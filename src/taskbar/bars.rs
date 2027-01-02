use super::*;
use std::collections::VecDeque;
use std::sync::Mutex;
use windows::Win32::Graphics::Gdi::*;
static NOTICES: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
pub(crate) fn notify(s: &str) {
    let mut items = NOTICES.lock().unwrap();
    if items.front().is_none_or(|v| v != s) {
        items.push_front(s.chars().take(128).collect());
        items.truncate(24);
    }
}
pub(crate) unsafe fn show_notices(hwnd: HWND) {
    let text = NOTICES
        .lock()
        .unwrap()
        .iter()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    MessageBoxW(
        hwnd,
        &HSTRING::from(if text.is_empty() {
            "Нет уведомлений".to_owned()
        } else {
            text
        }),
        w!("Rust Explorer · уведомления"),
        MB_OK,
    );
}
#[derive(Default)]
pub(super) struct Extra {
    pub hidden: bool,
    last: u64,
    fg: HWND,
    excluded: bool,
    panels: Vec<HWND>,
}
struct Panel {
    host: HWND,
    main: HWND,
    slots: Vec<(HWND, String)>,
    width: i32,
}
unsafe extern "system" fn panel_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut Panel;
    if ptr.is_null() {
        return DefWindowProcW(h, m, w, l);
    }
    let p = &*ptr;
    match m {
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(h, &mut paint);
            let brush = CreateSolidBrush(COLORREF(0x282320));
            FillRect(dc, &paint.rcPaint, brush);
            let _ = DeleteObject(brush);
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0xf4f3ef));
            SelectObject(dc, GetStockObject(DEFAULT_GUI_FONT));
            for (i, (hwnd, title)) in p.slots.iter().enumerate() {
                let mut rect = RECT {
                    left: i as i32 * p.width + 6,
                    top: 2,
                    right: (i as i32 + 1) * p.width - 6,
                    bottom: 34,
                };
                if *hwnd == GetForegroundWindow() {
                    SetDCBrushColor(dc, COLORREF(0xee9749));
                    FillRect(
                        dc,
                        &RECT {
                            top: 32,
                            bottom: 35,
                            ..rect
                        },
                        HBRUSH(GetStockObject(DC_BRUSH).0),
                    );
                }
                DrawTextW(
                    dc,
                    &mut title.encode_utf16().collect::<Vec<_>>(),
                    &mut rect,
                    DT_END_ELLIPSIS | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX,
                );
            }
            let _ = EndPaint(h, &paint);
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONUP => {
            if let Some((target, _)) = p.slots.get((l.0 as u16 as usize) / p.width.max(1) as usize)
            {
                let target = *target;
                if target == p.main {
                    toggle_main_window(target, target == GetForegroundWindow());
                    return LRESULT(0);
                }
                if IsIconic(target).as_bool() {
                    let _ = ShowWindowAsync(target, SW_RESTORE);
                }
                let _ = SetForegroundWindow(target);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let _ = PostMessageW(p.host, OPTIONS, WPARAM(0), LPARAM(0));
            LRESULT(0)
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(h, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            DefWindowProcW(h, m, w, l)
        }
        _ => DefWindowProcW(h, m, w, l),
    }
}
pub(super) const OPTIONS: u32 = WM_APP + 431;
pub(super) const POLL: usize = 141;
pub(super) unsafe fn clear(state: &mut TaskbarState) {
    for h in state.extra.panels.drain(..) {
        let _ = DestroyWindow(h);
    }
}
pub(super) unsafe fn setup(state: &mut TaskbarState) {
    let hwnd = state.hwnd;
    clear(state);
    let _ = KillTimer(hwnd, POLL);
    state.extra.last = GetTickCount64();
    state.extra.fg = HWND::default();
    state.extra.excluded = false;
    if state.extra.hidden && state.settings.taskbar_enabled && !state.hidden_for_fullscreen {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    state.extra.hidden = false;
    if !state.settings.taskbar_enabled {
        return;
    }
    if state.settings.hide_delay > 0 {
        let _ = SetTimer(hwnd, POLL, 150, None);
    }
    if !state.settings.extra_panels {
        return;
    }
    let class = w!("RustExplorerSecondaryPanel");
    let Ok(instance) = GetModuleHandleW(None) else {
        return;
    };
    RegisterClassW(&WNDCLASSW {
        lpfnWndProc: Some(panel_proc),
        hInstance: instance.into(),
        lpszClassName: class,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        ..Default::default()
    });
    for mon in crate::launcher::windows_view::monitors() {
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut info).as_bool() || info.dwFlags & 1 != 0 {
            continue;
        }
        let r = info.rcWork;
        if let Ok(h) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            class,
            None,
            WS_POPUP,
            r.left,
            r.bottom - 36,
            r.right - r.left,
            36,
            None,
            None,
            instance,
            None,
        ) {
            let panel = Box::new(Panel {
                host: hwnd,
                main: state.main_hwnd,
                slots: vec![],
                width: 140,
            });
            SetWindowLongPtrW(h, GWLP_USERDATA, Box::into_raw(panel) as isize);
            state.extra.panels.push(h);
        }
    }
    refresh(state);
}
pub(super) unsafe fn refresh(state: &TaskbarState) {
    for &h in &state.extra.panels {
        let mon = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        let p = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut Panel;
        if p.is_null() {
            continue;
        }
        let mut rect = RECT::default();
        let _ = GetClientRect(h, &mut rect);
        let fg = GetForegroundWindow();
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mut win = RECT::default();
        let full = GetMonitorInfoW(mon, &mut info).as_bool()
            && GetWindowRect(fg, &mut win).is_ok()
            && win.left <= info.rcMonitor.left
            && win.top <= info.rcMonitor.top
            && win.right >= info.rcMonitor.right
            && win.bottom >= info.rcMonitor.bottom;
        let p = &mut *p;
        p.slots.clear();
        if !full {
            for g in &state.groups {
                for (target, title) in &g.windows {
                    if MonitorFromWindow(*target, MONITOR_DEFAULTTONEAREST) == mon {
                        p.slots.push((*target, title.clone()));
                    }
                }
            }
        }
        p.width = (rect.right / p.slots.len().max(1) as i32).clamp(54, 180);
        let show = !p.slots.is_empty() && state.settings.taskbar_enabled;
        if IsWindowVisible(h).as_bool() != show {
            let _ = ShowWindow(h, if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
        if show {
            let _ = InvalidateRect(h, None, false);
        }
    }
}
pub(super) unsafe fn tick(s: &mut TaskbarState) {
    if s.hidden_for_fullscreen || !s.settings.taskbar_enabled || s.settings.hide_delay == 0 {
        return;
    }
    let hwnd = s.hwnd;
    let now = GetTickCount64();
    let fg = GetForegroundWindow();
    if fg != s.extra.fg {
        s.extra.fg = fg;
        s.extra.excluded = s.groups.iter().any(|g| {
            g.windows.iter().any(|(h, _)| *h == fg)
                && s.settings
                    .hide_except
                    .split(';')
                    .any(|x| !x.is_empty() && x.eq_ignore_ascii_case(&g.exe_name_low))
        });
    }
    let mut pt = POINT::default();
    let mut r = RECT::default();
    if GetCursorPos(&mut pt).is_err() || GetWindowRect(hwnd, &mut r).is_err() {
        return;
    }
    let hit = pt.x >= r.left
        && pt.x < r.right
        && pt.y
            >= if s.extra.hidden {
                GetSystemMetrics(SM_CYSCREEN) - 3
            } else {
                r.top - 4
            }
        && pt.y < GetSystemMetrics(SM_CYSCREEN);
    if hit
        || s.dragging
        || s.extra.excluded
        || [
            s.start_hwnd,
            s.cc_hwnd,
            s.tm_hwnd,
            s.cal_hwnd,
            s.tp_hwnd,
            s.fp_hwnd,
        ]
        .iter()
        .any(|h| IsWindowVisible(*h).as_bool())
    {
        s.extra.last = now;
        if s.extra.hidden {
            s.extra.hidden = false;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    } else if !s.extra.hidden && now.saturating_sub(s.extra.last) >= s.settings.hide_delay {
        s.extra.hidden = true;
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}
