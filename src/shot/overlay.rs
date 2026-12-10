use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, ValidateRect, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetActiveWindow, SetFocus, VK_BACK, VK_C, VK_CONTROL, VK_DELETE, VK_ESCAPE,
    VK_RETURN, VK_S, VK_Z,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::shot::capture::{
    capture_scrolling_region, capture_virtual_screen, next_shot_path, CapturedImage,
};
use crate::shot::editor::{
    draw_shot_layers, flatten_layers_to_image, open_shot_editor_with_layers, LayerKind, ShotLayer,
    ShotTool, PALETTE,
};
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
    Tool(ShotTool),
    Color(usize),
    Stroke(f32),
    Undo,
    Edit,
    Copy,
    Save,
    Pin,
    Scroll,
    Ocr,
    Cancel,
}

struct OvHit {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    action: OvAction,
}

#[derive(Clone)]
struct OvUndo {
    img_bgra: Vec<u8>,
    layers: Vec<ShotLayer>,
    next_step: u32,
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
    bitmap_dirty: bool,
    fmt: IDWriteTextFormat,
    step_fmt: IDWriteTextFormat,
    text_fmt: IDWriteTextFormat,
    b_dim: Option<ID2D1SolidColorBrush>,
    b_accent: Option<ID2D1SolidColorBrush>,
    b_bar: Option<ID2D1SolidColorBrush>,
    b_pill: Option<ID2D1SolidColorBrush>,
    b_soft: Option<ID2D1SolidColorBrush>,
    b_text: Option<ID2D1SolidColorBrush>,
    b_border: Option<ID2D1SolidColorBrush>,
    dragging_sel: bool,
    has_sel: bool,
    sel_start: (f32, f32),
    sel_end: (f32, f32),
    // Inline ShareX-style annotation state (coords are relative to selection top-left!)
    tool: ShotTool,
    color_idx: usize,
    stroke: f32,
    next_step: u32,
    layers: Vec<ShotLayer>,
    undo_stack: Vec<OvUndo>,
    selected_layer: Option<usize>,
    editing_text: Option<usize>,
    drawing: bool,
    draw_start: (f32, f32),
    draw_cur: (f32, f32),
    active_pen: Vec<(f32, f32)>,
    hits: Vec<OvHit>,
    hover_hit: Option<usize>,
    utf16_buf: Vec<u16>,
}

static OVERLAY_OPENING: AtomicBool = AtomicBool::new(false);
static OVERLAY_HWND: AtomicIsize = AtomicIsize::new(0);
static LAST_OVERLAY_OPEN_MS: AtomicU64 = AtomicU64::new(0);

/// Reliably brings a screenshot/editor/pin window to the foreground with active keyboard focus,
/// bypassing `ForegroundLockTimeout` even when triggered asynchronously from `WH_KEYBOARD_LL`.
pub fn force_foreground_window(hwnd: HWND, topmost: bool) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let fg = GetForegroundWindow();
        let cur_tid = GetCurrentThreadId();
        let fg_tid = if !fg.0.is_null() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let attached = if fg_tid != 0 && fg_tid != cur_tid {
            AttachThreadInput(fg_tid, cur_tid, true).as_bool()
        } else {
            false
        };
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetWindowPos(
            hwnd,
            if topmost { HWND_TOPMOST } else { HWND_TOP },
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        SwitchToThisWindow(hwnd, true);
        let _ = SetActiveWindow(hwnd);
        let _ = SetFocus(hwnd);
        if attached {
            let _ = AttachThreadInput(fg_tid, cur_tid, false);
        }
    }
}

pub fn open_capture_overlay(main_hwnd: HWND, mode: OverlayMode) {
    let now_ms = unsafe { GetTickCount64() };
    let prev_ms = LAST_OVERLAY_OPEN_MS.load(Ordering::Relaxed);
    let existing_raw = OVERLAY_HWND.load(Ordering::Relaxed);
    if existing_raw != 0 {
        let existing_hwnd = HWND(existing_raw as *mut c_void);
        if unsafe { IsWindow(existing_hwnd).as_bool() } {
            // Debounce key-repeat / dual-hook bounce within 280ms
            if now_ms.saturating_sub(prev_ms) < 280 {
                force_foreground_window(existing_hwnd, true);
                return;
            }
            // Stale or buried overlay from an earlier press: close it cleanly before fresh capture!
            unsafe {
                let _ = ShowWindow(existing_hwnd, SW_HIDE);
                let _ = DestroyWindow(existing_hwnd);
            }
            OVERLAY_HWND.store(0, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(25));
        } else {
            OVERLAY_HWND.store(0, Ordering::SeqCst);
        }
    }
    if OVERLAY_OPENING.swap(true, Ordering::SeqCst) {
        return;
    }
    LAST_OVERLAY_OPEN_MS.store(now_ms, Ordering::Relaxed);

    let Some((vx, vy, img)) = capture_virtual_screen() else {
        OVERLAY_OPENING.store(false, Ordering::SeqCst);
        return;
    };

    let Ok(instance) = (unsafe { GetModuleHandleW(None) }) else {
        OVERLAY_OPENING.store(false, Ordering::SeqCst);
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
        OVERLAY_OPENING.store(false, Ordering::SeqCst);
        return;
    };
    let Ok(dwrite) = (unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) }) else {
        OVERLAY_OPENING.store(false, Ordering::SeqCst);
        return;
    };
    let mk_fmt = |sz: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT| -> Option<IDWriteTextFormat> {
        unsafe {
            let f = dwrite
                .CreateTextFormat(
                    w!("Segoe UI Variable Text"),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    sz,
                    w!("ru-ru"),
                )
                .ok()?;
            let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = f.SetTextAlignment(align);
            Some(f)
        }
    };
    let (Some(fmt), Some(step_fmt), Some(text_fmt)) = (
        mk_fmt(12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER),
        mk_fmt(14.0, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER),
        mk_fmt(16.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING),
    ) else {
        OVERLAY_OPENING.store(false, Ordering::SeqCst);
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
        bitmap_dirty: true,
        fmt,
        step_fmt,
        text_fmt,
        b_dim: None,
        b_accent: None,
        b_bar: None,
        b_pill: None,
        b_soft: None,
        b_text: None,
        b_border: None,
        dragging_sel: false,
        has_sel: false,
        sel_start: (0.0, 0.0),
        sel_end: (0.0, 0.0),
        tool: ShotTool::Arrow,
        color_idx: 0,
        stroke: 4.0,
        next_step: 1,
        layers: Vec::new(),
        undo_stack: Vec::new(),
        selected_layer: None,
        editing_text: None,
        drawing: false,
        draw_start: (0.0, 0.0),
        draw_cur: (0.0, 0.0),
        active_pen: Vec::new(),
        hits: Vec::with_capacity(48),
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
        OVERLAY_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
        OVERLAY_OPENING.store(false, Ordering::SeqCst);
        force_foreground_window(hwnd, true);
    } else {
        unsafe {
            let _ = Box::from_raw(ptr);
        }
        OVERLAY_OPENING.store(false, Ordering::SeqCst);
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

    fn cropped_raw(&self) -> CapturedImage {
        let (l, t, r, b) = self.sel_rect();
        self.img.crop(l.max(0.0) as u32, t.max(0.0) as u32, (r - l).max(4.0) as u32, (b - t).max(4.0) as u32)
    }

    fn flattened_selection(&self) -> CapturedImage {
        let raw = self.cropped_raw();
        flatten_layers_to_image(&self.factory, &raw, &self.layers, &self.step_fmt, &self.text_fmt)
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

    fn push_undo(&mut self) {
        self.undo_stack.push(OvUndo {
            img_bgra: self.img.bgra.clone(),
            layers: self.layers.clone(),
            next_step: self.next_step,
        });
        if self.undo_stack.len() > 20 {
            self.undo_stack.remove(0);
        }
    }

    fn undo(&mut self) {
        if let Some(prev) = self.undo_stack.pop() {
            self.img.bgra = prev.img_bgra;
            self.layers = prev.layers;
            self.next_step = prev.next_step;
            self.selected_layer = None;
            self.editing_text = None;
            self.bitmap_dirty = true;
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
            let mk = |r, g, b, a| -> Result<ID2D1SolidColorBrush> {
                unsafe { base.CreateSolidColorBrush(&D2D1_COLOR_F { r, g, b, a }, None) }
            };
            self.b_dim = Some(mk(0.0, 0.0, 0.0, 0.46)?);
            self.b_accent = Some(mk(0.35, 0.72, 1.0, 1.0)?);
            self.b_bar = Some(mk(0.09, 0.10, 0.14, 0.95)?);
            self.b_pill = Some(mk(0.18, 0.20, 0.27, 0.95)?);
            self.b_soft = Some(mk(0.26, 0.46, 0.78, 0.85)?);
            self.b_text = Some(mk(0.96, 0.97, 1.0, 1.0)?);
            self.b_border = Some(mk(1.0, 1.0, 1.0, 0.16)?);
            self.target = Some(rt);
            self.bitmap_dirty = true;
        }
        if self.bitmap_dirty {
            if let Some(ref rt) = self.target {
                let base: ID2D1RenderTarget = rt.cast()?;
                let bmp_props = D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_IGNORE,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                };
                self.bitmap = unsafe {
                    base.CreateBitmap(
                        D2D_SIZE_U { width: self.img.width, height: self.img.height },
                        Some(self.img.bgra.as_ptr() as *const c_void),
                        self.img.width * 4,
                        &bmp_props,
                    )
                    .ok()
                };
                self.bitmap_dirty = false;
            }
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
        let Some(rt) = self.target.as_ref().cloned() else {
            return Ok(());
        };
        let base_rt: ID2D1RenderTarget = rt.cast()?;
        let Some(bmp) = self.bitmap.as_ref().cloned() else {
            self.target = None;
            self.bitmap_dirty = true;
            return Ok(());
        };
        let b_dim = self.b_dim.as_ref().unwrap().clone();
        let b_accent = self.b_accent.as_ref().unwrap().clone();
        let b_bar = self.b_bar.as_ref().unwrap().clone();
        let b_pill = self.b_pill.as_ref().unwrap().clone();
        let b_soft = self.b_soft.as_ref().unwrap().clone();
        let b_text = self.b_text.as_ref().unwrap().clone();
        let b_border = self.b_border.as_ref().unwrap().clone();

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

        if self.dragging_sel || self.has_sel {
            let (l, t, r, b) = self.sel_rect();
            let sw = (r - l).max(1.0);
            let sh = (b - t).max(1.0);

            unsafe {
                // Dim outside selection
                rt.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: t }, &b_dim);
                rt.FillRectangle(&D2D_RECT_F { left: 0.0, top: b, right: w, bottom: h }, &b_dim);
                rt.FillRectangle(&D2D_RECT_F { left: 0.0, top: t, right: l, bottom: b }, &b_dim);
                rt.FillRectangle(&D2D_RECT_F { left: r, top: t, right: w, bottom: b }, &b_dim);

                // Clip & render inline ShareX vector layers inside the selection!
                rt.PushAxisAlignedClip(&D2D_RECT_F { left: l, top: t, right: r, bottom: b }, D2D1_ANTIALIAS_MODE_ALIASED);
            }

            draw_shot_layers(
                &base_rt,
                sw,
                sh,
                l,
                t,
                1.0,
                &self.layers,
                self.selected_layer,
                &self.step_fmt,
                &self.text_fmt,
            );

            // Live drawing preview inside selection
            if self.drawing && self.tool != ShotTool::Select {
                let (x0, y0) = self.draw_start;
                let (x1, y1) = self.draw_cur;
                let preview = match self.tool {
                    ShotTool::Arrow => Some(LayerKind::Arrow { x0, y0, x1, y1 }),
                    ShotTool::Line => Some(LayerKind::Line { x0, y0, x1, y1 }),
                    ShotTool::Rect | ShotTool::Blur => Some(LayerKind::Rect { x0, y0, x1, y1 }),
                    ShotTool::Oval => Some(LayerKind::Oval { x0, y0, x1, y1 }),
                    ShotTool::Focus => Some(LayerKind::Focus { x0, y0, x1, y1 }),
                    ShotTool::Pen => Some(LayerKind::Pen { points: self.active_pen.clone(), is_marker: false }),
                    ShotTool::Marker => Some(LayerKind::Pen { points: self.active_pen.clone(), is_marker: true }),
                    _ => None,
                };
                if let Some(kind) = preview {
                    let pl = ShotLayer { kind, color: PALETTE[self.color_idx], stroke: self.stroke };
                    draw_shot_layers(&base_rt, sw, sh, l, t, 1.0, &[pl], None, &self.step_fmt, &self.text_fmt);
                }
            }

            unsafe {
                rt.PopAxisAlignedClip();
                rt.DrawRectangle(&D2D_RECT_F { left: l, top: t, right: r, bottom: b }, &b_accent, 2.0, None);
            }

            // Determine the exact monitor work area (above taskbar, per-monitor in multi-mon!)
            let (ml, mt, mr, mb) = unsafe {
                let pt = POINT {
                    x: self.vx + ((l + r) * 0.5) as i32,
                    y: self.vy + ((t + b) * 0.5) as i32,
                };
                let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                    let rc = mi.rcWork;
                    (
                        ((rc.left - self.vx) as f32).clamp(0.0, w),
                        ((rc.top - self.vy) as f32).clamp(0.0, h),
                        ((rc.right - self.vx) as f32).clamp(0.0, w),
                        ((rc.bottom - self.vy) as f32).clamp(0.0, h),
                    )
                } else {
                    (0.0, 0.0, w, (h - 60.0).max(200.0))
                }
            };
            let mon_w = (mr - ml).max(300.0);

            // Live dimensions badge (clamped inside monitor work area)
            let sz_txt = format!("{} × {}", sw.round() as i32, sh.round() as i32);
            let badge_x = l.clamp(ml + 6.0, (mr - 102.0).max(ml + 6.0));
            let badge_y = if t - 30.0 >= mt + 4.0 {
                t - 30.0
            } else {
                (t + 6.0).clamp(mt + 6.0, (mb - 30.0).max(mt + 6.0))
            };
            let badge_r = D2D_RECT_F { left: badge_x, top: badge_y, right: badge_x + 96.0, bottom: badge_y + 24.0 };
            unsafe {
                rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: badge_r, radiusX: 6.0, radiusY: 6.0 }, &b_bar);
            }
            self.draw_str(&rt, &sz_txt, badge_r, &b_text);

            // ShareX-style 2-Row Floating Annotation & Action Toolbar!
            if self.has_sel && !self.dragging_sel {
                let bar_w = 772.0_f32.min(mon_w - 20.0);
                let bar_h = 78.0;
                let bar_x = ((l + r - bar_w) * 0.5).clamp(ml + 10.0, (mr - bar_w - 10.0).max(ml + 10.0));
                let bar_y = if b + bar_h + 14.0 <= mb {
                    b + 10.0
                } else if t - bar_h - 14.0 >= mt {
                    t - bar_h - 10.0
                } else {
                    (mb - bar_h - 12.0).max(mt + 10.0)
                };
                let bar_r = D2D_RECT_F { left: bar_x, top: bar_y, right: bar_x + bar_w, bottom: bar_y + bar_h };
                unsafe {
                    rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: bar_r, radiusX: 11.0, radiusY: 11.0 }, &b_bar);
                    rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: bar_r, radiusX: 11.0, radiusY: 11.0 }, &b_accent, 1.0, None);
                }

                // Row 1: Direct ShareX Drawing Tools
                let tools: [(&str, OvAction, f32, bool); 11] = [
                    ("Выбор", OvAction::Tool(ShotTool::Select), 58.0, self.tool == ShotTool::Select),
                    ("Стрелка", OvAction::Tool(ShotTool::Arrow), 68.0, self.tool == ShotTool::Arrow),
                    ("Рамка", OvAction::Tool(ShotTool::Rect), 58.0, self.tool == ShotTool::Rect),
                    ("Овал", OvAction::Tool(ShotTool::Oval), 52.0, self.tool == ShotTool::Oval),
                    ("Перо", OvAction::Tool(ShotTool::Pen), 50.0, self.tool == ShotTool::Pen),
                    ("Маркер", OvAction::Tool(ShotTool::Marker), 62.0, self.tool == ShotTool::Marker),
                    ("Шаг ①", OvAction::Tool(ShotTool::Step), 58.0, self.tool == ShotTool::Step),
                    ("Текст", OvAction::Tool(ShotTool::Text), 54.0, self.tool == ShotTool::Text),
                    ("Блюр", OvAction::Tool(ShotTool::Blur), 54.0, self.tool == ShotTool::Blur),
                    ("Фокус", OvAction::Tool(ShotTool::Focus), 58.0, self.tool == ShotTool::Focus),
                    ("↶ Отм.", OvAction::Undo, 64.0, false),
                ];
                let mut bx = bar_x + 8.0;
                for (lbl, act, bw, active) in tools {
                    let br = D2D_RECT_F { left: bx, top: bar_y + 6.0, right: bx + bw, bottom: bar_y + 34.0 };
                    let hi = self.hits.len();
                    unsafe {
                        rt.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: br, radiusX: 7.0, radiusY: 7.0 },
                            if active || self.hover_hit == Some(hi) { &b_soft } else { &b_pill },
                        );
                        rt.DrawRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: br, radiusX: 7.0, radiusY: 7.0 },
                            if active { &b_accent } else { &b_border },
                            1.0,
                            None,
                        );
                    }
                    self.draw_str(&rt, lbl, br, &b_text);
                    self.hits.push(OvHit { left: br.left, top: br.top, right: br.right, bottom: br.bottom, action: act });
                    bx += bw + 5.0;
                }

                // Row 2: 8 Colors + Thickness + Export Actions
                let mut cx = bar_x + 8.0;
                for (i, col) in PALETTE.iter().enumerate() {
                    let cr = D2D_RECT_F { left: cx, top: bar_y + 45.0, right: cx + 20.0, bottom: bar_y + 65.0 };
                    if let Ok(cbr) = unsafe { base_rt.CreateSolidColorBrush(col, None) } {
                        unsafe {
                            rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: cr, radiusX: 10.0, radiusY: 10.0 }, &cbr);
                            if self.color_idx == i {
                                rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: cr, radiusX: 10.0, radiusY: 10.0 }, &b_text, 2.0, None);
                            }
                        }
                    }
                    self.hits.push(OvHit { left: cr.left, top: cr.top, right: cr.right, bottom: cr.bottom, action: OvAction::Color(i) });
                    cx += 23.0;
                }
                cx += 4.0;
                for (lbl, sz) in [("S", 2.0f32), ("M", 4.0), ("L", 7.0)] {
                    let sr = D2D_RECT_F { left: cx, top: bar_y + 42.0, right: cx + 24.0, bottom: bar_y + 68.0 };
                    unsafe {
                        rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: sr, radiusX: 6.0, radiusY: 6.0 }, if (self.stroke - sz).abs() < 0.5 { &b_soft } else { &b_pill });
                    }
                    self.draw_str(&rt, lbl, sr, &b_text);
                    self.hits.push(OvHit { left: sr.left, top: sr.top, right: sr.right, bottom: sr.bottom, action: OvAction::Stroke(sz) });
                    cx += 27.0;
                }
                cx += 6.0;

                let acts: [(&str, OvAction, f32, bool); 7] = [
                    ("Копировать", OvAction::Copy, 86.0, true),
                    ("Сохранить", OvAction::Save, 78.0, true),
                    ("Закрепить", OvAction::Pin, 74.0, false),
                    ("Длинный", OvAction::Scroll, 68.0, false),
                    ("OCR", OvAction::Ocr, 44.0, false),
                    ("Редактор", OvAction::Edit, 70.0, false),
                    ("✕", OvAction::Cancel, 28.0, false),
                ];
                for (lbl, act, bw, primary) in acts {
                    let ar = D2D_RECT_F { left: cx, top: bar_y + 42.0, right: cx + bw, bottom: bar_y + 68.0 };
                    let hi = self.hits.len();
                    unsafe {
                        rt.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: ar, radiusX: 7.0, radiusY: 7.0 },
                            if self.hover_hit == Some(hi) || primary { &b_soft } else { &b_pill },
                        );
                    }
                    self.draw_str(&rt, lbl, ar, &b_text);
                    self.hits.push(OvHit { left: ar.left, top: ar.top, right: ar.right, bottom: ar.bottom, action: act });
                    cx += bw + 5.0;
                }
            }
        } else {
            unsafe {
                rt.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, &b_dim);
            }
            let hint = if self.mode == OverlayMode::Record {
                "Выделите область экрана для записи GIF / MP4 (Esc — отмена)"
            } else {
                "Выделите область — рисовать, ставить метки и блюрить можно сразу поверх! (Enter — весь экран, Esc — отмена)"
            };
            let hr = D2D_RECT_F { left: (w - 720.0) * 0.5, top: 28.0, right: (w + 720.0) * 0.5, bottom: 64.0 };
            unsafe {
                rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: hr, radiusX: 10.0, radiusY: 10.0 }, &b_bar);
            }
            self.draw_str(&rt, hint, hr, &b_text);
        }

        if unsafe { rt.EndDraw(None, None) }.is_err() {
            self.target = None;
            self.bitmap = None;
            self.bitmap_dirty = true;
        }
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
        WM_CHAR => {
            if let Some(tidx) = st.editing_text {
                if let Some(layer) = st.layers.get_mut(tidx) {
                    if let LayerKind::Text { ref mut text, .. } = layer.kind {
                        let ch_code = wparam.0 as u32;
                        if ch_code == 8 {
                            text.pop();
                        } else if ch_code >= 32 {
                            if let Some(ch) = char::from_u32(ch_code) {
                                if !ch.is_control() {
                                    text.push(ch);
                                }
                            }
                        }
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;

            if st.editing_text.is_some() {
                if vk == VK_RETURN.0 || vk == VK_ESCAPE.0 {
                    st.editing_text = None;
                    let _ = InvalidateRect(hwnd, None, false);
                }
                return LRESULT(0);
            }

            if vk == VK_ESCAPE.0 {
                let _ = DestroyWindow(hwnd);
            } else if ctrl && vk == VK_Z.0 && st.has_sel {
                st.undo();
                let _ = InvalidateRect(hwnd, None, false);
            } else if ctrl && vk == VK_C.0 && st.has_sel {
                let flat = st.flattened_selection();
                let _ = DestroyWindow(hwnd);
                let _ = flat.copy_to_clipboard();
            } else if ctrl && vk == VK_S.0 && st.has_sel {
                let flat = st.flattened_selection();
                let _ = DestroyWindow(hwnd);
                let path = next_shot_path("shot", "png");
                let _ = flat.save_png(&path);
            } else if vk == VK_RETURN.0 {
                if st.has_sel {
                    let flat = st.flattened_selection();
                    let _ = DestroyWindow(hwnd);
                    let _ = flat.copy_to_clipboard();
                } else {
                    let img = st.img.clone();
                    let main = st.main_hwnd;
                    let _ = DestroyWindow(hwnd);
                    open_shot_editor_with_layers(img, Vec::new(), 1, main);
                }
            } else if (vk == VK_DELETE.0 || vk == VK_BACK.0) && st.has_sel {
                if let Some(sel) = st.selected_layer.take() {
                    if sel < st.layers.len() {
                        st.push_undo();
                        st.layers.remove(sel);
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            } else if !ctrl && st.has_sel {
                let next_tool = match vk as u8 as char {
                    'V' => Some(ShotTool::Select),
                    'A' => Some(ShotTool::Arrow),
                    'R' => Some(ShotTool::Rect),
                    'O' => Some(ShotTool::Oval),
                    'P' => Some(ShotTool::Pen),
                    'H' => Some(ShotTool::Marker),
                    'N' => Some(ShotTool::Step),
                    'T' => Some(ShotTool::Text),
                    'B' => Some(ShotTool::Blur),
                    'F' => Some(ShotTool::Focus),
                    _ => None,
                };
                if let Some(t) = next_tool {
                    st.tool = t;
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let _ = SetFocus(hwnd);
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;

            if st.has_sel {
                // 1. Check floating ShareX toolbar hits first
                let mut chosen = None;
                for h in &st.hits {
                    if x >= h.left && x <= h.right && y >= h.top && y <= h.bottom {
                        chosen = Some(h.action);
                        break;
                    }
                }
                if let Some(act) = chosen {
                    st.editing_text = None;
                    match act {
                        OvAction::Tool(t) => {
                            st.tool = t;
                            let _ = InvalidateRect(hwnd, None, false);
                            return LRESULT(0);
                        }
                        OvAction::Color(i) => {
                            st.color_idx = i;
                            if let Some(sel) = st.selected_layer {
                                if let Some(l) = st.layers.get_mut(sel) {
                                    l.color = PALETTE[i];
                                }
                            }
                            let _ = InvalidateRect(hwnd, None, false);
                            return LRESULT(0);
                        }
                        OvAction::Stroke(s) => {
                            st.stroke = s;
                            if let Some(sel) = st.selected_layer {
                                if let Some(l) = st.layers.get_mut(sel) {
                                    l.stroke = s;
                                }
                            }
                            let _ = InvalidateRect(hwnd, None, false);
                            return LRESULT(0);
                        }
                        OvAction::Undo => {
                            st.undo();
                            let _ = InvalidateRect(hwnd, None, false);
                            return LRESULT(0);
                        }
                        OvAction::Edit => {
                            let main = st.main_hwnd;
                            let raw = st.cropped_raw();
                            let layers = st.layers.clone();
                            let ns = st.next_step;
                            let _ = DestroyWindow(hwnd);
                            open_shot_editor_with_layers(raw, layers, ns, main);
                            return LRESULT(0);
                        }
                        OvAction::Copy => {
                            let flat = st.flattened_selection();
                            let _ = DestroyWindow(hwnd);
                            let _ = flat.copy_to_clipboard();
                            return LRESULT(0);
                        }
                        OvAction::Save => {
                            let flat = st.flattened_selection();
                            let _ = DestroyWindow(hwnd);
                            let path = next_shot_path("shot", "png");
                            let _ = flat.save_png(&path);
                            return LRESULT(0);
                        }
                        OvAction::Pin => {
                            let flat = st.flattened_selection();
                            let srect = st.screen_sel_rect();
                            let _ = DestroyWindow(hwnd);
                            open_pinned_screenshot(flat, srect.left, srect.top);
                            return LRESULT(0);
                        }
                        OvAction::Scroll => {
                            let main = st.main_hwnd;
                            let srect = st.screen_sel_rect();
                            let _ = DestroyWindow(hwnd);
                            if let Some(long_img) = capture_scrolling_region(srect) {
                                open_shot_editor_with_layers(long_img, Vec::new(), 1, main);
                            }
                            return LRESULT(0);
                        }
                        OvAction::Ocr => {
                            let flat = st.flattened_selection();
                            let _ = DestroyWindow(hwnd);
                            std::thread::spawn(move || {
                                let _ = recognize_text_windows_ocr(&flat);
                            });
                            return LRESULT(0);
                        }
                        OvAction::Cancel => {
                            let _ = DestroyWindow(hwnd);
                            return LRESULT(0);
                        }
                    }
                }

                // 2. Click INSIDE the selected region -> direct ShareX-style annotation!
                let (l, t, r, b) = st.sel_rect();
                if x >= l && x <= r && y >= t && y <= b {
                    let rx = x - l;
                    let ry = y - t;
                    match st.tool {
                        ShotTool::Select => {
                            st.editing_text = None;
                            let mut found = None;
                            for (i, layer) in st.layers.iter().enumerate().rev() {
                                let (bl, bt, br, bb) = layer.bounds();
                                if rx >= bl && rx <= br && ry >= bt && ry <= bb {
                                    found = Some(i);
                                    break;
                                }
                            }
                            st.selected_layer = found;
                            if found.is_some() {
                                st.push_undo();
                                st.drawing = true;
                                st.draw_start = (rx, ry);
                                st.draw_cur = (rx, ry);
                            }
                        }
                        ShotTool::Step => {
                            st.push_undo();
                            let n = st.next_step;
                            st.next_step += 1;
                            st.layers.push(ShotLayer {
                                kind: LayerKind::Step { x: rx, y: ry, num: n },
                                color: PALETTE[st.color_idx],
                                stroke: st.stroke,
                            });
                            st.selected_layer = Some(st.layers.len() - 1);
                        }
                        ShotTool::Text => {
                            st.push_undo();
                            st.layers.push(ShotLayer {
                                kind: LayerKind::Text { x: rx, y: ry, text: String::new() },
                                color: PALETTE[st.color_idx],
                                stroke: st.stroke,
                            });
                            let idx = st.layers.len() - 1;
                            st.selected_layer = Some(idx);
                            st.editing_text = Some(idx);
                        }
                        _ => {
                            st.editing_text = None;
                            st.drawing = true;
                            st.draw_start = (rx, ry);
                            st.draw_cur = (rx, ry);
                            if matches!(st.tool, ShotTool::Pen | ShotTool::Marker) {
                                st.active_pen.clear();
                                st.active_pen.push((rx, ry));
                            }
                        }
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                    return LRESULT(0);
                }
            }

            // 3. Click outside selection (or initial drag) -> start fresh region selection
            st.dragging_sel = true;
            st.has_sel = false;
            st.layers.clear();
            st.undo_stack.clear();
            st.selected_layer = None;
            st.editing_text = None;
            st.next_step = 1;
            st.sel_start = (x, y);
            st.sel_end = (x, y);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if st.dragging_sel {
                st.sel_end = (x, y);
                let _ = InvalidateRect(hwnd, None, false);
            } else if st.drawing {
                let (l, t, _, _) = st.sel_rect();
                let rx = x - l;
                let ry = y - t;
                if st.tool == ShotTool::Select {
                    if let Some(sel) = st.selected_layer {
                        let dx = rx - st.draw_cur.0;
                        let dy = ry - st.draw_cur.1;
                        if let Some(layer) = st.layers.get_mut(sel) {
                            layer.translate(dx, dy);
                        }
                    }
                } else if matches!(st.tool, ShotTool::Pen | ShotTool::Marker) {
                    st.active_pen.push((rx, ry));
                }
                st.draw_cur = (rx, ry);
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
            if st.dragging_sel {
                st.dragging_sel = false;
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
            } else if st.drawing {
                st.drawing = false;
                let (x0, y0) = st.draw_start;
                let (x1, y1) = st.draw_cur;
                let dist = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt();
                if st.tool != ShotTool::Select && (dist > 4.0 || st.active_pen.len() > 2) {
                    st.push_undo();
                    match st.tool {
                        ShotTool::Arrow => st.layers.push(ShotLayer { kind: LayerKind::Arrow { x0, y0, x1, y1 }, color: PALETTE[st.color_idx], stroke: st.stroke }),
                        ShotTool::Line => st.layers.push(ShotLayer { kind: LayerKind::Line { x0, y0, x1, y1 }, color: PALETTE[st.color_idx], stroke: st.stroke }),
                        ShotTool::Rect => st.layers.push(ShotLayer { kind: LayerKind::Rect { x0, y0, x1, y1 }, color: PALETTE[st.color_idx], stroke: st.stroke }),
                        ShotTool::Oval => st.layers.push(ShotLayer { kind: LayerKind::Oval { x0, y0, x1, y1 }, color: PALETTE[st.color_idx], stroke: st.stroke }),
                        ShotTool::Focus => st.layers.push(ShotLayer { kind: LayerKind::Focus { x0, y0, x1, y1 }, color: PALETTE[st.color_idx], stroke: st.stroke }),
                        ShotTool::Pen => st.layers.push(ShotLayer { kind: LayerKind::Pen { points: std::mem::take(&mut st.active_pen), is_marker: false }, color: PALETTE[st.color_idx], stroke: st.stroke }),
                        ShotTool::Marker => st.layers.push(ShotLayer { kind: LayerKind::Pen { points: std::mem::take(&mut st.active_pen), is_marker: true }, color: PALETTE[st.color_idx], stroke: st.stroke }),
                        ShotTool::Blur => {
                            let (l, t, _, _) = st.sel_rect();
                            let ax0 = (l + x0).max(0.0) as u32;
                            let ay0 = (t + y0).max(0.0) as u32;
                            let ax1 = (l + x1).max(0.0) as u32;
                            let ay1 = (t + y1).max(0.0) as u32;
                            st.img.pixelate_rect(ax0, ay0, ax1, ay1, 12);
                            st.bitmap_dirty = true;
                        }
                        _ => {}
                    }
                }
                st.active_pen.clear();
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
            let cur = hwnd.0 as isize;
            let _ = OVERLAY_HWND.compare_exchange(cur, 0, Ordering::SeqCst, Ordering::SeqCst);
            let _ = Box::from_raw(ptr);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
