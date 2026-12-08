use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::shot::capture::{
    capture_scrolling_region, capture_virtual_screen, next_shot_path, CapturedImage,
};
use crate::shot::editor::open_shot_editor;
use crate::shot::ocr::recognize_text_windows_ocr;
use crate::shot::pin::open_pinned_screenshot;
use crate::shot::recorder::start_screen_recording;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OverlayMode {
    Screenshot,
    Record,
}

#[derive(Clone, Copy)]
enum OvAction {
    Edit,
    Copy,
    Save,
    Pin,
    Scroll,
    Ocr,
    Record,
    Cancel,
}

struct OvHit {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    action: OvAction,
}

struct OverlayState {
    hwnd: HWND,
    main_hwnd: HWND,
    mode: OverlayMode,
    vx: i32,
    vy: i32,
    img: CapturedImage,
    factory: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    bitmap: Option<ID2D1Bitmap>,
    fmt: IDWriteTextFormat,
    b_dim: Option<ID2D1SolidColorBrush>,
    b_accent: Option<ID2D1SolidColorBrush>,
    b_bar: Option<ID2D1SolidColorBrush>,
    b_pill: Option<ID2D1SolidColorBrush>,
    b_soft: Option<ID2D1SolidColorBrush>,
    b_text: Option<ID2D1SolidColorBrush>,
    dragging: bool,
    has_sel: bool,
    sel_start: (f32, f32),
    sel_end: (f32, f32),
    hits: Vec<OvHit>,
    hover_hit: Option<usize>,
    utf16_buf: Vec<u16>,
}

static OVERLAY_OPEN: AtomicBool = AtomicBool::new(false);

pub fn open_capture_overlay(main_hwnd: HWND, mode: OverlayMode) {
    if OVERLAY_OPEN.swap(true, Ordering::SeqCst) {
        return;
    }
    let Some((vx, vy, img)) = capture_virtual_screen() else {
        OVERLAY_OPEN.store(false, Ordering::SeqCst);
        return;
    };

    let Ok(instance) = (unsafe { GetModuleHandleW(None) }) else {
        OVERLAY_OPEN.store(false, Ordering::SeqCst);
        return;
    };
    let cls = w!("RustShotOverlayClass");
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(overlay_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: cls,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }

    let Ok(factory) = (unsafe { D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }) else {
        OVERLAY_OPEN.store(false, Ordering::SeqCst);
        return;
    };
    let Ok(dwrite) = (unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) }) else {
        OVERLAY_OPEN.store(false, Ordering::SeqCst);
        return;
    };
    let Ok(fmt) = (unsafe {
        let f = dwrite.CreateTextFormat(
            w!("Segoe UI Variable Text"),
            None,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            13.0,
            w!("ru-ru"),
        );
        if let Ok(ref tf) = f {
            let _ = tf.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let _ = tf.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = tf.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
        }
        f
    }) else {
        OVERLAY_OPEN.store(false, Ordering::SeqCst);
        return;
    };

    let w = img.width as i32;
    let h = img.height as i32;
    let st = Box::new(OverlayState {
        hwnd: HWND::default(),
        main_hwnd,
        mode,
        vx,
        vy,
        img,
        factory,
        target: None,
        bitmap: None,
        fmt,
        b_dim: None,
        b_accent: None,
        b_bar: None,
        b_pill: None,
        b_soft: None,
        b_text: None,
        dragging: false,
        has_sel: false,
        sel_start: (0.0, 0.0),
        sel_end: (0.0, 0.0),
        hits: Vec::with_capacity(12),
        hover_hit: None,
        utf16_buf: Vec::with_capacity(64),
    });
    let ptr = Box::into_raw(st);

    if let Ok(hwnd) = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cls,
            w!("Rust Shot Overlay"),
            WS_POPUP | WS_VISIBLE,
            vx,
            vy,
            w,
            h,
            None,
            None,
            instance,
            Some(ptr as *const c_void),
        )
    } {
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
    } else {
        unsafe {
            let _ = Box::from_raw(ptr);
        }
        OVERLAY_OPEN.store(false, Ordering::SeqCst);
    }
}

impl OverlayState {
    fn sel_rect(&self) -> (f32, f32, f32, f32) {
        (
            self.sel_start.0.min(self.sel_end.0),
            self.sel_start.1.min(self.sel_end.1),
            self.sel_start.0.max(self.sel_end.0),
            self.sel_start.1.max(self.sel_end.1),
        )
    }

    fn cropped_selection(&self) -> CapturedImage {
        let (l, t, r, b) = self.sel_rect();
        self.img.crop(l.max(0.0) as u32, t.max(0.0) as u32, (r - l).max(4.0) as u32, (b - t).max(4.0) as u32)
    }

    fn screen_sel_rect(&self) -> RECT {
        let (l, t, r, b) = self.sel_rect();
        RECT {
            left: self.vx + l as i32,
            top: self.vy + t as i32,
            right: self.vx + r as i32,
            bottom: self.vy + b as i32,
        }
    }

    fn ensure_target(&mut self) -> Result<()> {
        if self.target.is_none() {
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U { width: self.img.width, height: self.img.height },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            let rt = unsafe { self.factory.CreateHwndRenderTarget(&rt_props, &hwnd_props)? };
            let base: ID2D1RenderTarget = rt.cast()?;
            let bmp_props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            let bmp = unsafe {
                base.CreateBitmap(
                    D2D_SIZE_U { width: self.img.width, height: self.img.height },
                    Some(self.img.bgra.as_ptr() as *const c_void),
                    self.img.width * 4,
                    &bmp_props,
                )?
            };
            let mk = |r, g, b, a| -> Result<ID2D1SolidColorBrush> {
                unsafe { base.CreateSolidColorBrush(&D2D1_COLOR_F { r, g, b, a }, None) }
            };
            self.b_dim = Some(mk(0.0, 0.0, 0.0, 0.46)?);
            self.b_accent = Some(mk(0.35, 0.72, 1.0, 1.0)?);
            self.b_bar = Some(mk(0.09, 0.10, 0.14, 0.94)?);
            self.b_pill = Some(mk(0.18, 0.20, 0.27, 0.95)?);
            self.b_soft = Some(mk(0.26, 0.46, 0.78, 0.85)?);
            self.b_text = Some(mk(0.96, 0.97, 1.0, 1.0)?);
            self.bitmap = Some(bmp);
            self.target = Some(rt);
        }
        Ok(())
    }

    fn draw_str(&mut self, rt: &ID2D1HwndRenderTarget, text: &str, rect: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
        self.utf16_buf.clear();
        self.utf16_buf.extend(text.encode_utf16());
        unsafe {
            rt.DrawText(&self.utf16_buf, &self.fmt, &rect, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    fn render(&mut self) -> Result<()> {
        self.hits.clear();
        self.ensure_target()?;
        let rt = self.target.as_ref().unwrap().clone();
        let bmp = self.bitmap.as_ref().unwrap().clone();
        let b_dim = self.b_dim.as_ref().unwrap().clone();
        let b_accent = self.b_accent.as_ref().unwrap().clone();
        let b_bar = self.b_bar.as_ref().unwrap().clone();
        let b_pill = self.b_pill.as_ref().unwrap().clone();
        let b_soft = self.b_soft.as_ref().unwrap().clone();
        let b_text = self.b_text.as_ref().unwrap().clone();

        let w = self.img.width as f32;
        let h = self.img.height as f32;

        unsafe {
            rt.BeginDraw();
            rt.DrawBitmap(
                &bmp,
                Some(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                None,
            );
        }

        if self.dragging || self.has_sel {
            let (l, t, r, b) = self.sel_rect();
            unsafe {
                // Dim outside selection
                rt.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: t }, &b_dim);
                rt.FillRectangle(&D2D_RECT_F { left: 0.0, top: b, right: w, bottom: h }, &b_dim);
                rt.FillRectangle(&D2D_RECT_F { left: 0.0, top: t, right: l, bottom: b }, &b_dim);
                rt.FillRectangle(&D2D_RECT_F { left: r, top: t, right: w, bottom: b }, &b_dim);
                rt.DrawRectangle(&D2D_RECT_F { left: l, top: t, right: r, bottom: b }, &b_accent, 2.0, None);
            }

            // Live dimensions badge
            let sz_txt = format!("{} × {}", (r - l).round() as i32, (b - t).round() as i32);
            let badge_y = if t > 34.0 { t - 30.0 } else { t + 6.0 };
            let badge_r = D2D_RECT_F { left: l, top: badge_y, right: l + 96.0, bottom: badge_y + 24.0 };
            unsafe {
                rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: badge_r, radiusX: 6.0, radiusY: 6.0 }, &b_bar);
            }
            self.draw_str(&rt, &sz_txt, badge_r, &b_text);

            // Floating Quick Action Bar after mouse release
            if self.has_sel && !self.dragging {
                let btns: [(&str, OvAction, f32, bool); 8] = [
                    ("Редактор", OvAction::Edit, 88.0, true),
                    ("Копировать", OvAction::Copy, 96.0, true),
                    ("Сохранить", OvAction::Save, 90.0, false),
                    ("Закрепить", OvAction::Pin, 88.0, false),
                    ("Длинный", OvAction::Scroll, 82.0, false),
                    ("OCR", OvAction::Ocr, 52.0, false),
                    ("GIF / MP4", OvAction::Record, 82.0, false),
                    ("✕", OvAction::Cancel, 34.0, false),
                ];
                let total_w: f32 = btns.iter().map(|b| b.2 + 6.0).sum::<f32>() + 10.0;
                let bar_x = ((l + r - total_w) * 0.5).clamp(12.0, (w - total_w - 12.0).max(12.0));
                let bar_y = if b + 52.0 < h { b + 10.0 } else { (t - 50.0).max(12.0) };
                let bar_r = D2D_RECT_F { left: bar_x, top: bar_y, right: bar_x + total_w, bottom: bar_y + 40.0 };
                unsafe {
                    rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: bar_r, radiusX: 10.0, radiusY: 10.0 }, &b_bar);
                    rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: bar_r, radiusX: 10.0, radiusY: 10.0 }, &b_accent, 1.0, None);
                }
                let mut bx = bar_x + 8.0;
                for (lbl, act, bw, primary) in btns {
                    let br = D2D_RECT_F { left: bx, top: bar_y + 5.0, right: bx + bw, bottom: bar_y + 35.0 };
                    let hi = self.hits.len();
                    unsafe {
                        rt.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: br, radiusX: 7.0, radiusY: 7.0 },
                            if self.hover_hit == Some(hi) || primary { &b_soft } else { &b_pill },
                        );
                    }
                    self.draw_str(&rt, lbl, br, &b_text);
                    self.hits.push(OvHit { left: br.left, top: br.top, right: br.right, bottom: br.bottom, action: act });
                    bx += bw + 6.0;
                }
            }
        } else {
            unsafe {
                rt.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, &b_dim);
            }
            let hint = if self.mode == OverlayMode::Record {
                "Выделите область экрана для записи GIF / MP4 (Esc — отмена)"
            } else {
                "Выделите область экрана для снимка Rust Shot (Enter — весь экран, Esc — отмена)"
            };
            let hr = D2D_RECT_F { left: (w - 580.0) * 0.5, top: 28.0, right: (w + 580.0) * 0.5, bottom: 64.0 };
            unsafe {
                rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: hr, radiusX: 10.0, radiusY: 10.0 }, &b_bar);
            }
            self.draw_str(&rt, hint, hr, &b_text);
        }

        let _ = unsafe { rt.EndDraw(None, None) };
        Ok(())
    }
}

unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let ptr = cs.lpCreateParams as *mut OverlayState;
        (*ptr).hwnd = hwnd;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut OverlayState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_RBUTTONDOWN => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                let _ = DestroyWindow(hwnd);
            } else if vk == VK_RETURN.0 {
                let img = if st.has_sel { st.cropped_selection() } else { st.img.clone() };
                let main = st.main_hwnd;
                let _ = DestroyWindow(hwnd);
                open_shot_editor(img, main);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;

            if st.has_sel {
                let mut chosen = None;
                for h in &st.hits {
                    if x >= h.left && x <= h.right && y >= h.top && y <= h.bottom {
                        chosen = Some(h.action);
                        break;
                    }
                }
                if let Some(act) = chosen {
                    let main = st.main_hwnd;
                    let crop = st.cropped_selection();
                    let srect = st.screen_sel_rect();
                    let _ = DestroyWindow(hwnd);
                    match act {
                        OvAction::Edit => open_shot_editor(crop, main),
                        OvAction::Copy => {
                            let _ = crop.copy_to_clipboard();
                        }
                        OvAction::Save => {
                            let path = next_shot_path("shot", "png");
                            let _ = crop.save_png(&path);
                        }
                        OvAction::Pin => open_pinned_screenshot(crop, srect.left, srect.top),
                        OvAction::Scroll => {
                            if let Some(long_img) = capture_scrolling_region(srect) {
                                open_shot_editor(long_img, main);
                            }
                        }
                        OvAction::Ocr => {
                            std::thread::spawn(move || {
                                let _ = recognize_text_windows_ocr(&crop);
                            });
                        }
                        OvAction::Record => start_screen_recording(srect, main),
                        OvAction::Cancel => {}
                    }
                    return LRESULT(0);
                }
            }

            st.dragging = true;
            st.has_sel = false;
            st.sel_start = (x, y);
            st.sel_end = (x, y);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if st.dragging {
                st.sel_end = (x, y);
                let _ = InvalidateRect(hwnd, None, false);
            } else if st.has_sel {
                let mut hi = None;
                for (i, h) in st.hits.iter().enumerate() {
                    if x >= h.left && x <= h.right && y >= h.top && y <= h.bottom {
                        hi = Some(i);
                        break;
                    }
                }
                if hi != st.hover_hit {
                    st.hover_hit = hi;
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if st.dragging {
                st.dragging = false;
                let (l, t, r, b) = st.sel_rect();
                if (r - l) > 10.0 && (b - t) > 10.0 {
                    st.has_sel = true;
                    if st.mode == OverlayMode::Record {
                        let srect = st.screen_sel_rect();
                        let main = st.main_hwnd;
                        let _ = DestroyWindow(hwnd);
                        start_screen_recording(srect, main);
                        return LRESULT(0);
                    }
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let _ = st.render();
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_DESTROY => {
            OVERLAY_OPEN.store(false, Ordering::SeqCst);
            let _ = Box::from_raw(ptr);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
