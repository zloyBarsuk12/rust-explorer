use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::settings::{AppSettings, ThemeId};
use crate::sys_controls::{get_cpu_usage_pct, get_process_exe_path, get_system_ram_info};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug)]
pub struct FanProfile {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug)]
pub struct FanChannel {
    pub name: String,
    pub rpm: Option<u32>,
    pub pct: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct ThermalSnapshot {
    pub cpu_pct: u32,
    pub cpu_temp_c: Option<f32>,
    pub gpu_pct: Option<u32>,
    pub gpu_temp_c: Option<f32>,
    pub gpu_fan_pct: Option<u32>,
    pub gpu_fan_rpm: Option<u32>,
    pub ram_used_gb: f64,
    pub ram_total_gb: f64,
    pub ram_pct: u32,
    pub fans: Vec<FanChannel>,
    pub fancontrol_exe: Option<PathBuf>,
    pub fancontrol_running: bool,
    pub profiles: Vec<FanProfile>,
    pub active_profile: String,
    pub dataserver_connected: bool,
}

impl ThermalSnapshot {
    pub fn primary_temp_c(&self) -> Option<f32> {
        self.cpu_temp_c.or(self.gpu_temp_c)
    }

    pub fn primary_rpm(&self) -> Option<u32> {
        self.fans
            .iter()
            .find_map(|f| f.rpm)
            .or(self.gpu_fan_rpm)
    }

    /// Concise badge text for the taskbar thermal capsule.
    pub fn taskbar_badge(&self) -> String {
        if let (Some(ct), Some(rpm)) = (self.cpu_temp_c, self.primary_rpm()) {
            return format!("{:.0}°C · {}", ct, rpm);
        }
        if let (Some(ct), Some(gt)) = (self.cpu_temp_c, self.gpu_temp_c) {
            return format!("C {:.0}° · G {:.0}°", ct, gt);
        }
        if let Some(gt) = self.gpu_temp_c {
            if let Some(rpm) = self.primary_rpm() {
                return format!("GPU {:.0}° · {}", gt, rpm);
            }
            if let Some(pct) = self.gpu_fan_pct {
                return format!("GPU {:.0}° · {}%", gt, pct);
            }
            return format!("GPU {:.0}°C", gt);
        }
        if let Some(rpm) = self.primary_rpm() {
            return format!("{} RPM", rpm);
        }
        if !self.active_profile.is_empty() {
            return format!("Fan: {}", self.active_profile.chars().take(8).collect::<String>());
        }
        format!("CPU {}%", self.cpu_pct)
    }
}

static SNAPSHOT: OnceLock<Mutex<ThermalSnapshot>> = OnceLock::new();
static POLLER_STARTED: AtomicBool = AtomicBool::new(false);
static DATASERVER_PORT: AtomicU16 = AtomicU16::new(5555);
static CONFIGURED_EXE: OnceLock<Mutex<String>> = OnceLock::new();
static ACTIVE_PROFILE_STORE: OnceLock<Mutex<String>> = OnceLock::new();

fn snapshot_lock() -> &'static Mutex<ThermalSnapshot> {
    SNAPSHOT.get_or_init(|| Mutex::new(ThermalSnapshot::default()))
}

fn configured_exe_lock() -> &'static Mutex<String> {
    CONFIGURED_EXE.get_or_init(|| Mutex::new(String::new()))
}

fn active_profile_lock() -> &'static Mutex<String> {
    ACTIVE_PROFILE_STORE.get_or_init(|| Mutex::new(String::new()))
}

pub fn get_snapshot() -> ThermalSnapshot {
    snapshot_lock()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn configure_fan_control(exe_path: &str, active_profile: &str, port: u16) {
    if let Ok(mut g) = configured_exe_lock().lock() {
        *g = exe_path.to_string();
    }
    if !active_profile.is_empty() {
        if let Ok(mut g) = active_profile_lock().lock() {
            *g = active_profile.to_string();
        }
    }
    if port > 0 {
        DATASERVER_PORT.store(port, Ordering::Relaxed);
    }
}

pub fn start_telemetry_poller(settings: &AppSettings) {
    configure_fan_control(
        &settings.fan_control_path,
        &settings.fan_active_profile,
        settings.fan_dataserver_port,
    );
    if POLLER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        let mut tick: u32 = 0;
        loop {
            refresh_snapshot_now(tick % 10 == 0);
            tick = tick.wrapping_add(1);
            std::thread::sleep(Duration::from_millis(2000));
        }
    });
}

pub fn trigger_immediate_rescan() {
    std::thread::spawn(|| {
        refresh_snapshot_now(true);
    });
}

// ---------------- DYNAMIC NVIDIA NVML (nvml.dll) ----------------

#[repr(C)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

#[repr(C)]
struct NvmlFanSpeedInfoV1 {
    version: u32,
    fan: u32,
    speed: u32,
}

type FnNvmlInit = unsafe extern "C" fn() -> i32;
type FnNvmlGetHandle = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
type FnNvmlGetTemp = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;
type FnNvmlGetUtil = unsafe extern "C" fn(*mut c_void, *mut NvmlUtilization) -> i32;
type FnNvmlGetFanPct = unsafe extern "C" fn(*mut c_void, *mut u32) -> i32;
type FnNvmlGetFanRpm = unsafe extern "C" fn(*mut c_void, *mut NvmlFanSpeedInfoV1) -> i32;

struct NvmlApi {
    device: *mut c_void,
    get_temp: Option<FnNvmlGetTemp>,
    get_util: Option<FnNvmlGetUtil>,
    get_fan_pct: Option<FnNvmlGetFanPct>,
    get_fan_rpm: Option<FnNvmlGetFanRpm>,
}

unsafe impl Send for NvmlApi {}
unsafe impl Sync for NvmlApi {}

static NVML: OnceLock<Option<NvmlApi>> = OnceLock::new();

fn init_nvml() -> Option<NvmlApi> {
    unsafe {
        let hmod = LoadLibraryW(w!("nvml.dll"))
            .or_else(|_| LoadLibraryW(w!("C:\\Program Files\\NVIDIA Corporation\\NVSMI\\nvml.dll")))
            .ok()?;
        let init_ptr = GetProcAddress(hmod, s!("nvmlInit_v2"))
            .or_else(|| GetProcAddress(hmod, s!("nvmlInit")))?;
        let init_fn: FnNvmlInit = std::mem::transmute(init_ptr);
        if init_fn() != 0 {
            return None;
        }
        let handle_ptr = GetProcAddress(hmod, s!("nvmlDeviceGetHandleByIndex_v2"))
            .or_else(|| GetProcAddress(hmod, s!("nvmlDeviceGetHandleByIndex")))?;
        let handle_fn: FnNvmlGetHandle = std::mem::transmute(handle_ptr);
        let mut dev: *mut c_void = std::ptr::null_mut();
        if handle_fn(0, &mut dev) != 0 || dev.is_null() {
            return None;
        }
        let get_temp = GetProcAddress(hmod, s!("nvmlDeviceGetTemperature"))
            .map(|p| std::mem::transmute::<_, FnNvmlGetTemp>(p));
        let get_util = GetProcAddress(hmod, s!("nvmlDeviceGetUtilizationRates"))
            .map(|p| std::mem::transmute::<_, FnNvmlGetUtil>(p));
        let get_fan_pct = GetProcAddress(hmod, s!("nvmlDeviceGetFanSpeed"))
            .map(|p| std::mem::transmute::<_, FnNvmlGetFanPct>(p));
        let get_fan_rpm = GetProcAddress(hmod, s!("nvmlDeviceGetFanSpeedRPM"))
            .map(|p| std::mem::transmute::<_, FnNvmlGetFanRpm>(p));

        Some(NvmlApi {
            device: dev,
            get_temp,
            get_util,
            get_fan_pct,
            get_fan_rpm,
        })
    }
}

fn read_nvml() -> (Option<f32>, Option<u32>, Option<u32>, Option<u32>) {
    let Some(api) = NVML.get_or_init(init_nvml).as_ref() else {
        return (None, None, None, None);
    };
    unsafe {
        let temp = api.get_temp.and_then(|f| {
            let mut t = 0u32;
            if f(api.device, 0, &mut t) == 0 && t < 130 {
                Some(t as f32)
            } else {
                None
            }
        });
        let util = api.get_util.and_then(|f| {
            let mut u = NvmlUtilization { gpu: 0, memory: 0 };
            if f(api.device, &mut u) == 0 {
                Some(u.gpu.min(100))
            } else {
                None
            }
        });
        let fan_pct = api.get_fan_pct.and_then(|f| {
            let mut p = 0u32;
            if f(api.device, &mut p) == 0 && p <= 100 {
                Some(p)
            } else {
                None
            }
        });
        let fan_rpm = api.get_fan_rpm.and_then(|f| {
            // NVML_FAN_SPEED_INFO_V1 = sizeof(NvmlFanSpeedInfoV1) | (1 << 24)
            let mut info = NvmlFanSpeedInfoV1 {
                version: (std::mem::size_of::<NvmlFanSpeedInfoV1>() as u32) | (1 << 24),
                fan: 0,
                speed: 0,
            };
            if f(api.device, &mut info) == 0 && info.speed < 10_000 {
                Some(info.speed)
            } else {
                None
            }
        });
        (temp, util, fan_pct, fan_rpm)
    }
}

// ---------------- FANCONTROL.EXE DISCOVERY & PROFILES ----------------

fn find_running_fancontrol() -> Option<PathBuf> {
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
            return None;
        }
    }
    let cnt = (bytes_ret as usize) / std::mem::size_of::<u32>();
    for &pid in &pids[..cnt.min(pids.len())] {
        if pid == 0 {
            continue;
        }
        if let Some(p) = get_process_exe_path(pid) {
            if p.file_name()
                .and_then(|s| s.to_str())
                .map(|n| n.eq_ignore_ascii_case("FanControl.exe"))
                .unwrap_or(false)
            {
                return Some(p);
            }
        }
    }
    None
}

fn locate_fancontrol_exe() -> (Option<PathBuf>, bool) {
    if let Some(running) = find_running_fancontrol() {
        return (Some(running), true);
    }
    if let Ok(cfg) = configured_exe_lock().lock() {
        if !cfg.is_empty() {
            let p = PathBuf::from(cfg.as_str());
            if p.is_file() {
                return (Some(p), false);
            }
        }
    }
    let mut candidates = vec![
        PathBuf::from("C:\\Program Files\\FanControl\\FanControl.exe"),
        PathBuf::from("C:\\Program Files (x86)\\FanControl\\FanControl.exe"),
        PathBuf::from("C:\\FanControl\\FanControl.exe"),
        PathBuf::from("C:\\Tools\\FanControl\\FanControl.exe"),
    ];
    if let Some(lad) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(&lad).join("FanControl\\FanControl.exe"));
        candidates.push(PathBuf::from(&lad).join("Programs\\FanControl\\FanControl.exe"));
    }
    if let Some(up) = std::env::var_os("USERPROFILE") {
        candidates.push(PathBuf::from(&up).join("FanControl\\FanControl.exe"));
        candidates.push(PathBuf::from(&up).join("Desktop\\FanControl\\FanControl.exe"));
    }
    for c in candidates {
        if c.is_file() {
            return (Some(c), false);
        }
    }
    (None, false)
}

pub fn scan_fancontrol_profiles(exe: &Path) -> Vec<FanProfile> {
    let Some(dir) = exe.parent() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for sub in [dir.join("Configurations"), dir.to_path_buf()] {
        let Ok(rd) = std::fs::read_dir(&sub) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("json"))
                    .unwrap_or(false)
            {
                let stem = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                let low = stem.to_lowercase();
                if low == "usersettings" || low == "cache" || low.ends_with(".deps") || low.ends_with(".runtimeconfig") {
                    continue;
                }
                if !out.iter().any(|p: &FanProfile| p.name.eq_ignore_ascii_case(&stem)) {
                    out.push(FanProfile { name: stem, path });
                }
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

/// Switches Fan Control configuration profile on the fly using official `-c` CLI flag.
pub fn apply_fan_profile(exe: &Path, profile: &FanProfile) -> bool {
    let ok = std::process::Command::new(exe)
        .args(["-c", &profile.path.to_string_lossy()])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .is_ok();
    if ok {
        if let Ok(mut g) = active_profile_lock().lock() {
            *g = profile.name.clone();
        }
        if let Ok(mut s) = snapshot_lock().lock() {
            s.active_profile = profile.name.clone();
        }
    }
    ok
}

pub fn open_fan_control_ui(exe: &Path) {
    let _ = std::process::Command::new(exe)
        .arg("-w")
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

// ---------------- OPTIONAL LOCAL FANCONTROL.DATASERVER READER ----------------

fn fetch_local_http_json(port: u16, path: &str) -> Option<String> {
    let path_w: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let hsession = WinHttpOpen(
            w!("RustExplorer-Thermal/0.4"),
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if hsession.is_null() {
            return None;
        }
        let _ = WinHttpSetTimeouts(hsession, 180, 180, 220, 320);
        let hconnect = WinHttpConnect(hsession, w!("127.0.0.1"), port, 0);
        if hconnect.is_null() {
            let _ = WinHttpCloseHandle(hsession);
            return None;
        }
        let hreq = WinHttpOpenRequest(
            hconnect,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_OPEN_REQUEST_FLAGS(0),
        );
        if hreq.is_null() {
            let _ = WinHttpCloseHandle(hconnect);
            let _ = WinHttpCloseHandle(hsession);
            return None;
        }
        let mut body = Vec::new();
        if WinHttpSendRequest(hreq, None, None, 0, 0, 0).is_ok()
            && WinHttpReceiveResponse(hreq, std::ptr::null_mut()).is_ok()
        {
            let mut buf = [0u8; 4096];
            let mut read = 0u32;
            while WinHttpReadData(hreq, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut read).is_ok()
                && read > 0
            {
                body.extend_from_slice(&buf[..read as usize]);
                if body.len() > 256 * 1024 {
                    break;
                }
            }
        }
        let _ = WinHttpCloseHandle(hreq);
        let _ = WinHttpCloseHandle(hconnect);
        let _ = WinHttpCloseHandle(hsession);
        if body.is_empty() {
            None
        } else {
            Some(String::from_utf8_lossy(&body).to_string())
        }
    }
}

/// Parses lightweight JSON sensor pairs (`"Name"/"name"`, `"Value"/"value"`) returned by
/// `FanControl.DataServer` or LibreHardwareMonitor web server without external crates.
pub(crate) fn parse_dataserver_sensors(json: &str) -> (Option<f32>, Option<f32>, Vec<FanChannel>) {
    let mut cpu_temp: Option<f32> = None;
    let mut gpu_temp: Option<f32> = None;
    let mut fans: Vec<FanChannel> = Vec::new();

    for chunk in json.split('{').skip(1) {
        let seg = chunk.split('}').next().unwrap_or(chunk);
        let Some(name) = extract_str_field(seg, "Name").or_else(|| extract_str_field(seg, "name")) else {
            continue;
        };
        let Some(val) = extract_num_field(seg, "Value").or_else(|| extract_num_field(seg, "value")) else {
            continue;
        };
        let low = name.to_lowercase();
        let unit_low = extract_str_field(seg, "Unit")
            .or_else(|| extract_str_field(seg, "Type"))
            .unwrap_or_default()
            .to_lowercase();

        let looks_temp = unit_low.contains("temp")
            || unit_low.contains("°c")
            || low.contains("temp")
            || low.contains("package")
            || low.contains("tctl")
            || low.contains("tdie");
        let looks_rpm = unit_low.contains("rpm") || unit_low.contains("fan") || low.contains("fan") || low.contains("pump");

        if looks_temp && val > 15.0 && val < 125.0 {
            if (low.contains("cpu") || low.contains("tctl") || low.contains("tdie") || low.contains("package"))
                && cpu_temp.is_none()
            {
                cpu_temp = Some(val);
            } else if low.contains("gpu") && gpu_temp.is_none() {
                gpu_temp = Some(val);
            }
        } else if looks_rpm && val >= 100.0 && val < 8000.0 && fans.len() < 6 {
            fans.push(FanChannel {
                name: name.chars().take(22).collect(),
                rpm: Some(val.round() as u32),
                pct: None,
            });
        }
    }

    (cpu_temp, gpu_temp, fans)
}

fn extract_str_field(seg: &str, key: &str) -> Option<String> {
    let needle = format!("\"{}\"", key);
    let pos = seg.find(&needle)?;
    let rest = &seg[pos + needle.len()..];
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start();
    let inner = after.strip_prefix('"')?;
    let end = inner.find('"')?;
    Some(inner[..end].to_string())
}

fn extract_num_field(seg: &str, key: &str) -> Option<f32> {
    let needle = format!("\"{}\"", key);
    let pos = seg.find(&needle)?;
    let rest = &seg[pos + needle.len()..];
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start().trim_start_matches('"');
    let num_str: String = after
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
        .collect();
    num_str.parse::<f32>().ok()
}

fn refresh_snapshot_now(rescan_exe: bool) {
    let cpu_pct = get_cpu_usage_pct();
    let (ram_used_gb, ram_total_gb, ram_pct) = get_system_ram_info();
    let (nv_temp, nv_util, nv_fan_pct, nv_fan_rpm) = read_nvml();

    let port = DATASERVER_PORT.load(Ordering::Relaxed);
    let mut ds_cpu_t = None;
    let mut ds_gpu_t = None;
    let mut ds_fans = Vec::new();
    let mut ds_ok = false;

    if port > 0 {
        if let Some(json) = fetch_local_http_json(port, "/data.json")
            .or_else(|| fetch_local_http_json(port, "/"))
        {
            ds_ok = true;
            let (ct, gt, fans) = parse_dataserver_sensors(&json);
            ds_cpu_t = ct;
            ds_gpu_t = gt;
            ds_fans = fans;
        }
    }

    let (fc_exe, fc_running, profiles) = if rescan_exe {
        let (exe, running) = locate_fancontrol_exe();
        let profs = exe
            .as_deref()
            .map(scan_fancontrol_profiles)
            .unwrap_or_default();
        (Some(exe), Some(running), Some(profs))
    } else {
        (None, None, None)
    };

    let active_prof = active_profile_lock()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    if let Ok(mut s) = snapshot_lock().lock() {
        s.cpu_pct = cpu_pct;
        s.ram_used_gb = ram_used_gb;
        s.ram_total_gb = ram_total_gb;
        s.ram_pct = ram_pct;
        s.cpu_temp_c = ds_cpu_t;
        s.gpu_temp_c = nv_temp.or(ds_gpu_t);
        s.gpu_pct = nv_util;
        s.gpu_fan_pct = nv_fan_pct;
        s.gpu_fan_rpm = nv_fan_rpm;
        s.dataserver_connected = ds_ok;
        s.active_profile = active_prof;

        let mut fans = ds_fans;
        if fans.is_empty() && (nv_fan_rpm.is_some() || nv_fan_pct.is_some()) {
            fans.push(FanChannel {
                name: "GPU Вентилятор".to_string(),
                rpm: nv_fan_rpm,
                pct: nv_fan_pct,
            });
        }
        s.fans = fans;

        if let Some(e) = fc_exe {
            s.fancontrol_exe = e;
        }
        if let Some(r) = fc_running {
            s.fancontrol_running = r;
        }
        if let Some(p) = profiles {
            s.profiles = p;
        }
    }
}

// ---------------- COSMIC GLASS FAN CONTROL POPOVER ----------------

const FP_W: i32 = 328;

#[derive(Clone)]
enum FanPopAction {
    Close,
    ApplyProfile(FanProfile),
    OpenFanControl,
    Rescan,
    OpenSettings,
}

struct FanPopHit {
    l: f32,
    t: f32,
    r: f32,
    b: f32,
    act: FanPopAction,
}

struct FanPopState {
    hwnd: HWND,
    main_hwnd: HWND,
    tb_hwnd: HWND,
    factory: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    dpi: f32,
    loaded_theme: Option<ThemeId>,
    title_fmt: IDWriteTextFormat,
    small_fmt: IDWriteTextFormat,
    center_fmt: IDWriteTextFormat,
    mono_fmt: IDWriteTextFormat,
    b_card: Option<ID2D1SolidColorBrush>,
    b_pill: Option<ID2D1SolidColorBrush>,
    b_soft: Option<ID2D1SolidColorBrush>,
    b_border: Option<ID2D1SolidColorBrush>,
    b_text: Option<ID2D1SolidColorBrush>,
    b_muted: Option<ID2D1SolidColorBrush>,
    b_accent: Option<ID2D1SolidColorBrush>,
    b_success: Option<ID2D1SolidColorBrush>,
    settings: AppSettings,
    hits: Vec<FanPopHit>,
    hover_idx: Option<usize>,
    width: u32,
    height: u32,
    utf16_buf: Vec<u16>,
}

pub fn create_fan_popover(main_hwnd: HWND, tb_hwnd: HWND, settings: &AppSettings) -> Result<HWND> {
    let instance = unsafe { GetModuleHandleW(None)? };
    let cls = w!("RustShellFanPopoverClass");
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(fp_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: cls,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }

    let factory: ID2D1Factory =
        unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
    let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };

    let mk = |font: PCWSTR, size: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT| -> Result<IDWriteTextFormat> {
        let f = unsafe {
            dwrite.CreateTextFormat(
                font,
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("ru-ru"),
            )?
        };
        unsafe {
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            f.SetTextAlignment(align)?;
        }
        Ok(f)
    };

    let init_dpi = unsafe {
        let d = GetDpiForWindow(tb_hwnd);
        if d > 0 { d as f32 } else { 96.0 }
    };

    let state = Box::new(FanPopState {
        hwnd: HWND::default(),
        main_hwnd,
        tb_hwnd,
        factory,
        target: None,
        dpi: init_dpi,
        loaded_theme: None,
        title_fmt: mk(w!("Segoe UI Variable Text"), 13.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        small_fmt: mk(w!("Segoe UI Variable Text"), 12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        center_fmt: mk(w!("Segoe UI Variable Text"), 11.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER)?,
        mono_fmt: mk(w!("Consolas"), 12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
        b_card: None,
        b_pill: None,
        b_soft: None,
        b_border: None,
        b_text: None,
        b_muted: None,
        b_accent: None,
        b_success: None,
        settings: settings.clone(),
        hits: Vec::new(),
        hover_idx: None,
        width: FP_W as u32,
        height: 300,
        utf16_buf: Vec::with_capacity(128),
    });
    let ptr = Box::into_raw(state);
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cls,
            w!("Rust Shell Fan Control"),
            WS_POPUP,
            100,
            100,
            FP_W,
            300,
            None,
            None,
            instance,
            Some(ptr as *const c_void),
        )?
    };
    apply_fp_backdrop(hwnd, settings);
    Ok(hwnd)
}

pub fn update_fan_popover_settings(fp_hwnd: HWND, settings: &AppSettings) {
    if fp_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(fp_hwnd, GWLP_USERDATA) as *mut FanPopState;
        if !ptr.is_null() {
            (*ptr).settings = settings.clone();
            (*ptr).loaded_theme = None;
            apply_fp_backdrop(fp_hwnd, settings);
        }
    }
}

pub fn toggle_fan_popover(fp_hwnd: HWND, screen_x: i32, tb_top: i32) {
    if fp_hwnd.0.is_null() {
        return;
    }
    unsafe {
        if IsWindowVisible(fp_hwnd).as_bool() {
            let _ = KillTimer(fp_hwnd, 77);
            let _ = ShowWindow(fp_hwnd, SW_HIDE);
            return;
        }
        let ptr = GetWindowLongPtrW(fp_hwnd, GWLP_USERDATA) as *mut FanPopState;
        if ptr.is_null() {
            return;
        }
        let st = &mut *ptr;
        let d = GetDpiForWindow(st.tb_hwnd);
        if d > 0 {
            st.dpi = d as f32;
        }
        let scale = (st.dpi / 96.0).max(1.0);
        let snap = get_snapshot();
        let prof_rows = ((snap.profiles.len().min(6) + 1) / 2) as i32;
        let fan_rows = snap.fans.len().min(4) as i32;
        let log_h = 196 + fan_rows * 24 + prof_rows.max(1) * 34;
        let phys_w = ((FP_W as f32) * scale).round() as i32;
        let phys_h = ((log_h as f32) * scale).round() as i32;
        st.width = phys_w.max(1) as u32;
        st.height = phys_h.max(1) as u32;
        if let Some(ref target) = st.target {
            target.SetDpi(st.dpi, st.dpi);
            let _ = target.Resize(&D2D_SIZE_U { width: st.width, height: st.height });
        }
        let sw = GetSystemMetrics(SM_CXSCREEN).max(800);
        let x = (screen_x - phys_w / 2).clamp(8, sw - phys_w - 8);
        let y = (tb_top - phys_h - 8).max(8);
        let _ = SetWindowPos(fp_hwnd, HWND_TOPMOST, x, y, phys_w, phys_h, SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(fp_hwnd);
        let _ = SetTimer(fp_hwnd, 77, 1500, None);
        let _ = InvalidateRect(fp_hwnd, None, false);
    }
}

fn apply_fp_backdrop(hwnd: HWND, settings: &AppSettings) {
    unsafe {
        let dark: BOOL = if settings.theme.is_light() { FALSE } else { TRUE };
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const c_void, 4);
        let corner: u32 = 2;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as *const c_void, 4);
        let margins = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        let val: u32 = settings.backdrop as u32;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &val as *const _ as *const c_void, 4);
    }
}

impl FanPopState {
    fn ensure_target(&mut self) -> Result<()> {
        if self.target.is_none() {
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: self.dpi,
                dpiY: self.dpi,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U { width: self.width.max(1), height: self.height.max(1) },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            self.target = Some(unsafe { self.factory.CreateHwndRenderTarget(&rt_props, &hwnd_props)? });
            self.loaded_theme = None;
        }
        if self.loaded_theme != Some(self.settings.theme) {
            let rt: ID2D1RenderTarget = self.target.as_ref().unwrap().cast()?;
            let p = self.settings.theme.palette();
            let mk = |col: D2D1_COLOR_F| -> Result<ID2D1SolidColorBrush> {
                unsafe { rt.CreateSolidColorBrush(&col, None) }
            };
            let mut card = p.dock;
            card.a = (self.settings.taskbar_opacity + 0.25).clamp(0.42, 0.94);
            self.b_card = Some(mk(card)?);
            self.b_pill = Some(mk(p.pill)?);
            self.b_soft = Some(mk(p.accent_soft)?);
            self.b_border = Some(mk(p.border)?);
            self.b_text = Some(mk(p.text)?);
            self.b_muted = Some(mk(p.muted)?);
            self.b_accent = Some(mk(p.accent)?);
            self.b_success = Some(mk(p.success)?);
            self.loaded_theme = Some(self.settings.theme);
        }
        Ok(())
    }

    fn draw_str(&mut self, target: &ID2D1HwndRenderTarget, text: &str, fmt: &IDWriteTextFormat, rect: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
        self.utf16_buf.clear();
        self.utf16_buf.extend(text.encode_utf16());
        unsafe {
            target.DrawText(&self.utf16_buf, fmt, &rect, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    fn render(&mut self) -> Result<()> {
        self.hits.clear();
        self.ensure_target()?;
        let target = self.target.as_ref().unwrap().clone();
        let scale = (self.dpi / 96.0).max(1.0);
        let w = self.width as f32 / scale;
        let h = self.height as f32 / scale;

        let b_card = self.b_card.as_ref().unwrap().clone();
        let b_pill = self.b_pill.as_ref().unwrap().clone();
        let b_soft = self.b_soft.as_ref().unwrap().clone();
        let b_border = self.b_border.as_ref().unwrap().clone();
        let b_text = self.b_text.as_ref().unwrap().clone();
        let b_muted = self.b_muted.as_ref().unwrap().clone();
        let b_accent = self.b_accent.as_ref().unwrap().clone();
        let b_success = self.b_success.as_ref().unwrap().clone();

        let title_fmt = self.title_fmt.clone();
        let small_fmt = self.small_fmt.clone();
        let center_fmt = self.center_fmt.clone();
        let mono_fmt = self.mono_fmt.clone();

        let snap = get_snapshot();

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, &b_card);
            target.DrawRectangle(&D2D_RECT_F { left: 0.5, top: 0.5, right: w - 0.5, bottom: h - 0.5 }, &b_border, 1.0, None);
        }

        // Header
        self.draw_str(&target, "Fan Control · Охлаждение", &title_fmt, D2D_RECT_F { left: 14.0, top: 10.0, right: w - 42.0, bottom: 32.0 }, &b_text);
        let close_r = D2D_RECT_F { left: w - 34.0, top: 10.0, right: w - 12.0, bottom: 32.0 };
        let close_i = self.hits.len();
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: close_r, radiusX: 6.0, radiusY: 6.0 }, if self.hover_idx == Some(close_i) { &b_soft } else { &b_pill });
        }
        self.draw_str(&target, "✕", &center_fmt, close_r, &b_text);
        self.hits.push(FanPopHit { l: close_r.left, t: close_r.top, r: close_r.right, b: close_r.bottom, act: FanPopAction::Close });

        let status_txt = if snap.dataserver_connected {
            "● FanControl DataServer подключён"
        } else if snap.fancontrol_running {
            "● FanControl запущен (профили + NVML)"
        } else if snap.fancontrol_exe.is_some() {
            "○ FanControl найден (готов к запуску)"
        } else {
            "○ Только системные датчики / NVML"
        };
        self.draw_str(
            &target,
            status_txt,
            &small_fmt,
            D2D_RECT_F { left: 14.0, top: 32.0, right: w - 14.0, bottom: 50.0 },
            if snap.fancontrol_running || snap.dataserver_connected { &b_success } else { &b_muted },
        );

        // Live Sensors Card
        let mut cy = 56.0;
        let sens_h = 68.0 + (snap.fans.len().min(4) as f32) * 24.0;
        let sens_r = D2D_RECT_F { left: 12.0, top: cy, right: w - 12.0, bottom: cy + sens_h };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: sens_r, radiusX: 10.0, radiusY: 10.0 }, &b_pill);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: sens_r, radiusX: 10.0, radiusY: 10.0 }, &b_border, 1.0, None);
        }

        let cpu_val = match snap.cpu_temp_c {
            Some(t) => format!("{}% · {:.0}°C", snap.cpu_pct, t),
            None => format!("{}%", snap.cpu_pct),
        };
        self.draw_str(&target, "Процессор (CPU)", &small_fmt, D2D_RECT_F { left: 22.0, top: cy + 6.0, right: w * 0.58, bottom: cy + 26.0 }, &b_text);
        self.draw_str(&target, &cpu_val, &mono_fmt, D2D_RECT_F { left: w * 0.5, top: cy + 6.0, right: w - 22.0, bottom: cy + 26.0 }, &b_accent);

        let gpu_val = match (snap.gpu_temp_c, snap.gpu_pct) {
            (Some(t), Some(u)) => format!("{}% · {:.0}°C", u, t),
            (Some(t), None) => format!("{:.0}°C", t),
            _ => "—".to_string(),
        };
        self.draw_str(&target, "Видеокарта (GPU)", &small_fmt, D2D_RECT_F { left: 22.0, top: cy + 28.0, right: w * 0.58, bottom: cy + 48.0 }, &b_text);
        self.draw_str(&target, &gpu_val, &mono_fmt, D2D_RECT_F { left: w * 0.5, top: cy + 28.0, right: w - 22.0, bottom: cy + 48.0 }, &b_success);

        let ram_val = format!("{:.1} / {:.0} ГБ", snap.ram_used_gb, snap.ram_total_gb);
        self.draw_str(&target, "Память (RAM)", &small_fmt, D2D_RECT_F { left: 22.0, top: cy + 50.0, right: w * 0.58, bottom: cy + 66.0 }, &b_muted);
        self.draw_str(&target, &ram_val, &mono_fmt, D2D_RECT_F { left: w * 0.5, top: cy + 50.0, right: w - 22.0, bottom: cy + 66.0 }, &b_muted);

        let mut fy = cy + 70.0;
        for f in snap.fans.iter().take(4) {
            let fval = match (f.rpm, f.pct) {
                (Some(r), Some(p)) => format!("{}% · {} RPM", p, r),
                (Some(r), None) => format!("{} RPM", r),
                (None, Some(p)) => format!("{}%", p),
                _ => "—".to_string(),
            };
            self.draw_str(&target, &f.name, &small_fmt, D2D_RECT_F { left: 22.0, top: fy, right: w * 0.6, bottom: fy + 20.0 }, &b_text);
            self.draw_str(&target, &fval, &mono_fmt, D2D_RECT_F { left: w * 0.5, top: fy, right: w - 22.0, bottom: fy + 20.0 }, &b_accent);
            fy += 24.0;
        }
        cy += sens_h + 10.0;

        // Profiles Grid
        self.draw_str(&target, "Профили Fan Control (1 клик):", &small_fmt, D2D_RECT_F { left: 14.0, top: cy, right: w - 14.0, bottom: cy + 18.0 }, &b_muted);
        cy += 22.0;

        if snap.profiles.is_empty() {
            self.draw_str(&target, "Профили .json не найдены (откройте Fan Control)", &small_fmt, D2D_RECT_F { left: 14.0, top: cy, right: w - 14.0, bottom: cy + 28.0 }, &b_muted);
            cy += 34.0;
        } else {
            let col_w = (w - 30.0) * 0.5;
            for (idx, prof) in snap.profiles.iter().take(6).enumerate() {
                let col = (idx % 2) as f32;
                let row = (idx / 2) as f32;
                let rx = 12.0 + col * (col_w + 6.0);
                let ry = cy + row * 34.0;
                let pr = D2D_RECT_F { left: rx, top: ry, right: rx + col_w, bottom: ry + 28.0 };
                let hit_i = self.hits.len();
                let is_active = snap.active_profile.eq_ignore_ascii_case(&prof.name);
                unsafe {
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: pr, radiusX: 8.0, radiusY: 8.0 },
                        if is_active || self.hover_idx == Some(hit_i) { &b_soft } else { &b_pill },
                    );
                    target.DrawRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: pr, radiusX: 8.0, radiusY: 8.0 },
                        if is_active { &b_accent } else { &b_border },
                        1.0,
                        None,
                    );
                }
                let lbl: String = prof.name.chars().take(16).collect();
                self.draw_str(&target, &lbl, &center_fmt, pr, &b_text);
                self.hits.push(FanPopHit { l: pr.left, t: pr.top, r: pr.right, b: pr.bottom, act: FanPopAction::ApplyProfile(prof.clone()) });
            }
            let rows = ((snap.profiles.len().min(6) + 1) / 2) as f32;
            cy += rows * 34.0 + 4.0;
        }

        // Bottom Buttons
        let btn_y = (h - 38.0).max(cy);
        let b1 = D2D_RECT_F { left: 12.0, top: btn_y, right: 158.0, bottom: btn_y + 28.0 };
        let b2 = D2D_RECT_F { left: 164.0, top: btn_y, right: 238.0, bottom: btn_y + 28.0 };
        let b3 = D2D_RECT_F { left: 244.0, top: btn_y, right: w - 12.0, bottom: btn_y + 28.0 };
        for (rect, lbl, act) in [
            (b1, "Открыть Fan Control", FanPopAction::OpenFanControl),
            (b2, "Обнов.", FanPopAction::Rescan),
            (b3, "Настр.", FanPopAction::OpenSettings),
        ] {
            let hi = self.hits.len();
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: 7.0, radiusY: 7.0 }, if self.hover_idx == Some(hi) { &b_soft } else { &b_pill });
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: 7.0, radiusY: 7.0 }, &b_border, 1.0, None);
            }
            self.draw_str(&target, lbl, &center_fmt, rect, &b_text);
            self.hits.push(FanPopHit { l: rect.left, t: rect.top, r: rect.right, b: rect.bottom, act });
        }

        let _ = unsafe { target.EndDraw(None, None) };
        Ok(())
    }
}

unsafe extern "system" fn fp_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let ptr = cs.lpCreateParams as *mut FanPopState;
        (*ptr).hwnd = hwnd;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FanPopState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;
    let scale = (st.dpi / 96.0).max(1.0);

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == 0 {
                let _ = KillTimer(hwnd, 77);
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == 77 && IsWindowVisible(hwnd).as_bool() {
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
            let mut hit = None;
            for (i, h) in st.hits.iter().enumerate() {
                if x >= h.l && x <= h.r && y >= h.t && y <= h.b {
                    hit = Some(i);
                    break;
                }
            }
            if hit != st.hover_idx {
                st.hover_idx = hit;
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
            let mut chosen = None;
            for h in &st.hits {
                if x >= h.l && x <= h.r && y >= h.t && y <= h.b {
                    chosen = Some(h.act.clone());
                    break;
                }
            }
            if let Some(act) = chosen {
                match act {
                    FanPopAction::Close => {
                        let _ = KillTimer(hwnd, 77);
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    FanPopAction::ApplyProfile(prof) => {
                        let snap = get_snapshot();
                        if let Some(exe) = snap.fancontrol_exe {
                            if apply_fan_profile(&exe, &prof) {
                                crate::window::set_active_fan_profile_from_ui(st.main_hwnd, prof.name);
                            }
                        }
                        let _ = InvalidateRect(hwnd, None, false);
                        let _ = InvalidateRect(st.tb_hwnd, None, false);
                    }
                    FanPopAction::OpenFanControl => {
                        let snap = get_snapshot();
                        if let Some(exe) = snap.fancontrol_exe {
                            let _ = AllowSetForegroundWindow(ASFW_ANY);
                            open_fan_control_ui(&exe);
                        }
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    FanPopAction::Rescan => {
                        trigger_immediate_rescan();
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                    FanPopAction::OpenSettings => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        crate::window::open_settings_tab_from_taskbar(st.main_hwnd, 3);
                    }
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let _ = st.render();
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, 77);
            let _ = Box::from_raw(ptr);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dataserver_json_sensors() {
        let sample = r#"[{"Name":"CPU Package","Unit":"°C","Value":52.4},{"Name":"GPU Core Temp","Unit":"°C","Value":46.0},{"Name":"CPU Fan","Unit":"RPM","Value":1180},{"Name":"Case Front Fan","Unit":"RPM","Value":910}]"#;
        let (ct, gt, fans) = parse_dataserver_sensors(sample);
        assert_eq!(ct, Some(52.4));
        assert_eq!(gt, Some(46.0));
        assert_eq!(fans.len(), 2);
        assert_eq!(fans[0].rpm, Some(1180));
        assert_eq!(fans[1].rpm, Some(910));
    }

    #[test]
    fn formats_taskbar_thermal_badge() {
        let mut s = ThermalSnapshot::default();
        s.cpu_pct = 24;
        assert_eq!(s.taskbar_badge(), "CPU 24%");

        s.gpu_temp_c = Some(46.0);
        s.gpu_fan_pct = Some(40);
        assert_eq!(s.taskbar_badge(), "GPU 46° · 40%");

        s.cpu_temp_c = Some(51.2);
        s.fans.push(FanChannel { name: "CPU Fan".into(), rpm: Some(1180), pct: Some(45) });
        assert_eq!(s.taskbar_badge(), "51°C · 1180");
    }
}
