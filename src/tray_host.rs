use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::{
    GlobalDeleteAtom, GlobalGetAtomNameW, COPYDATASTRUCT,
};
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryInfoKeyW, RegQueryValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, REG_DWORD, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};
use windows::Win32::UI::Controls::{TBSTATE_HIDDEN, TB_BUTTONCOUNT, TB_GETBUTTON};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::sys_controls::{extract_hires_exe_hicon, get_process_exe_path};

pub const WM_APP_TRAY_REFRESH: u32 = WM_APP + 21;
pub const WM_APP_TRAY_TOAST: u32 = WM_APP + 22;

const WM_TASKBAR_SET_OVERLAY_ICON: u32 = WM_USER + 79;
const WM_TASKBAR_SET_OVERLAY_ALT: u32 = WM_USER + 85;

/// Normalizes related multi-process desktop executables into a single canonical app family
/// so tray icons, overlays, and WPN notifications owned by helper binaries (e.g. Bitrix24's
/// `BDisk.exe` <-> `Bitrix24.exe`) always resolve to the same taskbar button!
pub fn canonical_app_family(exe_name_low: &str) -> &str {
    let s = exe_name_low.trim();
    if s.is_empty() {
        return "";
    }
    if s.contains("bitrix") || s == "bdisk.exe" || s == "bdisk" {
        "bitrix24"
    } else if s.contains("telegram") {
        "telegram"
    } else if s.contains("discord") {
        "discord"
    } else if s.contains("slack") {
        "slack"
    } else if s.contains("teams") {
        "teams"
    } else if s.contains("whatsapp") {
        "whatsapp"
    } else if s.contains("viber") {
        "viber"
    } else if s.contains("mattermost") {
        "mattermost"
    } else if s.contains("element") {
        "element"
    } else if s.contains("skype") {
        "skype"
    } else if s.contains("zulip") {
        "zulip"
    } else if s.contains("rocket") {
        "rocket"
    } else {
        s
    }
}

const NIF_MESSAGE: u32 = 0x0000_0001;
const NIF_ICON: u32 = 0x0000_0002;
const NIF_TIP: u32 = 0x0000_0004;
const NIF_STATE: u32 = 0x0000_0008;
const NIF_INFO: u32 = 0x0000_0010;
const NIF_GUID: u32 = 0x0000_0020;
const NIS_HIDDEN: u32 = 0x0000_0001;

const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIM_SETVERSION: u32 = 4;

const NIN_SELECT: u32 = 0x0400;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TrayIconSource {
    NativeHost,
    ExplorerToolbar,
    BackgroundApp,
}

#[derive(Clone)]
pub struct TrayIconEntry {
    pub hwnd_raw: isize,
    pub u_id: u32,
    pub callback_msg: u32,
    pub hicon: isize,
    pub icon_gen: u64,
    pub tooltip: String,
    pub raw_tooltip: String,
    pub hidden: bool,
    pub version: u32,
    pub pid: u32,
    pub guid: Option<[u8; 16]>,
    pub exe_path: Option<PathBuf>,
    pub source: TrayIconSource,
}

impl TrayIconEntry {
    pub fn hwnd(&self) -> HWND {
        HWND(self.hwnd_raw as *mut c_void)
    }

    pub fn icon_cache_key(&self) -> isize {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |v: u64| {
            for b in v.to_le_bytes() {
                h ^= b as u64;
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
        };
        mix(self.source as u8 as u64);
        mix(self.hwnd_raw as u64);
        mix(self.u_id as u64);
        mix(self.hicon as u64);
        mix(self.icon_gen);
        mix(self.pid as u64);
        let k = h as isize;
        if k == 0 { 1 } else { k }
    }
}

#[derive(Clone)]
pub struct TrayToast {
    pub owner_hwnd: isize,
    pub pid: u32,
    pub app_name: String,
    pub title: String,
    pub body: String,
}

struct OverlayRecord {
    pid: u32,
    family: String,
    hicon: isize,
    icon_gen: u64,
    desc: String,
}

static TRAY_ICONS: Mutex<Vec<TrayIconEntry>> = Mutex::new(Vec::new());
static PENDING_TOAST: Mutex<VecDeque<TrayToast>> = Mutex::new(VecDeque::new());
static OVERLAY_RECORDS: Mutex<Option<HashMap<isize, OverlayRecord>>> = Mutex::new(None);
static OVERLAY_GEN: AtomicU64 = AtomicU64::new(1);
static TRAY_HOST_CREATE_LOCK: Mutex<()> = Mutex::new(());
static SUPPLEMENTAL_TRAY_CACHE: Mutex<Option<(Instant, Arc<[TrayIconEntry]>)>> = Mutex::new(None);
static SUPPLEMENTAL_REFRESH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static SUPPLEMENTAL_WORKER: OnceLock<Arc<(Mutex<bool>, Condvar)>> = OnceLock::new();

#[derive(Clone)]
struct CachedNotifyRegRule {
    suffix: Option<Box<str>>,
    res_low: String,
    raw_tip: String,
    promoted: bool,
}

static NOTIFY_REG_CACHE: Mutex<Option<((u32, u32, u32), Arc<[CachedNotifyRegRule]>)>> =
    Mutex::new(None);
static HOST_NATIVE_TRAY_WHEN_HIDDEN: AtomicBool = AtomicBool::new(true);
static EXPLORER_DESKTOP_BOOTING: AtomicBool = AtomicBool::new(false);
static TRAY_HOST_HWND: AtomicIsize = AtomicIsize::new(0);
static TASKBAND_HWND: AtomicIsize = AtomicIsize::new(0);
static SAVED_TASKBAND_PROP: AtomicIsize = AtomicIsize::new(0);
static NOTIFY_TB_HWND: AtomicIsize = AtomicIsize::new(0);
static NOTIFY_TP_HWND: AtomicIsize = AtomicIsize::new(0);

/// Temporarily suspends our `Shell_TrayWnd` host while `C:\Windows\explorer.exe` is initializing
/// `Progman` / `SHELLDLL_DefView` so `explorer.exe` always boots in full Desktop Shell mode
/// (rendering desktop wallpaper & icons) instead of opening a File Explorer folder window.
pub fn set_explorer_desktop_booting(booting: bool) {
    EXPLORER_DESKTOP_BOOTING.store(booting, Ordering::SeqCst);
    if booting {
        let raw = TRAY_HOST_HWND.swap(0, Ordering::SeqCst);
        if raw != 0 {
            unsafe {
                let _ = DestroyWindow(HWND(raw as *mut c_void));
            }
        }
    }
}

pub fn set_tray_host_hide_windows_bar(hide_windows_bar: bool) {
    HOST_NATIVE_TRAY_WHEN_HIDDEN.store(hide_windows_bar, Ordering::Relaxed);
    if hide_windows_bar && !is_hosting_tray() {
        try_create_native_tray_host();
    }
}

fn prune_dead_overlays(map: &mut HashMap<isize, OverlayRecord>) {
    map.retain(|&h, rec| {
        let alive = unsafe { IsWindow(HWND(h as *mut c_void)).as_bool() };
        if !alive && rec.hicon != 0 {
            unsafe {
                let _ = DestroyIcon(HICON(rec.hicon as *mut c_void));
            }
            rec.hicon = 0;
        }
        alive
    });
}

pub fn get_overlay_icon(hwnd: HWND) -> (isize, u64) {
    if hwnd.0.is_null() {
        return (0, 0);
    }
    let Ok(mut guard) = OVERLAY_RECORDS.lock() else {
        return (0, 0);
    };
    let Some(map) = guard.as_mut() else {
        return (0, 0);
    };
    prune_dead_overlays(map);
    map.get(&(hwnd.0 as isize))
        .filter(|r| r.hicon != 0)
        .map(|r| (r.hicon, r.icon_gen))
        .unwrap_or((0, 0))
}

pub fn get_overlay_icon_by_pid(pid: u32) -> (isize, u64) {
    if pid == 0 {
        return (0, 0);
    }
    let Ok(mut guard) = OVERLAY_RECORDS.lock() else {
        return (0, 0);
    };
    let Some(map) = guard.as_mut() else {
        return (0, 0);
    };
    prune_dead_overlays(map);
    map.values()
        .filter(|r| r.pid == pid && r.hicon != 0)
        .max_by_key(|r| r.icon_gen)
        .map(|r| (r.hicon, r.icon_gen))
        .unwrap_or((0, 0))
}

pub fn get_overlay_icon_by_exe(exe_name_low: &str) -> (isize, u64) {
    let fam = canonical_app_family(exe_name_low);
    if fam.is_empty() {
        return (0, 0);
    }
    let Ok(mut guard) = OVERLAY_RECORDS.lock() else {
        return (0, 0);
    };
    let Some(map) = guard.as_mut() else {
        return (0, 0);
    };
    prune_dead_overlays(map);
    map.values()
        .filter(|r| r.family == fam && r.hicon != 0)
        .max_by_key(|r| r.icon_gen)
        .map(|r| (r.hicon, r.icon_gen))
        .unwrap_or((0, 0))
}

pub fn get_overlay_description(hwnd: HWND) -> Option<String> {
    if hwnd.0.is_null() {
        return None;
    }
    let Ok(mut guard) = OVERLAY_RECORDS.lock() else {
        return None;
    };
    let Some(map) = guard.as_mut() else {
        return None;
    };
    prune_dead_overlays(map);
    map.get(&(hwnd.0 as isize))
        .filter(|r| !r.desc.is_empty())
        .map(|r| r.desc.clone())
}

pub fn get_overlay_description_by_pid(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let Ok(mut guard) = OVERLAY_RECORDS.lock() else {
        return None;
    };
    let Some(map) = guard.as_mut() else {
        return None;
    };
    prune_dead_overlays(map);
    map.values()
        .filter(|r| r.pid == pid && !r.desc.is_empty())
        .max_by_key(|r| r.icon_gen)
        .map(|r| r.desc.clone())
}

pub fn get_overlay_description_by_exe(exe_name_low: &str) -> Option<String> {
    let fam = canonical_app_family(exe_name_low);
    if fam.is_empty() {
        return None;
    }
    let Ok(mut guard) = OVERLAY_RECORDS.lock() else {
        return None;
    };
    let Some(map) = guard.as_mut() else {
        return None;
    };
    prune_dead_overlays(map);
    map.values()
        .filter(|r| r.family == fam && !r.desc.is_empty())
        .max_by_key(|r| r.icon_gen)
        .map(|r| r.desc.clone())
}

unsafe fn find_foreign_shell_tray_hwnds() -> Vec<HWND> {
    let self_pid = std::process::id();
    let mut out = Vec::new();
    let mut prev = HWND::default();
    for _ in 0..8 {
        let Ok(h) = FindWindowExW(HWND::default(), prev, w!("Shell_TrayWnd"), PCWSTR::null()) else {
            break;
        };
        if h.0.is_null() {
            break;
        }
        prev = h;
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid != 0 && pid != self_pid {
            out.push(h);
        }
    }
    out
}

unsafe fn find_true_explorer_taskband(exp_tray: HWND) -> HWND {
    if let Some(rebar) = find_child(exp_tray, w!("ReBarWindow32")) {
        if let Some(ms) = find_child(rebar, w!("MSTaskSwWClass")) {
            return ms;
        }
    }
    if let Some(ms) = find_child(exp_tray, w!("MSTaskSwWClass")) {
        return ms;
    }
    HWND::default()
}

/// Keeps `TaskbandHWND` attached on BOTH our native `Shell_TrayWnd` AND any foreign `explorer.exe`
/// `Shell_TrayWnd` (which takes top Z-order if `explorer.exe` starts after Rust Shell!).
/// Our proxy forwards all `WM_USER` messages synchronously to `MSTaskSwWClass` with its real `LRESULT`,
/// preventing any `explorer.exe` / `shcore.dll` CPU spin while delivering Bitrix24/Firefox/Telegram badges.
pub fn ensure_taskband_alive() {
    unsafe {
        if HOST_NATIVE_TRAY_WHEN_HIDDEN.load(Ordering::Relaxed) && !is_hosting_tray() {
            try_create_native_tray_host();
        }
        let native_host = TRAY_HOST_HWND.load(Ordering::Relaxed);
        if native_host != 0 {
            let host = HWND(native_host as *mut c_void);
            if IsWindow(host).as_bool() {
                let cur = GetPropW(host, w!("TaskbandHWND")).0 as isize;
                if cur != native_host {
                    let _ = SetPropW(host, w!("TaskbandHWND"), HANDLE(host.0));
                }
                // Ensure our native Shell_TrayWnd stays ahead of any hidden background explorer.exe
                // Shell_TrayWnd in Z-order so Shell_NotifyIconW & new ITaskbarList3 hit us first!
                if HOST_NATIVE_TRAY_WHEN_HIDDEN.load(Ordering::Relaxed) {
                    if let Ok(top_tray) = FindWindowW(w!("Shell_TrayWnd"), None) {
                        if !top_tray.0.is_null() && top_tray != host {
                            let _ = SetWindowPos(
                                host,
                                HWND_TOPMOST,
                                -32000,
                                -32000,
                                1,
                                1,
                                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                            );
                        }
                    }
                }
            } else {
                TRAY_HOST_HWND.store(0, Ordering::Relaxed);
            }
        }
        ensure_taskband_overlay_receiver();
    }
}

pub fn notify_taskbar_button_created(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let msg = RegisterWindowMessageW(w!("TaskbarButtonCreated"));
        queue_notification(hwnd, msg);
    }
}

pub fn notify_shell_toast(title: &str, body: &str) {
    notify_shell_toast_app("Rust Shot", title, body);
}

pub fn notify_shell_toast_app(app_name: &str, title: &str, body: &str) {
    push_tray_toast(TrayToast {
        owner_hwnd: 0,
        pid: std::process::id(),
        app_name: app_name.to_string(),
        title: title.to_string(),
        body: body.to_string(),
    });
}

fn resolve_pid_and_family_for_hwnd(target_hwnd_raw: isize) -> (u32, String) {
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(HWND(target_hwnd_raw as *mut c_void), Some(&mut pid));
    }
    let family = if pid != 0 {
        get_process_exe_path(pid)
            .and_then(|p| p.file_name().map(|s| s.to_string_lossy().to_lowercase()))
            .map(|exe_low| canonical_app_family(&exe_low).to_string())
            .unwrap_or_default()
    } else {
        String::new()
    };
    (pid, family)
}

fn handle_set_overlay_icon(target_hwnd_raw: isize, raw_hicon: isize) {
    if target_hwnd_raw == 0 {
        return;
    }
    let (pid, family) = resolve_pid_and_family_for_hwnd(target_hwnd_raw);
    if let Ok(mut guard) = OVERLAY_RECORDS.lock() {
        let map = guard.get_or_insert_with(HashMap::new);
        prune_dead_overlays(map);
        if raw_hicon == 0 {
            if let Some(old_rec) = map.remove(&target_hwnd_raw) {
                if old_rec.hicon != 0 {
                    unsafe {
                        let _ = DestroyIcon(HICON(old_rec.hicon as *mut c_void));
                    }
                }
            }
        } else {
            let copied = unsafe {
                CopyIcon(HICON(raw_hicon as *mut c_void))
                    .map(|h| h.0 as isize)
                    .unwrap_or(0)
            };
            if copied != 0 {
                let gen_id = OVERLAY_GEN.fetch_add(1, Ordering::Relaxed);
                if let Some(rec) = map.get_mut(&target_hwnd_raw) {
                    if rec.hicon != 0 {
                        unsafe {
                            let _ = DestroyIcon(HICON(rec.hicon as *mut c_void));
                        }
                    }
                    rec.pid = pid;
                    if !family.is_empty() {
                        rec.family = family;
                    }
                    rec.hicon = copied;
                    rec.icon_gen = gen_id;
                } else {
                    map.insert(
                        target_hwnd_raw,
                        OverlayRecord {
                            pid,
                            family,
                            hicon: copied,
                            icon_gen: gen_id,
                            desc: String::new(),
                        },
                    );
                }
            }
        }
    }
    notify_ui_refresh();
}

fn handle_set_overlay_alt(target_hwnd_raw: isize, atom_lparam: isize) {
    if target_hwnd_raw == 0 {
        return;
    }
    let atom = (atom_lparam & 0xFFFF) as u16;
    let desc = if atom != 0 {
        let mut buf = [0u16; 256];
        let len = unsafe { GlobalGetAtomNameW(atom, &mut buf) } as usize;
        if len > 0 && len <= buf.len() {
            String::from_utf16_lossy(&buf[..len]).trim().to_string()
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    let (pid, family) = resolve_pid_and_family_for_hwnd(target_hwnd_raw);
    if let Ok(mut guard) = OVERLAY_RECORDS.lock() {
        let map = guard.get_or_insert_with(HashMap::new);
        prune_dead_overlays(map);
        if desc.is_empty() {
            let remove_entry = if let Some(rec) = map.get_mut(&target_hwnd_raw) {
                rec.desc.clear();
                rec.hicon == 0
            } else {
                false
            };
            if remove_entry {
                map.remove(&target_hwnd_raw);
            }
        } else if let Some(rec) = map.get_mut(&target_hwnd_raw) {
            rec.pid = pid;
            if !family.is_empty() {
                rec.family = family;
            }
            rec.desc = desc;
        } else {
            map.insert(
                target_hwnd_raw,
                OverlayRecord {
                    pid,
                    family,
                    hicon: 0,
                    icon_gen: OVERLAY_GEN.fetch_add(1, Ordering::Relaxed),
                    desc,
                },
            );
        }
    }
    notify_ui_refresh();
}

pub fn take_pending_toast() -> Option<TrayToast> {
    PENDING_TOAST.lock().ok().and_then(|mut q| q.pop_front())
}

fn push_tray_toast(toast: TrayToast) {
    if let Ok(mut q) = PENDING_TOAST.lock() {
        if q.len() >= 16 {
            q.pop_front();
        }
        q.push_back(toast);
    }
    let tb = NOTIFY_TB_HWND.load(Ordering::Relaxed);
    if tb != 0 {
        unsafe {
            let _ = PostMessageW(
                HWND(tb as *mut c_void),
                WM_APP_TRAY_TOAST,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

#[repr(C)]
struct ShellTrayDataHeader {
    dw_signature: u32, // 0x34753423
    dw_message: u32,   // NIM_*
}

#[repr(C)]
struct TbButton64 {
    i_bitmap: i32,
    id_command: i32,
    fs_state: u8,
    fs_style: u8,
    b_reserved: [u8; 6],
    dw_data: usize,
    i_string: isize,
}

#[repr(C)]
struct ExplorerTrayData64 {
    hwnd: usize,
    u_id: u32,
    u_callback_message: u32,
    reserved: [u32; 2],
    h_icon: usize,
}

fn u32_to_hwnd(v: u32) -> HWND {
    HWND(v as usize as *mut c_void)
}

fn u32_to_hicon(v: u32) -> HICON {
    HICON(v as usize as *mut c_void)
}

fn read_u32_le(slice: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = slice.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn decode_utf16_bytes(slice: &[u8]) -> String {
    let mut u16s = Vec::with_capacity(slice.len() / 2);
    for chunk in slice.chunks_exact(2) {
        let code = u16::from_le_bytes([chunk[0], chunk[1]]);
        if code == 0 {
            break;
        }
        u16s.push(code);
    }
    String::from_utf16_lossy(&u16s).trim().to_string()
}

fn notify_ui_refresh() {
    let tb = NOTIFY_TB_HWND.load(Ordering::Relaxed);
    if tb != 0 {
        unsafe {
            let _ = PostMessageW(
                HWND(tb as *mut c_void),
                WM_APP_TRAY_REFRESH,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
    let tp = NOTIFY_TP_HWND.load(Ordering::Relaxed);
    if tp != 0 {
        unsafe {
            let _ = PostMessageW(
                HWND(tp as *mut c_void),
                WM_APP_TRAY_REFRESH,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

/// Initializes a native Windows `Shell_TrayWnd` + `TrayNotifyWnd` host (even when `explorer.exe`
/// is hidden in the background for desktop icons), allows `WM_COPYDATA` across UIPI, and notifies
/// user apps (skipping `explorer.exe`) so tray icons & badges register directly with Rust Shell.
pub fn init_tray_host(tb_hwnd: HWND, tp_hwnd: HWND, hide_windows_bar: bool) {
    NOTIFY_TB_HWND.store(tb_hwnd.0 as isize, Ordering::Relaxed);
    NOTIFY_TP_HWND.store(tp_hwnd.0 as isize, Ordering::Relaxed);
    HOST_NATIVE_TRAY_WHEN_HIDDEN.store(hide_windows_bar, Ordering::Relaxed);
    try_create_native_tray_host();
    ensure_taskband_overlay_receiver();
}

/// Ensures our process receives `ITaskbarList3::SetOverlayIcon` (`WM_USER + 79`)
/// on BOTH our native `Shell_TrayWnd` AND any foreign `explorer.exe` `Shell_TrayWnd`.
/// Uses synchronous `SendMessageTimeoutW` forwarding to `explorer.exe`'s real `MSTaskSwWClass`
/// so Windows 11's `explorer.exe` + `shcore.dll` always receive genuine synchronous `LRESULT`s (0% CPU!).
fn ensure_taskband_overlay_receiver() {
    unsafe {
        let native_host = TRAY_HOST_HWND.load(Ordering::Relaxed);
        if native_host != 0 {
            let host = HWND(native_host as *mut c_void);
            if IsWindow(host).as_bool() {
                for m in (WM_USER + 48)..=(WM_USER + 100) {
                    let _ = ChangeWindowMessageFilterEx(host, m, MSGFLT_ALLOW, None);
                }
                let cur = GetPropW(host, w!("TaskbandHWND")).0 as isize;
                if cur != native_host {
                    let _ = SetPropW(host, w!("TaskbandHWND"), HANDLE(host.0));
                }
            }
        }

        let foreign_trays = find_foreign_shell_tray_hwnds();
        if foreign_trays.is_empty() {
            return;
        }

        let mut recv_raw = TASKBAND_HWND.load(Ordering::Relaxed);
        if recv_raw != 0 && !IsWindow(HWND(recv_raw as *mut c_void)).as_bool() {
            TASKBAND_HWND.store(0, Ordering::Relaxed);
            recv_raw = 0;
        }

        if recv_raw == 0 {
            let Ok(instance) = GetModuleHandleW(None) else {
                return;
            };
            let cls = w!("RustShellTaskbandClass");
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(taskband_proc),
                hInstance: instance.into(),
                lpszClassName: cls,
                ..Default::default()
            };
            RegisterClassExW(&wc);

            if let Ok(recv) = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                cls,
                w!(""),
                WS_POPUP,
                -32000,
                -32000,
                1,
                1,
                None,
                None,
                instance,
                None,
            ) {
                for m in (WM_USER + 48)..=(WM_USER + 100) {
                    let _ = ChangeWindowMessageFilterEx(recv, m, MSGFLT_ALLOW, None);
                }
                recv_raw = recv.0 as isize;
                TASKBAND_HWND.store(recv_raw, Ordering::Relaxed);
            }
        }

        if recv_raw == 0 {
            return;
        }

        let mut newly_attached = false;
        for exp_tray in foreign_trays {
            let true_ms = find_true_explorer_taskband(exp_tray);
            if !true_ms.0.is_null() && true_ms.0 as isize != recv_raw {
                SAVED_TASKBAND_PROP.store(true_ms.0 as isize, Ordering::Relaxed);
            } else {
                let cur_prop = GetPropW(exp_tray, w!("TaskbandHWND")).0 as isize;
                if cur_prop != 0 && cur_prop != recv_raw && cur_prop != native_host {
                    SAVED_TASKBAND_PROP.store(cur_prop, Ordering::Relaxed);
                }
            }
            let cur_prop = GetPropW(exp_tray, w!("TaskbandHWND")).0 as isize;
            if cur_prop != recv_raw {
                let _ = SetPropW(exp_tray, w!("TaskbandHWND"), HANDLE(recv_raw as *mut c_void));
                newly_attached = true;
            }
        }

        if newly_attached && !is_hosting_tray() {
            notify_user_apps_taskbar_ready();
        }
    }
}

// SendNotifyMessage can enter a tray owner's window procedure while it is
// waiting for a synchronous shell call. Post only pointer-free registered
// notifications so its message loop can finish the current operation first.
unsafe fn queue_notification(hwnd: HWND, msg: u32) {
    if msg != 0 && !hwnd.0.is_null() {
        let _ = PostMessageW(hwnd, msg, WPARAM(0), LPARAM(0));
    }
}

const TRAY_READY: u32 = WM_APP + 137;

/// Post TaskbarCreated to application windows. Buttons are notified individually
/// by refresh_windows when a window first appears on the taskbar.
/// Include hidden tray owners, but skip the desktop and both shell instances.
fn notify_user_apps_taskbar_ready() {
    struct NotifyCtx {
        self_pid: u32,
        msg_created: u32,
        pid_is_explorer: HashMap<u32, bool>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut NotifyCtx);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == ctx.self_pid {
            return TRUE;
        }
        let is_exp = *ctx.pid_is_explorer.entry(pid).or_insert_with(|| {
            get_process_exe_path(pid)
                .and_then(|exe| {
                    exe.file_name()
                        .and_then(|s| s.to_str())
                        .map(|n| ["explorer.exe", "rust-explorer.exe", "rust-explorer.exe.old", "dwm.exe"]
                            .iter().any(|name| n.eq_ignore_ascii_case(name)))
                })
                .unwrap_or(false)
        });
        if is_exp {
            return TRUE;
        }
        queue_notification(hwnd, ctx.msg_created);
        TRUE
    }
    unsafe {
        let mut ctx = NotifyCtx {
            self_pid: std::process::id(),
            msg_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            pid_is_explorer: HashMap::with_capacity(64),
        };
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize));
    }
}

unsafe fn forward_taskband_wm_user(
    self_hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    let mut orig = SAVED_TASKBAND_PROP.load(Ordering::Relaxed);
    if orig == 0 || orig == self_hwnd.0 as isize {
        for exp_tray in find_foreign_shell_tray_hwnds() {
            let true_ms = find_true_explorer_taskband(exp_tray);
            if !true_ms.0.is_null() && true_ms.0 as isize != self_hwnd.0 as isize {
                orig = true_ms.0 as isize;
                SAVED_TASKBAND_PROP.store(orig, Ordering::Relaxed);
                break;
            }
        }
    }
    if orig != 0 && orig != self_hwnd.0 as isize {
        let orig_hwnd = HWND(orig as *mut c_void);
        if IsWindow(orig_hwnd).as_bool() {
            let mut res: usize = 0;
            if SendMessageTimeoutW(
                orig_hwnd,
                msg,
                wparam,
                lparam,
                SMTO_NORMAL,
                180,
                Some(&mut res),
            )
            .0 != 0
            {
                return Some(LRESULT(res as isize));
            }
        }
    }
    None
}

unsafe extern "system" fn taskband_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_TASKBAR_SET_OVERLAY_ICON {
        handle_set_overlay_icon(wparam.0 as isize, lparam.0);
    } else if msg == WM_TASKBAR_SET_OVERLAY_ALT {
        handle_set_overlay_alt(wparam.0 as isize, lparam.0);
    }
    if msg >= WM_USER {
        if let Some(lr) = forward_taskband_wm_user(hwnd, msg, wparam, lparam) {
            return lr;
        }
        if msg == WM_TASKBAR_SET_OVERLAY_ALT {
            let atom = (lparam.0 & 0xFFFF) as u16;
            if atom != 0 {
                let _ = GlobalDeleteAtom(atom);
            }
        }
        return LRESULT(1);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn try_create_native_tray_host() {
    if TRAY_HOST_HWND.load(Ordering::Acquire) != 0 {
        return;
    }
    let Ok(_create_guard) = TRAY_HOST_CREATE_LOCK.lock() else {
        return;
    };
    if TRAY_HOST_HWND.load(Ordering::Acquire) != 0 {
        return;
    }
    if EXPLORER_DESKTOP_BOOTING.load(Ordering::Relaxed) {
        return;
    }
    // CRITICAL: Never claim `Shell_TrayWnd` before `explorer.exe` has initialized the Windows
    // Desktop (`Progman` / `SHELLDLL_DefView` + `SysListView32`), otherwise `explorer.exe` sees
    // `Shell_TrayWnd` already taken and refuses to create desktop icons & wallpaper!
    if !crate::desktop_icons::is_windows_desktop_alive() {
        crate::sys_controls::ensure_windows_desktop_host_async(
            HOST_NATIVE_TRAY_WHEN_HIDDEN.load(Ordering::Relaxed),
        );
        return;
    }

    unsafe {
        // Host our own topmost Shell_TrayWnd whenever explorer.exe's taskbar is absent OR hidden
        // so Windows 11 apps (Bitrix24, BDisk, Telegram, Steam) deliver live Shell_NotifyIconW
        // WM_COPYDATA icons/tooltips/toasts directly to Rust Shell!
        let foreign = find_foreign_shell_tray_hwnds();
        let had_preexisting_foreign_tray = !foreign.is_empty();
        if had_preexisting_foreign_tray && !HOST_NATIVE_TRAY_WHEN_HIDDEN.load(Ordering::Relaxed) {
            let any_visible = foreign.iter().any(|&h| IsWindowVisible(h).as_bool());
            if any_visible {
                return;
            }
        }

        let Ok(instance) = GetModuleHandleW(None) else {
            return;
        };

        let wc_tray = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(shell_tray_proc),
            hInstance: instance.into(),
            lpszClassName: w!("Shell_TrayWnd"),
            ..Default::default()
        };
        RegisterClassExW(&wc_tray);

        for cls in [w!("TrayNotifyWnd"), w!("SysPager"), w!("ReBarWindow32")] {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(tray_notify_proc),
                hInstance: instance.into(),
                lpszClassName: cls,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }

        if let Ok(host) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("Shell_TrayWnd"),
            w!(""),
            WS_POPUP,
            -32000,
            -32000,
            1,
            1,
            None,
            None,
            instance,
            None,
        ) {
            // Allow Medium-IL apps (Bitrix24, Telegram, Steam, Discord, VPNs) to send WM_COPYDATA
            // and ITaskbarList3 messages even when Rust Explorer is running elevated (UAC Admin mode)!
            let _ = ChangeWindowMessageFilterEx(host, WM_COPYDATA, MSGFLT_ALLOW, None);
            let _ = ChangeWindowMessageFilterEx(host, WM_USER + 1, MSGFLT_ALLOW, None);
            for m in (WM_USER + 48)..=(WM_USER + 100) {
                let _ = ChangeWindowMessageFilterEx(host, m, MSGFLT_ALLOW, None);
            }
            let _ = SetPropW(host, w!("TaskbandHWND"), HANDLE(host.0));

            TRAY_HOST_HWND.store(host.0 as isize, Ordering::Relaxed);
            if let Ok(notify) = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("TrayNotifyWnd"),
                w!(""),
                WS_CHILD,
                0,
                0,
                1,
                1,
                host,
                None,
                instance,
                None,
            ) {
                let _ = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("SysPager"),
                    w!(""),
                    WS_CHILD,
                    0,
                    0,
                    1,
                    1,
                    notify,
                    None,
                    instance,
                    None,
                );
            }

            // Handlers can now reply to WM_COPYDATA before any client registers.
            let _ = PostMessageW(host, TRAY_READY, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn destroy_tray_host() {
    unsafe {
        let saved = SAVED_TASKBAND_PROP.swap(0, Ordering::Relaxed);
        let recv_raw = TASKBAND_HWND.swap(0, Ordering::Relaxed);
        for exp_tray in find_foreign_shell_tray_hwnds() {
            let true_ms = find_true_explorer_taskband(exp_tray);
            let restore = if !true_ms.0.is_null() {
                true_ms.0 as isize
            } else {
                saved
            };
            if restore != 0 && restore != recv_raw {
                let _ = SetPropW(exp_tray, w!("TaskbandHWND"), HANDLE(restore as *mut c_void));
            }
        }
        if recv_raw != 0 {
            let _ = DestroyWindow(HWND(recv_raw as *mut c_void));
        }
    }
    if let Ok(mut guard) = OVERLAY_RECORDS.lock() {
        if let Some(map) = guard.as_mut() {
            for (_, rec) in map.drain() {
                if rec.hicon != 0 {
                    unsafe {
                        let _ = DestroyIcon(HICON(rec.hicon as *mut c_void));
                    }
                }
            }
        }
    }

    let raw = TRAY_HOST_HWND.swap(0, Ordering::Relaxed);
    if raw != 0 {
        unsafe {
            let _ = DestroyWindow(HWND(raw as *mut c_void));
        }
    }
    if let Ok(mut list) = TRAY_ICONS.lock() {
        for it in list.drain(..) {
            if it.source == TrayIconSource::NativeHost && it.hicon != 0 {
                unsafe {
                    let _ = DestroyIcon(HICON(it.hicon as *mut c_void));
                }
            }
        }
    }
}

pub fn is_hosting_tray() -> bool {
    TRAY_HOST_HWND.load(Ordering::Relaxed) != 0
}

/// Explicit user refresh. A newly created host already queues its own notification.
pub fn rebroadcast_taskbar_created() {
    if !is_hosting_tray() {
        try_create_native_tray_host();
        if is_hosting_tray() { return; }
    }
    notify_user_apps_taskbar_ready();
}

/// Returns active system tray icons using a prioritized 4-tier strategy:
/// 1. Native `Shell_TrayWnd` host (`WM_COPYDATA`) when `explorer.exe` is replaced.
/// 2. Cross-process `ToolbarWindow32` reader from `explorer.exe` (Win10 & classic Win11).
/// 3. Windows 11 `HKCU\Control Panel\NotifyIconSettings` intersected with live running processes
///    (exact registered tray apps with real tooltips & `IsPromoted` ordering — zero helper junk!).
/// 4. Strict hidden-window fallback only if tiers 1–3 return nothing.
fn get_cached_supplemental_tray_icons() -> Arc<[TrayIconEntry]> {
    const TTL: Duration = Duration::from_secs(12);
    let mut need_refresh = true;
    let cached = if let Ok(guard) = SUPPLEMENTAL_TRAY_CACHE.lock() {
        if let Some((ts, ref items)) = *guard {
            if ts.elapsed() < TTL {
                need_refresh = false;
            }
            Arc::clone(items)
        } else {
            Arc::default()
        }
    } else {
        Arc::default()
    };

    if need_refresh
        && !crate::sys_controls::is_fullscreen_game_active()
        && SUPPLEMENTAL_REFRESH_IN_FLIGHT
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    {
        let pair = SUPPLEMENTAL_WORKER.get_or_init(|| {
            let p = Arc::new((Mutex::new(false), Condvar::new()));
            let bg = Arc::clone(&p);
            let _ = std::thread::Builder::new()
                .name("rust-shell-tray-supp".to_string())
                .spawn(move || {
                    let (lock, cvar) = &*bg;
                    loop {
                        {
                            let mut guard = match lock.lock() {
                                Ok(g) => g,
                                Err(e) => e.into_inner(),
                            };
                            while !*guard {
                                guard = match cvar.wait(guard) {
                                    Ok(g) => g,
                                    Err(e) => e.into_inner(),
                                };
                            }
                            *guard = false;
                        }
                        if !crate::sys_controls::is_fullscreen_game_active() {
                            let mut seen_pids = HashSet::new();
                            let mut seen_exes = HashSet::new();
                            let mut merged = collect_explorer_toolbar_icons();
                            for it in &merged {
                                if it.pid != 0 {
                                    seen_pids.insert(it.pid);
                                }
                                if let Some(ref p) = it.exe_path {
                                    seen_exes.insert(p.to_string_lossy().to_lowercase());
                                }
                            }
                            let win11 =
                                collect_win11_notify_icon_settings(&seen_pids, &seen_exes);
                            merged.extend(win11);

                            let mut changed = false;
                            if let Ok(mut guard) = SUPPLEMENTAL_TRAY_CACHE.lock() {
                                let prev_len =
                                    guard.as_ref().map(|(_, v)| v.len()).unwrap_or(usize::MAX);
                                changed = prev_len != merged.len();
                                *guard = Some((Instant::now(), merged.into()));
                            }
                            SUPPLEMENTAL_REFRESH_IN_FLIGHT.store(false, Ordering::Release);
                            if changed {
                                notify_ui_refresh();
                            }
                        } else {
                            SUPPLEMENTAL_REFRESH_IN_FLIGHT.store(false, Ordering::Release);
                        }
                    }
                });
            p
        });
        let (lock, cvar) = &**pair;
        if let Ok(mut pending) = lock.lock() {
            *pending = true;
            cvar.notify_one();
        }
    }

    cached
}

pub fn get_tray_icons(visible_taskbar_pids: &[u32]) -> Vec<TrayIconEntry> {
    if !is_hosting_tray() {
        try_create_native_tray_host();
    }

    let mut result: Vec<TrayIconEntry> = Vec::new();
    let mut seen_pids: HashSet<u32> = HashSet::new();
    let mut seen_exes: HashSet<String> = HashSet::new();

    // Tier 1: Native Shell_TrayWnd host (in-memory, instant)
    if is_hosting_tray() {
        if let Ok(mut list) = TRAY_ICONS.lock() {
            list.retain(|it| {
                let alive = unsafe { IsWindow(it.hwnd()).as_bool() };
                if !alive && it.hicon != 0 {
                    unsafe {
                        let _ = DestroyIcon(HICON(it.hicon as *mut c_void));
                    }
                }
                alive
            });
            for it in list.iter().filter(|e| !e.hidden) {
                if it.pid != 0 {
                    seen_pids.insert(it.pid);
                }
                if let Some(ref p) = it.exe_path {
                    seen_exes.insert(p.to_string_lossy().to_lowercase());
                }
                result.push(it.clone());
            }
        }
    }

    // Tiers 2 & 3: Cached background snapshot of Explorer ToolbarWindow32 + Win11 NotifyIconSettings
    // (never blocks the UI thread on cross-process memory or 2000+ registry/process syscalls!)
    for it in get_cached_supplemental_tray_icons().iter() {
        if it.hwnd_raw != 0 && unsafe { !IsWindow(it.hwnd()).as_bool() } {
            continue;
        }
        let dup_pid = it.pid != 0 && seen_pids.contains(&it.pid);
        let dup_exe = it
            .exe_path
            .as_ref()
            .map(|p| seen_exes.contains(&p.to_string_lossy().to_lowercase()))
            .unwrap_or(false);
        if !dup_pid && !dup_exe {
            if it.pid != 0 {
                seen_pids.insert(it.pid);
            }
            if let Some(ref p) = it.exe_path {
                seen_exes.insert(p.to_string_lossy().to_lowercase());
            }
            result.push(it.clone());
        }
    }

    // Tier 4: Strict fallback only when not hosting tray and Tiers 2–3 have not yielded entries yet
    if !is_hosting_tray()
        && result.is_empty()
        && !SUPPLEMENTAL_REFRESH_IN_FLIGHT.load(Ordering::Relaxed)
    {
        result = collect_strict_background_tray_apps(visible_taskbar_pids);
    }

    result
}

unsafe fn find_child(parent: HWND, cls: PCWSTR) -> Option<HWND> {
    let h = FindWindowExW(parent, HWND::default(), cls, PCWSTR::null()).ok()?;
    if h.0.is_null() {
        None
    } else {
        Some(h)
    }
}

fn collect_explorer_toolbar_icons() -> Vec<TrayIconEntry> {
    let mut toolbars = Vec::new();
    unsafe {
        if let Ok(shell_tray) = FindWindowW(w!("Shell_TrayWnd"), None) {
            if !shell_tray.0.is_null() {
                if let Some(notify) = find_child(shell_tray, w!("TrayNotifyWnd")) {
                    if let Some(pager) = find_child(notify, w!("SysPager")) {
                        if let Some(tb) = find_child(pager, w!("ToolbarWindow32")) {
                            toolbars.push(tb);
                        }
                    }
                    if let Some(tb) = find_child(notify, w!("ToolbarWindow32")) {
                        if !toolbars.contains(&tb) {
                            toolbars.push(tb);
                        }
                    }
                }
            }
        }
        if let Ok(overflow) = FindWindowW(w!("NotifyIconOverflowWindow"), None) {
            if !overflow.0.is_null() {
                if let Some(tb) = find_child(overflow, w!("ToolbarWindow32")) {
                    if !toolbars.contains(&tb) {
                        toolbars.push(tb);
                    }
                }
            }
        }
    }

    let mut out = Vec::new();
    let mut seen_keys: HashSet<(isize, u32)> = HashSet::new();

    for tb in toolbars {
        let mut count_res: usize = 0;
        let sent_ok = unsafe {
            SendMessageTimeoutW(
                tb,
                TB_BUTTONCOUNT,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                100,
                Some(&mut count_res),
            )
            .0 != 0
        };
        let count = count_res as isize;
        if !sent_ok || count <= 0 || count > 256 {
            continue;
        }
        let mut exp_pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(tb, Some(&mut exp_pid));
        }
        if exp_pid == 0 || exp_pid == std::process::id() {
            continue;
        }

        unsafe {
            let Ok(hproc) = OpenProcess(
                PROCESS_VM_OPERATION | PROCESS_VM_READ | PROCESS_VM_WRITE,
                false,
                exp_pid,
            ) else {
                continue;
            };

            let remote_buf = VirtualAllocEx(
                hproc,
                None,
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            );
            if remote_buf.is_null() {
                let _ = CloseHandle(hproc);
                continue;
            }

            for idx in 0..(count as usize) {
                let mut btn_ok: usize = 0;
                let sent = SendMessageTimeoutW(
                    tb,
                    TB_GETBUTTON,
                    WPARAM(idx),
                    LPARAM(remote_buf as isize),
                    SMTO_ABORTIFHUNG,
                    100,
                    Some(&mut btn_ok),
                )
                .0 != 0;
                if !sent {
                    break;
                }
                if btn_ok == 0 {
                    continue;
                }
                let mut btn = std::mem::zeroed::<TbButton64>();
                if ReadProcessMemory(
                    hproc,
                    remote_buf,
                    &mut btn as *mut _ as *mut c_void,
                    std::mem::size_of::<TbButton64>(),
                    None,
                )
                .is_err()
                {
                    continue;
                }
                if (btn.fs_state as u32 & TBSTATE_HIDDEN) != 0 || btn.dw_data == 0 {
                    continue;
                }

                let mut td = std::mem::zeroed::<ExplorerTrayData64>();
                if ReadProcessMemory(
                    hproc,
                    btn.dw_data as *const c_void,
                    &mut td as *mut _ as *mut c_void,
                    std::mem::size_of::<ExplorerTrayData64>(),
                    None,
                )
                .is_err()
                {
                    continue;
                }
                let owner_hwnd = HWND(td.hwnd as *mut c_void);
                if owner_hwnd.0.is_null() || !IsWindow(owner_hwnd).as_bool() {
                    continue;
                }
                let key = (owner_hwnd.0 as isize, td.u_id);
                if !seen_keys.insert(key) {
                    continue;
                }

                let mut pid: u32 = 0;
                GetWindowThreadProcessId(owner_hwnd, Some(&mut pid));
                if pid == std::process::id() {
                    continue;
                }

                let exe_path = if pid != 0 { get_process_exe_path(pid) } else { None };
                let mut raw_tooltip = String::new();
                let mut tooltip = String::new();
                if btn.i_string > 0xFFFF {
                    let mut tip_buf = [0u16; 128];
                    if ReadProcessMemory(
                        hproc,
                        btn.i_string as *const c_void,
                        tip_buf.as_mut_ptr() as *mut c_void,
                        tip_buf.len() * 2,
                        None,
                    )
                    .is_ok()
                    {
                        let end = tip_buf.iter().position(|&c| c == 0).unwrap_or(tip_buf.len());
                        raw_tooltip = String::from_utf16_lossy(&tip_buf[..end]).trim().to_string();
                        tooltip = clean_tooltip_label(&raw_tooltip);
                    }
                }
                if tooltip.is_empty() {
                    tooltip = exe_path
                        .as_ref()
                        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_string()))
                        .unwrap_or_else(|| "Tray App".to_string());
                }
                if raw_tooltip.is_empty() {
                    raw_tooltip = tooltip.clone();
                }

                out.push(TrayIconEntry {
                    hwnd_raw: owner_hwnd.0 as isize,
                    u_id: td.u_id,
                    callback_msg: td.u_callback_message,
                    hicon: td.h_icon as isize,
                    icon_gen: 0,
                    tooltip,
                    raw_tooltip,
                    hidden: false,
                    version: 0,
                    pid,
                    guid: None,
                    exe_path,
                    source: TrayIconSource::ExplorerToolbar,
                });
            }

            let _ = VirtualFreeEx(hproc, remote_buf, 0, MEM_RELEASE);
            let _ = CloseHandle(hproc);
        }
    }

    out
}

// ---------------- TIER 3: WINDOWS 11 NOTIFYICONSETTINGS REGISTRY ----------------

fn expand_percent_env_vars(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let var_name = &after[..end];
            if !var_name.is_empty() {
                if let Some(val) = std::env::var_os(var_name) {
                    out.push_str(&val.to_string_lossy());
                    rest = &after[end + 1..];
                    continue;
                }
            }
            out.push('%');
            rest = after;
        } else {
            out.push('%');
            out.push_str(after);
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn reg_query_string(hkey: HKEY, name: PCWSTR) -> Option<String> {
    let mut ty = REG_VALUE_TYPE(0);
    let mut len: u32 = 0;
    unsafe {
        if RegQueryValueExW(hkey, name, None, Some(&mut ty), None, Some(&mut len)).is_err() {
            return None;
        }
        if (ty != REG_SZ && ty != REG_EXPAND_SZ) || len < 2 || len > 8192 {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        if RegQueryValueExW(
            hkey,
            name,
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
        .is_err()
        {
            return None;
        }
        let decoded = decode_utf16_bytes(&buf[..len as usize]);
        if ty == REG_EXPAND_SZ {
            Some(expand_percent_env_vars(&decoded))
        } else {
            Some(decoded)
        }
    }
}

fn reg_query_dword(hkey: HKEY, name: PCWSTR) -> Option<u32> {
    let mut ty = REG_VALUE_TYPE(0);
    let mut val: u32 = 0;
    let mut len: u32 = 4;
    unsafe {
        if RegQueryValueExW(
            hkey,
            name,
            None,
            Some(&mut ty),
            Some(&mut val as *mut _ as *mut u8),
            Some(&mut len),
        )
        .is_err()
        {
            return None;
        }
        if ty == REG_DWORD && len == 4 {
            Some(val)
        } else {
            None
        }
    }
}

/// Resolves Windows Known Folder GUID prefixes stored in `NotifyIconSettings\*\ExecutablePath`
/// (e.g. `{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}\Steam\steam.exe` -> `C:\Program Files (x86)\Steam\steam.exe`).
pub(crate) fn resolve_known_folder_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    let Some(rest_after_brace) = trimmed.strip_prefix('{') else {
        return trimmed.to_string();
    };
    let Some(end_brace) = rest_after_brace.find('}') else {
        return trimmed.to_string();
    };
    let guid = rest_after_brace[..end_brace].to_ascii_uppercase();
    let suffix = &rest_after_brace[end_brace + 1..];

    let base_opt: Option<String> = match guid.as_str() {
        // ProgramFiles (64-bit)
        "6D809377-6AF0-444B-8957-A3773F02200E" | "905E63B6-C1BF-494E-B29C-65B732D3D21A" => {
            std::env::var("ProgramFiles").ok().or_else(|| Some("C:\\Program Files".to_string()))
        }
        // ProgramFilesX86
        "7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E" => std::env::var("ProgramFiles(x86)")
            .ok()
            .or_else(|| Some("C:\\Program Files (x86)".to_string())),
        // Windows
        "F38BF404-1D43-42F2-9305-67DE0B28FC23" => {
            std::env::var("SystemRoot").ok().or_else(|| Some("C:\\Windows".to_string()))
        }
        // System32
        "1AC14E77-02E7-4E5D-B744-2EB1AE5198B7" => {
            let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
            Some(format!("{root}\\System32"))
        }
        // SysWOW64
        "D65231B0-B2F1-4857-A4CE-A8E7C6EA7D27" => {
            let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
            Some(format!("{root}\\SysWOW64"))
        }
        // LocalAppData
        "F1B32785-6FBA-4FCF-9D55-7B8E7F157091" => std::env::var("LOCALAPPDATA").ok(),
        // RoamingAppData
        "3EB685DB-65F9-4CF6-A03A-E3EF65729F3D" => std::env::var("APPDATA").ok(),
        // Profile (USERPROFILE)
        "5E6C858F-0E22-4760-9AFE-EA3317B67173" => std::env::var("USERPROFILE").ok(),
        // ProgramData
        "62AB5D82-FDC1-4DC3-A9DD-070D1D495D97" => {
            std::env::var("ProgramData").ok().or_else(|| Some("C:\\ProgramData".to_string()))
        }
        _ => None,
    };

    if let Some(base) = base_opt {
        format!("{}{}", base.trim_end_matches('\\'), suffix)
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn clean_tooltip_label(raw: &str) -> String {
    for line in raw.lines() {
        let s = line.trim();
        if !s.is_empty() {
            return s.to_string();
        }
    }
    String::new()
}

fn find_best_windows_by_pid() -> HashMap<u32, isize> {
    struct WinCtx {
        map: HashMap<u32, (u8, isize)>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut WinCtx);
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return TRUE;
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let has_caption = (style & WS_CAPTION.0) != 0 || (style & WS_SYSMENU.0) != 0;
        let vis = IsWindowVisible(hwnd).as_bool();
        let score = if vis && has_caption {
            4
        } else if has_caption {
            3
        } else if vis {
            2
        } else {
            1
        };
        let replace = match ctx.map.get(&pid) {
            Some(&(prev, _)) => score > prev,
            None => true,
        };
        if replace {
            ctx.map.insert(pid, (score, hwnd.0 as isize));
        }
        TRUE
    }
    let mut ctx = WinCtx {
        map: HashMap::with_capacity(64),
    };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.map.into_iter().map(|(k, (_, h))| (k, h)).collect()
}

fn enumerate_running_exes() -> HashMap<String, (u32, PathBuf, isize)> {
    let self_pid = std::process::id();
    let best_hwnds = find_best_windows_by_pid();

    let mut pids = vec![0u32; 2048];
    let mut bytes_returned: u32 = 0;
    unsafe {
        if EnumProcesses(
            pids.as_mut_ptr(),
            (pids.len() * std::mem::size_of::<u32>()) as u32,
            &mut bytes_returned,
        )
        .is_err()
        {
            return HashMap::new();
        }
    }
    let count = (bytes_returned as usize) / std::mem::size_of::<u32>();
    let mut running: HashMap<String, (u32, PathBuf, isize)> = HashMap::with_capacity(96);

    for &pid in &pids[..count.min(pids.len())] {
        if pid == 0 || pid == self_pid {
            continue;
        }
        let Some(exe) = get_process_exe_path(pid) else {
            continue;
        };
        let low = exe.to_string_lossy().to_lowercase();
        let hwnd_raw = best_hwnds.get(&pid).copied().unwrap_or(0);
        // Prefer the PID that actually owns a window if multiple instances share the exe
        let replace = match running.get(&low) {
            Some(&(_, _, prev_h)) => prev_h == 0 && hwnd_raw != 0,
            None => true,
        };
        if replace {
            running.insert(low, (pid, exe, hwnd_raw));
        }
    }
    running
}

fn load_or_get_cached_notify_reg_rules(root: HKEY) -> Arc<[CachedNotifyRegRule]> {
    let mut subkeys: u32 = 0;
    let mut ft = FILETIME::default();
    let info_ok = unsafe {
        RegQueryInfoKeyW(
            root,
            PWSTR::null(),
            None,
            None,
            Some(&mut subkeys),
            None,
            None,
            None,
            None,
            None,
            None,
            Some(&mut ft),
        )
        == ERROR_SUCCESS
    };
    let stamp = (subkeys, ft.dwHighDateTime, ft.dwLowDateTime);
    if info_ok && subkeys > 0 {
        if let Ok(guard) = NOTIFY_REG_CACHE.lock() {
            if let Some((prev_stamp, ref rules)) = *guard {
                if prev_stamp == stamp {
                    return rules.clone();
                }
            }
        }
    }

    let mut rules = Vec::with_capacity(subkeys.min(512) as usize);
    let mut idx: u32 = 0;
    loop {
        let mut name_buf = [0u16; 256];
        let mut name_len: u32 = name_buf.len() as u32;
        let enum_res = unsafe {
            RegEnumKeyExW(
                root,
                idx,
                PWSTR(name_buf.as_mut_ptr()),
                &mut name_len,
                None,
                PWSTR::null(),
                None,
                None,
            )
        };
        if enum_res == ERROR_NO_MORE_ITEMS {
            break;
        }
        idx += 1;
        if idx > 512 {
            break;
        }
        if enum_res != ERROR_SUCCESS {
            continue;
        }

        let mut sub = HKEY::default();
        let opened = unsafe {
            RegOpenKeyExW(root, PCWSTR(name_buf.as_ptr()), 0, KEY_READ, &mut sub).is_ok()
        };
        if !opened {
            continue;
        }
        let raw_exe = reg_query_string(sub, w!("ExecutablePath"));
        let raw_tip = reg_query_string(sub, w!("InitialTooltip")).unwrap_or_default();
        let promoted = reg_query_dword(sub, w!("IsPromoted")).unwrap_or(0) != 0;
        unsafe {
            let _ = RegCloseKey(sub);
        }
        if let Some(raw_exe) = raw_exe {
            let res_low = resolve_known_folder_path(&raw_exe).to_lowercase();
            let suffix = raw_exe.strip_prefix('{').and_then(|s| s.split_once('}'))
                .map(|(_, tail)| tail.to_lowercase().into_boxed_str()).filter(|s| s.len() > 6);
            rules.push(CachedNotifyRegRule {
                suffix,
                res_low,
                raw_tip,
                promoted,
            });
        }
    }

    let rules: Arc<[CachedNotifyRegRule]> = rules.into();
    if info_ok {
        if let Ok(mut guard) = NOTIFY_REG_CACHE.lock() {
            *guard = Some((stamp, rules.clone()));
        }
    }
    rules
}

fn collect_win11_notify_icon_settings(
    already_pids: &HashSet<u32>,
    already_exes: &HashSet<String>,
) -> Vec<TrayIconEntry> {
    let mut root = HKEY::default();
    let open_ok = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Control Panel\\NotifyIconSettings"),
            0,
            KEY_READ,
            &mut root,
        )
        .is_ok()
    };
    if !open_ok {
        return Vec::new();
    }

    let rules = load_or_get_cached_notify_reg_rules(root);
    unsafe {
        let _ = RegCloseKey(root);
    }
    if rules.is_empty() {
        return Vec::new();
    }

    let running = enumerate_running_exes();
    if running.is_empty() {
        return Vec::new();
    }

    struct RegCand {
        pid: u32,
        hwnd_raw: isize,
        exe_path: PathBuf,
        tooltip: String,
        raw_tooltip: String,
        promoted: bool,
    }

    let mut matched: HashMap<String, RegCand> = HashMap::new();

    for rule in rules.iter() {
        let raw_tip = &rule.raw_tip;
        let promoted = rule.promoted;

        // Match exact resolved path against live running processes (or suffix match if an
        // unrecognized KnownFolder GUID was used).
        let live_match = running.get(&rule.res_low).or_else(|| {
            let suffix = rule.suffix.as_deref()?;
            running.iter().find(|(k, _)| k.ends_with(suffix)).map(|(_, v)| v)
        });

        let Some(&(pid, ref exe_path, hwnd_raw)) = live_match else {
            continue;
        };
        let exe_low = exe_path.to_string_lossy().to_lowercase();

        // Never show Rust Explorer or Windows Explorer in the tray
        if let Some(fname) = exe_path.file_name().and_then(|s| s.to_str()) {
            if fname.eq_ignore_ascii_case("rust-explorer.exe")
                || fname.eq_ignore_ascii_case("rust-explorer-setup.exe")
                || fname.eq_ignore_ascii_case("explorer.exe")
            {
                continue;
            }
        }
        if already_pids.contains(&pid) || already_exes.contains(&exe_low) {
            continue;
        }

        let clean_tip = clean_tooltip_label(raw_tip);
        let label = if !clean_tip.is_empty() && !is_technical_window_title(&clean_tip) {
            clean_tip
        } else {
            exe_path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "Tray App".to_string())
        };

        // Deduplicate by exe path, preferring IsPromoted == true and non-empty tooltips
        let replace = match matched.get(&exe_low) {
            None => true,
            Some(prev) => {
                (promoted && !prev.promoted)
                    || (promoted == prev.promoted && !raw_tip.is_empty() && prev.tooltip.len() < label.len())
            }
        };
        if replace {
            matched.insert(
                exe_low,
                RegCand {
                    pid,
                    hwnd_raw,
                    exe_path: exe_path.clone(),
                    raw_tooltip: if raw_tip.is_empty() { label.clone() } else { raw_tip.clone() },
                    tooltip: label,
                    promoted,
                },
            );
        }
    }

    let mut entries: Vec<RegCand> = matched.into_values().collect();
    // Show promoted (pinned) tray icons first so they appear directly next to "^" on the taskbar!
    entries.sort_by(|a, b| {
        b.promoted
            .cmp(&a.promoted)
            .then_with(|| a.tooltip.to_lowercase().cmp(&b.tooltip.to_lowercase()))
    });

    entries
        .into_iter()
        .map(|c| TrayIconEntry {
            hwnd_raw: c.hwnd_raw,
            u_id: 0,
            callback_msg: 0,
            hicon: 0,
            icon_gen: 0,
            tooltip: c.tooltip,
            raw_tooltip: c.raw_tooltip,
            hidden: false,
            version: 0,
            pid: c.pid,
            guid: None,
            exe_path: Some(c.exe_path),
            source: TrayIconSource::BackgroundApp,
        })
        .collect()
}

// ---------------- TIER 4: STRICT FALLBACK ----------------

pub(crate) fn is_excluded_background_exe(exe_path: &Path) -> bool {
    let full_low = exe_path.to_string_lossy().to_lowercase();
    let name_low = exe_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();

    if name_low.is_empty() {
        return true;
    }

    if full_low.starts_with("c:\\windows\\") && name_low != "securityhealthsystray.exe" {
        return true;
    }

    if full_low.contains("\\windowsapps\\microsoft.windows.")
        || full_low.contains("\\windowsapps\\microsoftwindows.")
        || full_low.contains("\\windowsapps\\microsoft.xboxgamingoverlay")
        || full_low.contains("\\windowsapps\\microsoft.yourphone")
        || full_low.contains("\\windowsapps\\microsoft.desktopappinstaller")
    {
        return true;
    }

    matches!(
        name_low.as_str(),
        "explorer.exe"
            | "rust-explorer.exe"
            | "rust-explorer-setup.exe"
            | "svchost.exe"
            | "conhost.exe"
            | "openconsole.exe"
            | "runtimebroker.exe"
            | "searchhost.exe"
            | "startmenuexperiencehost.exe"
            | "shellexperiencehost.exe"
            | "textinputhost.exe"
            | "lockapp.exe"
            | "applicationframehost.exe"
            | "msedgewebview2.exe"
            | "steamwebhelper.exe"
            | "epicwebhelper.exe"
            | "epiconlineservicesuserhelper.exe"
            | "eosoverlayrenderer-win64-shipping.exe"
            | "eosoverlayrenderer-win32-shipping.exe"
            | "lghub_agent.exe"
            | "lghub_updater.exe"
            | "nvcontainer.exe"
            | "nvidia overlay.exe"
    ) || name_low.contains("crashpad")
        || name_low.contains("crashhandler")
        || name_low.contains("webview2")
        || name_low.contains("overlayrenderer")
        || name_low.contains("language_server")
}

fn is_technical_window_title(title: &str) -> bool {
    let t = title.trim();
    if t.is_empty() {
        return true;
    }
    matches!(
        t,
        "Default IME"
            | "MSCTFIME UI"
            | "GDI+ Window"
            | "DDE Server Window"
            | "Hidden Window"
            | "BroadcastEventWindow"
            | "BroadcastListenerWindow"
            | "CopyDataMessageManager"
            | "__wglDummyWindowFodder"
            | "MCI command handling window"
            | "Program Manager"
            | "Windows Input Experience"
            | "MediaContextNotificationWindow"
            | "SystemResourceNotifyWindow"
            | ".NET-BroadcastEventWindow"
    ) || t.starts_with("__")
        || t.starts_with("GDI+ Window (")
        || t.starts_with(".NET-BroadcastEventWindow.")
        || t.starts_with("Chrome_WidgetWin_")
        || t.starts_with("Qt5QWindow")
        || t.starts_with("Qt6QWindow")
        || t.starts_with("HwndWrapper[")
        || t.ends_with("ListenerWindow")
        || t.ends_with("MessageManager")
        || t.ends_with("_MainWindow")
}

fn collect_strict_background_tray_apps(visible_taskbar_pids: &[u32]) -> Vec<TrayIconEntry> {
    let self_pid = std::process::id();
    let visible_pid_set: HashSet<u32> = visible_taskbar_pids.iter().copied().collect();
    let mut visible_exes: HashSet<String> = HashSet::new();
    for &vpid in visible_taskbar_pids {
        if vpid != 0 {
            if let Some(p) = get_process_exe_path(vpid) {
                visible_exes.insert(p.to_string_lossy().to_lowercase());
            }
        }
    }

    struct BgCtx {
        self_pid: u32,
        visible_pids: HashSet<u32>,
        by_pid: HashMap<u32, (isize, String)>,
    }

    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut BgCtx);
        if IsWindowVisible(hwnd).as_bool() {
            return TRUE;
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        if (style & WS_CAPTION.0) == 0 {
            return TRUE;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == ctx.self_pid || ctx.visible_pids.contains(&pid) {
            return TRUE;
        }
        let mut tbuf = [0u16; 128];
        let tlen = GetWindowTextW(hwnd, &mut tbuf);
        if tlen <= 0 {
            return TRUE;
        }
        let title = String::from_utf16_lossy(&tbuf[..tlen as usize]).trim().to_string();
        if is_technical_window_title(&title) {
            return TRUE;
        }
        ctx.by_pid.entry(pid).or_insert((hwnd.0 as isize, title));
        TRUE
    }

    let mut ctx = BgCtx {
        self_pid,
        visible_pids: visible_pid_set,
        by_pid: HashMap::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize));
    }

    let mut out = Vec::new();
    for (pid, (hwnd_raw, title)) in ctx.by_pid {
        let Some(exe_path) = get_process_exe_path(pid) else {
            continue;
        };
        if is_excluded_background_exe(&exe_path) {
            continue;
        }
        let exe_low = exe_path.to_string_lossy().to_lowercase();
        if !visible_exes.insert(exe_low) {
            continue;
        }
        out.push(TrayIconEntry {
            hwnd_raw,
            u_id: 0,
            callback_msg: 0,
            hicon: 0,
            icon_gen: 0,
            raw_tooltip: title.clone(),
            tooltip: title,
            hidden: false,
            version: 0,
            pid,
            guid: None,
            exe_path: Some(exe_path),
            source: TrayIconSource::BackgroundApp,
        });
    }
    out.sort_by(|a, b| a.tooltip.to_lowercase().cmp(&b.tooltip.to_lowercase()));
    out
}

/// Sends a real left/double/right click to a tray icon's owner window, or restores/wakes
/// a tray-resident background application when running in Windows 11 hybrid mode.
pub fn send_tray_icon_click(
    entry: &TrayIconEntry,
    right_click: bool,
    double_click: bool,
    sx: i32,
    sy: i32,
) {
    let target = entry.hwnd();
    if entry.source == TrayIconSource::BackgroundApp || entry.callback_msg == 0 {
        if right_click {
            return;
        }
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let mut restored = false;
            if !target.0.is_null() && IsWindow(target).as_bool() {
                let style = GetWindowLongW(target, GWL_STYLE) as u32;
                let looks_like_main = (style & WS_CAPTION.0) != 0
                    || (style & WS_SYSMENU.0) != 0
                    || (style & WS_THICKFRAME.0) != 0;
                if looks_like_main {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(target, SW_SHOW);
                    if IsIconic(target).as_bool() {
                        let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(target, SW_RESTORE);
                    }
                    crate::taskbar::focus_responsive_window(target);
                    restored = true;
                }
            }
            if !restored {
                if let Some(ref exe) = entry.exe_path {
                    let wide: Vec<u16> = exe
                        .to_string_lossy()
                        .encode_utf16()
                        .chain(std::iter::once(0))
                        .collect();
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
        }
        return;
    }

    if target.0.is_null() {
        return;
    }
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        // A tray callback can be a hidden message window. Only post to it.

        if entry.version >= 4 {
            let wp = WPARAM((((sy as u32 & 0xFFFF) << 16) | (sx as u32 & 0xFFFF)) as usize);
            let mk_lp = |m: u32| LPARAM((((entry.u_id & 0xFFFF) << 16) | (m & 0xFFFF)) as isize);
            if right_click {
                let _ = PostMessageW(target, entry.callback_msg, wp, mk_lp(WM_RBUTTONDOWN));
                let _ = PostMessageW(target, entry.callback_msg, wp, mk_lp(WM_RBUTTONUP));
                let _ = PostMessageW(target, entry.callback_msg, wp, mk_lp(WM_CONTEXTMENU));
            } else if double_click {
                let _ = PostMessageW(target, entry.callback_msg, wp, mk_lp(WM_LBUTTONDBLCLK));
                let _ = PostMessageW(target, entry.callback_msg, wp, mk_lp(NIN_SELECT));
            } else {
                let _ = PostMessageW(target, entry.callback_msg, wp, mk_lp(WM_LBUTTONDOWN));
                let _ = PostMessageW(target, entry.callback_msg, wp, mk_lp(WM_LBUTTONUP));
                let _ = PostMessageW(target, entry.callback_msg, wp, mk_lp(NIN_SELECT));
            }
        } else {
            let wp = WPARAM(entry.u_id as usize);
            if right_click {
                let _ = PostMessageW(target, entry.callback_msg, wp, LPARAM(WM_RBUTTONDOWN as isize));
                let _ = PostMessageW(target, entry.callback_msg, wp, LPARAM(WM_RBUTTONUP as isize));
                let _ = PostMessageW(target, entry.callback_msg, wp, LPARAM(WM_CONTEXTMENU as isize));
            } else if double_click {
                let _ = PostMessageW(target, entry.callback_msg, wp, LPARAM(WM_LBUTTONDBLCLK as isize));
            } else {
                let _ = PostMessageW(target, entry.callback_msg, wp, LPARAM(WM_LBUTTONDOWN as isize));
                let _ = PostMessageW(target, entry.callback_msg, wp, LPARAM(WM_LBUTTONUP as isize));
            }
        }
    }
}

unsafe extern "system" fn tray_notify_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn shell_tray_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_TASKBAR_SET_OVERLAY_ICON {
        handle_set_overlay_icon(wparam.0 as isize, lparam.0);
        if let Some(lr) = forward_taskband_wm_user(hwnd, msg, wparam, lparam) {
            return lr;
        }
        return LRESULT(1);
    }
    if msg == WM_TASKBAR_SET_OVERLAY_ALT {
        handle_set_overlay_alt(wparam.0 as isize, lparam.0);
        if let Some(lr) = forward_taskband_wm_user(hwnd, msg, wparam, lparam) {
            return lr;
        }
        let atom = (lparam.0 & 0xFFFF) as u16;
        if atom != 0 {
            let _ = GlobalDeleteAtom(atom);
        }
        return LRESULT(1);
    }
    if (WM_USER + 48..=WM_USER + 120).contains(&msg) {
        if let Some(lr) = forward_taskband_wm_user(hwnd, msg, wparam, lparam) {
            return lr;
        }
        return LRESULT(1);
    }
    if msg == TRAY_READY {
        if TRAY_HOST_HWND.load(Ordering::Relaxed) == hwnd.0 as isize {
            notify_user_apps_taskbar_ready();
        }
        return LRESULT(0);
    }
    if msg == WM_COPYDATA && lparam.0 != 0 {
        let cds = &*(lparam.0 as *const COPYDATASTRUCT);

        // dwData == 3: Shell_NotifyIconGetRect query — return right-side taskbar coords
        if cds.dwData == 3 {
            let sw = GetSystemMetrics(SM_CXSCREEN).max(800);
            let sh = GetSystemMetrics(SM_CYSCREEN).max(600);
            let x = (sw - 220).max(0) as u32;
            let y = (sh - 48).max(0) as u32;
            return LRESULT((((y & 0xFFFF) << 16) | (x & 0xFFFF)) as isize);
        }

        let hdr_size = std::mem::size_of::<ShellTrayDataHeader>();
        if cds.dwData == 1
            && !cds.lpData.is_null()
            && (cds.cbData as usize) >= hdr_size + 24
        {
            let raw = std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
            let hdr = &*(cds.lpData as *const ShellTrayDataHeader);
            if hdr.dw_signature == 0x3475_3423 {
                let payload = &raw[hdr_size..];
                let Some(raw_hwnd) = read_u32_le(payload, 4) else {
                    return LRESULT(0);
                };
                let Some(uid) = read_u32_le(payload, 8) else {
                    return LRESULT(0);
                };
                let Some(flags) = read_u32_le(payload, 12) else {
                    return LRESULT(0);
                };
                let Some(cb_msg) = read_u32_le(payload, 16) else {
                    return LRESULT(0);
                };
                let Some(raw_hicon) = read_u32_le(payload, 20) else {
                    return LRESULT(0);
                };

                let (raw_tip_opt, tip_str) = if (flags & NIF_TIP) != 0 {
                    if payload.len() >= 280 {
                        let r = decode_utf16_bytes(&payload[24..280]);
                        let c = clean_tooltip_label(&r);
                        (Some(r), Some(c))
                    } else if payload.len() >= 152 {
                        let r = decode_utf16_bytes(&payload[24..152]);
                        let c = clean_tooltip_label(&r);
                        (Some(r), Some(c))
                    } else {
                        (None, None)
                    }
                } else {
                    (None, None)
                };

                let dw_state = read_u32_le(payload, 280).unwrap_or(0);
                let dw_state_mask = read_u32_le(payload, 284).unwrap_or(0);
                let info_body = if (flags & NIF_INFO) != 0 && payload.len() >= 800 {
                    decode_utf16_bytes(&payload[288..800])
                } else {
                    String::new()
                };
                let timeout_or_ver = read_u32_le(payload, 800);
                let info_title = if (flags & NIF_INFO) != 0 && payload.len() >= 932 {
                    decode_utf16_bytes(&payload[804..932])
                } else {
                    String::new()
                };
                let guid = if (flags & NIF_GUID) != 0 && payload.len() >= 952 {
                    let mut g = [0u8; 16];
                    g.copy_from_slice(&payload[936..952]);
                    if g.iter().any(|&b| b != 0) {
                        Some(g)
                    } else {
                        None
                    }
                } else {
                    None
                };

                let owner_hwnd = u32_to_hwnd(raw_hwnd);
                let mut pid: u32 = 0;
                GetWindowThreadProcessId(owner_hwnd, Some(&mut pid));
                let exe_path = if pid != 0 { get_process_exe_path(pid) } else { None };

                let matches_entry = |e: &TrayIconEntry| -> bool {
                    if let Some(g) = guid {
                        if e.guid == Some(g) {
                            return true;
                        }
                    }
                    e.hwnd_raw == owner_hwnd.0 as isize && e.u_id == uid
                };

                let mut pending_toast: Option<TrayToast> = None;

                if let Ok(mut list) = TRAY_ICONS.lock() {
                    match hdr.dw_message {
                        NIM_ADD | NIM_MODIFY => {
                            let new_icon = if (flags & NIF_ICON) != 0 && raw_hicon != 0 {
                                let src = u32_to_hicon(raw_hicon);
                                CopyIcon(src).map(|h| h.0 as isize).unwrap_or(0)
                            } else {
                                0
                            };

                            let resolved_app_name = if let Some(existing) = list.iter_mut().find(|e| matches_entry(e)) {
                                if (flags & NIF_MESSAGE) != 0 {
                                    existing.callback_msg = cb_msg;
                                }
                                if (flags & NIF_ICON) != 0 {
                                    if existing.hicon != 0 {
                                        let _ = DestroyIcon(HICON(existing.hicon as *mut c_void));
                                    }
                                    existing.hicon = new_icon;
                                    existing.icon_gen = OVERLAY_GEN.fetch_add(1, Ordering::Relaxed);
                                }
                                if let Some(rt) = raw_tip_opt {
                                    if !rt.is_empty() {
                                        existing.raw_tooltip = rt;
                                    }
                                }
                                if let Some(t) = tip_str {
                                    if !t.is_empty() {
                                        existing.tooltip = t;
                                    }
                                }
                                if (flags & NIF_STATE) != 0 && (dw_state_mask & NIS_HIDDEN) != 0 {
                                    existing.hidden = (dw_state & NIS_HIDDEN) != 0;
                                }
                                if guid.is_some() {
                                    existing.guid = guid;
                                }
                                if existing.exe_path.is_none() {
                                    existing.exe_path = exe_path;
                                }
                                existing.tooltip.clone()
                            } else if hdr.dw_message == NIM_MODIFY {
                                // Win32 Shell_NotifyIconW contract: return FALSE (0) when an app
                                // sends NIM_MODIFY for an icon that hasn't been registered yet so
                                // Electron / Qt / Steam / Bitrix re-send NIM_ADD with NIF_MESSAGE!
                                if new_icon != 0 {
                                    let _ = DestroyIcon(HICON(new_icon as *mut c_void));
                                }
                                return LRESULT(0);
                            } else {
                                let mut hicon = new_icon;
                                if hicon == 0 {
                                    if let Some(ref exe) = exe_path {
                                        hicon = extract_hires_exe_hicon(exe, 48);
                                    }
                                }
                                let tooltip = tip_str
                                    .filter(|t| !t.is_empty())
                                    .or_else(|| {
                                        exe_path
                                            .as_ref()
                                            .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_string()))
                                    })
                                    .unwrap_or_else(|| "Tray App".to_string());
                                let hidden = (flags & NIF_STATE) != 0
                                    && (dw_state_mask & NIS_HIDDEN) != 0
                                    && (dw_state & NIS_HIDDEN) != 0;
                                let raw_tooltip = raw_tip_opt
                                    .filter(|t| !t.is_empty())
                                    .unwrap_or_else(|| tooltip.clone());
                                let app_lbl = tooltip.clone();
                                let icon_gen = if hicon != 0 {
                                    OVERLAY_GEN.fetch_add(1, Ordering::Relaxed)
                                } else {
                                    0
                                };
                                list.push(TrayIconEntry {
                                    hwnd_raw: owner_hwnd.0 as isize,
                                    u_id: uid,
                                    callback_msg: if (flags & NIF_MESSAGE) != 0 { cb_msg } else { 0 },
                                    hicon,
                                    icon_gen,
                                    tooltip,
                                    raw_tooltip,
                                    hidden,
                                    version: 0,
                                    pid,
                                    guid,
                                    exe_path,
                                    source: TrayIconSource::NativeHost,
                                });
                                app_lbl
                            };

                            if (flags & NIF_INFO) != 0 && (!info_body.is_empty() || !info_title.is_empty()) {
                                pending_toast = Some(TrayToast {
                                    owner_hwnd: owner_hwnd.0 as isize,
                                    pid,
                                    app_name: resolved_app_name,
                                    title: info_title,
                                    body: info_body,
                                });
                            }
                        }
                        NIM_DELETE => {
                            if let Some(pos) = list.iter().position(|e| matches_entry(e)) {
                                let removed = list.remove(pos);
                                if removed.hicon != 0 {
                                    let _ = DestroyIcon(HICON(removed.hicon as *mut c_void));
                                }
                            }
                        }
                        NIM_SETVERSION => {
                            if let Some(existing) = list.iter_mut().find(|e| matches_entry(e)) {
                                if let Some(ver) = timeout_or_ver {
                                    existing.version = ver;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(toast) = pending_toast {
                    push_tray_toast(toast);
                }
                notify_ui_refresh();
                return LRESULT(1);
            }
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_registration_waits_for_the_owner_message_loop() {
        // This hidden window belongs to the test. No broadcast to desktop apps.
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW, w!("STATIC"), w!("tray-test"), WS_POPUP,
                0, 0, 16, 16, None, None, GetModuleHandleW(None).unwrap(), None,
            ).unwrap();
            let ready = RegisterWindowMessageW(w!("TaskbarCreated"));
            assert_ne!(ready, 0);
            queue_notification(hwnd, ready);
            notify_taskbar_button_created(hwnd);
            let mut msg = MSG::default();
            let button = RegisterWindowMessageW(w!("TaskbarButtonCreated"));
            for id in [ready, button] {
                assert!(PeekMessageW(&mut msg, hwnd, id, id, PM_REMOVE).as_bool());
                assert_eq!(msg.message, id);
                assert!(!PeekMessageW(&mut msg, hwnd, id, id, PM_REMOVE).as_bool());
            }
            DestroyWindow(hwnd).unwrap();
        }
    }

    #[test]
    fn resolves_known_folder_guid_paths() {
        let p = resolve_known_folder_path("{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}\\Steam\\steam.exe");
        assert!(p.to_lowercase().ends_with("\\steam\\steam.exe"));
        assert!(!p.starts_with('{'));

        let plain = resolve_known_folder_path("C:\\Apps\\FanControl.exe");
        assert_eq!(plain, "C:\\Apps\\FanControl.exe");
    }

    #[test]
    fn cleans_multiline_tooltips_and_detects_technical_titles() {
        assert_eq!(clean_tooltip_label("OneDrive - Личная\nОбновлено"), "OneDrive - Личная");
        assert!(is_technical_window_title("__wglDummyWindowFodder"));
        assert!(is_technical_window_title("BroadcastListenerWindow"));
        assert!(is_technical_window_title("CopyDataMessageManager"));
        assert!(is_technical_window_title("Logi_Devio_MainWindow"));
        assert!(!is_technical_window_title("Steam"));
        assert!(!is_technical_window_title("Logitech G HUB"));
    }

    #[test]
    fn excludes_windows_system_and_helpers() {
        assert!(is_excluded_background_exe(Path::new("C:\\Windows\\explorer.exe")));
        assert!(is_excluded_background_exe(Path::new("C:\\Windows\\System32\\RuntimeBroker.exe")));
        assert!(is_excluded_background_exe(Path::new("C:\\Program Files\\Epic\\EOSOverlayRenderer-Win64-Shipping.exe")));
        assert!(is_excluded_background_exe(Path::new("C:\\Program Files\\LGHUB\\lghub_agent.exe")));
        assert!(!is_excluded_background_exe(Path::new("C:\\Program Files (x86)\\Steam\\steam.exe")));
        assert!(!is_excluded_background_exe(Path::new("C:\\Users\\Me\\AppData\\Roaming\\Telegram Desktop\\Telegram.exe")));
    }

    #[test]
    fn decodes_utf16_tip_bytes_safely() {
        let mut bytes = Vec::new();
        for u in "Telegram".encode_utf16().chain(std::iter::once(0u16)) {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        bytes.extend_from_slice(&[0x41, 0x00, 0x42, 0x00]);
        assert_eq!(decode_utf16_bytes(&bytes), "Telegram");
    }

    #[test]
    fn zero_extends_u32_handles() {
        let h = u32_to_hwnd(0x8001_2345);
        assert_eq!(h.0 as usize, 0x8001_2345usize);
    }

    #[test]
    fn normalizes_bitrix24_and_bdisk_to_same_app_family() {
        assert_eq!(canonical_app_family("bitrix24.exe"), "bitrix24");
        assert_eq!(canonical_app_family("bdisk.exe"), "bitrix24");
        assert_eq!(canonical_app_family("BitrixDesktop.exe".to_lowercase().as_str()), "bitrix24");
        assert_eq!(canonical_app_family("telegram.exe"), "telegram");
        assert_eq!(canonical_app_family("firefox.exe"), "firefox.exe");
    }

    #[test]
    fn expands_percent_env_vars_and_avoids_cache_key_collisions() {
        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
        assert_eq!(
            expand_percent_env_vars("%SystemRoot%\\System32\\SecurityHealthSystray.exe"),
            format!("{sys_root}\\System32\\SecurityHealthSystray.exe")
        );
        assert_eq!(expand_percent_env_vars("NoPercentHere"), "NoPercentHere");
        assert_eq!(expand_percent_env_vars("Trailing%Unclosed"), "Trailing%Unclosed");

        let mk_entry = |hwnd_raw: isize, u_id: u32, icon_gen: u64| TrayIconEntry {
            hwnd_raw,
            u_id,
            callback_msg: 0,
            hicon: 0x1234,
            icon_gen,
            tooltip: String::new(),
            raw_tooltip: String::new(),
            hidden: false,
            version: 0,
            pid: 100,
            guid: None,
            exe_path: None,
            source: TrayIconSource::NativeHost,
        };
        let e1 = mk_entry(0x10020, 1, 1);
        let e2 = mk_entry(0x10020, 2, 1);
        let e3 = mk_entry(0x10020, 1, 2);
        assert_ne!(e1.icon_cache_key(), e2.icon_cache_key());
        assert_ne!(e1.icon_cache_key(), e3.icon_cache_key());
    }
}
