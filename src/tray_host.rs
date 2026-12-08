use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Mutex;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};
use windows::Win32::UI::Controls::{TBSTATE_HIDDEN, TB_BUTTONCOUNT, TB_GETBUTTON};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::sys_controls::{extract_hires_exe_hicon, get_process_exe_path};

pub const WM_APP_TRAY_REFRESH: u32 = WM_APP + 21;

const NIF_MESSAGE: u32 = 0x0000_0001;
const NIF_ICON: u32 = 0x0000_0002;
const NIF_TIP: u32 = 0x0000_0004;
const NIF_STATE: u32 = 0x0000_0008;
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
    pub tooltip: String,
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
        if self.hicon != 0 {
            self.hicon
        } else if self.pid != 0 {
            -(self.pid as isize)
        } else {
            self.hwnd_raw
        }
    }
}

static TRAY_ICONS: Mutex<Vec<TrayIconEntry>> = Mutex::new(Vec::new());
static TRAY_HOST_HWND: AtomicIsize = AtomicIsize::new(0);
static NOTIFY_TB_HWND: AtomicIsize = AtomicIsize::new(0);
static NOTIFY_TP_HWND: AtomicIsize = AtomicIsize::new(0);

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

/// Initializes a native Windows `Shell_TrayWnd` + `TrayNotifyWnd` host when `explorer.exe`
/// is not running, allows `WM_COPYDATA` across UIPI (critical for UAC Admin mode), and
/// broadcasts `TaskbarCreated` so background apps register their tray icons with Rust Shell.
pub fn init_tray_host(tb_hwnd: HWND, tp_hwnd: HWND) {
    NOTIFY_TB_HWND.store(tb_hwnd.0 as isize, Ordering::Relaxed);
    NOTIFY_TP_HWND.store(tp_hwnd.0 as isize, Ordering::Relaxed);
    try_create_native_tray_host();
}

fn try_create_native_tray_host() {
    if TRAY_HOST_HWND.load(Ordering::Relaxed) != 0 {
        return;
    }

    unsafe {
        // Only create our own Shell_TrayWnd if Windows explorer.exe's taskbar is not present
        if let Ok(existing) = FindWindowW(w!("Shell_TrayWnd"), None) {
            if !existing.0.is_null() {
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
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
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
            // Allow Medium-IL apps (Telegram, Steam, Discord, VPNs) to send WM_COPYDATA
            // even when Rust Explorer is running elevated (UAC Admin mode)!
            let _ = ChangeWindowMessageFilterEx(host, WM_COPYDATA, MSGFLT_ALLOW, None);
            let _ = ChangeWindowMessageFilterEx(host, WM_USER + 1, MSGFLT_ALLOW, None);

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

            // Broadcast TaskbarCreated immediately and once more after 1.2s for late-starting apps
            broadcast_taskbar_created_now();
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(1200));
                if TRAY_HOST_HWND.load(Ordering::Relaxed) != 0 {
                    broadcast_taskbar_created_now();
                }
            });
        }
    }
}

fn broadcast_taskbar_created_now() {
    unsafe {
        let msg = RegisterWindowMessageW(w!("TaskbarCreated"));
        if msg != 0 {
            let _ = SendNotifyMessageW(HWND_BROADCAST, msg, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn destroy_tray_host() {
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

/// Re-broadcasts `TaskbarCreated` so tray apps re-register cleanly.
pub fn rebroadcast_taskbar_created() {
    if !is_hosting_tray() {
        try_create_native_tray_host();
    }
    if is_hosting_tray() {
        broadcast_taskbar_created_now();
    }
}

/// Returns active system tray icons using a 3-tier strategy:
/// 1. Native `Shell_TrayWnd` host (`WM_COPYDATA`) when `explorer.exe` is replaced.
/// 2. Cross-process `ToolbarWindow32` reader from `explorer.exe` (Win10 & Win11 classic).
/// 3. Live background tray-resident user GUI app discovery (Win11 22H2–24H2 XAML tray fallback).
pub fn get_tray_icons(visible_taskbar_pids: &[u32]) -> Vec<TrayIconEntry> {
    if !is_hosting_tray() {
        try_create_native_tray_host();
    }

    let mut result: Vec<TrayIconEntry> = Vec::new();
    let mut seen_pids: HashSet<u32> = HashSet::new();
    let mut seen_exes: HashSet<String> = HashSet::new();

    // Tier 1: Native Shell_TrayWnd host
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
    } else {
        // Tier 2: Read live icons from Windows explorer.exe ToolbarWindow32 (tray + overflow)
        let explorer_icons = collect_explorer_toolbar_icons();
        for it in explorer_icons {
            if it.pid != 0 {
                seen_pids.insert(it.pid);
            }
            if let Some(ref p) = it.exe_path {
                seen_exes.insert(p.to_string_lossy().to_lowercase());
            }
            result.push(it);
        }
    }

    // Tier 3: Supplement with background tray-resident user GUI apps (essential on Win11 22H2+ XAML tray
    // where explorer.exe no longer populates legacy ToolbarWindow32, and for apps that missed TaskbarCreated)
    let bg_apps = collect_background_tray_apps(visible_taskbar_pids, &seen_pids, &seen_exes);
    result.extend(bg_apps);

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
        let count = unsafe { SendMessageW(tb, TB_BUTTONCOUNT, WPARAM(0), LPARAM(0)).0 };
        if count <= 0 || count > 256 {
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
                let ok = SendMessageW(tb, TB_GETBUTTON, WPARAM(idx), LPARAM(remote_buf as isize)).0;
                if ok == 0 {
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
                        tooltip = String::from_utf16_lossy(&tip_buf[..end]).trim().to_string();
                    }
                }
                if tooltip.is_empty() {
                    tooltip = exe_path
                        .as_ref()
                        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_string()))
                        .unwrap_or_else(|| "Tray App".to_string());
                }

                out.push(TrayIconEntry {
                    hwnd_raw: owner_hwnd.0 as isize,
                    u_id: td.u_id,
                    callback_msg: td.u_callback_message,
                    // Non-owned handle from explorer; we prefer high-res exe icon fallback if invalid
                    hicon: td.h_icon as isize,
                    tooltip,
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

    // Exclude Windows OS core system directories (except user-facing SecurityHealthSystray if ever matched)
    if full_low.starts_with("c:\\windows\\")
        && name_low != "securityhealthsystray.exe"
    {
        return true;
    }

    // Exclude Windows built-in UWP system shells
    if full_low.contains("\\windowsapps\\microsoft.windows.")
        || full_low.contains("\\windowsapps\\microsoftwindows.")
        || full_low.contains("\\windowsapps\\microsoft.xboxgamingoverlay")
        || full_low.contains("\\windowsapps\\microsoft.yourphone")
        || full_low.contains("\\windowsapps\\microsoft.desktopappinstaller")
        || full_low.contains("\\windowsapps\\microsoft.widgetsplatformruntime")
        || full_low.contains("\\windowsapps\\microsoft.ui.xaml")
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
            | "searchapp.exe"
            | "startmenuexperiencehost.exe"
            | "shellexperiencehost.exe"
            | "textinputhost.exe"
            | "lockapp.exe"
            | "applicationframehost.exe"
            | "ctfmon.exe"
            | "sihost.exe"
            | "taskhostw.exe"
            | "dwm.exe"
            | "dllhost.exe"
            | "backgroundtaskhost.exe"
            | "msedgewebview2.exe"
            | "webviewhost.exe"
            | "widgets.exe"
            | "widgetservice.exe"
            | "phoneexperiencehost.exe"
            | "gamebar.exe"
            | "gamebarftserver.exe"
            | "smartscreen.exe"
            | "crashpad_handler.exe"
            | "crashhandler.exe"
            | "crashhandler64.exe"
            | "steamwebhelper.exe"
            | "epicwebhelper.exe"
            | "cefsharp.browsersubprocess.exe"
            | "node.exe"
            | "python.exe"
            | "pythonw.exe"
            | "cmd.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "git.exe"
            | "ssh.exe"
            | "ssh-agent.exe"
            | "cargo.exe"
            | "rustc.exe"
            | "rust-analyzer.exe"
            | "wmiprvse.exe"
            | "audiodg.exe"
            | "fontdrvhost.exe"
            | "spoolsv.exe"
            | "lsass.exe"
            | "services.exe"
            | "wininit.exe"
            | "winlogon.exe"
            | "csrss.exe"
            | "smss.exe"
            | "systemsettings.exe"
            | "useroobebroker.exe"
            | "crossdeviceresume.exe"
            | "dataexchangehost.exe"
            | "filecoauth.exe"
            | "mousocoreworker.exe"
            | "tiworker.exe"
            | "trustedinstaller.exe"
            | "msiexec.exe"
            | "update.exe"
            | "squirrel.exe"
    ) || name_low.contains("crashpad")
        || name_low.contains("crashhandler")
        || name_low.contains("webview2")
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
            | "MCI command handling window"
            | "Program Manager"
            | "Windows Input Experience"
            | "MediaContextNotificationWindow"
            | "SystemResourceNotifyWindow"
            | ".NET-BroadcastEventWindow"
    ) || t.starts_with("GDI+ Window (")
        || t.starts_with(".NET-BroadcastEventWindow.")
        || t.starts_with("Chrome_WidgetWin_")
        || t.starts_with("Qt5QWindow")
        || t.starts_with("Qt6QWindow")
        || t.starts_with("HwndWrapper[")
}

fn collect_background_tray_apps(
    visible_taskbar_pids: &[u32],
    already_pids: &HashSet<u32>,
    already_exes: &HashSet<String>,
) -> Vec<TrayIconEntry> {
    let self_pid = std::process::id();
    let mut visible_exes: HashSet<String> = already_exes.clone();
    let visible_pid_set: HashSet<u32> = visible_taskbar_pids.iter().copied().collect();

    for &vpid in visible_taskbar_pids {
        if vpid != 0 {
            if let Some(p) = get_process_exe_path(vpid) {
                visible_exes.insert(p.to_string_lossy().to_lowercase());
            }
        }
    }

    struct Cand {
        hwnd_raw: isize,
        score: u8,
        title: String,
    }

    struct BgScanCtx {
        self_pid: u32,
        visible_pids: HashSet<u32>,
        already_pids: HashSet<u32>,
        by_pid: HashMap<u32, Cand>,
    }

    unsafe extern "system" fn bg_enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut BgScanCtx);
        // Only interested in hidden / tray-minimized windows (visible windows are on taskbar)
        if IsWindowVisible(hwnd).as_bool() {
            return TRUE;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0
            || pid == ctx.self_pid
            || ctx.visible_pids.contains(&pid)
            || ctx.already_pids.contains(&pid)
        {
            return TRUE;
        }

        let mut cls_buf = [0u16; 64];
        let clen = GetClassNameW(hwnd, &mut cls_buf);
        if clen > 0 {
            let cls = String::from_utf16_lossy(&cls_buf[..clen as usize]);
            if matches!(
                cls.as_str(),
                "IME"
                    | "MSCTFIME UI"
                    | "CicMarshalWndClass"
                    | "OleMainThreadWndClass"
                    | "GDI+ Hook Window Class"
                    | "WorkerW"
                    | "Progman"
                    | "DummyDWMListenerWindow"
                    | "MS_WebcheckMonitor"
                    | "CiceroUIWndFrame"
                    | "EdgeUiInputTopWndClass"
                    | "PseudoConsoleWindow"
                    | "Shell_TrayWnd"
                    | "Shell_SecondaryTrayWnd"
                    | "XamlExplorerHostIslandWindow"
            ) {
                return TRUE;
            }
        }

        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let has_caption = (style & WS_CAPTION.0) != 0 || (style & WS_SYSMENU.0) != 0;

        let mut tbuf = [0u16; 128];
        let tlen = GetWindowTextW(hwnd, &mut tbuf);
        let raw_title = if tlen > 0 {
            String::from_utf16_lossy(&tbuf[..tlen as usize]).trim().to_string()
        } else {
            String::new()
        };
        let clean_title = if is_technical_window_title(&raw_title) {
            String::new()
        } else {
            raw_title
        };

        let score = if has_caption && !clean_title.is_empty() {
            3
        } else if !clean_title.is_empty() {
            2
        } else if has_caption {
            1
        } else {
            return TRUE;
        };

        let replace = match ctx.by_pid.get(&pid) {
            Some(prev) => score > prev.score,
            None => true,
        };
        if replace {
            ctx.by_pid.insert(
                pid,
                Cand {
                    hwnd_raw: hwnd.0 as isize,
                    score,
                    title: clean_title,
                },
            );
        }
        TRUE
    }

    let mut ctx = BgScanCtx {
        self_pid,
        visible_pids: visible_pid_set,
        already_pids: already_pids.clone(),
        by_pid: HashMap::with_capacity(32),
    };
    unsafe {
        let _ = EnumWindows(Some(bg_enum_cb), LPARAM(&mut ctx as *mut _ as isize));
    }

    let mut out = Vec::new();
    let mut emitted_exes = visible_exes;

    for (pid, cand) in ctx.by_pid {
        let Some(exe_path) = get_process_exe_path(pid) else {
            continue;
        };
        if is_excluded_background_exe(&exe_path) {
            continue;
        }
        let exe_low = exe_path.to_string_lossy().to_lowercase();
        if !emitted_exes.insert(exe_low) {
            continue;
        }
        let label = if !cand.title.is_empty() {
            cand.title
        } else {
            exe_path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "Tray App".to_string())
        };
        out.push(TrayIconEntry {
            hwnd_raw: cand.hwnd_raw,
            u_id: 0,
            callback_msg: 0,
            hicon: 0,
            tooltip: label,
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
/// a tray-resident background application when running in Windows 11 hybrid fallback mode.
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
                let looks_like_main =
                    (style & WS_CAPTION.0) != 0 || (style & WS_SYSMENU.0) != 0 || (style & WS_THICKFRAME.0) != 0;
                if looks_like_main {
                    let _ = ShowWindow(target, SW_SHOW);
                    if IsIconic(target).as_bool() {
                        let _ = ShowWindow(target, SW_RESTORE);
                    }
                    let _ = SetForegroundWindow(target);
                    SwitchToThisWindow(target, true);
                    restored = IsWindowVisible(target).as_bool();
                }
            }
            // Many single-instance tray apps (Telegram, Discord, Steam, VPNs) wake their window
            // cleanly when their executable is launched again.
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
        let _ = SetForegroundWindow(target);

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

                let tip_str = if (flags & NIF_TIP) != 0 {
                    if payload.len() >= 280 {
                        Some(decode_utf16_bytes(&payload[24..280]))
                    } else if payload.len() >= 152 {
                        Some(decode_utf16_bytes(&payload[24..152]))
                    } else {
                        None
                    }
                } else {
                    None
                };

                let dw_state = read_u32_le(payload, 280).unwrap_or(0);
                let dw_state_mask = read_u32_le(payload, 284).unwrap_or(0);
                let timeout_or_ver = read_u32_le(payload, 800);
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

                if let Ok(mut list) = TRAY_ICONS.lock() {
                    match hdr.dw_message {
                        NIM_ADD | NIM_MODIFY => {
                            let new_icon = if (flags & NIF_ICON) != 0 && raw_hicon != 0 {
                                let src = u32_to_hicon(raw_hicon);
                                CopyIcon(src).map(|h| h.0 as isize).unwrap_or(0)
                            } else {
                                0
                            };

                            if let Some(existing) = list.iter_mut().find(|e| matches_entry(e)) {
                                if (flags & NIF_MESSAGE) != 0 {
                                    existing.callback_msg = cb_msg;
                                }
                                if (flags & NIF_ICON) != 0 && new_icon != 0 {
                                    if existing.hicon != 0 {
                                        let _ = DestroyIcon(HICON(existing.hicon as *mut c_void));
                                    }
                                    existing.hicon = new_icon;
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
                                list.push(TrayIconEntry {
                                    hwnd_raw: owner_hwnd.0 as isize,
                                    u_id: uid,
                                    callback_msg: if (flags & NIF_MESSAGE) != 0 { cb_msg } else { 0 },
                                    hicon,
                                    tooltip,
                                    hidden,
                                    version: 0,
                                    pid,
                                    guid,
                                    exe_path,
                                    source: TrayIconSource::NativeHost,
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
    fn excludes_windows_system_and_helpers() {
        assert!(is_excluded_background_exe(Path::new("C:\\Windows\\explorer.exe")));
        assert!(is_excluded_background_exe(Path::new("C:\\Windows\\System32\\RuntimeBroker.exe")));
        assert!(is_excluded_background_exe(Path::new("C:\\Program Files\\App\\msedgewebview2.exe")));
        assert!(is_excluded_background_exe(Path::new("C:\\Program Files (x86)\\Steam\\bin\\cef\\steamwebhelper.exe")));
        assert!(is_excluded_background_exe(Path::new("C:\\Users\\Me\\AppData\\Local\\Programs\\RustExplorer\\rust-explorer.exe")));
    }

    #[test]
    fn keeps_real_user_tray_apps() {
        assert!(!is_excluded_background_exe(Path::new("C:\\Users\\Me\\AppData\\Roaming\\Telegram Desktop\\Telegram.exe")));
        assert!(!is_excluded_background_exe(Path::new("C:\\Program Files (x86)\\Steam\\steam.exe")));
        assert!(!is_excluded_background_exe(Path::new("C:\\Users\\Me\\AppData\\Local\\Discord\\app-1.0\\Discord.exe")));
        assert!(!is_excluded_background_exe(Path::new("C:\\Program Files\\AmneziaVPN\\AmneziaVPN.exe")));
        assert!(!is_excluded_background_exe(Path::new("C:\\Windows\\System32\\SecurityHealthSystray.exe")));
    }

    #[test]
    fn decodes_utf16_tip_bytes_safely() {
        let mut bytes = Vec::new();
        for u in "Telegram".encode_utf16().chain(std::iter::once(0u16)) {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        bytes.extend_from_slice(&[0x41, 0x00, 0x42, 0x00]); // trailing garbage after NUL
        assert_eq!(decode_utf16_bytes(&bytes), "Telegram");
    }

    #[test]
    fn zero_extends_u32_handles() {
        let h = u32_to_hwnd(0x8001_2345);
        assert_eq!(h.0 as usize, 0x8001_2345usize);
    }
}
