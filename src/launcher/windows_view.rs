use super::*;
use windows::Win32::Graphics::Dwm::*;
#[derive(Default)]
pub(super) struct Preview {
    pub source: isize,
    thumb: isize,
}
impl Drop for Preview {
    fn drop(&mut self) {
        if self.thumb != 0 {
            unsafe {
                let _ = DwmUnregisterThumbnail(self.thumb);
            }
        }
    }
}
impl Preview {
    pub unsafe fn update(
        &mut self,
        host: HWND,
        list: HWND,
        help: HWND,
        width: i32,
        height: i32,
        source: isize,
    ) {
        if self.source == source {
            return;
        }
        *self = Self { source, thumb: 0 };
        let normal =
            w!("@ окна   ·   / файлы    ·   ! Everything   ·   ? веб   ·   = 3*5   ·   = 5 km m");
        let _ = SetWindowTextW(
            help,
            if source == 0 {
                normal
            } else {
                w!("Ctrl+1…6 зоны   ·   Ctrl+7 следующий монитор   ·   Ctrl+W закрыть")
            },
        );
        if source != 0 && width >= 580 {
            if let Ok(thumb) = DwmRegisterThumbnail(host, HWND(source as *mut _)) {
                self.thumb = thumb;
                if let Ok(size) = DwmQueryThumbnailSourceSize(thumb) {
                    let area = width * 2 / 5;
                    let ratio = (area as f32 / size.cx.max(1) as f32)
                        .min((height - 145) as f32 / size.cy.max(1) as f32);
                    let w = (size.cx as f32 * ratio) as i32;
                    let h = (size.cy as f32 * ratio) as i32;
                    let x = width - area - 26 + (area - w) / 2;
                    let y = 76 + (height - 126 - h) / 2;
                    let opts = DWM_THUMBNAIL_PROPERTIES {
                        dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
                        rcDestination: RECT {
                            left: x,
                            top: y,
                            right: x + w,
                            bottom: y + h,
                        },
                        opacity: 255,
                        fVisible: TRUE,
                        ..Default::default()
                    };
                    if DwmUpdateThumbnailProperties(thumb, &opts).is_ok() {
                        let _ = MoveWindow(list, 12, 76, width - area - 48, height - 126, true);
                        return;
                    }
                }
            }
        }
        let _ = MoveWindow(list, 12, 76, width - 38, height - 126, true);
    }
}
unsafe extern "system" fn monitor(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    (*(data.0 as *mut Vec<HMONITOR>)).push(h);
    TRUE
}
pub(crate) unsafe fn monitors() -> Vec<HMONITOR> {
    let mut out = vec![];
    let _ = EnumDisplayMonitors(
        None,
        None,
        Some(monitor),
        LPARAM(std::ptr::addr_of_mut!(out) as isize),
    );
    out
}
fn zone(r: RECT, key: usize) -> RECT {
    let mid_x = r.left + (r.right - r.left) / 2;
    let mid_y = r.top + (r.bottom - r.top) / 2;
    RECT {
        left: if matches!(key, 2 | 4 | 6) {
            mid_x
        } else {
            r.left
        },
        right: if matches!(key, 1 | 3 | 5) {
            mid_x
        } else {
            r.right
        },
        top: if matches!(key, 5 | 6) { mid_y } else { r.top },
        bottom: if matches!(key, 3 | 4) {
            mid_y
        } else {
            r.bottom
        },
    }
}
pub unsafe fn act(host: HWND, src: isize, key: usize) {
    let hwnd = HWND(src as *mut _);
    if !IsWindow(hwnd).as_bool() {
        return;
    }
    if key == 0x57 {
        if MessageBoxW(
            host,
            w!("Закрыть выбранное окно?"),
            w!("Rust Launcher"),
            MB_YESNO | MB_DEFBUTTON2,
        ) == IDYES
        {
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        return;
    }
    let mut mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    if key == 55 {
        let all = monitors();
        if all.len() < 2 {
            return;
        }
        let pos = all.iter().position(|&m| m == mon).unwrap_or(0);
        mon = all[(pos + 1) % all.len()];
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(mon, &mut info).as_bool() {
        return;
    }
    let r = zone(info.rcWork, key - 48);
    if IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
        let _ = ShowWindowAsync(hwnd, SW_RESTORE);
    }
    let _ = SetWindowPos(
        hwnd,
        None,
        r.left,
        r.top,
        r.right - r.left,
        r.bottom - r.top,
        SWP_NOACTIVATE | SWP_NOZORDER | SWP_ASYNCWINDOWPOS,
    );
}
#[test]
fn negative_monitor_coordinates() {
    let r = RECT {
        left: -1920,
        top: 0,
        right: 0,
        bottom: 1040,
    };
    assert_eq!(zone(r, 4).left, -960);
    assert_eq!(zone(r, 5).top, 520);
    assert_eq!(zone(r, 1).right, zone(r, 2).left);
}
#[test]
#[ignore]
fn dedicated_dwm_probe() {
    unsafe {
        let make = || {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                None,
                WS_POPUP,
                0,
                0,
                640,
                420,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        let h = make();
        let source = make();
        let mut p = Preview::default();
        let item = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            None,
            WS_CHILD,
            0,
            0,
            120,
            40,
            h,
            None,
            None,
            None,
        )
        .unwrap();
        p.update(h, item, item, 640, 420, source.0 as isize);
        let registered = p.thumb != 0;
        p.update(h, item, item, 640, 420, 0);
        assert_eq!(p.thumb, 0);
        DestroyWindow(source).unwrap();
        DestroyWindow(h).unwrap();
        assert!(registered);
    }
}
