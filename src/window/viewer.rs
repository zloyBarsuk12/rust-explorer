use super::*;
use crate::icons::RawPremulBitmap;
use crate::lang::t;
use std::sync::mpsc::{self, Receiver};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;

const READY: u32 = WM_APP + 134;
type Picture = (RawPremulBitmap, u32, u32);

pub(crate) struct View {
    pub path: PathBuf,
    pub image: Option<Picture>,
    pub loading: bool,
    pub zoom: f32,
    pub offset: (f32, f32),
    drag: Option<(f32, f32)>,
    result: Receiver<Option<Picture>>,
}

pub(super) fn supported(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            let e = ext.to_ascii_lowercase();
            crate::icons::is_thumbnail_image_ext(&e)
                || matches!(
                    e.as_str(),
                    "heic" | "heif" | "avif" | "jfif" | "jpe" | "dib"
                )
        })
}

pub(super) fn open(state: &mut AppState, hwnd: HWND, path: PathBuf) {
    state.context_menu = None;
    state.drag_file = false;
    state.drag_group = false;
    state.search_focused = false;
    state.hits.clear();
    state.viewer = None;
    if let Some(renderer) = state.renderer.as_mut() {
        renderer.drop_picture();
    }
    let (tx, result) = mpsc::channel();
    let file = path.clone();
    let raw = hwnd.0 as isize;
    // The pool coalesces wheel/key bursts. A stale sender cannot deliver to a new view.
    crate::memory::PREVIEW.submit(134, move || {
        use windows::Win32::System::Com::*;
        let pic = unsafe {
            if CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() {
                let r = crate::icons::decode_picture(&file, 4096, true);
                CoUninitialize();
                r
            } else {
                None
            }
        };
        if tx.send(pic).is_ok() {
            unsafe {
                let _ = PostMessageW(HWND(raw as *mut _), READY, WPARAM(0), LPARAM(0));
            }
        }
    });
    state.viewer = Some(Box::new(View {
        path,
        image: None,
        loading: true,
        zoom: 1.,
        offset: (0., 0.),
        drag: None,
        result,
    }));
    unsafe {
        let _ = InvalidateRect(hwnd, None, false);
    }
}

fn step(state: &mut AppState, hwnd: HWND, forward: bool) {
    let pane = state.pane();
    let Some(path) = state.viewer.as_ref().map(|v| &v.path) else {
        return;
    };
    let names = &pane.listing;
    let visible = &pane.visible_indices;
    let Some(i) = visible.iter().position(|&n| {
        Some(std::ffi::OsStr::new(names.name_of(&names.entries[n]))) == path.file_name()
    }) else {
        return;
    };
    for k in 1..visible.len() {
        let j = if forward {
            (i + k) % visible.len()
        } else {
            (i + visible.len() - k) % visible.len()
        };
        let e = &names.entries[visible[j]];
        let name = Path::new(names.name_of(e));
        if !e.is_dir && supported(name) {
            let next = names.current_path.join(name);
            open(state, hwnd, next);
            return;
        }
    }
}

pub(crate) fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}
pub(crate) const FOOT: f32 = 52.;
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Action {
    Back,
    Prev,
    Next,
    Plus,
    Minus,
    Fit,
    Actual,
    External,
    Min,
    Max,
    Close,
}
pub(crate) fn buttons(w: f32, h: f32) -> impl Iterator<Item = (Action, D2D_RECT_F, &'static str)> {
    use Action::*;
    let y = h - FOOT + 9.;
    let mid = w / 2.;
    [
        (Back, rect(10., 5., 90., 28.), t("←  Назад", "←  Back")),
        (Min, rect(w - 126., 4., 40., 30.), "—"),
        (Max, rect(w - 85., 4., 40., 30.), "□"),
        (Close, rect(w - 44., 4., 40., 30.), "×"),
        (Prev, rect(mid - 155., y, 42., 34.), "←"),
        (Minus, rect(mid - 107., y, 38., 34.), "−"),
        (Fit, rect(mid - 63., y, 68., 34.), t("Вписать", "Fit")),
        (Actual, rect(mid + 11., y, 52., 34.), "1:1"),
        (Plus, rect(mid + 69., y, 38., 34.), "+"),
        (Next, rect(mid + 113., y, 42., 34.), "→"),
        (
            External,
            rect(w - 127., y, 115., 34.),
            t("В Windows ↗", "External ↗"),
        ),
    ]
    .into_iter()
    .filter(move |(a, _, _)| *a != External || w >= 590.)
}

impl View {
    pub fn fit(&self, w: f32, h: f32, scale: f32) -> f32 {
        let Some((_, iw, ih)) = &self.image else {
            return 1.;
        };
        ((w - 16.) / *iw as f32)
            .min((h - TITLEBAR_H - FOOT - 16.) / *ih as f32)
            .min(1. / scale)
            .max(0.00001)
    }
    pub fn bounds(&self, w: f32, h: f32, scale: f32) -> D2D_RECT_F {
        let Some((_, iw, ih)) = &self.image else {
            return rect(0., 0., 0., 0.);
        };
        let z = self.zoom * self.fit(w, h, scale);
        let (dw, dh) = (*iw as f32 * z, *ih as f32 * z);
        let avail = h - TITLEBAR_H - FOOT;
        let dx = ((dw - w) / 2.).max(0.);
        let dy = ((dh - avail) / 2.).max(0.);
        rect(
            (w - dw) / 2. + self.offset.0.clamp(-dx, dx),
            TITLEBAR_H + (avail - dh) / 2. + self.offset.1.clamp(-dy, dy),
            dw,
            dh,
        )
    }
    fn clamp(&mut self, w: f32, h: f32, scale: f32) {
        let b = self.bounds(w, h, scale);
        self.offset = (
            (b.left + b.right - w) * 0.5,
            (b.top + b.bottom - h + FOOT - TITLEBAR_H) * 0.5,
        );
    }
}

pub(super) fn close(state: &mut AppState) {
    if state.viewer.take().is_some() {
        if let Some(r) = state.renderer.as_mut() {
            r.drop_picture();
        }
        unsafe {
            let _ = InvalidateRect(state.main_hwnd, None, false);
        }
    }
}

pub(super) unsafe fn handle(
    state: &mut AppState,
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> Option<LRESULT> {
    use Action::*;
    let (w, h, s) = (
        state.logical_width().max(320.),
        state.logical_height().max(240.),
        state.scale(),
    );
    let v = state.viewer.as_mut()?;
    let (x, y) = (lp.0 as i16 as f32 / s, (lp.0 >> 16) as i16 as f32 / s);
    let mut pivot = (w / 2., (h + TITLEBAR_H - FOOT) / 2.);
    let action = match msg {
        READY => {
            if let Ok(pic) = v.result.try_recv() {
                v.image = pic;
                v.loading = false;
            }
            None
        }
        WM_NCHITTEST => {
            let mut pt = POINT {
                x: lp.0 as i16 as i32,
                y: (lp.0 >> 16) as i16 as i32,
            };
            let _ = ScreenToClient(hwnd, &mut pt);
            let px = pt.x as f32 / s;
            let py = pt.y as f32 / s;
            if py < TITLEBAR_H
                && py >= 6.
                && px >= 6.
                && px < w - 6.
                && (px < 105. || px > w - 130.)
            {
                return Some(LRESULT(HTCLIENT as isize));
            }
            return None;
        }
        WM_CLOSE | WM_DESTROY | WM_DROPFILES | WM_HOTKEY => {
            close(state);
            return None;
        }
        WM_SHOWWINDOW if wp.0 == 0 => {
            close(state);
            return None;
        }
        WM_SYSKEYDOWN if wp.0 as u16 == VK_LEFT.0 => Some(Back),
        WM_SYSKEYDOWN => return Some(DefWindowProcW(hwnd, msg, wp, lp)),
        WM_KEYDOWN => match wp.0 as u16 {
            k if k == VK_ESCAPE.0 || k == VK_BACK.0 || k == 0x20 => Some(Back),
            k if k == VK_LEFT.0 || k == VK_PRIOR.0 => Some(Prev),
            k if k == VK_RIGHT.0 || k == VK_NEXT.0 => Some(Next),
            k if k == VK_OEM_PLUS.0 || k == 0x6B => Some(Plus),
            k if k == VK_OEM_MINUS.0 || k == 0x6D => Some(Minus),
            0x30 => Some(Fit),
            0x31 => Some(Actual),
            0x4F if lp.0 & (1 << 30) == 0 => Some(External),
            _ => return Some(LRESULT(0)),
        },
        WM_MOUSEWHEEL => {
            let mut pt = POINT {
                x: lp.0 as i16 as i32,
                y: (lp.0 >> 16) as i16 as i32,
            };
            let _ = ScreenToClient(hwnd, &mut pt);
            pivot = (pt.x as f32 / s, pt.y as f32 / s);
            Some(if (wp.0 >> 16) as i16 > 0 { Plus } else { Minus })
        }
        WM_LBUTTONDBLCLK if y >= TITLEBAR_H && y < h - FOOT => {
            Some(if v.zoom == 1. { Actual } else { Fit })
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let hit = buttons(w, h)
                .find(|(_, b, _)| x >= b.left && x < b.right && y >= b.top && y < b.bottom);
            if hit.is_none() && y >= TITLEBAR_H && y < h - FOOT {
                v.drag = Some((x, y));
                let _ = SetCapture(hwnd);
            }
            hit.map(|b| b.0)
        }
        WM_MOUSEMOVE => {
            let Some((a, b)) = v.drag else {
                return Some(LRESULT(0));
            };
            v.offset.0 += x - a;
            v.offset.1 += y - b;
            v.clamp(w, h, s);
            v.drag = Some((x, y));
            None
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            v.drag = None;
            return None;
        }
        WM_LBUTTONUP => {
            if v.drag.take().is_some() {
                let _ = ReleaseCapture();
            }
            return Some(LRESULT(0));
        }
        WM_CHAR | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_CONTEXTMENU | WM_MBUTTONDOWN
        | WM_MBUTTONUP | WM_XBUTTONDOWN | WM_XBUTTONUP => return Some(LRESULT(0)),
        _ => return None,
    };
    match action {
        Some(Prev | Next) => step(state, hwnd, action == Some(Next)),
        Some(Back) => {
            let drag = v.drag.is_some();
            close(state);
            if drag {
                let _ = ReleaseCapture();
            }
        }
        Some(Min) => {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
        Some(Max) => {
            let _ = ShowWindow(
                hwnd,
                if IsZoomed(hwnd).as_bool() {
                    SW_RESTORE
                } else {
                    SW_MAXIMIZE
                },
            );
        }
        Some(Close) => {
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        Some(External) => {
            AppState::open_external(hwnd, v.path.clone());
        }
        Some(a) => {
            let last = v.zoom;
            let actual = 1. / (s * v.fit(w, h, s));
            v.zoom = match a {
                Fit => 1.,
                Actual => actual,
                Plus => (last * 1.25).min(actual * 8.),
                _ => (last / 1.25).max(0.1),
            };
            if matches!(a, Fit | Actual) {
                v.offset = (0., 0.)
            } else {
                let (cx, cy) = (pivot.0 - w / 2., pivot.1 - (h + TITLEBAR_H - FOOT) / 2.);
                v.offset = (
                    cx + (v.offset.0 - cx) * v.zoom / last,
                    cy + (v.offset.1 - cy) * v.zoom / last,
                );
            }
            v.clamp(w, h, s);
        }
        None => {}
    }
    let _ = InvalidateRect(hwnd, None, false);
    Some(LRESULT(0))
}

#[cfg(test)]
pub(crate) fn sample() -> View {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/images/explorer.png");
    let picture = crate::icons::decode_picture(&file, 256, true).unwrap();
    assert!(picture.0.width <= 256 && picture.0.height <= 256);
    View {
        path: file,
        image: Some(picture),
        loading: false,
        zoom: 1.,
        offset: (0., 0.),
        drag: None,
        result: mpsc::channel().1,
    }
}
#[test]
fn format_selection() {
    for p in [
        r"\\server\photos\Вечер.JPEG",
        "a.PNG",
        "b.WeBP",
        "a.tif",
        "c.HEIC",
    ] {
        assert!(supported(Path::new(p)))
    }
    for p in ["a.png.exe", "notes.txt", "a.pdf", "a.lnk"] {
        assert!(!supported(Path::new(p)))
    }
}
#[test]
fn fit_pan_and_invalid_image() {
    let _com = crate::shot::ImagingApartment::enter();
    assert!(crate::icons::decode_picture(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("Cargo.toml")
            .as_path(),
        100,
        true
    )
    .is_none());
    let mut v = sample();
    for dpi in [1., 1.5, 2.] {
        v.zoom = 1.;
        let r = v.bounds(720., 480., dpi);
        assert!(r.left >= 0. && r.right <= 720. && r.top >= TITLEBAR_H && r.bottom <= 480. - FOOT);
        v.zoom = 10.;
        v.offset = (1e7, -1e7);
        let p = v.bounds(720., 480., dpi);
        assert!(p.left <= 0.01 && p.bottom >= 480. - FOOT - 0.01);
    }
}
