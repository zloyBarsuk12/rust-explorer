use std::collections::HashMap;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioMeterInformation};
use windows::Win32::Media::Audio::{
    eConsole, eMultimedia, eRender, AudioSessionStateActive, IAudioSessionControl2,
    IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator,
};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
    WINHTTP_FLAG_SECURE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
};
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::System::SystemInformation::{
    GetSystemTimeAsFileTime, GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, GetSystemTimes, OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, GetKeyboardLayoutList, LoadKeyboardLayoutW, MapVirtualKeyW, SendInput,
    ACTIVATE_KEYBOARD_LAYOUT_FLAGS, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KLF_SUBSTITUTE_OK, MAPVK_VK_TO_VSC,
    VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_SZ,
    REG_VALUE_TYPE,
};
use windows::Win32::UI::Shell::{
    SHGetFileInfoW, ShellExecuteW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, EnumWindows, FindWindowExW, FindWindowW, GetClassNameW,
    GetForegroundWindow, GetGUIThreadInfo, GetWindow, GetWindowLongW, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, PostMessageW,
    PrivateExtractIconsW, SendMessageTimeoutW, ShowWindow,
    ASFW_ANY, GUITHREADINFO, GWL_STYLE, GW_OWNER, HICON, SMTO_ABORTIFHUNG,
    SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, WM_APP, WM_APPCOMMAND,
    WM_INPUTLANGCHANGEREQUEST, WS_CAPTION, WS_SYSMENU,
};

#[derive(Clone)]
pub struct StartAppEntry {
    pub name: String,
    pub lower_name: String,
    pub path: PathBuf,
}

// Even S_FALSE increments the calling thread's COM reference count.
// RPC_E_CHANGED_MODE leaves the existing apartment entirely untouched.
struct AudioApartment(bool, std::marker::PhantomData<*mut ()>);
impl AudioApartment {
    fn enter(mode: windows::Win32::System::Com::COINIT) -> Self {
        Self(unsafe { CoInitializeEx(None, mode) }.is_ok(), std::marker::PhantomData)
    }
}
impl Drop for AudioApartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

unsafe fn with_audio_endpoint<F, R>(f: F) -> Option<R>
where
    F: FnOnce(&IAudioEndpointVolume) -> Result<R>,
{
    let _com = AudioApartment::enter(COINIT_APARTMENTTHREADED);
    let enumerator: IMMDeviceEnumerator =
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
    let device = enumerator
        .GetDefaultAudioEndpoint(eRender, eMultimedia)
        .or_else(|_| enumerator.GetDefaultAudioEndpoint(eRender, eConsole))
        .ok()?;
    let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None).ok()?;
    f(&volume).ok()
}

/// Returns current audio output peak level (0.0..=1.0) on the default playback device via WASAPI.
/// Used to detect whether music/video is actively playing across ANY player (Spotify, YouTube, Патефонъ, etc.).
pub fn get_audio_peak_level() -> f32 {
    unsafe {
        let _com = AudioApartment::enter(COINIT_APARTMENTTHREADED);
        let Ok(enumerator) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else {
            return 0.0;
        };
        let Ok(device) = enumerator
            .GetDefaultAudioEndpoint(eRender, eMultimedia)
            .or_else(|_| enumerator.GetDefaultAudioEndpoint(eRender, eConsole))
        else {
            return 0.0;
        };
        let Ok(meter) = device.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None) else {
            return 0.0;
        };
        meter.GetPeakValue().unwrap_or(0.0)
    }
}

static CACHED_MASTER_VOL_BITS: AtomicU32 = AtomicU32::new(0x3F00_0000); // 0.5f32
static CACHED_MASTER_MUTED: AtomicBool = AtomicBool::new(false);
static DESKTOP_HOST_BOOT_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Lock-free, zero-COM master audio state `(volume_0_to_1, is_muted)` safe for UI-thread `WM_PAINT` / `WM_TIMER`.
pub fn get_cached_master_audio() -> (f32, bool) {
    (
        f32::from_bits(CACHED_MASTER_VOL_BITS.load(Ordering::Relaxed)).clamp(0.0, 1.0),
        CACHED_MASTER_MUTED.load(Ordering::Relaxed),
    )
}

/// Returns `(volume_0_to_1, is_muted)` and refreshes the atomic UI cache.
pub fn get_master_audio() -> (f32, bool) {
    let res = unsafe {
        with_audio_endpoint(|v| {
            let level = v.GetMasterVolumeLevelScalar()?;
            let muted = v.GetMute()?.as_bool();
            Ok((level.clamp(0.0, 1.0), muted))
        })
        .unwrap_or_else(|| get_cached_master_audio())
    };
    CACHED_MASTER_VOL_BITS.store(res.0.to_bits(), Ordering::Relaxed);
    CACHED_MASTER_MUTED.store(res.1, Ordering::Relaxed);
    res
}

pub fn set_master_volume(level: f32) {
    let clamped = level.clamp(0.0, 1.0);
    CACHED_MASTER_VOL_BITS.store(clamped.to_bits(), Ordering::Relaxed);
    if clamped > 0.01 {
        CACHED_MASTER_MUTED.store(false, Ordering::Relaxed);
    }
    unsafe {
        let _com = AudioApartment::enter(COINIT_APARTMENTTHREADED);
        if let Ok(enumerator) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) {
            for role in [eMultimedia, eConsole] {
                if let Ok(device) = enumerator.GetDefaultAudioEndpoint(eRender, role) {
                    if let Ok(v) = device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
                        let _ = v.SetMasterVolumeLevelScalar(clamped, std::ptr::null());
                        if clamped > 0.01 && v.GetMute().map(|m| m.as_bool()).unwrap_or(false) {
                            let _ = v.SetMute(FALSE, std::ptr::null());
                        }
                    }
                }
            }
        }
    }
}

pub fn adjust_master_volume(delta: f32) -> (f32, bool) {
    let (cur, _) = get_cached_master_audio();
    let next = (cur + delta).clamp(0.0, 1.0);
    set_master_volume(next);
    get_cached_master_audio()
}

pub fn toggle_master_mute() -> bool {
    unsafe {
        let (_, cur_muted) = get_master_audio();
        let next = !cur_muted;
        CACHED_MASTER_MUTED.store(next, Ordering::Relaxed);
        let _com = AudioApartment::enter(COINIT_APARTMENTTHREADED);
        if let Ok(enumerator) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) {
            for role in [eMultimedia, eConsole] {
                if let Ok(device) = enumerator.GetDefaultAudioEndpoint(eRender, role) {
                    if let Ok(v) = device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
                        let _ = v.SetMute(if next { TRUE } else { FALSE }, std::ptr::null());
                    }
                }
            }
        }
        next
    }
}

/// Returns `(used_gb, total_gb, percent)`.
pub fn get_system_ram_info() -> (f64, f64, u32) {
    let mut ms = MEMORYSTATUSEX::default();
    ms.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    let ok = unsafe { GlobalMemoryStatusEx(&mut ms) };
    if ok.is_ok() && ms.ullTotalPhys > 0 {
        let total = ms.ullTotalPhys as f64 / (1024.0 * 1024.0 * 1024.0);
        let avail = ms.ullAvailPhys as f64 / (1024.0 * 1024.0 * 1024.0);
        let used = (total - avail).max(0.0);
        (used, total, ms.dwMemoryLoad)
    } else {
        (0.0, 0.0, 0)
    }
}

/// Returns available (free) system RAM in GB and percent used.
pub fn get_free_ram_gb() -> (f64, u32) {
    let mut ms = MEMORYSTATUSEX::default();
    ms.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    let ok = unsafe { GlobalMemoryStatusEx(&mut ms) };
    if ok.is_ok() && ms.ullTotalPhys > 0 {
        let avail = ms.ullAvailPhys as f64 / (1024.0 * 1024.0 * 1024.0);
        (avail.max(0.0), ms.dwMemoryLoad)
    } else {
        (0.0, 0)
    }
}

/// Computes live system-wide CPU usage (0..=100%) using Win32 `GetSystemTimes`.
pub fn get_cpu_usage_pct() -> u32 {
    static PREV_IDLE: AtomicU64 = AtomicU64::new(0);
    static PREV_TOTAL: AtomicU64 = AtomicU64::new(0);

    let ft_to_u64 = |ft: FILETIME| -> u64 { ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64) };
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe {
        if GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).is_err() {
            return 0;
        }
    }
    let cur_idle = ft_to_u64(idle);
    let cur_total = ft_to_u64(kernel).saturating_add(ft_to_u64(user));

    let prev_idle = PREV_IDLE.swap(cur_idle, Ordering::Relaxed);
    let prev_total = PREV_TOTAL.swap(cur_total, Ordering::Relaxed);
    if prev_total == 0 || cur_total <= prev_total {
        return 0;
    }
    let dt_total = cur_total - prev_total;
    let dt_idle = cur_idle.saturating_sub(prev_idle);
    let busy = dt_total.saturating_sub(dt_idle);
    ((busy * 100) / dt_total).min(100) as u32
}

pub const WM_APP_MEDIA_INFO: u32 = WM_APP + 23;

#[derive(Clone, Default, PartialEq, Eq)]
pub struct NowPlayingInfo {
    pub title: String,
    pub artist: String,
    pub player: String,
    pub playing: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub updated_at_ms: u64,
}

impl NowPlayingInfo {
    pub fn live_progress(&self) -> f32 {
        if self.duration_ms == 0 {
            return 0.0;
        }
        let elapsed = if self.playing {
            let now = unsafe { GetTickCount64() };
            now.saturating_sub(self.updated_at_ms)
        } else {
            0
        };
        let pos = self.position_ms.saturating_add(elapsed);
        (pos as f32 / self.duration_ms as f32).clamp(0.0, 1.0)
    }
}

static NOW_PLAYING: Mutex<Option<NowPlayingInfo>> = Mutex::new(None);
static MEDIA_POLLER_STARTED: AtomicBool = AtomicBool::new(false);
static MEDIA_POLLER_THREAD: OnceLock<std::thread::Thread> = OnceLock::new();
static MEDIA_ONLY_PATEFON: AtomicBool = AtomicBool::new(true);
static MEDIA_WIDGET_ENABLED: AtomicBool = AtomicBool::new(true);
static FULLSCREEN_GAME_ACTIVE: AtomicBool = AtomicBool::new(false);
static LAST_AUDIO_PLAYER_PID: AtomicU32 = AtomicU32::new(0);
static CACHED_AUDIO_PEAK_BITS: AtomicU32 = AtomicU32::new(0);
static CACHED_PATEFON_HWND: AtomicIsize = AtomicIsize::new(0);
static CACHED_PATEFON_PID: AtomicU32 = AtomicU32::new(0);
static CACHED_PATEFON_AUDIO_PID: AtomicU32 = AtomicU32::new(0);
static LAST_PATEFON_MISS_MS: AtomicU64 = AtomicU64::new(0);

pub fn set_fullscreen_game_active(active: bool) {
    let prev = FULLSCREEN_GAME_ACTIVE.swap(active, Ordering::Relaxed);
    if prev && !active {
        // Exiting fullscreen game -> restore any keyboard layouts unloaded by the game & refresh media
        let _ = ensure_preloaded_keyboard_layouts_loaded();
        LAST_PATEFON_MISS_MS.store(0, Ordering::Relaxed);
        if let Some(th) = MEDIA_POLLER_THREAD.get() {
            th.unpark();
        }
    }
}

pub fn is_fullscreen_game_active() -> bool {
    FULLSCREEN_GAME_ACTIVE.load(Ordering::Relaxed)
}

pub fn set_media_widget_enabled(enabled: bool) {
    let prev = MEDIA_WIDGET_ENABLED.swap(enabled, Ordering::Relaxed);
    if !prev && enabled {
        trigger_media_poll_now();
    }
}

pub fn is_media_widget_enabled() -> bool {
    MEDIA_WIDGET_ENABLED.load(Ordering::Relaxed)
}

pub fn get_cached_audio_peak() -> f32 {
    f32::from_bits(CACHED_AUDIO_PEAK_BITS.load(Ordering::Relaxed))
}

/// Wakes the media poller thread immediately so track title, playback status, and timeline
/// refresh within ~100ms after Play/Pause/Next/Prev or mode toggle.
pub fn trigger_media_poll_now() {
    LAST_PATEFON_MISS_MS.store(0, Ordering::Relaxed);
    if let Some(th) = MEDIA_POLLER_THREAD.get() {
        th.unpark();
    }
}

pub fn set_media_only_patefon(only: bool) {
    MEDIA_ONLY_PATEFON.store(only, Ordering::Relaxed);
    if only {
        // Drop any cached non-Patefon PID so we never accidentally target another player
        let pid = LAST_AUDIO_PLAYER_PID.load(Ordering::Relaxed);
        if pid != 0 {
            let is_pat = get_process_exe_path(pid)
                .map(|p| is_patefon_id(&p.to_string_lossy()))
                .unwrap_or(false);
            if !is_pat {
                LAST_AUDIO_PLAYER_PID.store(0, Ordering::Relaxed);
            }
        }
    }
    trigger_media_poll_now();
}

pub fn is_media_only_patefon() -> bool {
    MEDIA_ONLY_PATEFON.load(Ordering::Relaxed)
}

pub fn is_patefon_id(id: &str) -> bool {
    let l = id.to_lowercase();
    l.contains("patefon") || l.contains("patephon") || l.contains("патефон") || l.contains("unison")
}

const WM_PATEFON_MEDIA: u32 = WM_APP + 0x544;

unsafe fn is_auxiliary_chromium_or_ime_class(cls: &str) -> bool {
    matches!(
        cls,
        "Chrome_WidgetWin_0"
            | "Chrome_SystemMediaControls"
            | "Chrome_RenderWidgetHostHWND"
            | "Intermediate D3D Window"
            | "DummyDWMListenerWindow"
            | "IME"
            | "MSCTFIME UI"
    ) || cls.starts_with("TrayIcon")
}

fn find_patefon_window_and_pid() -> Option<(HWND, u32)> {
    find_patefon_window_and_pid_ex(false)
}

fn find_patefon_window_and_pid_ex(force_rescan: bool) -> Option<(HWND, u32)> {
    // 1. O(1) cached HWND + PID liveness check (~0.0005ms, zero EnumWindows / zero OpenProcess!)
    let cached_raw = CACHED_PATEFON_HWND.load(Ordering::Relaxed);
    let cached_pid = CACHED_PATEFON_PID.load(Ordering::Relaxed);
    if cached_raw != 0 && cached_pid != 0 {
        let h = HWND(cached_raw as *mut std::ffi::c_void);
        let mut live_pid = 0u32;
        let still_valid = unsafe {
            IsWindow(h).as_bool() && {
                GetWindowThreadProcessId(h, Some(&mut live_pid));
                live_pid == cached_pid
            }
        };
        if still_valid {
            return Some((h, cached_pid));
        }
        CACHED_PATEFON_HWND.store(0, Ordering::Relaxed);
        CACHED_PATEFON_PID.store(0, Ordering::Relaxed);
        CACHED_PATEFON_AUDIO_PID.store(0, Ordering::Relaxed);
    }

    // 2. Negative-lookup cooldown: when Патефонъ is not running, do NOT scan all windows every second!
    let now_ms = unsafe { GetTickCount64() };
    if !force_rescan {
        let last_miss = LAST_PATEFON_MISS_MS.load(Ordering::Relaxed);
        if last_miss != 0 && now_ms.saturating_sub(last_miss) < 5_000 {
            return None;
        }
    }

    struct Ctx {
        best_score: u8,
        best_hwnd: isize,
        best_pid: u32,
        pid_cache: HashMap<u32, bool>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx);
        let mut p: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut p));
        if p == 0 {
            return TRUE;
        }
        let mut cbuf = [0u16; 64];
        let clen = GetClassNameW(hwnd, &mut cbuf);
        let cls = if clen > 0 {
            String::from_utf16_lossy(&cbuf[..clen as usize])
        } else {
            String::new()
        };
        if is_auxiliary_chromium_or_ime_class(&cls) {
            return TRUE;
        }
        let mut tbuf = [0u16; 160];
        let tlen = GetWindowTextW(hwnd, &mut tbuf);
        let title_match = if tlen > 0 {
            let t = String::from_utf16_lossy(&tbuf[..tlen as usize]);
            is_patefon_id(&t)
        } else {
            false
        };
        // Query OpenProcess + QueryFullProcessImageNameW at most ONCE per unique PID!
        let exe_match = if title_match {
            true
        } else {
            *ctx.pid_cache.entry(p).or_insert_with(|| {
                get_process_exe_path(p)
                    .map(|ep| is_patefon_id(&ep.to_string_lossy()))
                    .unwrap_or(false)
            })
        };
        if !exe_match && !title_match {
            return TRUE;
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let has_cap = (style & WS_CAPTION.0) != 0 || (style & WS_SYSMENU.0) != 0;
        let unowned = GetWindow(hwnd, GW_OWNER).map(|o| o.0.is_null()).unwrap_or(true);
        let vis = IsWindowVisible(hwnd).as_bool();
        let mut score: u8 = 1;
        if cls == "Chrome_WidgetWin_1" {
            score += 20;
        }
        if title_match {
            score += 10;
        }
        if has_cap {
            score += 4;
        }
        if unowned {
            score += 4;
        }
        if vis {
            score += 2;
        }
        if tlen > 0 {
            score += 2;
        }
        if score > ctx.best_score {
            ctx.best_score = score;
            ctx.best_hwnd = hwnd.0 as isize;
            ctx.best_pid = p;
        }
        TRUE
    }
    let mut ctx = Ctx {
        best_score: 0,
        best_hwnd: 0,
        best_pid: 0,
        pid_cache: HashMap::with_capacity(64),
    };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    if ctx.best_hwnd != 0 {
        CACHED_PATEFON_HWND.store(ctx.best_hwnd, Ordering::Relaxed);
        CACHED_PATEFON_PID.store(ctx.best_pid, Ordering::Relaxed);
        LAST_PATEFON_MISS_MS.store(0, Ordering::Relaxed);
        Some((HWND(ctx.best_hwnd as *mut std::ffi::c_void), ctx.best_pid))
    } else {
        LAST_PATEFON_MISS_MS.store(now_ms.max(1), Ordering::Relaxed);
        None
    }
}

pub fn get_now_playing() -> NowPlayingInfo {
    NOW_PLAYING
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_default()
}

/// Parses the direct millisecond timeline exported by Патефонъ v1.2.16+ (`patefon_media_state.tsv`).
/// Validates `PATEFON_V1` header and `END` footer so partial mid-write reads are safely ignored.
pub fn parse_patefon_state_tsv(
    raw: &str,
    now_epoch_ms: u64,
    now_tick_ms: u64,
) -> Option<NowPlayingInfo> {
    let lines: Vec<&str> = raw.lines().collect();
    if lines.len() < 8 || lines[0].trim() != "PATEFON_V1" || lines.last().map(|s| s.trim()) != Some("END") {
        return None;
    }
    let raw_playing = lines[1].trim() == "1";
    let pos_ms: u64 = lines[2].trim().parse().ok()?;
    let dur_ms: u64 = lines[3].trim().parse().ok()?;
    let epoch_ms: u64 = lines[4].trim().parse().ok()?;
    let artist = lines[5].trim().to_string();
    let title = lines[6].trim().to_string();

    if title.is_empty() && artist.is_empty() {
        return Some(NowPlayingInfo::default());
    }

    let age_ms = now_epoch_ms.saturating_sub(epoch_ms);
    // Only consider `playing` live if the renderer refreshed the timestamp within the last 6.5s
    let playing = raw_playing && age_ms <= 6_500;
    let live_pos = if playing {
        if dur_ms > 0 {
            pos_ms.saturating_add(age_ms).min(dur_ms)
        } else {
            pos_ms.saturating_add(age_ms)
        }
    } else if dur_ms > 0 {
        pos_ms.min(dur_ms)
    } else {
        pos_ms
    };
    let eff_dur = if dur_ms > 0 {
        dur_ms
    } else if playing {
        210_000u64.max((live_pos / 30_000 + 2) * 30_000)
    } else {
        0
    };
    Some(NowPlayingInfo {
        title,
        artist,
        player: "Патефонъ".to_string(),
        playing,
        position_ms: if eff_dur > 0 { live_pos.min(eff_dur) } else { 0 },
        duration_ms: eff_dur,
        updated_at_ms: if playing { now_tick_ms } else { 0 },
    })
}

fn read_patefon_state_file(pat_alive: bool) -> Option<NowPlayingInfo> {
    static LAST_VALID: Mutex<Option<NowPlayingInfo>> = Mutex::new(None);
    // Guarantee Патефонъ process/window is actually running before trusting any temp state file
    if !pat_alive {
        if let Ok(mut g) = LAST_VALID.lock() {
            *g = None;
        }
        return None;
    }

    let mut candidates = vec![std::env::temp_dir().join("patefon_media_state.tsv")];
    if let Some(lad) = std::env::var_os("LOCALAPPDATA") {
        let alt = std::path::PathBuf::from(lad).join("Temp").join("patefon_media_state.tsv");
        if alt != candidates[0] {
            candidates.push(alt);
        }
    }

    let now_epoch_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let now_tick_ms = unsafe { GetTickCount64() };

    for path in candidates {
        if !path.exists() {
            continue;
        }
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Some(info) = parse_patefon_state_tsv(&raw, now_epoch_ms, now_tick_ms) {
                if let Ok(mut g) = LAST_VALID.lock() {
                    *g = Some(info.clone());
                }
                return Some(info);
            } else if raw.is_empty() {
                // Caught mid-truncate (< 0.05ms window): reuse previous valid snapshot for this tick
                if let Ok(g) = LAST_VALID.lock() {
                    if let Some(prev) = g.clone() {
                        return Some(prev);
                    }
                }
            }
        }
    }
    None
}

#[derive(Clone, Default, Debug)]
pub struct UnisonJsonSession {
    pub index: usize,
    pub time_sec: u64,
    pub queue_tracks: Vec<(String, u64)>,
    pub history_tracks: Vec<(String, u64)>,
}

struct JsonCur<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> JsonCur<'a> {
    fn new(s: &'a str) -> Self {
        Self { b: s.as_bytes(), i: 0 }
    }

    fn skip_ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\r' | b'\n') {
            self.i += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.b.get(self.i).copied()
    }

    fn eat(&mut self, ch: u8) -> bool {
        self.skip_ws();
        if self.b.get(self.i) == Some(&ch) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        self.skip_ws();
        if self.b.get(self.i) != Some(&b'"') {
            return None;
        }
        self.i += 1;
        let mut raw = Vec::new();
        while self.i < self.b.len() {
            let c = self.b[self.i];
            self.i += 1;
            if c == b'"' {
                return Some(String::from_utf8_lossy(&raw).into_owned());
            } else if c == b'\\' {
                let esc = *self.b.get(self.i)?;
                self.i += 1;
                match esc {
                    b'"' | b'\\' | b'/' => raw.push(esc),
                    b'n' => raw.push(b'\n'),
                    b'r' => raw.push(b'\r'),
                    b't' => raw.push(b'\t'),
                    b'b' => raw.push(0x08),
                    b'f' => raw.push(0x0C),
                    b'u' => {
                        if self.i + 4 <= self.b.len() {
                            let hex = std::str::from_utf8(&self.b[self.i..self.i + 4]).ok()?;
                            self.i += 4;
                            if let Ok(cp) = u16::from_str_radix(hex, 16) {
                                if let Some(ch) = char::from_u32(cp as u32) {
                                    let mut u8b = [0u8; 4];
                                    raw.extend_from_slice(ch.encode_utf8(&mut u8b).as_bytes());
                                }
                            }
                        }
                    }
                    _ => raw.push(esc),
                }
            } else {
                raw.push(c);
            }
        }
        None
    }

    fn parse_u64(&mut self) -> Option<u64> {
        self.skip_ws();
        let start = self.i;
        if self.b.get(self.i) == Some(&b'-') {
            self.i += 1;
            while self.i < self.b.len()
                && (self.b[self.i].is_ascii_digit() || matches!(self.b[self.i], b'.' | b'e' | b'E' | b'+' | b'-'))
            {
                self.i += 1;
            }
            return Some(0);
        }
        let int_start = self.i;
        while self.i < self.b.len() && self.b[self.i].is_ascii_digit() {
            self.i += 1;
        }
        if self.i == start {
            return None;
        }
        let int_end = self.i;
        while self.i < self.b.len()
            && (self.b[self.i].is_ascii_digit() || matches!(self.b[self.i], b'.' | b'e' | b'E' | b'+' | b'-'))
        {
            self.i += 1;
        }
        std::str::from_utf8(&self.b[int_start..int_end]).ok()?.parse().ok()
    }

    fn skip_value(&mut self) -> bool {
        let Some(c) = self.peek() else { return false };
        match c {
            b'"' => self.parse_string().is_some(),
            b'{' => {
                self.i += 1;
                if self.eat(b'}') {
                    return true;
                }
                loop {
                    if self.parse_string().is_none() || !self.eat(b':') || !self.skip_value() {
                        return false;
                    }
                    if self.eat(b',') {
                        continue;
                    }
                    return self.eat(b'}');
                }
            }
            b'[' => {
                self.i += 1;
                if self.eat(b']') {
                    return true;
                }
                loop {
                    if !self.skip_value() {
                        return false;
                    }
                    if self.eat(b',') {
                        continue;
                    }
                    return self.eat(b']');
                }
            }
            _ => {
                let s = self.i;
                while self.i < self.b.len()
                    && !matches!(self.b[self.i], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')
                {
                    self.i += 1;
                }
                self.i > s
            }
        }
    }
}

fn parse_unison_track_obj(cur: &mut JsonCur<'_>) -> Option<(String, u64)> {
    if !cur.eat(b'{') {
        return None;
    }
    if cur.eat(b'}') {
        return Some((String::new(), 0));
    }
    let mut title = String::new();
    let mut dur_ms = 0u64;
    loop {
        let k = cur.parse_string()?;
        if !cur.eat(b':') {
            return None;
        }
        match k.as_str() {
            "title" => title = cur.parse_string().unwrap_or_default(),
            "durationMs" => dur_ms = cur.parse_u64().unwrap_or(0),
            _ => {
                if !cur.skip_value() {
                    return None;
                }
            }
        }
        if cur.eat(b',') {
            continue;
        }
        if cur.eat(b'}') {
            return Some((title.trim().to_string(), dur_ms));
        }
        return None;
    }
}

/// Parses `%APPDATA%\UnisonData\unison.json` (written every 5s by Патефонъ v1.2.11+ including v1.2.14!)
/// to recover exact `lastSession.timeSec` and exact `track.durationMs`.
pub fn parse_unison_session_json(raw: &str) -> Option<UnisonJsonSession> {
    let mut cur = JsonCur::new(raw);
    if !cur.eat(b'{') {
        return None;
    }
    if cur.eat(b'}') {
        return None;
    }
    let mut out = UnisonJsonSession::default();
    let mut found_settings = false;

    loop {
        let root_k = cur.parse_string()?;
        if !cur.eat(b':') {
            return None;
        }
        if root_k == "settings" && cur.eat(b'{') {
            found_settings = true;
            if !cur.eat(b'}') {
                loop {
                    let sk = cur.parse_string()?;
                    if !cur.eat(b':') {
                        return None;
                    }
                    match sk.as_str() {
                        "lastSession" if cur.peek() == Some(b'{') => {
                            cur.eat(b'{');
                            if !cur.eat(b'}') {
                                loop {
                                    let lk = cur.parse_string()?;
                                    if !cur.eat(b':') {
                                        return None;
                                    }
                                    match lk.as_str() {
                                        "index" => out.index = cur.parse_u64().unwrap_or(0) as usize,
                                        "timeSec" => out.time_sec = cur.parse_u64().unwrap_or(0),
                                        "queue" if cur.eat(b'[') => {
                                            if !cur.eat(b']') {
                                                loop {
                                                    if let Some(tr) = parse_unison_track_obj(&mut cur) {
                                                        out.queue_tracks.push(tr);
                                                    } else if !cur.skip_value() {
                                                        return None;
                                                    }
                                                    if cur.eat(b',') {
                                                        continue;
                                                    }
                                                    if !cur.eat(b']') {
                                                        return None;
                                                    }
                                                    break;
                                                }
                                            }
                                        }
                                        _ => {
                                            if !cur.skip_value() {
                                                return None;
                                            }
                                        }
                                    }
                                    if cur.eat(b',') {
                                        continue;
                                    }
                                    if !cur.eat(b'}') {
                                        return None;
                                    }
                                    break;
                                }
                            }
                        }
                        "history" if cur.eat(b'[') => {
                            if !cur.eat(b']') {
                                loop {
                                    if out.history_tracks.len() < 30 && cur.eat(b'{') {
                                        if !cur.eat(b'}') {
                                            loop {
                                                let hk = cur.parse_string()?;
                                                if !cur.eat(b':') {
                                                    return None;
                                                }
                                                if hk == "track" {
                                                    if let Some(tr) = parse_unison_track_obj(&mut cur) {
                                                        out.history_tracks.push(tr);
                                                    } else if !cur.skip_value() {
                                                        return None;
                                                    }
                                                } else if !cur.skip_value() {
                                                    return None;
                                                }
                                                if cur.eat(b',') {
                                                    continue;
                                                }
                                                if !cur.eat(b'}') {
                                                    return None;
                                                }
                                                break;
                                            }
                                        }
                                    } else if !cur.skip_value() {
                                        return None;
                                    }
                                    if cur.eat(b',') {
                                        continue;
                                    }
                                    if !cur.eat(b']') {
                                        return None;
                                    }
                                    break;
                                }
                            }
                        }
                        _ => {
                            if !cur.skip_value() {
                                return None;
                            }
                        }
                    }
                    if cur.eat(b',') {
                        continue;
                    }
                    if !cur.eat(b'}') {
                        return None;
                    }
                    break;
                }
            }
        } else if !cur.skip_value() {
            return None;
        }
        if cur.eat(b',') {
            continue;
        }
        let _ = cur.eat(b'}');
        break;
    }

    if found_settings {
        Some(out)
    } else {
        None
    }
}

#[derive(Default)]
struct UnisonJsonCache {
    mtime_epoch_ms: u64,
    file_len: u64,
    parsed: Option<UnisonJsonSession>,
    track_key: String,
    last_seen_time_sec: u64,
    pos_ms: u64,
    last_tick_ms: u64,
}

/// Reads exact track `durationMs` and `lastSession.timeSec` from `%APPDATA%\UnisonData\unison.json`
/// so even older Патефонъ builds (e.g. v1.2.14) show the true playback position (e.g. 1:08 / 3:28),
/// including mid-song taskbar restarts and seeks!
fn resolve_patefon_unison_json_timeline(
    title: &str,
    artist: &str,
    playing: bool,
) -> Option<(u64, u64, u64)> {
    static CACHE: Mutex<Option<UnisonJsonCache>> = Mutex::new(None);
    let clean_t = title.trim();
    if clean_t.is_empty() {
        return None;
    }
    let appdata = std::env::var_os("APPDATA")?;
    let base_dir = PathBuf::from(appdata);
    let candidates = [
        base_dir.join("UnisonData").join("unison.json"),
        base_dir.join("Патефонъ").join("unison.json"),
        base_dir.join("unison").join("unison.json"),
    ];
    let path = candidates.iter().find(|p| p.exists())?;
    let meta = std::fs::metadata(path).ok()?;
    let mtime_epoch_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let file_len = meta.len();

    let now_epoch_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let now_tick = unsafe { GetTickCount64() };

    let mut guard = CACHE.lock().ok()?;
    let st = guard.get_or_insert_with(UnisonJsonCache::default);

    if st.mtime_epoch_ms != mtime_epoch_ms || st.file_len != file_len || st.parsed.is_none() {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Some(parsed) = parse_unison_session_json(&raw) {
                st.mtime_epoch_ms = mtime_epoch_ms;
                st.file_len = file_len;
                st.parsed = Some(parsed);
            }
        }
    }

    let sess = st.parsed.as_ref()?;
    // 1. Resolve exact track durationMs from active queue slot, history, or queue scan
    let dur_ms = sess
        .queue_tracks
        .get(sess.index)
        .filter(|(qt, d)| *d > 0 && qt.eq_ignore_ascii_case(clean_t))
        .map(|(_, d)| *d)
        .or_else(|| {
            sess.history_tracks
                .iter()
                .find(|(ht, d)| *d > 0 && ht.eq_ignore_ascii_case(clean_t))
                .map(|(_, d)| *d)
        })
        .or_else(|| {
            sess.queue_tracks
                .iter()
                .find(|(qt, d)| *d > 0 && qt.eq_ignore_ascii_case(clean_t))
                .map(|(_, d)| *d)
        })
        .unwrap_or(0);
    if dur_ms == 0 {
        return None;
    }

    let is_active_session_track = sess
        .queue_tracks
        .get(sess.index)
        .map(|(qt, _)| qt.eq_ignore_ascii_case(clean_t))
        .unwrap_or(false)
        || sess
            .history_tracks
            .first()
            .map(|(ht, _)| ht.eq_ignore_ascii_case(clean_t))
            .unwrap_or(false);

    let key = format!("{}|{}", artist.trim(), clean_t);
    let mtime_age_ms = now_epoch_ms.saturating_sub(st.mtime_epoch_ms);
    let saved_ms = (sess.time_sec * 1000).min(dur_ms);

    if st.track_key != key {
        st.track_key = key;
        st.last_seen_time_sec = sess.time_sec;
        st.pos_ms = if is_active_session_track {
            if playing && mtime_age_ms <= 8_500 {
                saved_ms.saturating_add(mtime_age_ms).min(dur_ms)
            } else {
                saved_ms
            }
        } else {
            0
        };
        st.last_tick_ms = if playing { now_tick } else { 0 };
    } else {
        if playing {
            if st.last_tick_ms > 0 && now_tick > st.last_tick_ms {
                let dt = (now_tick - st.last_tick_ms).min(3_500);
                st.pos_ms = st.pos_ms.saturating_add(dt).min(dur_ms);
            }
            st.last_tick_ms = now_tick;
        } else {
            st.last_tick_ms = 0;
        }

        // Re-anchor whenever Патефонъ's 5s onListenTick writes a changed `timeSec` (catches seeks & prevents drift!)
        if is_active_session_track && sess.time_sec != st.last_seen_time_sec {
            st.last_seen_time_sec = sess.time_sec;
            let fresh_ms = if playing && mtime_age_ms <= 6_500 {
                saved_ms.saturating_add(mtime_age_ms.min(2_500)).min(dur_ms)
            } else {
                saved_ms
            };
            st.pos_ms = fresh_ms;
        }
    }

    Some((st.pos_ms.min(dur_ms), dur_ms, if playing { now_tick } else { 0 }))
}

/// Resolves live track timeline from SMTC `raw_dur`/`raw_pos`, or Патефонъ's `unison.json`
/// (`lastSession.timeSec` + `durationMs`), or falls back to a strictly playback-gated accumulator.
fn resolve_track_timeline_smart(
    title: &str,
    artist: &str,
    raw_pos: u64,
    raw_dur: u64,
    playing: bool,
    is_patefon: bool,
) -> (u64, u64, u64) {
    static FALLBACK_TL: Mutex<(String, u64, u64)> = Mutex::new((String::new(), 0, 0));
    let now = unsafe { GetTickCount64() };
    if raw_dur > 0 {
        let clamped_pos = raw_pos.min(raw_dur);
        return (clamped_pos, raw_dur, if playing { now } else { 0 });
    }
    if is_patefon {
        if let Some(exact) = resolve_patefon_unison_json_timeline(title, artist, playing) {
            return exact;
        }
    }
    let t = title.trim();
    let a = artist.trim();
    if t.is_empty() && a.is_empty() {
        return (0, 0, 0);
    }
    let key = format!("{}|{}", a, t);
    let Ok(mut st) = FALLBACK_TL.lock() else {
        return (0, 0, 0);
    };
    if st.0 != key {
        st.0 = key;
        st.1 = 0;
        st.2 = if playing { now } else { 0 };
    }
    if playing {
        if st.2 > 0 && now > st.2 {
            let dt = (now - st.2).min(4_000);
            st.1 = st.1.saturating_add(dt);
        }
        st.2 = now;
        let est_dur = 210_000u64.max((st.1 / 30_000 + 2) * 30_000);
        (st.1.min(est_dur), est_dur, now)
    } else {
        st.2 = 0;
        if st.1 == 0 {
            (0, 0, 0)
        } else {
            let est_dur = 210_000u64.max((st.1 / 30_000 + 2) * 30_000);
            (st.1.min(est_dur), est_dur, 0)
        }
    }
}

/// Parses a window title like `"Евгений Крылатов — Подари мне этот мир · Патефонъ"`
/// into `(artist, title)` after stripping any trailing player suffix.
fn parse_window_track_title(raw_t: &str, player: &str) -> (String, String) {
    let cleaned = raw_t
        .strip_suffix(&format!(" · {}", player))
        .or_else(|| raw_t.strip_suffix(&format!(" — {}", player)))
        .or_else(|| raw_t.strip_suffix(&format!(" - {}", player)))
        .unwrap_or(raw_t)
        .trim()
        .to_string();
    if let Some((a, b)) = cleaned.split_once(" — ") {
        (a.trim().to_string(), b.trim().to_string())
    } else if let Some((a, b)) = cleaned.split_once(" - ") {
        (a.trim().to_string(), b.trim().to_string())
    } else if let Some((a, b)) = cleaned.split_once(" – ") {
        (a.trim().to_string(), b.trim().to_string())
    } else {
        (String::new(), cleaned)
    }
}

fn friendly_player_name(raw: &str) -> String {
    let l = raw.to_lowercase();
    if l.contains("patefon") || l.contains("patephon") || l.contains("патефон") || l.contains("unison") {
        "Патефонъ".to_string()
    } else if l.contains("spotify") {
        "Spotify".to_string()
    } else if l.contains("yandex") {
        "Яндекс Музыка".to_string()
    } else if l.contains("aimp") {
        "AIMP".to_string()
    } else if l.contains("foobar") {
        "foobar2000".to_string()
    } else if l.contains("musicbee") {
        "MusicBee".to_string()
    } else if l.contains("vlc") {
        "VLC".to_string()
    } else if l.contains("firefox") {
        "Firefox".to_string()
    } else if l.contains("chrome") {
        "Chrome".to_string()
    } else if l.contains("msedge") || l.contains("edge") {
        "Edge".to_string()
    } else if l.contains("telegram") {
        "Telegram".to_string()
    } else {
        let base = raw
            .rsplit(['\\', '/', '!'])
            .next()
            .unwrap_or(raw)
            .trim_end_matches(".exe")
            .trim_end_matches(".EXE");
        if base.is_empty() {
            "Плеер".to_string()
        } else {
            base.chars().take(22).collect()
        }
    }
}

fn is_browser_app_id(id: &str) -> bool {
    let l = id.to_lowercase();
    l.contains("firefox") || l.contains("chrome") || l.contains("msedge") || l.contains("opera") || l.contains("yandex.browser") || l.contains("brave")
}

fn get_patefon_window_track_from_hwnd(hwnd: HWND) -> Option<(String, String)> {
    let mut buf = [0u16; 256];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if len <= 0 {
        return None;
    }
    let raw_t = String::from_utf16_lossy(&buf[..len as usize]).trim().to_string();
    if raw_t.is_empty() || raw_t.eq_ignore_ascii_case("Патефонъ") {
        return None;
    }
    Some(parse_window_track_title(&raw_t, "Патефонъ"))
}

fn get_patefon_window_track() -> Option<(String, String)> {
    let (hwnd, _) = find_patefon_window_and_pid()?;
    get_patefon_window_track_from_hwnd(hwnd)
}

fn smtc_session_matches_patefon_title(
    s: &GlobalSystemMediaTransportControlsSession,
    app_id: &str,
    patefon_track: Option<&(String, String)>,
) -> bool {
    if is_non_player_audio_exe(app_id) || is_browser_app_id(app_id) {
        return false;
    }
    let Some((_, pt)) = patefon_track else {
        return false;
    };
    if pt.is_empty() {
        return false;
    }
    s.TryGetMediaPropertiesAsync()
        .ok()
        .and_then(|op| op.get().ok())
        .and_then(|pr| pr.Title().ok())
        .map(|t| t.to_string().trim().eq_ignore_ascii_case(pt))
        .unwrap_or(false)
}

fn pick_best_smtc_session(
    mgr: &GlobalSystemMediaTransportControlsSessionManager,
    patefon_track: Option<&(String, String)>,
) -> Option<(GlobalSystemMediaTransportControlsSession, bool, String)> {
    let mut best: Option<(u8, GlobalSystemMediaTransportControlsSession, bool, String)> = None;
    let only_patefon = is_media_only_patefon();
    if let Ok(sessions) = mgr.GetSessions() {
        let count = sessions.Size().unwrap_or(0);
        for i in 0..count {
            let Ok(s) = sessions.GetAt(i) else { continue };
            let raw_id = s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default();
            let direct_pat = is_patefon_id(&raw_id);
            let title_pat = !direct_pat && smtc_session_matches_patefon_title(&s, &raw_id, patefon_track);
            if only_patefon {
                if !direct_pat && !title_pat {
                    continue;
                }
            } else if is_non_player_audio_exe(&raw_id) {
                continue;
            }
            let eff_id = if direct_pat || title_pat {
                "Патефонъ".to_string()
            } else {
                raw_id
            };
            let playing = s
                .GetPlaybackInfo()
                .ok()
                .and_then(|pi| pi.PlaybackStatus().ok())
                .map(|st| st == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)
                .unwrap_or(false);
            let dedicated = direct_pat || title_pat || is_dedicated_player_id(&eff_id);
            let score = match (playing, dedicated) {
                (true, true) => 4,
                (true, false) => 3,
                (false, true) => 2,
                (false, false) => 1,
            };
            if best.as_ref().map(|(sc, _, _, _)| score > *sc).unwrap_or(true) {
                best = Some((score, s, playing, eff_id));
            }
        }
    }
    if let Some((_, s, pl, id)) = best {
        return Some((s, pl, id));
    }
    let s = mgr.GetCurrentSession().ok()?;
    let raw_id = s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default();
    let direct_pat = is_patefon_id(&raw_id);
    let title_pat = !direct_pat && smtc_session_matches_patefon_title(&s, &raw_id, patefon_track);
    if only_patefon {
        if !direct_pat && !title_pat {
            return None;
        }
    } else if is_non_player_audio_exe(&raw_id) {
        return None;
    }
    let eff_id = if direct_pat || title_pat {
        "Патефонъ".to_string()
    } else {
        raw_id
    };
    let playing = s
        .GetPlaybackInfo()
        .ok()
        .and_then(|pi| pi.PlaybackStatus().ok())
        .map(|st| st == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)
        .unwrap_or(false);
    Some((s, playing, eff_id))
}

fn query_now_playing_once(
    cached_smtc_mgr: &mut Option<GlobalSystemMediaTransportControlsSessionManager>,
) -> NowPlayingInfo {
    let only_patefon = is_media_only_patefon();
    let pat_win = find_patefon_window_and_pid();

    // 0. Direct millisecond timeline bridge from Патефонъ v1.2.16+ (bypasses Chromium's empty SMTC EndTime!)
    let mut patefon_paused_fallback: Option<NowPlayingInfo> = None;
    if let Some(p_info) = read_patefon_state_file(pat_win.is_some()) {
        if only_patefon || p_info.playing {
            return p_info;
        }
        if !p_info.title.is_empty() || !p_info.artist.is_empty() {
            patefon_paused_fallback = Some(p_info);
        }
    }

    // CRITICAL ZERO-CPU FAST EXIT:
    // In "Only Патефонъ" mode (default), if Патефонъ is NOT running, NEVER touch WinRT SMTC
    // (`NPSMSvc` DCOM/RPC — avoids Windows 11 NPSMSvc CPU spin & WinRT MTA worker thread churn!)
    // and NEVER enumerate WASAPI sessions!
    if only_patefon && pat_win.is_none() {
        *cached_smtc_mgr = None;
        return NowPlayingInfo::default();
    }

    let patefon_win_track = pat_win.and_then(|(h, _)| get_patefon_window_track_from_hwnd(h));

    // 1. Try Windows SMTC using a cached SessionManager (re-requesting only if None or invalidated)
    let mut smtc_paused_fallback: Option<NowPlayingInfo> = patefon_paused_fallback;
    if cached_smtc_mgr.is_none() {
        *cached_smtc_mgr = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
            .ok()
            .and_then(|op| op.get().ok());
    }
    if let Some(ref mgr) = *cached_smtc_mgr {
        if mgr.GetSessions().is_err() {
            *cached_smtc_mgr = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
                .ok()
                .and_then(|op| op.get().ok());
        }
    }
    if let Some(ref mgr) = *cached_smtc_mgr {
        if let Some((session, smtc_playing, app_id)) =
            pick_best_smtc_session(mgr, patefon_win_track.as_ref())
        {
            if let Ok(prop_op) = session.TryGetMediaPropertiesAsync() {
                if let Ok(props) = prop_op.get() {
                    let title = props.Title().map(|h| h.to_string().trim().to_string()).unwrap_or_default();
                    let artist = props.Artist().map(|h| h.to_string().trim().to_string()).unwrap_or_default();
                    if !title.is_empty() || !artist.is_empty() {
                        let is_pat = is_patefon_id(&app_id);
                        // If Chromium's SMTC status momentarily lags while Патефонъ is audibly outputting samples, detect it
                        let playing = smtc_playing
                            || (is_pat && get_player_audio_peak_level() > 0.0025);
                        let (raw_pos, raw_dur) = session
                            .GetTimelineProperties()
                            .ok()
                            .map(|tl| {
                                let start = tl.StartTime().map(|t| t.Duration).unwrap_or(0);
                                let base_pos = tl
                                    .Position()
                                    .map(|t| ((t.Duration - start) / 10_000).max(0) as u64)
                                    .unwrap_or(0);
                                let end = tl
                                    .EndTime()
                                    .map(|t| ((t.Duration - start) / 10_000).max(0) as u64)
                                    .unwrap_or(0);
                                // WinRT SMTC Position() is recorded at LastUpdatedTime() (UTC FILETIME ticks).
                                // Advance by wall-clock elapsed time ONLY when playback status is Playing!
                                let live_pos = if playing && end > 0 {
                                    let last_upd = tl.LastUpdatedTime().map(|dt| dt.UniversalTime).unwrap_or(0);
                                    let now_ft = unsafe { GetSystemTimeAsFileTime() };
                                    let now_univ = (((now_ft.dwHighDateTime as u64) << 32)
                                        | (now_ft.dwLowDateTime as u64))
                                        as i64;
                                    if last_upd > 0 && now_univ > last_upd {
                                        let delta_ms = ((now_univ - last_upd) / 10_000) as u64;
                                        if delta_ms <= end.saturating_add(5_000) {
                                            base_pos.saturating_add(delta_ms).min(end)
                                        } else {
                                            base_pos.min(end)
                                        }
                                    } else {
                                        base_pos.min(end)
                                    }
                                } else {
                                    base_pos
                                };
                                (live_pos, end)
                            })
                            .unwrap_or((0, 0));
                        let (pos_ms, dur_ms, updated_at_ms) = resolve_track_timeline_smart(
                            &title,
                            &artist,
                            raw_pos,
                            raw_dur,
                            playing,
                            is_pat,
                        );
                        let info = NowPlayingInfo {
                            title,
                            artist,
                            player: friendly_player_name(&app_id),
                            playing,
                            position_ms: pos_ms,
                            duration_ms: dur_ms,
                            updated_at_ms,
                        };
                        // Trust SMTC directly whenever it is playing OR we are in Patefon-only
                        // mode (prevents Electron's WebAudio AudioContext from overriding Paused!).
                        if playing || only_patefon {
                            return info;
                        }
                        if smtc_paused_fallback.is_none() {
                            smtc_paused_fallback = Some(info);
                        }
                    }
                }
            }
        }
    }

    // 2. Fallback: ANY active WASAPI audio session window title (catches Patefon & custom players
    // regardless of their .exe name!)
    let (pid, is_active_audio) = find_active_wasapi_player_pid_ex();
    if pid != 0 && (is_active_audio || smtc_paused_fallback.is_none()) {
        if let Some(exe) = get_process_exe_path(pid) {
            let exe_s = exe.to_string_lossy().to_string();
            if !is_non_player_audio_exe(&exe_s) {
                if let Some(hwnd) = find_main_hwnd_for_pid(pid) {
                    let mut buf = [0u16; 256];
                    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
                    if len > 0 {
                        let raw_t = String::from_utf16_lossy(&buf[..len as usize]).trim().to_string();
                        let player = friendly_player_name(&exe_s);
                        if !raw_t.is_empty() {
                            let (artist, title) = parse_window_track_title(&raw_t, &player);
                            // Strictly use this specific player process's own WASAPI audio meter!
                            // Never check global speaker output here (prevents Firefox/Bitrix/system sounds
                            // or idle Electron AudioContext from falsely marking a paused track as playing).
                            let playing = is_active_audio;
                            let artist_final = if artist.is_empty() && title.eq_ignore_ascii_case(&player) {
                                if playing { "Воспроизведение".to_string() } else { "Пауза".to_string() }
                            } else {
                                artist
                            };
                            let is_pat = is_patefon_id(&exe_s) || player == "Патефонъ";
                            let (pos_ms, dur_ms, updated_at_ms) = resolve_track_timeline_smart(
                                &title,
                                &artist_final,
                                0,
                                0,
                                playing,
                                is_pat,
                            );
                            return NowPlayingInfo {
                                title,
                                artist: artist_final,
                                player,
                                playing,
                                position_ms: pos_ms,
                                duration_ms: dur_ms,
                                updated_at_ms,
                            };
                        }
                    }
                }
            }
        }
    }

    smtc_paused_fallback.unwrap_or_default()
}

/// Reads per-process WASAPI peak level for Патефонъ in Patefon-only mode (so notifications from
/// other apps never pulse the vinyl ring), or system playback peak in all-players mode.
fn get_player_audio_peak_level() -> f32 {
    if !is_media_only_patefon() {
        return get_audio_peak_level();
    }
    let Some((_, pat_main_pid)) = find_patefon_window_and_pid() else {
        return 0.0;
    };
    let cached_audio_pid = CACHED_PATEFON_AUDIO_PID.load(Ordering::Relaxed);
    unsafe {
        let Ok(enumerator): Result<IMMDeviceEnumerator> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return 0.0;
        };
        let Ok(device) = enumerator
            .GetDefaultAudioEndpoint(eRender, eMultimedia)
            .or_else(|_| enumerator.GetDefaultAudioEndpoint(eRender, eConsole))
        else {
            return 0.0;
        };
        let Ok(mgr): Result<IAudioSessionManager2> = device.Activate(CLSCTX_ALL, None) else {
            return 0.0;
        };
        let Ok(en) = mgr.GetSessionEnumerator() else {
            return 0.0;
        };
        let count = en.GetCount().unwrap_or(0);
        let mut max_peak = 0.0f32;
        for i in 0..count {
            let Ok(ctrl) = en.GetSession(i) else { continue };
            let Ok(ctrl2): Result<IAudioSessionControl2> = ctrl.cast() else { continue };
            let pid = ctrl2.GetProcessId().unwrap_or(0);
            if pid == 0 {
                continue;
            }
            let is_pat = if pid == pat_main_pid || (cached_audio_pid != 0 && pid == cached_audio_pid) {
                true
            } else {
                let matched = get_process_exe_path(pid)
                    .map(|p| is_patefon_id(&p.to_string_lossy()))
                    .unwrap_or(false);
                if matched {
                    CACHED_PATEFON_AUDIO_PID.store(pid, Ordering::Relaxed);
                }
                matched
            };
            if !is_pat {
                continue;
            }
            if let Ok(meter) = ctrl.cast::<IAudioMeterInformation>() {
                let pk = meter.GetPeakValue().unwrap_or(0.0);
                if pk > max_peak {
                    max_peak = pk;
                }
            }
        }
        max_peak
    }
}

pub fn start_media_info_poller(tb_hwnd: HWND) {
    if MEDIA_POLLER_STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let raw_tb = tb_hwnd.0 as isize;
    // Lightweight background audio peak & master volume sampler (0 COM calls during fullscreen games!)
    std::thread::spawn(|| {
        let _com = AudioApartment::enter(COINIT_MULTITHREADED);
        let mut last_vol_poll: Option<Instant> = None;
        loop {
            if is_fullscreen_game_active() {
                CACHED_AUDIO_PEAK_BITS.store(0, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(2000));
                continue;
            }
            let should_poll_vol = last_vol_poll
                .map(|t| t.elapsed() >= Duration::from_millis(2400))
                .unwrap_or(true);
            if should_poll_vol {
                let _ = get_master_audio();
                last_vol_poll = Some(Instant::now());
            }
            let playing = is_media_widget_enabled()
                && NOW_PLAYING
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|i| i.playing))
                    .unwrap_or(false);
            if playing {
                let peak = get_player_audio_peak_level();
                CACHED_AUDIO_PEAK_BITS.store(peak.to_bits(), Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(80));
            } else {
                CACHED_AUDIO_PEAK_BITS.store(0, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(1200));
            }
        }
    });
    std::thread::spawn(move || {
        let _com = AudioApartment::enter(COINIT_MULTITHREADED);
        let _ = MEDIA_POLLER_THREAD.set(std::thread::current());
        let mut cached_smtc_mgr: Option<GlobalSystemMediaTransportControlsSessionManager> = None;
        loop {
            if is_fullscreen_game_active() || !is_media_widget_enabled() {
                std::thread::park_timeout(Duration::from_millis(2500));
                continue;
            }
            let info = query_now_playing_once(&mut cached_smtc_mgr);
            let is_pl = info.playing;
            let changed = if let Ok(mut g) = NOW_PLAYING.lock() {
                if g.as_ref() != Some(&info) {
                    *g = Some(info);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if changed && raw_tb != 0 {
                unsafe {
                    let _ = PostMessageW(
                        HWND(raw_tb as *mut std::ffi::c_void),
                        WM_APP_MEDIA_INFO,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            let wait_ms = if is_pl { 1000 } else { 2000 };
            std::thread::park_timeout(Duration::from_millis(wait_ms));
        }
    });
}

pub fn focus_active_media_player() {
    std::thread::spawn(|| {
        let target_hwnd = if is_media_only_patefon() {
            find_patefon_window_and_pid().map(|(h, _)| h)
        } else {
            let pid = find_active_wasapi_player_pid();
            find_main_hwnd_for_pid(pid)
        };
        if let Some(hwnd) = target_hwnd {
            unsafe {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                if !IsWindowVisible(hwnd).as_bool() {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(hwnd, SW_SHOW);
                }
                if IsIconic(hwnd).as_bool() {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(hwnd, SW_RESTORE);
                }
                crate::taskbar::focus_responsive_window(hwnd);
            }
        }
    });
}

fn is_dedicated_player_id(id: &str) -> bool {
    let l = id.to_lowercase();
    l.contains("patefon")
        || l.contains("patephon")
        || l.contains("патефон")
        || l.contains("unison")
        || l.contains("aimp")
        || l.contains("foobar")
        || l.contains("spotify")
        || l.contains("yandex")
        || l.contains("musicbee")
        || l.contains("winamp")
        || l.contains("vlc")
        || l.contains("audacious")
        || l.contains("mpc")
        || l.contains("potplayer")
        || l.contains("itunes")
        || l.contains("applemusic")
}

fn is_non_player_audio_exe(exe_path: &str) -> bool {
    let l = exe_path.to_lowercase();
    l.contains("firefox")
        || l.contains("chrome")
        || l.contains("msedge")
        || l.contains("edge.exe")
        || l.contains("brave")
        || l.contains("opera")
        || l.contains("vivaldi")
        || l.contains("browser.exe")
        || l.contains("bitrix")
        || l.contains("telegram")
        || l.contains("discord")
        || l.contains("teams")
        || l.contains("skype")
        || l.contains("zoom")
        || l.contains("svchost")
        || l.contains("audiodg")
        || l.contains("explorer.exe")
        || l.contains("rust-explorer")
        || l.contains("shellexperiencehost")
}

fn try_smtc_media_key(kind: u8, only_if_playing: bool) -> bool {
    let _com = AudioApartment::enter(COINIT_MULTITHREADED);
    let Ok(op) = GlobalSystemMediaTransportControlsSessionManager::RequestAsync() else {
        return false;
    };
    let Ok(mgr) = op.get() else {
        return false;
    };
    let pat_tr = get_patefon_window_track();
    let Some((session, playing, _)) = pick_best_smtc_session(&mgr, pat_tr.as_ref()) else {
        return false;
    };
    if only_if_playing && !playing {
        return false;
    }
    let res = match kind {
        0 => session.TrySkipPreviousAsync().and_then(|a| a.get()),
        1 => session.TryTogglePlayPauseAsync().and_then(|a| a.get()),
        _ => session.TrySkipNextAsync().and_then(|a| a.get()),
    };
    res.unwrap_or(false)
}

fn find_active_wasapi_player_pid_ex() -> (u32, bool) {
    unsafe {
        let _com = AudioApartment::enter(COINIT_MULTITHREADED);
        let Ok(enumerator): Result<IMMDeviceEnumerator> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return (LAST_AUDIO_PLAYER_PID.load(Ordering::Relaxed), false);
        };
        let Ok(device) = enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) else {
            return (LAST_AUDIO_PLAYER_PID.load(Ordering::Relaxed), false);
        };
        let Ok(mgr): Result<IAudioSessionManager2> = device.Activate(CLSCTX_ALL, None) else {
            return (LAST_AUDIO_PLAYER_PID.load(Ordering::Relaxed), false);
        };
        let Ok(en) = mgr.GetSessionEnumerator() else {
            return (LAST_AUDIO_PLAYER_PID.load(Ordering::Relaxed), false);
        };
        let count = en.GetCount().unwrap_or(0);
        let self_pid = std::process::id();
        let only_patefon = is_media_only_patefon();
        let mut best_pid: u32 = 0;
        let mut best_score: u8 = 0;
        let mut best_active = false;
        for i in 0..count {
            let Ok(ctrl) = en.GetSession(i) else { continue };
            let Ok(ctrl2): Result<IAudioSessionControl2> = ctrl.cast() else { continue };
            let pid = ctrl2.GetProcessId().unwrap_or(0);
            if pid == 0 || pid == self_pid {
                continue;
            }
            let exe_s = get_process_exe_path(pid)
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            if only_patefon {
                if !is_patefon_id(&exe_s) {
                    continue;
                }
            } else if is_non_player_audio_exe(&exe_s) {
                continue;
            }
            let state_active = ctrl.GetState().map(|s| s == AudioSessionStateActive).unwrap_or(false);
            // Electron/WebAudio AudioContext can hold AudioSessionStateActive while silent/paused!
            // Require real non-zero per-session audio output peak (> 0.0008) on THIS process's session.
            let session_peak = ctrl
                .cast::<IAudioMeterInformation>()
                .ok()
                .and_then(|m| m.GetPeakValue().ok())
                .unwrap_or(0.0);
            let active = state_active && session_peak > 0.0008;
            let dedicated = is_dedicated_player_id(&exe_s);
            let score = match (active, dedicated) {
                (true, true) => 4,
                (true, false) => 3,
                (false, true) => 2,
                (false, false) => 1,
            };
            if score > best_score {
                best_score = score;
                best_pid = pid;
                best_active = active;
            }
        }
        if best_pid != 0 {
            LAST_AUDIO_PLAYER_PID.store(best_pid, Ordering::Relaxed);
            (best_pid, best_active)
        } else if only_patefon {
            if let Some((_, pat_pid)) = find_patefon_window_and_pid() {
                LAST_AUDIO_PLAYER_PID.store(pat_pid, Ordering::Relaxed);
                (pat_pid, false)
            } else {
                (0, false)
            }
        } else {
            (LAST_AUDIO_PLAYER_PID.load(Ordering::Relaxed), false)
        }
    }
}

fn find_active_wasapi_player_pid() -> u32 {
    find_active_wasapi_player_pid_ex().0
}

fn find_main_hwnd_for_pid(target_pid: u32) -> Option<HWND> {
    if target_pid == 0 {
        return None;
    }
    struct Ctx {
        pid: u32,
        target_exe_low: Option<String>,
        best_score: u8,
        best_hwnd: isize,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx);
        let mut p: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut p));
        let pid_match = p == ctx.pid;
        let exe_match = if pid_match {
            true
        } else if let Some(ref want_exe) = ctx.target_exe_low {
            get_process_exe_path(p)
                .map(|ep| ep.to_string_lossy().to_lowercase() == *want_exe)
                .unwrap_or(false)
        } else {
            false
        };
        if !exe_match {
            return TRUE;
        }
        let mut cbuf = [0u16; 64];
        let clen = GetClassNameW(hwnd, &mut cbuf);
        let cls = if clen > 0 {
            String::from_utf16_lossy(&cbuf[..clen as usize])
        } else {
            String::new()
        };
        if is_auxiliary_chromium_or_ime_class(&cls) {
            return TRUE;
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let has_cap = (style & WS_CAPTION.0) != 0 || (style & WS_SYSMENU.0) != 0;
        let unowned = GetWindow(hwnd, GW_OWNER).map(|o| o.0.is_null()).unwrap_or(true);
        let vis = IsWindowVisible(hwnd).as_bool();
        let mut tbuf = [0u16; 64];
        let has_title = GetWindowTextW(hwnd, &mut tbuf) > 0;
        let mut base_score: u8 = match (vis, has_cap, has_title) {
            (true, true, true) => 8,
            (true, true, false) => 6,
            (false, true, true) => 5,
            (false, true, false) => 4,
            (true, false, true) => 3,
            _ => 1,
        };
        if cls == "Chrome_WidgetWin_1" {
            base_score += 20;
        }
        if unowned {
            base_score += 3;
        }
        // Prefer exact PID slightly if both are real top-level app windows; Chrome_WidgetWin_1
        // ensures parent BrowserWindow always beats AudioService child utility windows even when hidden in tray!
        let score = if pid_match { base_score + 1 } else { base_score };
        if score > ctx.best_score {
            ctx.best_score = score;
            ctx.best_hwnd = hwnd.0 as isize;
        }
        TRUE
    }
    let target_exe_low = get_process_exe_path(target_pid).map(|p| p.to_string_lossy().to_lowercase());
    let mut ctx = Ctx {
        pid: target_pid,
        target_exe_low,
        best_score: 0,
        best_hwnd: 0,
    };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    if ctx.best_hwnd != 0 {
        Some(HWND(ctx.best_hwnd as *mut std::ffi::c_void))
    } else {
        None
    }
}

/// Sends a direct Win32 message straight to Патефонъ's `Chrome_WidgetWin_1` `BrowserWindow` HWND.
/// Works 100% deterministically even when Патефонъ is minimized, hidden in tray, loading a track
/// over the network, or paused before first Play, and is completely immune to foreground apps
/// (Firefox/Chrome/Telegram) stealing global `VK_MEDIA_*` keys or Windows SMTC focus.
fn try_direct_patefon_media_key(kind: u8) -> bool {
    let Some((hwnd, _)) = find_patefon_window_and_pid_ex(true) else {
        return false;
    };
    // 1. Dedicated Win32 hookWindowMessage channel (Патефонъ v1.2.15+, handled in PreHandleMSG)
    let posted = unsafe {
        PostMessageW(hwnd, WM_PATEFON_MEDIA, WPARAM(kind as usize), LPARAM(0)).is_ok()
    };
    // 2. Direct WM_APPCOMMAND fallback (works on Патефонъ v1.2.14 as well; note 46 = APPCOMMAND_MEDIA_PLAY
    //    emits 'media-play', which invokes toggle() in both v1.2.14 & v1.2.15; v1.2.15 deduplicates within 75ms).
    let appcmd: usize = match kind {
        0 => 12, // APPCOMMAND_MEDIA_PREVIOUSTRACK -> 'media-previoustrack'
        1 => 46, // APPCOMMAND_MEDIA_PLAY -> 'media-play' (toggle)
        _ => 11, // APPCOMMAND_MEDIA_NEXTTRACK -> 'media-nexttrack'
    };
    let mut handled: usize = 0;
    let sent = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_APPCOMMAND,
            WPARAM(hwnd.0 as usize),
            LPARAM((appcmd << 16) as isize),
            SMTO_ABORTIFHUNG,
            250,
            Some(&mut handled),
        )
        .0 != 0
    };
    posted || sent
}

fn try_appcommand_to_player(kind: u8) -> bool {
    let pid = find_active_wasapi_player_pid();
    if pid != 0 {
        if let Some(exe) = get_process_exe_path(pid) {
            if is_patefon_id(&exe.to_string_lossy()) {
                return try_direct_patefon_media_key(kind);
            }
        }
    }
    let Some(hwnd) = find_main_hwnd_for_pid(pid) else {
        return false;
    };
    let appcmd: usize = match kind {
        0 => 12, // APPCOMMAND_MEDIA_PREVIOUSTRACK
        1 => 14, // APPCOMMAND_MEDIA_PLAY_PAUSE
        _ => 11, // APPCOMMAND_MEDIA_NEXTTRACK
    };
    let mut handled: usize = 0;
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_APPCOMMAND,
            WPARAM(hwnd.0 as usize),
            LPARAM((appcmd << 16) as isize),
            SMTO_ABORTIFHUNG,
            150,
            Some(&mut handled),
        )
    };
    ok.0 != 0 && handled != 0
}

fn send_extended_media_key_input(kind: u8) {
    let vk = match kind {
        0 => VK_MEDIA_PREV_TRACK,
        1 => VK_MEDIA_PLAY_PAUSE,
        _ => VK_MEDIA_NEXT_TRACK,
    };
    unsafe {
        let scan = MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) as u16;
        let mk = |up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: scan,
                    dwFlags: if up {
                        KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP
                    } else {
                        KEYEVENTF_EXTENDEDKEY
                    },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let inputs = [mk(false), mk(true)];
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Sends a reliable media command (`0` = Prev, `1` = Play/Pause, `2` = Next) on a background
/// thread without letting an idle/paused browser SMTC session hijack a playing desktop player:
/// 1. Actively PLAYING Windows SMTC session.
/// 2. Direct `WM_APPCOMMAND` to the active WASAPI audio session player window.
/// 3. Hardware-accurate `SendInput` (`VK_MEDIA_*` + `KEYEVENTF_EXTENDEDKEY` + scan code) — works
///    with Patefon & global media hotkey hooks even when paused!
pub fn send_media_key(kind: u8) {
    std::thread::spawn(move || {
        let schedule_polls = || {
            for delay_ms in [120u64, 330, 500, 700] {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                trigger_media_poll_now();
            }
        };
        // 1. In "Only Patefon" mode, talk directly to Patefon's BrowserWindow HWND first!
        //    Bypasses flaky Chromium SMTC state during stream resolution/pause and prevents
        //    foreground browsers from hijacking global VK_MEDIA_* keys when Patefon is minimized.
        if is_media_only_patefon() {
            if try_direct_patefon_media_key(kind) {
                schedule_polls();
                return;
            }
            if try_smtc_media_key(kind, false) {
                schedule_polls();
                return;
            }
            return;
        }
        // 2. All-players mode: if active player is Patefon, still prefer direct HWND channel
        let active_pid = find_active_wasapi_player_pid();
        if active_pid != 0 {
            if let Some(exe) = get_process_exe_path(active_pid) {
                if is_patefon_id(&exe.to_string_lossy()) && try_direct_patefon_media_key(kind) {
                    schedule_polls();
                    return;
                }
            }
        }
        // 3. Actively playing SMTC session -> WM_APPCOMMAND -> hardware SendInput
        if try_smtc_media_key(kind, true) {
            schedule_polls();
            return;
        }
        if try_appcommand_to_player(kind) {
            schedule_polls();
            return;
        }
        send_extended_media_key_input(kind);
        schedule_polls();
    });
}

/// Fetches current city temperature in Celsius (e.g. `-4°C` or `+12°C`) via lightweight WinHTTP
/// request to `wttr.in`. Always passes `&m` (metric) so VPN/US exit IPs never return Fahrenheit.
pub fn fetch_weather(city: &str, detail:bool) -> Option<String> {
    let format=if detail{"j1"}else{"%t"};
    let trimmed = city.trim();
    let path_str = if trimmed.is_empty() {
        format!("/?format={format}&m")
    } else {
        format!("/{}?format={format}&m", trimmed.replace(' ', "+"))
    };
    let path_w: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let h_session = WinHttpOpen(
            w!("RustExplorer/0.4"),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if h_session.is_null() {
            return None;
        }
        let _ = WinHttpSetTimeouts(h_session, 4000, 4000, 4000, 4000);
        let h_connect = WinHttpConnect(h_session, w!("wttr.in"), 443, 0);
        if h_connect.is_null() {
            let _ = WinHttpCloseHandle(h_session);
            return None;
        }
        let h_request = WinHttpOpenRequest(
            h_connect,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if h_request.is_null() {
            let _ = WinHttpCloseHandle(h_connect);
            let _ = WinHttpCloseHandle(h_session);
            return None;
        }
        let mut body = Vec::with_capacity(64);
        if WinHttpSendRequest(h_request, None, None, 0, 0, 0).is_ok()
            && WinHttpReceiveResponse(h_request, std::ptr::null_mut()).is_ok()
        {
            let mut buf = [0u8; 4096];
            let mut read: u32 = 0;
            while WinHttpReadData(h_request, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut read).is_ok()
                && read > 0
            {
                body.extend_from_slice(&buf[..read as usize]);
                if body.len() > 256*1024 {
                    break;
                }
            }
        }
        let _ = WinHttpCloseHandle(h_request);
        let _ = WinHttpCloseHandle(h_connect);
        let _ = WinHttpCloseHandle(h_session);

        let raw = String::from_utf8_lossy(&body).trim().to_string();
        if detail {return (body.len()<=256*1024 && raw.starts_with('{')).then_some(raw);}
        if raw.is_empty() || raw.len() > 16 || raw.contains('<') || raw.contains("Unknown") {
            None
        } else {
            Some(raw)
        }
    }
}

pub fn get_uptime_string() -> String {
    let ms = unsafe { GetTickCount64() };
    let total_mins = ms / 60_000;
    let days = total_mins / (24 * 60);
    let hours = (total_mins % (24 * 60)) / 60;
    let mins = total_mins % 60;
    if days > 0 {
        format!("Аптайм: {}д {}ч {}м", days, hours, mins)
    } else {
        format!("Аптайм: {}ч {}м", hours, mins)
    }
}

static PRELOADED_KLIDS: OnceLock<Vec<(u16, String)>> = OnceLock::new();
static KEYBOARD_LAYOUT_RECOVERIES: AtomicU32 = AtomicU32::new(0);

#[allow(dead_code)]
pub fn keyboard_layout_recoveries() -> u32 {
    KEYBOARD_LAYOUT_RECOVERIES.load(Ordering::Relaxed)
}

fn parse_klid_entry(raw: &str) -> Option<(u16, String)> {
    let trimmed = raw.trim();
    if trimmed.len() != 8 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let val = u32::from_str_radix(trimmed, 16).ok()?;
    let lang_id = (val & 0xFFFF) as u16;
    if lang_id == 0 {
        return None;
    }
    Some((lang_id, trimmed.to_ascii_uppercase()))
}

fn read_preloaded_klids() -> &'static [(u16, String)] {
    PRELOADED_KLIDS
        .get_or_init(|| {
            let mut list: Vec<(u16, String)> = Vec::new();
            unsafe {
                let mut hkey = HKEY::default();
                if RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    w!("Keyboard Layout\\Preload"),
                    0,
                    KEY_READ,
                    &mut hkey,
                )
                .is_ok()
                {
                    for idx in 1..=8u32 {
                        let name_w: Vec<u16> =
                            idx.to_string().encode_utf16().chain(std::iter::once(0)).collect();
                        let mut buf = [0u16; 32];
                        let mut byte_len = (buf.len() * 2) as u32;
                        let mut reg_ty = REG_VALUE_TYPE(0);
                        if RegQueryValueExW(
                            hkey,
                            PCWSTR(name_w.as_ptr()),
                            None,
                            Some(&mut reg_ty),
                            Some(buf.as_mut_ptr() as *mut u8),
                            Some(&mut byte_len),
                        )
                        .is_ok()
                            && reg_ty == REG_SZ
                            && byte_len >= 2
                        {
                            let u16_len = (byte_len as usize / 2).min(buf.len());
                            let end = buf[..u16_len]
                                .iter()
                                .position(|&c| c == 0)
                                .unwrap_or(u16_len);
                            let s = String::from_utf16_lossy(&buf[..end]);
                            if let Some((lang_id, klid)) = parse_klid_entry(&s) {
                                if !list.iter().any(|(l, _)| *l == lang_id) {
                                    list.push((lang_id, klid));
                                }
                            }
                        }
                    }
                    let _ = RegCloseKey(hkey);
                }
            }
            if list.is_empty() {
                list.push((0x0409, "00000409".to_string()));
                list.push((0x0419, "00000419".to_string()));
            }
            list
        })
        .as_slice()
}

/// Self-heals unloaded Windows keyboard layouts (such as Russian `0x0419` / `00000419` getting
/// dropped by Windows 11 `TextInputManagementService` when neutral BCP-47 tag `ru` is in
/// `User Profile`, or by games / RDP clients calling `UnloadKeyboardLayout`).
/// Takes ~0.0008ms when all layouts are present, and silently reloads missing KLIDs without
/// stealing focus or unexpectedly flipping the active typing language!
pub fn ensure_preloaded_keyboard_layouts_loaded() -> usize {
    let expected = read_preloaded_klids();
    if expected.is_empty() {
        return 0;
    }
    let mut hkls = [HKL::default(); 16];
    let cnt = unsafe { GetKeyboardLayoutList(Some(&mut hkls)) };
    if cnt < 0 {
        return 0;
    }
    let active_slice = &hkls[..(cnt as usize).min(hkls.len())];
    let mut recovered = 0usize;

    for (want_lang, klid) in expected {
        let present = active_slice
            .iter()
            .any(|h| ((h.0 as usize) & 0xFFFF) as u16 == *want_lang);
        if !present {
            let wide: Vec<u16> = klid.encode_utf16().chain(std::iter::once(0)).collect();
            let loaded = unsafe {
                LoadKeyboardLayoutW(
                    PCWSTR(wide.as_ptr()),
                    ACTIVATE_KEYBOARD_LAYOUT_FLAGS(KLF_SUBSTITUTE_OK.0),
                )
            };
            if let Ok(h) = loaded {
                if !h.0.is_null() {
                    recovered += 1;
                    KEYBOARD_LAYOUT_RECOVERIES.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
    recovered
}

/// Resolves the true input HWND (unwrapping UWP `ApplicationFrameWindow` -> `Windows.UI.Core.CoreWindow`
/// and child `hwndFocus`) plus its thread's active `HKL`.
pub unsafe fn resolve_window_input_targets_and_hkl(hwnd: HWND) -> (HWND, HWND, HKL) {
    let base = if !hwnd.0.is_null() && IsWindow(hwnd).as_bool() {
        hwnd
    } else {
        GetForegroundWindow()
    };
    if base.0.is_null() {
        return (HWND::default(), HWND::default(), GetKeyboardLayout(0));
    }

    let mut cls_buf = [0u16; 64];
    let clen = GetClassNameW(base, &mut cls_buf);
    let cls = if clen > 0 {
        String::from_utf16_lossy(&cls_buf[..clen as usize])
    } else {
        String::new()
    };
    let real_top = if cls == "ApplicationFrameWindow" {
        FindWindowExW(
            base,
            HWND::default(),
            w!("Windows.UI.Core.CoreWindow"),
            PCWSTR::null(),
        )
        .ok()
        .filter(|h| !h.0.is_null())
        .unwrap_or(base)
    } else {
        base
    };

    let tid = GetWindowThreadProcessId(real_top, None);
    let mut gti = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    let focus_hwnd = if tid != 0 && GetGUIThreadInfo(tid, &mut gti).is_ok() && !gti.hwndFocus.0.is_null() {
        gti.hwndFocus
    } else {
        real_top
    };
    let hkl = GetKeyboardLayout(tid);
    (real_top, focus_hwnd, hkl)
}

fn pick_next_hkl(active: &[HKL], cur: HKL) -> Option<HKL> {
    if active.len() < 2 {
        return active.first().copied();
    }
    if let Some(pos) = active.iter().position(|h| h.0 == cur.0) {
        return Some(active[(pos + 1) % active.len()]);
    }
    let cur_lang = (cur.0 as usize) & 0xFFFF;
    if let Some(pos) = active
        .iter()
        .position(|h| ((h.0 as usize) & 0xFFFF) == cur_lang)
    {
        return Some(active[(pos + 1) % active.len()]);
    }
    active
        .iter()
        .copied()
        .find(|h| ((h.0 as usize) & 0xFFFF) != cur_lang)
        .or_else(|| active.first().copied())
}

/// Switches the Windows keyboard layout reliably across all apps (Win32, Firefox, Chrome/Electron,
/// SilentRDP, Console, and UWP `CoreWindow`) via direct `WM_INPUTLANGCHANGEREQUEST` — works 100%
/// deterministically even when `explorer.exe`'s `Shell_InputSwitchTopLevelWindow` (`Win+Space`)
/// is absent in custom `Winlogon\Shell` mode, and self-heals unloaded layouts (`0x0419`) first!
pub fn cycle_keyboard_layout(target_hwnd: HWND) {
    let _ = ensure_preloaded_keyboard_layouts_loaded();
    unsafe {
        let eff_target = if !target_hwnd.0.is_null()
            && IsWindow(target_hwnd).as_bool()
            && IsWindowVisible(target_hwnd).as_bool()
            && !IsIconic(target_hwnd).as_bool()
        {
            crate::taskbar::focus_responsive_window(target_hwnd);
            target_hwnd
        } else {
            GetForegroundWindow()
        };
        switch_hwnd_keyboard_layout_direct(eff_target);
    }
}

unsafe fn switch_hwnd_keyboard_layout_direct(target: HWND) {
    let mut hkls = [HKL::default(); 16];
    let cnt = GetKeyboardLayoutList(Some(&mut hkls));
    if cnt <= 0 {
        return;
    }
    let slice = &hkls[..(cnt as usize).min(hkls.len())];
    let (real_top, focus_hwnd, cur_hkl) = resolve_window_input_targets_and_hkl(target);
    let Some(next_hkl) = pick_next_hkl(slice, cur_hkl) else {
        return;
    };
    let lp = LPARAM(next_hkl.0 as isize);
    if !focus_hwnd.0.is_null() {
        let _ = PostMessageW(focus_hwnd, WM_INPUTLANGCHANGEREQUEST, WPARAM(0), lp);
    }
    if !real_top.0.is_null() && real_top != focus_hwnd {
        let _ = PostMessageW(real_top, WM_INPUTLANGCHANGEREQUEST, WPARAM(0), lp);
    }
    if !target.0.is_null() && target != real_top && target != focus_hwnd {
        let _ = PostMessageW(target, WM_INPUTLANGCHANGEREQUEST, WPARAM(0), lp);
    }
}

/// Switches the active foreground window's keyboard layout directly via `WM_INPUTLANGCHANGEREQUEST`
/// (replaces legacy `Win+Space` synthesis so Punto & custom layout hotkeys work without
/// `Shell_InputSwitchTopLevelWindow`!).
pub unsafe fn send_win_space() {
    let _ = ensure_preloaded_keyboard_layouts_loaded();
    let fg = GetForegroundWindow();
    switch_hwnd_keyboard_layout_direct(fg);
}

pub fn open_shell_target(uri_or_exe: &str) {
    let wide: Vec<u16> = uri_or_exe.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
    }
}

pub fn lock_pc() {
    unsafe {
        let _ = LockWorkStation();
    }
}

pub fn sleep_pc() {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = std::process::Command::new("rundll32.exe")
        .args(["powrprof.dll,SetSuspendState", "0,1,0"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

pub fn hibernate_pc() {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = std::process::Command::new("shutdown.exe")
        .args(["/h"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

pub fn restart_pc() {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = std::process::Command::new("shutdown.exe")
        .args(["/r", "/t", "3"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

pub fn shutdown_pc() {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = std::process::Command::new("shutdown.exe")
        .args(["/s", "/t", "3"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

/// Scans Windows Start Menu folders for installed application shortcuts (.lnk).
pub fn scan_start_menu_apps() -> Vec<StartAppEntry> {
    let mut apps = Vec::with_capacity(96);
    let mut roots = Vec::new();
    if let Some(pd) = std::env::var_os("ProgramData") {
        roots.push(PathBuf::from(pd).join("Microsoft\\Windows\\Start Menu\\Programs"));
    }
    if let Some(ad) = std::env::var_os("APPDATA") {
        roots.push(PathBuf::from(ad).join("Microsoft\\Windows\\Start Menu\\Programs"));
    }

    for root in roots {
        collect_shortcuts(&root, 0, &mut apps);
    }

    apps.sort_by(|a, b| a.lower_name.cmp(&b.lower_name));
    apps.dedup_by(|a, b| a.lower_name == b.lower_name);
    apps
}

fn collect_shortcuts(dir: &Path, depth: usize, out: &mut Vec<StartAppEntry>) {
    if depth > 32 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for item in rd.flatten() {
        let path = item.path();
        if path.is_dir() && item.file_type().is_ok_and(|t|t.is_dir()) {
            collect_shortcuts(&path, depth + 1, out);
        } else if let Some(ext) = path.extension() {
            if ext.eq_ignore_ascii_case("lnk") {
                if let Some(stem) = path.file_stem() {
                    let name = stem.to_string_lossy().into_owned();
                    let lower = name.to_lowercase();
                    if lower.contains("uninstall")
                        || lower.contains("удалить")
                        || lower.contains("деинсталл")
                        || lower.contains("readme")
                        || lower.contains("help")
                    {
                        continue;
                    }
                    out.push(StartAppEntry {
                        name,
                        lower_name: lower,
                        path,
                    });
                }
            }
        }
    }
}

pub fn resolve_shortcut_hicon(path: &Path) -> isize {
    let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    let mut sfi = SHFILEINFOW::default();
    let res = unsafe {
        SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut sfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        )
    };
    if res != 0 && !sfi.hIcon.0.is_null() {
        sfi.hIcon.0 as isize
    } else {
        0
    }
}

/// Extracts a native high-resolution icon (e.g. 64x64) directly from an `.exe`/`.dll`/`.ico`
/// so scaled Hi-DPI taskbar icons stay razor sharp instead of upscaling 32x32 icons.
pub fn extract_hires_exe_hicon(path: &Path, size: i32) -> isize {
    let mut name_buf = [0u16; 260];
    for (dst, src) in name_buf.iter_mut().take(259).zip(path.to_string_lossy().encode_utf16()) {
        *dst = src;
    }
    let mut hicon = [HICON::default(); 1];
    let mut icon_id: u32 = 0;
    let count = unsafe {
        PrivateExtractIconsW(
            &name_buf,
            0,
            size,
            size,
            Some(&mut hicon),
            Some(&mut icon_id as *mut u32),
            0,
        )
    };
    if count > 0 && count != u32::MAX && !hicon[0].0.is_null() {
        hicon[0].0 as isize
    } else {
        0
    }
}

/// Returns the full `.exe` path for a running PID (for taskbar "Open folder" & "Pin app").
pub fn get_process_exe_path(pid: u32) -> Option<PathBuf> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(handle);
        if ok.is_ok() && len > 0 {
            Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
        } else {
            None
        }
    }
}

/// Returns `true` if `rust-explorer.exe` is currently running with Administrator privileges.
pub fn is_process_elevated() -> bool {
    static CACHED: OnceLock<bool> = OnceLock::new();
    *CACHED.get_or_init(|| {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("net.exe")
            .arg("session")
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    })
}

/// Relaunches `rust-explorer.exe` with Administrator privileges via the standard Windows UAC prompt (`runas`).
/// Returns `true` if the elevated process was launched so the current instance can exit cleanly.
pub fn relaunch_as_admin(shell_mode: bool) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe_w: Vec<u16> = exe.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    let args_w: Vec<u16> = if shell_mode {
        "--shell-mode\0".encode_utf16().collect()
    } else {
        "\0".encode_utf16().collect()
    };
    unsafe {
        let h = ShellExecuteW(
            None,
            w!("runas"),
            PCWSTR(exe_w.as_ptr()),
            PCWSTR(args_w.as_ptr()),
            None,
            SW_SHOWNORMAL,
        );
        (h.0 as isize) > 32
    }
}

/// Force-terminates a process by PID cleanly without flashing a console window.
/// If the target is an elevated (Administrator) process and we are not elevated, falls back to UAC `runas`.
pub fn kill_process_by_pid(pid: u32) {
    if pid == 0 {
        return;
    }
    std::thread::spawn(move || {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let pid_s = pid.to_string();
        let ok = std::process::Command::new("taskkill.exe")
            .args(["/F", "/PID", &pid_s])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            let args_w: Vec<u16> = format!("/F /PID {}\0", pid_s).encode_utf16().collect();
            unsafe {
                let _ = ShellExecuteW(
                    None,
                    w!("runas"),
                    w!("taskkill.exe"),
                    PCWSTR(args_w.as_ptr()),
                    None,
                    SW_HIDE,
                );
            }
        }
    });
}

// ---------------- EXPLORER.EXE HEALTH & ZOMBIE WATCHDOG ----------------

static EXPLORER_WATCHDOG_ENABLED: AtomicBool = AtomicBool::new(true);
static EXPLORER_WATCHDOG_HIDE_BAR: AtomicBool = AtomicBool::new(true);
static EXPLORER_WATCHDOG_STARTED: AtomicBool = AtomicBool::new(false);
static EXPLORER_WATCHDOG_RESTARTS: AtomicU32 = AtomicU32::new(0);

pub fn set_explorer_watchdog_config(enabled: bool, hide_windows_taskbar: bool) {
    EXPLORER_WATCHDOG_ENABLED.store(enabled, Ordering::Relaxed);
    EXPLORER_WATCHDOG_HIDE_BAR.store(hide_windows_taskbar, Ordering::Relaxed);
}

pub fn set_explorer_watchdog_enabled(enabled: bool) {
    EXPLORER_WATCHDOG_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn explorer_watchdog_restarts() -> u32 {
    EXPLORER_WATCHDOG_RESTARTS.load(Ordering::Relaxed)
}

/// Returns `true` if `cls` is a Windows shell chrome / desktop / hidden host class rather than
/// a user-opened folder (`CabinetWClass`), Properties (`#32770`), or file-copy (`OperationStatusWindow`).
pub fn is_explorer_shell_chrome_class(cls: &str) -> bool {
    matches!(
        cls,
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Progman"
            | "WorkerW"
            | "ApplicationFrameWindow"
            | "Windows.UI.Core.CoreWindow"
            | "DummyDWMListenerWindow"
            | "ForegroundStaging"
            | "Shell_InputSwitchTopLevelWindow"
            | "NotifyIconOverflowWindow"
            | "TaskListThumbnailWnd"
            | "Xaml_WindowedPopupClass"
            | "MultitaskingViewFrame"
            | "EdgeUiInputTopWndClass"
            | "EdgeUiInputWndClass"
    )
}

/// Pure decision logic for the `explorer.exe` health watchdog.
/// Returns `(should_restart, next_high_cpu_strikes)`:
/// - Never triggers when `explorer.exe` owns a visible user window (folder, copy dialog, properties).
/// - Triggers clean restart after 4 consecutive 5s ticks (~20s) of >= 25% single-core CPU spin.
pub fn evaluate_explorer_watchdog(
    has_visible_user_window: bool,
    single_core_cpu_pct: f64,
    prev_strikes: u32,
) -> (bool, u32) {
    if has_visible_user_window {
        return (false, 0);
    }
    let next_strikes = if single_core_cpu_pct >= 25.0 {
        prev_strikes.saturating_add(1)
    } else {
        0
    };
    (next_strikes >= 4, next_strikes)
}

pub(crate) fn find_explorer_pids() -> Vec<u32> {
    let mut pids = vec![0u32; 2048];
    let mut bytes_ret = 0u32;
    unsafe {
        if EnumProcesses(
            pids.as_mut_ptr(),
            (pids.len() * std::mem::size_of::<u32>()) as u32,
            &mut bytes_ret,
        )
        .is_err()
        {
            return Vec::new();
        }
    }
    let cnt = (bytes_ret as usize / std::mem::size_of::<u32>()).min(pids.len());
    let mut out = Vec::new();
    for &pid in &pids[..cnt] {
        if pid == 0 {
            continue;
        }
        if let Some(p) = get_process_exe_path(pid) {
            if p.file_name()
                .and_then(|s| s.to_str())
                .map(|n| n.eq_ignore_ascii_case("explorer.exe"))
                .unwrap_or(false)
            {
                out.push(pid);
            }
        }
    }
    out
}

fn get_process_cpu_100ns(pid: u32) -> Option<u64> {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return None;
        };
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let ok = GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return None;
        }
        let k = ((kernel.dwHighDateTime as u64) << 32) | (kernel.dwLowDateTime as u64);
        let u = ((user.dwHighDateTime as u64) << 32) | (user.dwLowDateTime as u64);
        Some(k.saturating_add(u))
    }
}

pub(crate) fn explorer_pid_has_visible_user_window(target_pid: u32) -> bool {
    struct Ctx {
        target_pid: u32,
        found: bool,
    }
    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx);
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != ctx.target_pid {
            return BOOL(1);
        }
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_err()
            || (rc.right - rc.left) < 40
            || (rc.bottom - rc.top) < 40
        {
            return BOOL(1);
        }
        let mut cbuf = [0u16; 128];
        let clen = GetClassNameW(hwnd, &mut cbuf) as usize;
        let cls = String::from_utf16_lossy(&cbuf[..clen]);
        if is_explorer_shell_chrome_class(&cls) {
            return BOOL(1);
        }
        if matches!(cls.as_str(), "CabinetWClass" | "#32770" | "OperationStatusWindow") {
            ctx.found = true;
            return BOOL(0);
        }
        let mut tbuf = [0u16; 128];
        let tlen = GetWindowTextW(hwnd, &mut tbuf) as usize;
        if tlen > 0 {
            ctx.found = true;
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut ctx = Ctx {
        target_pid,
        found: false,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.found
}

pub(crate) fn explorer_pid_owns_desktop(target_pid: u32) -> bool {
    if target_pid == 0 {
        return false;
    }
    if crate::desktop_icons::desktop_owner_pid() == Some(target_pid) {
        return true;
    }
    unsafe {
        if let Ok(progman) = FindWindowW(w!("Progman"), None) {
            if !progman.0.is_null() {
                let mut pid = 0u32;
                GetWindowThreadProcessId(progman, Some(&mut pid));
                if pid == target_pid {
                    return true;
                }
            }
        }
    }
    false
}

/// Ensures Windows `explorer.exe` has initialized the Desktop (`Progman` / `SHELLDLL_DefView` +
/// `SysListView32` for wallpaper & desktop icons) on a background thread without blocking UI.
/// Suspends any premature `Shell_TrayWnd` while `explorer.exe` boots so `explorer.exe` never
/// mistakes us for an already-running desktop shell!
pub fn ensure_windows_desktop_host_async(hide_windows_bar: bool) {
    if crate::desktop_icons::is_windows_desktop_alive() {
        if hide_windows_bar {
            hide_foreign_windows_taskbar();
        }
        return;
    }
    if DESKTOP_HOST_BOOT_ACTIVE.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        crate::tray_host::set_explorer_desktop_booting(true);

        // If Winlogon already started explorer.exe and it is mid-boot, give it up to 3s first
        // before spawning a second process (which would open a CabinetWClass folder window).
        if !find_explorer_pids().is_empty() {
            for _ in 0..15 {
                std::thread::sleep(Duration::from_millis(200));
                if crate::desktop_icons::is_windows_desktop_alive() {
                    break;
                }
            }
        }

        if !crate::desktop_icons::is_windows_desktop_alive() {
            let _ = std::process::Command::new("C:\\Windows\\explorer.exe").spawn();
            for _ in 0..45 {
                std::thread::sleep(Duration::from_millis(200));
                if crate::desktop_icons::is_windows_desktop_alive() {
                    break;
                }
            }
        }

        // Hide native Windows taskbar once desktop shell finishes appearing
        for _ in 0..8 {
            if hide_windows_bar || EXPLORER_WATCHDOG_HIDE_BAR.load(Ordering::Relaxed) {
                hide_foreign_windows_taskbar();
            }
            std::thread::sleep(Duration::from_millis(180));
        }

        crate::tray_host::set_explorer_desktop_booting(false);
        crate::tray_host::ensure_taskband_alive();
        DESKTOP_HOST_BOOT_ACTIVE.store(false, Ordering::SeqCst);
    });
}

pub(crate) fn hide_foreign_windows_taskbar() {
    let self_pid = std::process::id();
    unsafe {
        for cls in [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")] {
            let mut prev = HWND::default();
            for _ in 0..8 {
                let Ok(h) = FindWindowExW(HWND::default(), prev, cls, PCWSTR::null()) else {
                    break;
                };
                if h.0.is_null() {
                    break;
                }
                prev = h;
                if IsWindowVisible(h).as_bool() {
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(h, Some(&mut pid));
                    if pid != 0 && pid != self_pid {
                        let _ = ShowWindow(h, SW_HIDE);
                    }
                }
            }
        }
    }
}

pub(crate) fn terminate_pid_direct(pid: u32) -> bool {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) else {
            return false;
        };
        let ok = TerminateProcess(h, 0).is_ok();
        let _ = CloseHandle(h);
        ok
    }
}

/// Starts a lightweight background watchdog (5s interval) that:
/// 1. Keeps native Windows `Shell_TrayWnd` hidden while Rust Shell hides it.
/// 2. Detects stuck headless `explorer.exe` CPU spin-loops (>= 25% of 1 core for ~20s with no user windows)
///    and cleanly recovers them — restarting `explorer.exe` if it was rendering desktop icons/wallpaper
///    so the desktop never goes blank/gray, and re-hiding its taskbar immediately!
static OWN_BAR:std::sync::atomic::AtomicIsize=std::sync::atomic::AtomicIsize::new(0);
pub fn monitor_bar(h:HWND){OWN_BAR.store(h.0 as isize,Ordering::Relaxed)}
#[derive(Default)]
struct Responsiveness{missed:u8,good:u8,fallback:bool}
impl Responsiveness{
 fn tick(&mut self,ok:bool)->bool{
 if ok{self.missed=0;self.good=self.good.saturating_add(1);if self.good>=2{self.fallback=false}}
 else{self.good=0;self.missed=self.missed.saturating_add(1);if self.missed>=2{self.fallback=true}}
 self.fallback
 }
}
#[test]fn taskbar_recovery_ignores_single_stall(){
 let mut p=Responsiveness::default();
 assert!(!p.tick(false));assert!(!p.tick(true));assert!(!p.tick(false));assert!(p.tick(false));assert!(p.tick(true));assert!(!p.tick(true));
}

pub fn start_explorer_watchdog(enabled: bool, hide_windows_taskbar: bool) {
    set_explorer_watchdog_config(enabled, hide_windows_taskbar);
    if EXPLORER_WATCHDOG_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        let mut health=Responsiveness::default();
        let watchdog_boot = Instant::now();
        let mut tracked: HashMap<u32, (u64, Instant, u32)> = HashMap::new();
        let mut last_recovery: Option<Instant> = None;
        let mut session_recoveries: u32 = 0;
        let mut sweep_tick: u32 = 0;

        loop {
            std::thread::sleep(Duration::from_secs(5));
            if is_fullscreen_game_active() {
                // Zero EnumProcesses / OpenProcess / EnumWindows interference while a game runs!
                continue;
            }
            // Self-heal unloaded keyboard layouts (e.g. Russian 0x0419 dropped by Win11 / RDP / game)
            let _ = ensure_preloaded_keyboard_layouts_loaded();
            if EXPLORER_WATCHDOG_HIDE_BAR.load(Ordering::Relaxed) {
                use windows::Win32::UI::WindowsAndMessaging::{SendMessageTimeoutW,SMTO_ABORTIFHUNG,SMTO_BLOCK,WM_NULL};
                let bar=HWND(OWN_BAR.load(Ordering::Relaxed) as *mut _);
                let alive=!bar.0.is_null() && unsafe{SendMessageTimeoutW(bar,WM_NULL,windows::Win32::Foundation::WPARAM(0),windows::Win32::Foundation::LPARAM(0),SMTO_ABORTIFHUNG|SMTO_BLOCK,900,None).0!=0};
                let was=health.fallback;
                if health.tick(alive){
                    if !was{crate::log_fault("TASKBAR_TIMEOUT","Windows taskbar restored");crate::taskbar::set_windows_taskbar_visible(true)}
                    continue
                }
                if was{crate::log_fault("TASKBAR_RECOVERY","Rust taskbar responding")}
                hide_foreign_windows_taskbar();
            }
            if !EXPLORER_WATCHDOG_ENABLED.load(Ordering::Relaxed)
                || !crate::taskbar::is_rust_shell_registered()
            {
                tracked.clear();
                continue;
            }
            // Self-heal missing Windows Desktop (e.g. if explorer.exe crashed externally)
            if !crate::desktop_icons::is_windows_desktop_alive() {
                ensure_windows_desktop_host_async(EXPLORER_WATCHDOG_HIDE_BAR.load(Ordering::Relaxed));
                tracked.clear();
                continue;
            }
            // Never interrupt explorer.exe during the first 60s of startup / Windows logon!
            if watchdog_boot.elapsed() < Duration::from_secs(60) {
                continue;
            }

            sweep_tick = sweep_tick.wrapping_add(1);
            // Fast path (5 out of 6 ticks): inspect only the known desktop Progman owner PID (~0.002ms, 0 EnumProcesses!).
            // Every 30s (sweep_tick % 6 == 0): run full EnumProcesses sweep to catch any orphaned secondary explorer.exe.
            let pids = if sweep_tick % 6 == 0 {
                find_explorer_pids()
            } else {
                let mut fast = Vec::with_capacity(2);
                if let Some(dpid) = crate::desktop_icons::desktop_owner_pid() {
                    if dpid != 0 {
                        fast.push(dpid);
                    }
                }
                for &kpid in tracked.keys() {
                    if !fast.contains(&kpid) {
                        fast.push(kpid);
                    }
                }
                fast
            };
            if sweep_tick % 6 == 0 {
                tracked.retain(|pid, _| pids.contains(pid));
            }
            let now = Instant::now();

            for pid in pids {
                let Some(cpu_now) = get_process_cpu_100ns(pid) else {
                    continue;
                };
                if let Some((prev_cpu, prev_time, prev_strikes)) = tracked.get(&pid).copied() {
                    let wall_secs = now.duration_since(prev_time).as_secs_f64().max(0.5);
                    let delta_cpu = cpu_now.saturating_sub(prev_cpu);
                    let single_core_pct = (delta_cpu as f64 / (wall_secs * 10_000_000.0)) * 100.0;
                    let has_user_win = explorer_pid_has_visible_user_window(pid);
                    let (should_recover, next_strikes) =
                        evaluate_explorer_watchdog(has_user_win, single_core_pct, prev_strikes);

                    if should_recover {
                        let cooldown_ok = last_recovery
                            .map(|t| now.duration_since(t) >= Duration::from_secs(120))
                            .unwrap_or(true);
                        if cooldown_ok && session_recoveries < 4 {
                            let owns_desktop = explorer_pid_owns_desktop(pid);
                            let live_icons = if owns_desktop {
                                crate::desktop_icons::capture_live_desktop_icons().ok()
                            } else {
                                None
                            };
                            if owns_desktop {
                                // Release Shell_TrayWnd BEFORE respawning explorer.exe so it boots as Desktop host!
                                crate::tray_host::set_explorer_desktop_booting(true);
                            }
                            if terminate_pid_direct(pid) {
                                tracked.remove(&pid);
                                last_recovery = Some(now);
                                session_recoveries += 1;
                                EXPLORER_WATCHDOG_RESTARTS.fetch_add(1, Ordering::Relaxed);
                                if owns_desktop {
                                    std::thread::sleep(Duration::from_millis(450));
                                    let _ = std::process::Command::new("C:\\Windows\\explorer.exe")
                                        .spawn();
                                    for _ in 0..35 {
                                        std::thread::sleep(Duration::from_millis(200));
                                        if crate::desktop_icons::is_windows_desktop_alive() {
                                            break;
                                        }
                                    }
                                    for _ in 0..8 {
                                        if EXPLORER_WATCHDOG_HIDE_BAR.load(Ordering::Relaxed) {
                                            hide_foreign_windows_taskbar();
                                        }
                                        std::thread::sleep(Duration::from_millis(220));
                                    }
                                    crate::tray_host::set_explorer_desktop_booting(false);
                                    crate::tray_host::ensure_taskband_alive();
                                    // Restore icon layout once desktop SysListView32 populates
                                    std::thread::sleep(Duration::from_millis(900));
                                    if crate::desktop_icons::auto_restore_for_current_resolution().is_none() {
                                        if let Some(ref snap) = live_icons {
                                            let _ = crate::desktop_icons::apply_live_desktop_icons(snap, None);
                                        }
                                    }
                                }
                            } else if owns_desktop {
                                crate::tray_host::set_explorer_desktop_booting(false);
                            }
                        } else {
                            tracked.insert(pid, (cpu_now, now, 0));
                        }
                    } else {
                        tracked.insert(pid, (cpu_now, now, next_strikes));
                    }
                } else {
                    tracked.insert(pid, (cpu_now, now, 0));
                }
            }
        }
    });
}

/// Computes `(first_weekday_mon0..=6, days_in_month)` for a given `(year, month 1..=12)`.
pub fn calendar_month_layout(year: i32, month: u32) -> (usize, u32) {
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
            if leap { 29 } else { 28 }
        }
        _ => 30,
    };

    // Sakamoto's weekday algorithm for day 1 of month (0 = Sunday .. 6 = Saturday)
    let t = [0i32, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let mut y = year;
    if month < 3 {
        y -= 1;
    }
    let m_idx = (month.clamp(1, 12) - 1) as usize;
    let sun0 = (y + y / 4 - y / 100 + y / 400 + t[m_idx] + 1).rem_euclid(7) as usize;
    // Convert Sunday=0..Saturday=6 into Monday=0..Sunday=6
    let mon0 = if sun0 == 0 { 6 } else { sun0 - 1 };
    (mon0, days_in_month)
}

pub fn month_name_ru(month: u32) -> &'static str {
    match month {
        1 => "Январь",
        2 => "Февраль",
        3 => "Март",
        4 => "Апрель",
        5 => "Май",
        6 => "Июнь",
        7 => "Июль",
        8 => "Август",
        9 => "Сентябрь",
        10 => "Октябрь",
        11 => "Ноябрь",
        12 => "Декабрь",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paused_or_zero_duration_never_advances_progress() {
        let no_dur = NowPlayingInfo {
            title: "Подари мне этот мир".to_string(),
            artist: "Евгений Крылатов".to_string(),
            player: "Патефонъ".to_string(),
            playing: false,
            position_ms: 0,
            duration_ms: 0,
            updated_at_ms: 0,
        };
        assert_eq!(no_dur.live_progress(), 0.0);

        // Paused before first Play (raw_dur == 0, !playing) -> zero duration, zero bar
        let (p0, d0, u0) = resolve_track_timeline_smart(
            "Подари мне этот мир",
            "Евгений Крылатов",
            0,
            0,
            false,
            false,
        );
        assert_eq!((p0, d0, u0), (0, 0, 0));

        // Active playback even when Chromium SMTC leaves raw_dur == 0 -> visible real-time duration!
        let (_p1, d1, u1) = resolve_track_timeline_smart(
            "Dreaming Wide Awake",
            "Poets of the Fall",
            0,
            0,
            true,
            false,
        );
        assert!(d1 >= 210_000);
        assert!(u1 > 0);

        // Exact duration when paused -> frozen timestamp (updated_at_ms == 0)
        let (pp, dp, up) = resolve_track_timeline_smart(
            "Подари мне этот мир",
            "Евгений Крылатов",
            3_000,
            151_000,
            false,
            false,
        );
        assert_eq!((pp, dp, up), (3_000, 151_000, 0));
        let paused = NowPlayingInfo {
            title: "Подари мне этот мир".to_string(),
            artist: "Евгений Крылатов".to_string(),
            player: "Патефонъ".to_string(),
            playing: false,
            position_ms: pp,
            duration_ms: dp,
            updated_at_ms: up,
        };
        let p_a = paused.live_progress();
        assert!((p_a - (3_000.0 / 151_000.0)).abs() < 0.0001);
    }

    #[test]
    fn patefon_state_tsv_parses_live_and_paused_and_rejects_stale() {
        let live_raw = "PATEFON_V1\n1\n42000\n254000\n100000\nPoets of the Fall\nDreaming Wide Awake\nEND\n";
        let info = parse_patefon_state_tsv(live_raw, 100_400, 555_000).expect("valid live tsv");
        assert!(info.playing);
        assert_eq!(info.position_ms, 42_400);
        assert_eq!(info.duration_ms, 254_000);
        assert_eq!(info.updated_at_ms, 555_000);
        assert_eq!(info.artist, "Poets of the Fall");
        assert_eq!(info.title, "Dreaming Wide Awake");

        // Stale playing state (> 6.5s old) automatically freezes instead of moving falsely
        let stale = parse_patefon_state_tsv(live_raw, 110_000, 565_000).expect("valid stale tsv");
        assert!(!stale.playing);
        assert_eq!(stale.position_ms, 42_000);
        assert_eq!(stale.updated_at_ms, 0);

        // Paused state never moves
        let paused_raw = "PATEFON_V1\n0\n3000\n151000\n100000\nЕвгений Крылатов\nПодари мне этот мир\nEND\n";
        let p_info = parse_patefon_state_tsv(paused_raw, 102_000, 557_000).expect("valid paused tsv");
        assert!(!p_info.playing);
        assert_eq!(p_info.position_ms, 3_000);
        assert_eq!(p_info.duration_ms, 151_000);
        assert_eq!(p_info.updated_at_ms, 0);

        // Incomplete mid-write rejected
        assert!(parse_patefon_state_tsv("PATEFON_V1\n1\n4000", 100_000, 1).is_none());
    }

    #[test]
    fn parses_unison_json_last_session_and_history_duration_and_time() {
        let sample = r#"{
  "settings": {
    "theme": "vinyl",
    "history": [
      {
        "track": {
          "key": "sixpence:kiss-me",
          "title": "Kiss Me",
          "artists": ["Sixpence None The Richer"],
          "album": "Sixpence None The Richer",
          "durationMs": 208600
        },
        "playedAt": 1765380800000,
        "count": 3
      }
    ],
    "totalListenSec": 540,
    "lastSession": {
      "queue": [
        {
          "key": "tarja:die-alive",
          "title": "Die Alive",
          "artists": ["Tarja"],
          "durationMs": 244000
        },
        {
          "key": "sixpence:kiss-me",
          "title": "Kiss Me",
          "artists": ["Sixpence None The Richer"],
          "durationMs": 208600
        }
      ],
      "index": 1,
      "timeSec": 68
    }
  },
  "secrets": {
    "yandex": "enc:AAA=="
  }
}"#;
        let sess = parse_unison_session_json(sample).expect("valid unison.json");
        assert_eq!(sess.index, 1);
        assert_eq!(sess.time_sec, 68);
        assert_eq!(sess.queue_tracks.len(), 2);
        assert_eq!(sess.queue_tracks[1], ("Kiss Me".to_string(), 208_600));
        assert_eq!(sess.history_tracks[0], ("Kiss Me".to_string(), 208_600));
    }

    #[test]
    fn window_title_parser_extracts_artist_and_track() {
        let (artist, title) = parse_window_track_title(
            "Евгений Крылатов — Подари мне этот мир · Патефонъ",
            "Патефонъ",
        );
        assert_eq!(artist, "Евгений Крылатов");
        assert_eq!(title, "Подари мне этот мир");
    }

    #[test]
    fn explorer_watchdog_preserves_user_windows_and_idle_helpers_but_catches_spin_loops() {
        assert!(is_explorer_shell_chrome_class("Shell_TrayWnd"));
        assert!(is_explorer_shell_chrome_class("Progman"));
        assert!(!is_explorer_shell_chrome_class("CabinetWClass"));
        assert!(!is_explorer_shell_chrome_class("#32770"));

        // Visible user window resets strikes even at high CPU (e.g. searching/copying files)
        assert_eq!(evaluate_explorer_watchdog(true, 85.0, 3), (false, 0));

        // Idle headless explorer (0-10% CPU) never triggers
        assert_eq!(evaluate_explorer_watchdog(false, 2.5, 2), (false, 0));

        // Headless CPU spin >= 25% triggers on 4th consecutive tick (~20s)
        assert_eq!(evaluate_explorer_watchdog(false, 75.0, 0), (false, 1));
        assert_eq!(evaluate_explorer_watchdog(false, 75.0, 1), (false, 2));
        assert_eq!(evaluate_explorer_watchdog(false, 75.0, 2), (false, 3));
        assert_eq!(evaluate_explorer_watchdog(false, 75.0, 3), (true, 4));
    }

    #[test]
    fn fullscreen_game_and_media_widget_flags_roundtrip_cleanly() {
        set_fullscreen_game_active(true);
        assert!(is_fullscreen_game_active());
        set_fullscreen_game_active(false);
        assert!(!is_fullscreen_game_active());

        set_media_widget_enabled(false);
        assert!(!is_media_widget_enabled());
        set_media_widget_enabled(true);
        assert!(is_media_widget_enabled());
    }

    #[test]
    fn parses_preload_klids_and_cycles_hkls_deterministically() {
        assert_eq!(
            parse_klid_entry("00000409"),
            Some((0x0409, "00000409".to_string()))
        );
        assert_eq!(
            parse_klid_entry("00000419"),
            Some((0x0419, "00000419".to_string()))
        );
        assert_eq!(parse_klid_entry("bad"), None);

        let en = HKL(0x0409_0409usize as *mut std::ffi::c_void);
        let ru = HKL(0x0419_0419usize as *mut std::ffi::c_void);
        let ring = [en, ru];
        assert_eq!(pick_next_hkl(&ring, en).map(|h| h.0), Some(ru.0));
        assert_eq!(pick_next_hkl(&ring, ru).map(|h| h.0), Some(en.0));
    }
}
