//! Placement in physical pixels. Keep UI minima in logical (96 dpi) units.
use super::*;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

#[derive(Clone, Copy)]
pub(super) struct Layout {
    pub dual: bool,
    pub sidebar: u16,
    pub inspector: bool,
    pub split: f32,
}

impl Layout {
    pub fn from_settings(s: &AppSettings) -> Self {
        Self {
            dual: s.dual_pane,
            sidebar: s.sidebar_width,
            inspector: s.show_inspector,
            split: 0.5,
        }
    }

    fn width(self) -> f32 {
        // Both metadata columns need 600 logical pixels per pane. Leave extra room
        // for its splitter, scroll bar and file names.
        let panes = if self.dual {
            660.0 / self.split.min(1.0 - self.split).clamp(0.24, 0.5)
        } else {
            900.0
        };
        (panes + self.sidebar as f32 + if self.inspector { INSPECTOR_W } else { 0.0 }).max(1210.0)
    }
}

fn fit(work: RECT, dpi: u32, layout: Layout, previous: Option<RECT>) -> RECT {
    let sw = (work.right - work.left).max(1);
    let sh = (work.bottom - work.top).max(1);
    let scale = dpi.max(96) as f32 / 96.;
    let cap_w = (sw * 95 / 100).max(1);
    let cap_h = (sh * 92 / 100).max(1);
    let min_w = ((layout.width() * scale).ceil() as i32).min(cap_w);
    let min_h = ((760. * scale).ceil() as i32).min(cap_h);
    let mut h = (sh * 84 / 100).clamp(min_h, cap_h);
    // Keep an ultrawide monitor usable for other apps.
    let mut w = (sw * 84 / 100).min(h * 215 / 100).clamp(min_w, cap_w);
    if let Some(old) = previous {
        let ow = old.right - old.left;
        let oh = old.bottom - old.top;
        if ow >= min_w && oh >= min_h && ow <= sw && oh <= sh {
            let left = old.left.clamp(work.left, work.right - ow);
            let top = old.top.clamp(work.top, work.bottom - oh);
            return RECT {
                left,
                top,
                right: left + ow,
                bottom: top + oh,
            };
        }
        // Never shrink a usable dimension just because the other one is too small.
        w = w.max(ow.min(cap_w));
        h = h.max(oh.min(cap_h));
    }
    let left = work.left + (sw - w) / 2;
    let top = work.top + (sh - h) / 2;
    RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

fn display(hwnd: Option<HWND>) -> (RECT, u32) {
    unsafe {
        let monitor = match hwnd {
            Some(h) => MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST),
            None => {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST)
            }
        };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if GetMonitorInfoW(monitor, &mut info).as_bool()
            && info.rcWork.right > info.rcWork.left
            && info.rcWork.bottom > info.rcWork.top
        {
            info.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: GetSystemMetrics(SM_CXSCREEN),
                bottom: GetSystemMetrics(SM_CYSCREEN),
            }
        };
        let (mut dx, mut dy) = (96, 96);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_err() {
            dx = hwnd.map(|h| GetDpiForWindow(h)).unwrap_or(96);
        }
        (work, dx)
    }
}

pub(super) fn initial(settings: &AppSettings) -> (RECT, u32) {
    let (work, dpi) = display(None);
    (fit(work, dpi, Layout::from_settings(settings), None), dpi)
}

pub(super) fn on_show(hwnd: HWND, layout: Layout, first: bool) {
    unsafe {
        if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return;
        }
        let mut old = RECT::default();
        if GetWindowRect(hwnd, &mut old).is_err() {
            return;
        }
        let (work, dpi) = display((!first).then_some(hwnd));
        let next = fit(work, dpi, layout, (!first).then_some(old));
        if next != old {
            let _ = SetWindowPos(
                hwnd,
                None,
                next.left,
                next.top,
                next.right - next.left,
                next.bottom - next.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dual() -> Layout {
        Layout {
            dual: true,
            sidebar: 206,
            inspector: true,
            split: 0.5,
        }
    }
    fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
        RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        }
    }
    #[test]
    fn ultrawide_and_reopen() {
        let work = rect(0, 0, 5120, 1392);
        let r = fit(work, 96, dual(), None);
        assert_eq!((r.right - r.left, r.bottom - r.top), (2513, 1169));
        assert_eq!(fit(work, 96, dual(), Some(rect(20, 16, 1160, 710))), r);
        let custom = rect(100, 50, 1950, 900);
        assert_eq!(fit(work, 96, dual(), Some(custom)), custom);
        assert_eq!(
            fit(work, 96, dual(), Some(rect(-5000, 50, 1950, 900))),
            rect(0, 50, 1950, 900)
        );
    }
    #[test]
    fn scaled_and_offset_work_areas() {
        for (w, h) in [
            (800, 552),
            (1366, 720),
            (1920, 1032),
            (2560, 1392),
            (3840, 2112),
            (1080, 1872),
            (5120, 1392),
        ] {
            for dpi in [96, 120, 144, 168, 192] {
                for layout in [
                    dual(),
                    Layout {
                        dual: false,
                        ..dual()
                    },
                    Layout {
                        sidebar: 540,
                        split: 0.4,
                        ..dual()
                    },
                ] {
                    let work = rect(-w, 55, w, h);
                    let r = fit(work, dpi, layout, None);
                    assert!(
                        r.left > work.left
                            && r.right < work.right
                            && r.top > work.top
                            && r.bottom < work.bottom
                    );
                    assert_eq!(fit(work, dpi, layout, Some(r)), r);
                    let need = (layout.width() * dpi as f32 / 96.).ceil() as i32;
                    assert!(r.right - r.left >= need.min(w * 95 / 100));
                }
            }
        }
    }
    #[test]
    fn hidden_native_window_reopens_at_usable_size() {
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("Placement test"),
                WS_POPUP,
                12,
                12,
                300,
                180,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let (work, dpi) = display(Some(hwnd));
            let expected = fit(work, dpi, dual(), Some(rect(12, 12, 300, 180)));
            let mut observed = RECT::default();
            for _ in 0..3 {
                on_show(hwnd, dual(), false);
                GetWindowRect(hwnd, &mut observed).unwrap();
                assert_eq!(observed, expected);
                assert!(!IsWindowVisible(hwnd).as_bool());
            }
            println!("Hidden test HWND after three fits: {observed:?}");
            DestroyWindow(hwnd).unwrap();
        }
    }

    #[test]
    fn current_desktop() {
        let (work, dpi) = display(None);
        let r = fit(work, dpi, dual(), None);
        println!(
            "work {:?} dpi {} opening {:?} {}x{}",
            work,
            dpi,
            r,
            r.right - r.left,
            r.bottom - r.top
        );
        assert!(r.right > r.left && r.bottom > r.top);
    }
}
