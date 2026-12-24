use super::{TmAction, TmItem};
use windows::core::HSTRING;
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, PartialEq)]
pub struct Target {
    pub(super) hwnd: HWND,
    pid: u32,
    thread: u32,
    class: String,
}

impl Target {
    pub unsafe fn capture(hwnd: HWND, expected: u32) -> Option<Self> {
        let mut pid = 0;
        let thread = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if thread == 0 || pid != expected || pid == 0 {
            return None;
        }
        let mut buf = [0; 256];
        let n = GetClassNameW(hwnd, &mut buf);
        if n <= 0 {
            return None;
        }
        let class = String::from_utf16_lossy(&buf[..n as usize]);
        if matches!(
            class.as_str(),
            "WorkerW" | "Progman" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        ) {
            return None;
        }
        Some(Self {
            hwnd,
            pid,
            thread,
            class,
        })
    }

    pub fn folder(&self) -> bool {
        matches!(self.class.as_str(), "CabinetWClass" | "ExploreWClass")
    }
}

pub unsafe fn group(items: &mut Vec<TmItem>, windows: &[(HWND, String)], pid: u32) {
    let mut list: Vec<_> = windows
        .iter()
        .filter_map(|(h, _)| Target::capture(*h, pid))
        .collect();
    // Explorer may host file operations in the same process as folder windows.
    if list.iter().any(Target::folder) {
        list.retain(Target::folder);
    }
    if list.len() > 1 {
        items.push(TmItem {
            label: format!(
                "{} ({})",
                crate::lang::t("Закрыть все окна", "Close all windows"),
                list.len()
            ),
            danger: true,
            action: TmAction::Close(list),
        });
    }
}

pub unsafe fn request(tb: HWND, targets: &[Target]) {
    let mut failure = None;
    for t in targets {
        // A popup can outlive a window, and Windows reuses handles.
        if Target::capture(t.hwnd, t.pid).as_ref() != Some(t) {
            continue;
        }
        let result = if t.folder() {
            PostMessageW(t.hwnd, WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0))
        } else {
            PostMessageW(t.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0))
        };
        if let Err(e) = result {
            if IsWindow(t.hwnd).as_bool() {
                failure = Some(e);
            }
        }
    }
    if !tb.0.is_null() {
        let _ = SetTimer(tb, 3, 200, None);
    }
    if let Some(err) = failure {
        let msg = format!(
            "{}\n{}",
            crate::lang::t(
                "Не удалось отправить команду закрытия окна.",
                "Could not send the window close request."
            ),
            err
        );
        MessageBoxW(
            tb,
            &HSTRING::from(msg),
            &HSTRING::from("Rust Explorer"),
            MB_OK | MB_ICONWARNING,
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_menu::{create_task_menu, AppSettings, TaskMenuState, TM_ROW_H};
    use windows::core::w;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;

    #[test]
    fn close_menu_routes_only_to_selected_windows() {
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let cls = w!("CabinetWClass");
            // Process-local stand-ins. Never enumerate or message desktop windows.
            unsafe extern "system" fn proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
                DefWindowProcW(h, msg, w, l)
            }
            let wc = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: instance.into(),
                lpszClassName: cls,
                ..Default::default()
            };
            assert_ne!(RegisterClassW(&wc), 0);
            let make = |class| {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    class,
                    w!("test"),
                    WS_POPUP | WS_SYSMENU,
                    0,
                    0,
                    100,
                    100,
                    None,
                    None,
                    instance,
                    None,
                )
                .unwrap()
            };
            let pid = std::process::id();
            let mut wins: Vec<_> = (0..7).map(|_| (make(cls), String::new())).collect();
            let other = make(w!("STATIC"));
            wins.push((other, String::new()));
            let menu = create_task_menu(HWND::default(), HWND::default(), &AppSettings::default())
                .unwrap();
            let ptr = GetWindowLongPtrW(menu, GWLP_USERDATA) as *mut TaskMenuState;
            (*ptr).dpi = 96.;
            let click = move |items: Vec<TmItem>, msg| {
                let y = 7 + TM_ROW_H * (items.len() as i32 - 1) + 15;
                (*ptr).items = items;
                SendMessageW(menu, msg, WPARAM(0), LPARAM(((y << 16) | 20) as isize));
            };
            let mut items: Vec<_> = wins[..7]
                .iter()
                .map(|(h, _)| TmItem {
                    label: String::new(),
                    danger: false,
                    action: TmAction::Restore(*h),
                })
                .collect();
            group(&mut items, &wins, pid);
            assert_eq!(items.len(), 8);
            assert!(items[7].label.ends_with("(7)"));
            (*ptr).items = items.clone();
            for dpi in [96., 120., 144., 192.] {
                (*ptr).dpi = dpi;
                (*ptr).width = (272. * dpi / 96.) as u32;
                let pos = |x: i32, y: i32| {
                    LPARAM((((y * dpi as i32 / 96) << 16) | (x * dpi as i32 / 96)) as isize)
                };
                assert_eq!((*ptr).hit(pos(251, 22)), Some((0, false)));
                assert_eq!((*ptr).hit(pos(251, 232)), Some((7, false)));
                let selected = make(cls);
                (&mut (*ptr).items)[3].action =
                    TmAction::WindowRow(Target::capture(selected, pid).unwrap());
                for (x, hot) in [
                    (20, false),
                    (235, false),
                    (251, true),
                    (269, false),
                    (251, true),
                ] {
                    SendMessageW(menu, WM_MOUSEMOVE, WPARAM(0), pos(x, 112));
                    assert_eq!((*ptr).hover, Some((3, hot)));
                }
                SendMessageW(menu, super::super::WM_MOUSELEAVE, WPARAM(0), LPARAM(0));
                assert_eq!((*ptr).hover, None);
                SendMessageW(menu, WM_MOUSEMOVE, WPARAM(0), pos(251, 112));
                SendMessageW(menu, WM_LBUTTONDOWN, WPARAM(0), pos(251, 112));
                let mut m = MSG::default();
                assert!(!IsWindowVisible(selected).as_bool());
                assert!(
                    PeekMessageW(&mut m, selected, WM_SYSCOMMAND, WM_SYSCOMMAND, PM_REMOVE)
                        .as_bool()
                );
                assert_eq!(m.wParam.0, SC_CLOSE as usize);
                DispatchMessageW(&m);
                assert!(!IsWindow(selected).as_bool());
                for &(h, _) in &wins {
                    assert!(IsWindow(h).as_bool());
                    assert!(
                        !PeekMessageW(&mut m, h, WM_SYSCOMMAND, WM_SYSCOMMAND, PM_REMOVE).as_bool()
                    );
                    assert!(!PeekMessageW(&mut m, h, WM_CLOSE, WM_CLOSE, PM_REMOVE).as_bool());
                }
            }
            (*ptr).dpi = 96.;
            (*ptr).width = 272;
            click(items, WM_LBUTTONDOWN);
            let mut m = MSG::default();
            for &(h, _) in &wins[..7] {
                assert!(PeekMessageW(&mut m, h, WM_SYSCOMMAND, WM_SYSCOMMAND, PM_REMOVE).as_bool());
                assert_eq!(m.wParam.0, SC_CLOSE as usize);
                DispatchMessageW(&m);
                assert!(!IsWindow(h).as_bool());
            }
            assert!(!PeekMessageW(&mut m, other, WM_CLOSE, WM_CLOSE, PM_REMOVE).as_bool());
            assert!(Target::capture(other, pid + 1).is_none());
            let mut t = Target::capture(other, pid).unwrap();
            t.thread += 1;
            request(HWND::default(), &[t]);
            assert!(!PeekMessageW(&mut m, other, WM_CLOSE, WM_CLOSE, PM_REMOVE).as_bool());
            click(
                vec![TmItem {
                    label: String::new(),
                    danger: false,
                    action: TmAction::Close(vec![Target::capture(other, pid).unwrap()]),
                }],
                WM_RBUTTONDOWN,
            );
            assert!(PeekMessageW(&mut m, other, WM_CLOSE, WM_CLOSE, PM_REMOVE).as_bool());
            DispatchMessageW(&m);
            assert!(!IsWindow(other).as_bool());
            DestroyWindow(menu).unwrap();
            UnregisterClassW(cls, instance).unwrap();
        }
    }
}
