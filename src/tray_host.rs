use std::ffi::c_void;
use std::sync::Mutex;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::sys_controls::{extract_hires_exe_hicon, get_process_exe_path};

const NIF_MESSAGE: u32 = 0x0000_0001;
const NIF_ICON: u32 = 0x0000_0002;
const NIF_TIP: u32 = 0x0000_0004;
const NIF_STATE: u32 = 0x0000_0008;
const NIS_HIDDEN: u32 = 0x0000_0001;

const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIM_SETVERSION: u32 = 4;

const NIN_SELECT: u32 = 0x0400;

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
}

impl TrayIconEntry {
    pub fn hwnd(&self) -> HWND {
        HWND(self.hwnd_raw as *mut c_void)
    }
}

static TRAY_ICONS: Mutex<Vec<TrayIconEntry>> = Mutex::new(Vec::new());
static TRAY_HOST_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static NOTIFY_TB_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

#[repr(C)]
struct ShellTrayDataHeader {
    dw_signature: u32, // 0x34753423
    dw_message: u32,   // NIM_*
}

#[repr(C)]
struct NotifyIconDataWire {
    cb_size: u32,
    hwnd: u32,
    u_id: u32,
    u_flags: u32,
    u_callback_message: u32,
    h_icon: u32,
    sz_tip: [u16; 128],
    dw_state: u32,
    dw_state_mask: u32,
    sz_info: [u16; 256],
    u_timeout_or_version: u32,
    sz_info_title: [u16; 64],
    dw_info_flags: u32,
    guid_item: [u8; 16],
    h_balloon_icon: u32,
}

fn u32_to_hwnd(v: u32) -> HWND {
    HWND((v as i32 as isize) as *mut c_void)
}

fn u32_to_hicon(v: u32) -> HICON {
    HICON((v as i32 as isize) as *mut c_void)
}

fn decode_utf16z(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end]).trim().to_string()
}

/// Initializes a native Windows `Shell_TrayWnd` + `TrayNotifyWnd` host when `explorer.exe`
/// is not running, and broadcasts `TaskbarCreated` so all background apps (Telegram, Steam,
/// Discord, VPN, NVIDIA, Shot, etc.) immediately register their tray icons with Rust Shell!
pub fn init_tray_host(tb_hwnd: HWND) {
    NOTIFY_TB_HWND.store(tb_hwnd.0 as isize, std::sync::atomic::Ordering::Relaxed);
    if TRAY_HOST_HWND.load(std::sync::atomic::Ordering::Relaxed) != 0 {
        return;
    }

    unsafe {
        // Only register Shell_TrayWnd if Windows explorer.exe's taskbar is not already present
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

        let wc_notify = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(tray_notify_proc),
            hInstance: instance.into(),
            lpszClassName: w!("TrayNotifyWnd"),
            ..Default::default()
        };
        RegisterClassExW(&wc_notify);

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
            TRAY_HOST_HWND.store(host.0 as isize, std::sync::atomic::Ordering::Relaxed);
            let _ = CreateWindowExW(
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
            );
            // Tell every running application to re-register its tray icon with our Shell!
            let msg = RegisterWindowMessageW(w!("TaskbarCreated"));
            if msg != 0 {
                let _ = SendNotifyMessageW(HWND_BROADCAST, msg, WPARAM(0), LPARAM(0));
            }
        }
    }
}

pub fn destroy_tray_host() {
    let raw = TRAY_HOST_HWND.swap(0, std::sync::atomic::Ordering::Relaxed);
    if raw != 0 {
        unsafe {
            let _ = DestroyWindow(HWND(raw as *mut c_void));
        }
    }
    if let Ok(mut list) = TRAY_ICONS.lock() {
        for it in list.drain(..) {
            if it.hicon != 0 {
                unsafe {
                    let _ = DestroyIcon(HICON(it.hicon as *mut c_void));
                }
            }
        }
    }
}

pub fn is_hosting_tray() -> bool {
    TRAY_HOST_HWND.load(std::sync::atomic::Ordering::Relaxed) != 0
}

/// Returns all currently active (non-hidden, live window) system tray icons.
pub fn get_tray_icons() -> Vec<TrayIconEntry> {
    let Ok(mut list) = TRAY_ICONS.lock() else {
        return Vec::new();
    };
    // Prune icons whose owner window has closed
    list.retain(|it| {
        let alive = unsafe { IsWindow(it.hwnd()).as_bool() };
        if !alive && it.hicon != 0 {
            unsafe {
                let _ = DestroyIcon(HICON(it.hicon as *mut c_void));
            }
        }
        alive
    });
    list.iter().filter(|it| !it.hidden).cloned().collect()
}

/// Sends a real left/double/right click to a tray icon's owner window so apps open or show their native menu!
pub fn send_tray_icon_click(entry: &TrayIconEntry, right_click: bool, double_click: bool, sx: i32, sy: i32) {
    let target = entry.hwnd();
    if entry.callback_msg == 0 || target.0.is_null() {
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

/// Re-broadcasts `TaskbarCreated` so any tray apps that started earlier re-register cleanly.
pub fn rebroadcast_taskbar_created() {
    if !is_hosting_tray() {
        return;
    }
    unsafe {
        let msg = RegisterWindowMessageW(w!("TaskbarCreated"));
        if msg != 0 {
            let _ = SendNotifyMessageW(HWND_BROADCAST, msg, WPARAM(0), LPARAM(0));
        }
    }
}

unsafe extern "system" fn shell_tray_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_COPYDATA && lparam.0 != 0 {
        let cds = &*(lparam.0 as *const COPYDATASTRUCT);
        if cds.dwData == 1
            && !cds.lpData.is_null()
            && (cds.cbData as usize) >= std::mem::size_of::<ShellTrayDataHeader>() + 280
        {
            let hdr = &*(cds.lpData as *const ShellTrayDataHeader);
            if hdr.dw_signature == 0x3475_3423 {
                let nid_ptr = (cds.lpData as *const u8)
                    .add(std::mem::size_of::<ShellTrayDataHeader>())
                    as *const NotifyIconDataWire;
                let nid = &*nid_ptr;
                let owner_hwnd = u32_to_hwnd(nid.hwnd);
                let uid = nid.u_id;
                let flags = nid.u_flags;
                let mut pid: u32 = 0;
                GetWindowThreadProcessId(owner_hwnd, Some(&mut pid));

                if let Ok(mut list) = TRAY_ICONS.lock() {
                    match hdr.dw_message {
                        NIM_ADD | NIM_MODIFY => {
                            let new_icon = if (flags & NIF_ICON) != 0 && nid.h_icon != 0 {
                                let src = u32_to_hicon(nid.h_icon);
                                CopyIcon(src).map(|h| h.0 as isize).unwrap_or(0)
                            } else {
                                0
                            };

                            if let Some(existing) =
                                list.iter_mut().find(|e| e.hwnd_raw == owner_hwnd.0 as isize && e.u_id == uid)
                            {
                                if (flags & NIF_MESSAGE) != 0 {
                                    existing.callback_msg = nid.u_callback_message;
                                }
                                if (flags & NIF_ICON) != 0 && new_icon != 0 {
                                    if existing.hicon != 0 {
                                        let _ = DestroyIcon(HICON(existing.hicon as *mut c_void));
                                    }
                                    existing.hicon = new_icon;
                                }
                                if (flags & NIF_TIP) != 0 {
                                    existing.tooltip = decode_utf16z(&nid.sz_tip);
                                }
                                if (flags & NIF_STATE) != 0 && (nid.dw_state_mask & NIS_HIDDEN) != 0 {
                                    existing.hidden = (nid.dw_state & NIS_HIDDEN) != 0;
                                }
                            } else {
                                let mut hicon = new_icon;
                                if hicon == 0 && pid != 0 {
                                    if let Some(exe) = get_process_exe_path(pid) {
                                        hicon = extract_hires_exe_hicon(&exe, 48);
                                    }
                                }
                                let tooltip = if (flags & NIF_TIP) != 0 {
                                    decode_utf16z(&nid.sz_tip)
                                } else if pid != 0 {
                                    get_process_exe_path(pid)
                                        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_string()))
                                        .unwrap_or_else(|| "Tray App".to_string())
                                } else {
                                    "Tray App".to_string()
                                };
                                let hidden = (flags & NIF_STATE) != 0
                                    && (nid.dw_state_mask & NIS_HIDDEN) != 0
                                    && (nid.dw_state & NIS_HIDDEN) != 0;
                                list.push(TrayIconEntry {
                                    hwnd_raw: owner_hwnd.0 as isize,
                                    u_id: uid,
                                    callback_msg: if (flags & NIF_MESSAGE) != 0 {
                                        nid.u_callback_message
                                    } else {
                                        0
                                    },
                                    hicon,
                                    tooltip,
                                    hidden,
                                    version: 0,
                                    pid,
                                });
                            }
                        }
                        NIM_DELETE => {
                            if let Some(pos) =
                                list.iter().position(|e| e.hwnd_raw == owner_hwnd.0 as isize && e.u_id == uid)
                            {
                                let removed = list.remove(pos);
                                if removed.hicon != 0 {
                                    let _ = DestroyIcon(HICON(removed.hicon as *mut c_void));
                                }
                            }
                        }
                        NIM_SETVERSION => {
                            if let Some(existing) =
                                list.iter_mut().find(|e| e.hwnd_raw == owner_hwnd.0 as isize && e.u_id == uid)
                            {
                                if (cds.cbData as usize)
                                    >= std::mem::size_of::<ShellTrayDataHeader>() + 804
                                {
                                    existing.version = nid.u_timeout_or_version;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                let tb = NOTIFY_TB_HWND.load(std::sync::atomic::Ordering::Relaxed);
                if tb != 0 {
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                        HWND(tb as *mut c_void),
                        None,
                        false,
                    );
                }
                return LRESULT(1);
            }
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
