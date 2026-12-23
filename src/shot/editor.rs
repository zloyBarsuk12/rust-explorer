use std::ffi::c_void;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, MonitorFromWindow, ValidateRect,
    MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapCacheOnLoad, WICRect,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CLSCTX_INPROC_SERVER,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VK_BACK, VK_C, VK_CONTROL, VK_DELETE, VK_ESCAPE, VK_G,
    VK_RETURN, VK_S, VK_Y, VK_Z,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::shot::capture::{next_shot_path, shot_library_root, CapturedImage, FramePreset};
use crate::shot::ocr::recognize_text_windows_ocr;
use crate::shot::pin::open_pinned_screenshot;
use crate::window::navigate_from_taskbar;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ShotTool {
    Select,
    Arrow,
    Line,
    Rect,
    Oval,
    Pen,
    Marker,
    Step,
    Text,
    Focus,
    Blur,
    Crop,
}

#[derive(Clone)]
pub enum LayerKind {
    Arrow { x0: f32, y0: f32, x1: f32, y1: f32 },
    Line { x0: f32, y0: f32, x1: f32, y1: f32 },
    Rect { x0: f32, y0: f32, x1: f32, y1: f32 },
    Oval { x0: f32, y0: f32, x1: f32, y1: f32 },
    Pen { points: Vec<(f32, f32)>, is_marker: bool },
    Step { x: f32, y: f32, num: u32 },
    Text { x: f32, y: f32, text: String },
    Focus { x0: f32, y0: f32, x1: f32, y1: f32 },
}

#[derive(Clone)]
pub struct ShotLayer {
    pub kind: LayerKind,
    pub color: D2D1_COLOR_F,
    pub stroke: f32,
}

impl ShotLayer {
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        match &self.kind {
            LayerKind::Arrow { x0, y0, x1, y1 }
            | LayerKind::Line { x0, y0, x1, y1 }
            | LayerKind::Rect { x0, y0, x1, y1 }
            | LayerKind::Oval { x0, y0, x1, y1 }
            | LayerKind::Focus { x0, y0, x1, y1 } => {
                (x0.min(*x1) - 8.0, y0.min(*y1) - 8.0, x0.max(*x1) + 8.0, y0.max(*y1) + 8.0)
            }
            LayerKind::Pen { points, .. } => {
                let mut l = f32::MAX;
                let mut t = f32::MAX;
                let mut r = f32::MIN;
                let mut b = f32::MIN;
                for &(x, y) in points {
                    l = l.min(x);
                    t = t.min(y);
                    r = r.max(x);
                    b = b.max(y);
                }
                (l - 8.0, t - 8.0, r + 8.0, b + 8.0)
            }
            LayerKind::Step { x, y, .. } => (x - 18.0, y - 18.0, x + 18.0, y + 18.0),
            LayerKind::Text { x, y, text } => {
                let tw = (text.chars().count().max(3) as f32 * 9.5 + 22.0).max(56.0);
                (*x - 4.0, *y - 4.0, *x + tw, *y + 32.0)
            }
        }
    }

    pub fn translate(&mut self, dx: f32, dy: f32) {
        match &mut self.kind {
            LayerKind::Arrow { x0, y0, x1, y1 }
            | LayerKind::Line { x0, y0, x1, y1 }
            | LayerKind::Rect { x0, y0, x1, y1 }
            | LayerKind::Oval { x0, y0, x1, y1 }
            | LayerKind::Focus { x0, y0, x1, y1 } => {
                *x0 += dx;
                *y0 += dy;
                *x1 += dx;
                *y1 += dy;
            }
            LayerKind::Pen { points, .. } => {
                for p in points {
                    p.0 += dx;
                    p.1 += dy;
                }
            }
            LayerKind::Step { x, y, .. } | LayerKind::Text { x, y, .. } => {
                *x += dx;
                *y += dy;
            }
        }
    }
}

#[derive(Clone)]
struct EditorSnapshot {
    pixels: super::capture::PixelChange,
    layers: Vec<ShotLayer>,
    next_step: u32,
}

#[derive(Clone)]
enum EdAction {
    Tool(ShotTool),
    Color(usize),
    Stroke(f32),
    CycleFrame,
    Undo,
    Redo,
    DeleteSel,
    Copy,
    Save,
    Pin,
    Ocr,
    OpenLib,
}

struct EdHit {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    action: EdAction,
}

pub const PALETTE: [D2D1_COLOR_F; 8] = [
    D2D1_COLOR_F { r: 0.96, g: 0.25, b: 0.30, a: 1.0 }, // Red
    D2D1_COLOR_F { r: 0.98, g: 0.56, b: 0.16, a: 1.0 }, // Orange
    D2D1_COLOR_F { r: 0.98, g: 0.84, b: 0.18, a: 1.0 }, // Yellow
    D2D1_COLOR_F { r: 0.22, g: 0.84, b: 0.48, a: 1.0 }, // Green
    D2D1_COLOR_F { r: 0.16, g: 0.78, b: 0.96, a: 1.0 }, // Cyan
    D2D1_COLOR_F { r: 0.32, g: 0.52, b: 1.00, a: 1.0 }, // Blue
    D2D1_COLOR_F { r: 0.76, g: 0.40, b: 0.98, a: 1.0 }, // Purple
    D2D1_COLOR_F { r: 0.98, g: 0.98, b: 1.00, a: 1.0 }, // White
];

const TOOLBAR_H: f32 = 80.0;
const STATUS_H: f32 = 28.0;

struct EditorState {
    hwnd: HWND,
    main_hwnd: HWND,
    img: CapturedImage,
    layers: Vec<ShotLayer>,
    undo_stack: Vec<EditorSnapshot>,
    redo_stack: Vec<EditorSnapshot>,
    tool: ShotTool,
    color_idx: usize,
    stroke: f32,
    frame_preset: FramePreset,
    next_step: u32,
    selected_layer: Option<usize>,
    editing_text: Option<usize>,
    dragging: bool,
    drag_start: (f32, f32),
    drag_cur: (f32, f32),
    active_pen: Vec<(f32, f32)>,
    zoom: f32,
    pan_x: f32,
    pan_y: f32,
    toast: String,
    factory: ID2D1Factory,
    target: Option<ID2D1RenderTarget>,
    strip: Option<crate::strip::Strip>,
    legacy: bool,
    base_bitmap: Option<ID2D1Bitmap>,
    bitmap_dirty: bool,
    small_fmt: IDWriteTextFormat,
    center_fmt: IDWriteTextFormat,
    step_fmt: IDWriteTextFormat,
    text_layer_fmt: IDWriteTextFormat,
    b_bg: Option<ID2D1SolidColorBrush>,
    b_bar: Option<ID2D1SolidColorBrush>,
    b_pill: Option<ID2D1SolidColorBrush>,
    b_soft: Option<ID2D1SolidColorBrush>,
    b_border: Option<ID2D1SolidColorBrush>,
    b_text: Option<ID2D1SolidColorBrush>,
    b_muted: Option<ID2D1SolidColorBrush>,
    b_accent: Option<ID2D1SolidColorBrush>,
    b_dim: Option<ID2D1SolidColorBrush>,
    hits: Vec<EdHit>,
    width: u32,
    height: u32,
    dpi: f32,
    utf16_buf: Vec<u16>,
}

const WM_APP_OCR_DONE: u32 = WM_APP + 30;

/// Opens the full Direct2D Vector Layer Editor for `img`.
pub fn open_shot_editor(img: CapturedImage, main_hwnd: HWND) {
    open_shot_editor_with_layers_and_frame(img, Vec::new(), 1, FramePreset::None, main_hwnd);
}

pub fn open_shot_editor_with_layers_and_frame(
    img: CapturedImage,
    layers: Vec<ShotLayer>,
    next_step: u32,
    frame_preset: FramePreset,
    main_hwnd: HWND,
) {
    let Ok(instance) = (unsafe { GetModuleHandleW(None) }) else {
        return;
    };
    let cls = w!("RustShotEditorWindowClass");
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(editor_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: cls,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }

    let Ok(factory) = (unsafe { D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }) else {
        return;
    };
    let Ok(dwrite) = (unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) }) else {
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

    let (Some(small_fmt), Some(center_fmt), Some(step_fmt), Some(text_layer_fmt)) = (
        mk_fmt(12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING),
        mk_fmt(11.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER),
        mk_fmt(14.0, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER),
        mk_fmt(16.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING),
    ) else {
        return;
    };

    let init_dpi = unsafe {
        let d = if !main_hwnd.0.is_null() && IsWindow(main_hwnd).as_bool() {
            GetDpiForWindow(main_hwnd)
        } else {
            0
        };
        if d > 0 { d as f32 } else { 96.0 }
    };
    let init_scale = (init_dpi / 96.0).max(1.0);
    let work = unsafe {
        let hmon = if !main_hwnd.0.is_null() && IsWindow(main_hwnd).as_bool() {
            MonitorFromWindow(main_hwnd, MONITOR_DEFAULTTONEAREST)
        } else {
            MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTONEAREST)
        };
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: GetSystemMetrics(SM_CXSCREEN).max(900),
                bottom: GetSystemMetrics(SM_CYSCREEN).max(640),
            }
        }
    };
    let work_w = (work.right - work.left).max(800);
    let work_h = (work.bottom - work.top).max(600);
    // Scale 960x620 DIP minimum by monitor DPI so the 878-DIP toolbar is never cut off on HiDPI!
    let max_w = (work_w - 48).max(640);
    let max_h = (work_h - 48).max(480);
    let min_w = ((960.0 * init_scale).round() as i32).min(max_w);
    let min_h = ((620.0 * init_scale).round() as i32).min(max_h);
    let want_w = (img.width as i32) + ((80.0 * init_scale).round() as i32);
    let want_h = (img.height as i32) + ((170.0 * init_scale).round() as i32);
    let win_w = want_w.clamp(min_w, max_w);
    let win_h = want_h.clamp(min_h, max_h);
    let wx = work.left + (work_w - win_w) / 2;
    let wy = work.top + (work_h - win_h) / 2;

    let st = Box::new(EditorState {
        hwnd: HWND::default(),
        main_hwnd,
        img,
        layers,
        undo_stack: Vec::new(),
        redo_stack: Vec::new(),
        tool: ShotTool::Arrow,
        color_idx: 0,
        stroke: 4.0,
        frame_preset,
        next_step,
        selected_layer: None,
        editing_text: None,
        dragging: false,
        drag_start: (0.0, 0.0),
        drag_cur: (0.0, 0.0),
        active_pen: Vec::new(),
        zoom: 1.0,
        pan_x: 0.0,
        pan_y: 0.0,
        toast: "Слои: V Выбор • A Стрелка • R Рамка • N Шаг • T Текст • B Блюр • Ctrl+C Копировать".to_string(),
        factory,
        target: None,
        strip: None,
        legacy: std::env::var("RUST_EXPLORER_RENDERER").as_deref() == Ok("auto"),
        base_bitmap: None,
        bitmap_dirty: true,
        small_fmt,
        center_fmt,
        step_fmt,
        text_layer_fmt,
        b_bg: None,
        b_bar: None,
        b_pill: None,
        b_soft: None,
        b_border: None,
        b_text: None,
        b_muted: None,
        b_accent: None,
        b_dim: None,
        hits: Vec::with_capacity(64),
        width: win_w as u32,
        height: win_h as u32,
        dpi: init_dpi,
        utf16_buf: Vec::with_capacity(256),
    });
    let ptr = Box::into_raw(st);

    if let Ok(hwnd) = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            cls,
            w!("Rust Shot — Редактор со слоями"),
            WS_OVERLAPPEDWINDOW,
            wx,
            wy,
            win_w,
            win_h,
            None,
            None,
            instance,
            None,
        )
    } {
        unsafe {
            (*ptr).hwnd = hwnd;
            let d = GetDpiForWindow(hwnd);
            if d > 0 {
                (*ptr).dpi = d as f32;
            }
            let mut rc = RECT::default();
            if GetClientRect(hwnd, &mut rc).is_ok() {
                (*ptr).width = (rc.right - rc.left).max(1) as u32;
                (*ptr).height = (rc.bottom - rc.top).max(1) as u32;
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
            let dark: BOOL = TRUE;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const _ as *const c_void,
                4,
            );
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        crate::shot::overlay::force_foreground_window(hwnd, false);
    } else {
        unsafe {
            let _ = Box::from_raw(ptr);
        }
    }
}

impl EditorState {
    fn scale(&self) -> f32 {
        (self.dpi / 96.0).max(1.0)
    }

    fn log_w(&self) -> f32 {
        self.width as f32 / self.scale()
    }

    fn log_h(&self) -> f32 {
        self.height as f32 / self.scale()
    }

    fn canvas_origin(&self) -> (f32, f32) {
        let cw = self.log_w();
        let ch = (self.log_h() - TOOLBAR_H - STATUS_H).max(60.0);
        let iw = self.img.width as f32 * self.zoom;
        let ih = self.img.height as f32 * self.zoom;
        let ox = ((cw - iw) * 0.5).max(16.0) + self.pan_x;
        let oy = TOOLBAR_H + ((ch - ih) * 0.5).max(16.0) + self.pan_y;
        (ox, oy)
    }

    fn screen_to_img(&self, sx: f32, sy: f32) -> (f32, f32) {
        let (ox, oy) = self.canvas_origin();
        ((sx - ox) / self.zoom, (sy - oy) / self.zoom)
    }

    fn push_undo(&mut self) {
        self.undo_stack.push(EditorSnapshot {
            pixels: super::capture::PixelChange::Layers,
            layers: self.layers.clone(),
            next_step: self.next_step,
        });
        if self.undo_stack.len() > 24 {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    fn undo(&mut self) {
        if let Some(mut item) = self.undo_stack.pop() {
            item.pixels.swap(&mut self.img);
            std::mem::swap(&mut self.layers, &mut item.layers);
            std::mem::swap(&mut self.next_step, &mut item.next_step);
            self.redo_stack.push(item);
            self.selected_layer = None;
            self.editing_text = None;
            self.bitmap_dirty = true;
            self.toast = "Отменено (Undo)".to_string();
        }
    }

    fn redo(&mut self) {
        if let Some(mut item) = self.redo_stack.pop() {
            item.pixels.swap(&mut self.img);
            std::mem::swap(&mut self.layers, &mut item.layers);
            std::mem::swap(&mut self.next_step, &mut item.next_step);
            self.undo_stack.push(item);
            self.selected_layer = None;
            self.editing_text = None;
            self.bitmap_dirty = true;
            self.toast = "Повторено (Redo)".to_string();
        }
    }

    fn ensure_target(&mut self) -> Result<()> {
        if self.strip.as_ref().is_some_and(|s| s.width < self.width) {
            self.base_bitmap = None;
            self.strip = None;
            self.target = None;
        }
        if self.target.is_none() {
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: self.dpi,
                dpiY: self.dpi,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U { width: self.width.max(1), height: self.height.max(1) },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            let band = if self.legacy { None } else {
                crate::strip::Strip::new(&self.factory, &rt_props, self.width.max(1).next_multiple_of(512), 128).ok()
            };
            let rt: ID2D1RenderTarget = if let Some((strip, target)) = band {
                self.strip = Some(strip);
                target
            } else {
                crate::graphics::hwnd_target(&self.factory, &rt_props, &hwnd_props)?.cast()?
            };
            let base: ID2D1RenderTarget = rt.cast()?;
            let mk = |r, g, b, a| -> Result<ID2D1SolidColorBrush> {
                unsafe { base.CreateSolidColorBrush(&D2D1_COLOR_F { r, g, b, a }, None) }
            };
            self.b_bg = Some(mk(0.08, 0.09, 0.12, 1.0)?);
            self.b_bar = Some(mk(0.11, 0.12, 0.17, 1.0)?);
            self.b_pill = Some(mk(0.17, 0.19, 0.25, 1.0)?);
            self.b_soft = Some(mk(0.24, 0.42, 0.72, 0.45)?);
            self.b_border = Some(mk(1.0, 1.0, 1.0, 0.14)?);
            self.b_text = Some(mk(0.95, 0.96, 1.0, 1.0)?);
            self.b_muted = Some(mk(0.65, 0.70, 0.80, 1.0)?);
            self.b_accent = Some(mk(0.35, 0.68, 1.0, 1.0)?);
            self.b_dim = Some(mk(0.0, 0.0, 0.0, 0.56)?);
            self.target = Some(rt);
            self.bitmap_dirty = true;
        }
        if self.bitmap_dirty && self.strip.is_none() {
            if let Some(ref rt) = self.target {
                let base: ID2D1RenderTarget = rt.cast()?;
                let props = D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_IGNORE,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                };
                self.base_bitmap = unsafe {
                    base.CreateBitmap(
                        D2D_SIZE_U { width: self.img.width, height: self.img.height },
                        Some(self.img.bgra.as_ptr() as *const c_void),
                        self.img.width * 4,
                        &props,
                    )
                    .ok()
                };
                self.bitmap_dirty = false;
            }
        }
        Ok(())
    }

    fn draw_str(&mut self, rt: &ID2D1RenderTarget, text: &str, fmt: &IDWriteTextFormat, rect: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
        self.utf16_buf.clear();
        self.utf16_buf.extend(text.encode_utf16());
        unsafe {
            rt.DrawText(&self.utf16_buf, fmt, &rect, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    /// Renders all vector layers onto ANY `ID2D1RenderTarget` (used for both live Overlay/Editor & WIC PNG Export!).
    pub fn draw_layers_onto(
        rt: &ID2D1RenderTarget,
        img_w: f32,
        img_h: f32,
        ox: f32,
        oy: f32,
        zoom: f32,
        layers: &[ShotLayer],
        selected: Option<usize>,
        step_fmt: &IDWriteTextFormat,
        text_fmt: &IDWriteTextFormat,
    ) {
        let dim = unsafe { rt.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.56 }, None).ok() };
        let shadow = unsafe { rt.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.45 }, None).ok() };
        let white = unsafe { rt.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None).ok() };
        let pill_bg = unsafe { rt.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.08, g: 0.09, b: 0.13, a: 0.88 }, None).ok() };
        let sel_brush = unsafe { rt.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.35, g: 0.78, b: 1.0, a: 0.95 }, None).ok() };

        let tx = |x: f32| ox + x * zoom;
        let ty = |y: f32| oy + y * zoom;

        for (idx, layer) in layers.iter().enumerate() {
            let Ok(brush) = (unsafe { rt.CreateSolidColorBrush(&layer.color, None) }) else {
                continue;
            };
            let sw = (layer.stroke * zoom).max(1.5);
            match &layer.kind {
                LayerKind::Line { x0, y0, x1, y1 } => unsafe {
                    rt.DrawLine(
                        D2D_POINT_2F { x: tx(*x0), y: ty(*y0) },
                        D2D_POINT_2F { x: tx(*x1), y: ty(*y1) },
                        &brush,
                        sw,
                        None,
                    );
                },
                LayerKind::Arrow { x0, y0, x1, y1 } => unsafe {
                    let p0 = D2D_POINT_2F { x: tx(*x0), y: ty(*y0) };
                    let p1 = D2D_POINT_2F { x: tx(*x1), y: ty(*y1) };
                    let ang = (p1.y - p0.y).atan2(p1.x - p0.x);
                    let head = (14.0 + sw * 2.4).min(40.0);
                    let a1 = ang + 2.68;
                    let a2 = ang - 2.68;
                    let q1 = D2D_POINT_2F { x: p1.x + head * a1.cos(), y: p1.y + head * a1.sin() };
                    let q2 = D2D_POINT_2F { x: p1.x + head * a2.cos(), y: p1.y + head * a2.sin() };
                    // ShareX-style contrast shadow so arrows pop on both white & dark screens
                    if let Some(ref sh) = shadow {
                        rt.DrawLine(
                            D2D_POINT_2F { x: p0.x + 1.5, y: p0.y + 1.5 },
                            D2D_POINT_2F { x: p1.x + 1.5, y: p1.y + 1.5 },
                            sh,
                            sw + 1.5,
                            None,
                        );
                    }
                    rt.DrawLine(p0, p1, &brush, sw, None);
                    rt.DrawLine(p1, q1, &brush, sw, None);
                    rt.DrawLine(p1, q2, &brush, sw, None);
                    rt.DrawLine(q1, q2, &brush, sw * 0.85, None);
                },
                LayerKind::Rect { x0, y0, x1, y1 } => unsafe {
                    let r = D2D_RECT_F {
                        left: tx(x0.min(*x1)),
                        top: ty(y0.min(*y1)),
                        right: tx(x0.max(*x1)),
                        bottom: ty(y0.max(*y1)),
                    };
                    if let Some(ref sh) = shadow {
                        let sr = D2D_RECT_F { left: r.left + 1.5, top: r.top + 1.5, right: r.right + 1.5, bottom: r.bottom + 1.5 };
                        rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: sr, radiusX: 4.0 * zoom, radiusY: 4.0 * zoom }, sh, sw + 1.0, None);
                    }
                    rt.DrawRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: r, radiusX: 4.0 * zoom, radiusY: 4.0 * zoom },
                        &brush,
                        sw,
                        None,
                    );
                },
                LayerKind::Oval { x0, y0, x1, y1 } => unsafe {
                    let cx = tx((*x0 + *x1) * 0.5);
                    let cy = ty((*y0 + *y1) * 0.5);
                    let rx = ((x1 - x0).abs() * 0.5 * zoom).max(1.0);
                    let ry = ((y1 - y0).abs() * 0.5 * zoom).max(1.0);
                    rt.DrawEllipse(
                        &D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: rx, radiusY: ry },
                        &brush,
                        sw,
                        None,
                    );
                },
                LayerKind::Pen { points, is_marker } => {
                    let pen_brush = if *is_marker {
                        let mut c = layer.color;
                        c.a = 0.36;
                        unsafe { rt.CreateSolidColorBrush(&c, None).unwrap_or(brush.clone()) }
                    } else {
                        brush.clone()
                    };
                    let pw = if *is_marker { sw * 3.8 } else { sw };
                    for win in points.windows(2) {
                        unsafe {
                            rt.DrawLine(
                                D2D_POINT_2F { x: tx(win[0].0), y: ty(win[0].1) },
                                D2D_POINT_2F { x: tx(win[1].0), y: ty(win[1].1) },
                                &pen_brush,
                                pw,
                                None,
                            );
                        }
                    }
                }
                LayerKind::Step { x, y, num } => {
                    let rad = 14.0 * zoom;
                    let cx = tx(*x);
                    let cy = ty(*y);
                    unsafe {
                        rt.FillEllipse(
                            &D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: rad, radiusY: rad },
                            &brush,
                        );
                        if let Some(ref wbr) = white {
                            rt.DrawEllipse(
                                &D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: rad, radiusY: rad },
                                wbr,
                                1.6 * zoom,
                                None,
                            );
                            let s: Vec<u16> = format!("{}", num).encode_utf16().collect();
                            rt.DrawText(
                                &s,
                                step_fmt,
                                &D2D_RECT_F { left: cx - rad, top: cy - rad, right: cx + rad, bottom: cy + rad },
                                wbr,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                DWRITE_MEASURING_MODE_NATURAL,
                            );
                        }
                    }
                }
                LayerKind::Text { x, y, text } => {
                    let display = if text.is_empty() { "Текст..." } else { text.as_str() };
                    let tw = (display.chars().count().max(3) as f32 * 9.5 + 22.0) * zoom;
                    let th = 28.0 * zoom;
                    let r = D2D_RECT_F { left: tx(*x), top: ty(*y), right: tx(*x) + tw, bottom: ty(*y) + th };
                    unsafe {
                        if let Some(ref bg) = pill_bg {
                            rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 6.0 * zoom, radiusY: 6.0 * zoom }, bg);
                        }
                        rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 6.0 * zoom, radiusY: 6.0 * zoom }, &brush, 1.4 * zoom, None);
                        let wide: Vec<u16> = display.encode_utf16().collect();
                        rt.DrawText(
                            &wide,
                            text_fmt,
                            &D2D_RECT_F { left: r.left + 8.0 * zoom, top: r.top, right: r.right - 6.0 * zoom, bottom: r.bottom },
                            &brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                }
                LayerKind::Focus { x0, y0, x1, y1 } => {
                    if let Some(ref dbr) = dim {
                        let lx = tx(x0.min(*x1));
                        let rx = tx(x0.max(*x1));
                        let ty0 = ty(y0.min(*y1));
                        let by0 = ty(y0.max(*y1));
                        let il = ox;
                        let it = oy;
                        let ir = ox + img_w * zoom;
                        let ib = oy + img_h * zoom;
                        unsafe {
                            rt.FillRectangle(&D2D_RECT_F { left: il, top: it, right: ir, bottom: ty0.max(it) }, dbr);
                            rt.FillRectangle(&D2D_RECT_F { left: il, top: by0.min(ib), right: ir, bottom: ib }, dbr);
                            rt.FillRectangle(&D2D_RECT_F { left: il, top: ty0.max(it), right: lx.max(il), bottom: by0.min(ib) }, dbr);
                            rt.FillRectangle(&D2D_RECT_F { left: rx.min(ir), top: ty0.max(it), right: ir, bottom: by0.min(ib) }, dbr);
                            rt.DrawRectangle(&D2D_RECT_F { left: lx, top: ty0, right: rx, bottom: by0 }, &brush, 1.5 * zoom, None);
                        }
                    }
                }
            }

            if selected == Some(idx) {
                if let Some(ref sb) = sel_brush {
                    let (bl, bt, br, bb) = layer.bounds();
                    let l = tx(bl);
                    let t = ty(bt);
                    let r = tx(br);
                    let b = ty(bb);
                    unsafe {
                        rt.DrawRectangle(&D2D_RECT_F { left: l, top: t, right: r, bottom: b }, sb, 1.5, None);
                        // ShareX-style corner handles
                        for (hx, hy) in [(l, t), (r, t), (l, b), (r, b)] {
                            rt.FillRectangle(
                                &D2D_RECT_F { left: hx - 3.5, top: hy - 3.5, right: hx + 3.5, bottom: hy + 3.5 },
                                sb,
                            );
                        }
                    }
                }
            }
        }
    }

    /// Bakes base image + all Direct2D vector layers at 1:1 native pixels via WIC Bitmap RenderTarget!
    fn flatten_to_image(&self) -> CapturedImage {
        flatten_layers_to_image(&self.factory, &self.img, &self.layers, &self.step_fmt, &self.text_layer_fmt)
    }

    fn export_image(&self) -> (CapturedImage, bool) {
        let flat = self.flatten_to_image();
        flat.apply_frame_preset(self.frame_preset)
    }
}

/// Composite vector layers in native coordinates, retaining one band of scratch pixels.
fn flatten_in_strips(
    factory: &ID2D1Factory,
    img: &CapturedImage,
    layers: &[ShotLayer],
    step_fmt: &IDWriteTextFormat,
    text_fmt: &IDWriteTextFormat,
) -> Result<CapturedImage> {
    use crate::strip::Strip;
    let props = D2D1_RENDER_TARGET_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96., dpiY: 96., ..Default::default()
    };
    let (strip, rt) = Strip::new(factory, &props, img.width, img.height.min(128))?;
    let stride = img.width as usize * 4;
    let mut out = vec![0; img.bgra.len()];
    for y in (0..img.height).step_by(strip.height as usize) {
        let rows = strip.height.min(img.height - y);
        strip.background(&img.bgra, y, rows)?;
        Strip::position(&rt, y as f32);
        unsafe { rt.BeginDraw(); }
        EditorState::draw_layers_onto(&rt, img.width as f32, img.height as f32,
            0., 0., 1., layers, None, step_fmt, text_fmt);
        unsafe { rt.EndDraw(None, None)?; }
        strip.read_rows(&mut out[y as usize * stride..(y + rows) as usize * stride])?;
    }
    for pixel in out.chunks_exact_mut(4) { pixel[3] = 255; }
    Ok(CapturedImage { width: img.width, height: img.height, bgra: out.into() })
}

#[test]
fn annotated_export_preserves_pixels_across_strips() -> Result<()> {
    let _apartment = super::ImagingApartment::enter();
    let factory: ID2D1Factory = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
    let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
    let font = unsafe {
        dw.CreateTextFormat(w!("Segoe UI"), None, DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, 12., w!("en-us"))?
    };
    let img = CapturedImage { width: 64, height: 259, bgra: [12, 72, 131, 255].repeat(64*259).into() };
    let line = ShotLayer {
        kind: LayerKind::Line { x0: 24., y0: 2., x1: 24., y1: 258. },
        color: D2D1_COLOR_F { r: 1., g: 0., b: 0., a: 1. },
        stroke: 6.,
    };
    let out = flatten_in_strips(&factory, &img, &[line], &font, &font)?;
    for y in [127, 128, 255, 256, 257] {
        assert_eq!(out.pixel_rgb(24, y), (255,0,0));
        assert_eq!(out.pixel_rgb(41, y), (131,72,12));
        assert_eq!(img.pixel_rgb(24, y), (131,72,12));
    }
    Ok(())
}

pub fn flatten_layers_to_image(
    factory: &ID2D1Factory,
    img: &CapturedImage,
    layers: &[ShotLayer],
    step_fmt: &IDWriteTextFormat,
    text_fmt: &IDWriteTextFormat,
) -> CapturedImage {
    if layers.is_empty() {
        return img.clone();
    }
    unsafe {
        let _apartment = super::ImagingApartment::enter();
        if let Ok(rendered) = flatten_in_strips(factory, img, layers, step_fmt, text_fmt) {
            return rendered;
        }
        // Keep the previous full-frame export as a compatibility fallback.
        let Ok(wic) = CoCreateInstance::<_, IWICImagingFactory>(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) else {
            return img.clone();
        };
        let Ok(wic_bmp) = wic.CreateBitmap(img.width, img.height, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad) else {
            return img.clone();
        };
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
        let Ok(rt) = factory.CreateWicBitmapRenderTarget(&wic_bmp, &rt_props) else {
            return img.clone();
        };
        let bmp_props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        if let Ok(base_bmp) = rt.CreateBitmap(
            D2D_SIZE_U { width: img.width, height: img.height },
            Some(img.bgra.as_ptr() as *const c_void),
            img.width * 4,
            &bmp_props,
        ) {
            rt.BeginDraw();
            rt.DrawBitmap(
                &base_bmp,
                Some(&D2D_RECT_F { left: 0.0, top: 0.0, right: img.width as f32, bottom: img.height as f32 }),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                None,
            );
            EditorState::draw_layers_onto(
                &rt,
                img.width as f32,
                img.height as f32,
                0.0,
                0.0,
                1.0,
                layers,
                None,
                step_fmt,
                text_fmt,
            );
            let _ = rt.EndDraw(None, None);
        }
        let mut out = vec![0u8; (img.width * img.height * 4) as usize];
        let rc = WICRect {
            X: 0,
            Y: 0,
            Width: img.width as i32,
            Height: img.height as i32,
        };
        if wic_bmp.CopyPixels(&rc, img.width * 4, &mut out).is_ok() {
            for px in out.chunks_exact_mut(4) {
                px[3] = 255;
            }
            return CapturedImage {
                width: img.width,
                height: img.height,
                bgra: out.into(),
            };
        }
    }
    img.clone()
}

pub fn draw_shot_layers(
    rt: &ID2D1RenderTarget,
    img_w: f32,
    img_h: f32,
    ox: f32,
    oy: f32,
    zoom: f32,
    layers: &[ShotLayer],
    selected: Option<usize>,
    step_fmt: &IDWriteTextFormat,
    text_fmt: &IDWriteTextFormat,
) {
    EditorState::draw_layers_onto(rt, img_w, img_h, ox, oy, zoom, layers, selected, step_fmt, text_fmt);
}

impl EditorState {

    fn render(&mut self) -> Result<()> {
        self.hits.clear();
        self.ensure_target()?;
        if let Some(strip) = self.strip.take() {
            let result = (|| -> Result<()> {
                let dc = crate::strip::WindowDc::new(self.hwnd)?;
                for y in (0..self.height).step_by(strip.height as usize) {
                    let top = y as f32 * 96. / self.dpi;
                    let bottom = (y + strip.height) as f32 * 96. / self.dpi;
                    crate::strip::Strip::position(self.target.as_ref().unwrap(), top);
                    let region = self.upload_visible_rows(top, bottom)?;
                    self.paint(region)?;
                    strip.present(dc.1, y, self.height - y)?;
                }
                Ok(())
            })();
            if result.is_ok() {
                self.strip = Some(strip);
                return result;
            }
            self.target = None;
            self.base_bitmap = None;
            self.legacy = true;
            self.ensure_target()?;
        }
        self.paint(Some((0, self.img.height)))
    }

    // Sample one extra pixel on each side so bilinear zoom has the
    // same neighbours on both sides of a strip boundary.
    fn upload_visible_rows(&mut self, top: f32, bottom: f32) -> Result<Option<(u32, u32)>> {
        let (_, oy) = self.canvas_origin();
        let start = (((top - oy) / self.zoom).floor() as u32).saturating_sub(1);
        let end = (((bottom - oy) / self.zoom).ceil() as u32).saturating_add(1).min(self.img.height);
        if start >= end { return Ok(None); }
        let width = self.img.width;
        let height = end - start;
        if self.base_bitmap.as_ref().is_none_or(|b| {
            let size = unsafe { b.GetPixelSize() };
            size.width != width || size.height < height
        }) {
            let props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                dpiX: 96., dpiY: 96.,
            };
            let size = D2D_SIZE_U { width, height: height.next_multiple_of(32) };
            self.base_bitmap = Some(unsafe { self.target.as_ref().unwrap().CreateBitmap(size, None, 0, &props)? });
        }
        let rows = D2D_RECT_U { left: 0, top: 0, right: width, bottom: height };
        let offset = start as usize * width as usize * 4;
        unsafe {
            self.base_bitmap.as_ref().unwrap().CopyFromMemory(Some(&rows),
                self.img.bgra[offset..].as_ptr().cast(), width * 4)?;
        }
        Ok(Some((start, end)))
    }

    fn paint(&mut self, region: Option<(u32, u32)>) -> Result<()> {
        self.hits.clear();
        let target = self.target.as_ref().unwrap().clone();
        let base_rt = target.clone();
        let w = self.log_w();
        let h = self.log_h();

        let b_bg = self.b_bg.as_ref().unwrap().clone();
        let b_bar = self.b_bar.as_ref().unwrap().clone();
        let b_pill = self.b_pill.as_ref().unwrap().clone();
        let b_soft = self.b_soft.as_ref().unwrap().clone();
        let b_border = self.b_border.as_ref().unwrap().clone();
        let b_text = self.b_text.as_ref().unwrap().clone();
        let b_muted = self.b_muted.as_ref().unwrap().clone();
        let b_accent = self.b_accent.as_ref().unwrap().clone();

        let small_fmt = self.small_fmt.clone();
        let center_fmt = self.center_fmt.clone();
        let step_fmt = self.step_fmt.clone();
        let text_layer_fmt = self.text_layer_fmt.clone();

        let (ox, oy) = self.canvas_origin();
        let iw = self.img.width as f32 * self.zoom;
        let ih = self.img.height as f32 * self.zoom;

        unsafe {
            target.BeginDraw();
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, &b_bg);

            // Canvas area with clipping
            target.PushAxisAlignedClip(
                &D2D_RECT_F { left: 0.0, top: TOOLBAR_H, right: w, bottom: h - STATUS_H },
                D2D1_ANTIALIAS_MODE_ALIASED,
            );
            {
                if self.frame_preset != FramePreset::None {
                    let fpad = (22.0 * self.zoom).max(8.0);
                    let fr = D2D_RECT_F {
                        left: ox - fpad,
                        top: oy - fpad * 0.88,
                        right: ox + iw + fpad,
                        bottom: oy + ih + fpad * 1.12,
                    };
                    let fcol = match self.frame_preset {
                        FramePreset::Ocean => D2D1_COLOR_F { r: 0.09, g: 0.44, b: 0.72, a: 0.92 },
                        FramePreset::Mint => D2D1_COLOR_F { r: 0.11, g: 0.68, b: 0.54, a: 0.92 },
                        FramePreset::Sunset => D2D1_COLOR_F { r: 0.96, g: 0.42, b: 0.36, a: 0.92 },
                        FramePreset::Graphite => D2D1_COLOR_F { r: 0.15, g: 0.18, b: 0.23, a: 0.95 },
                        FramePreset::Shadow | FramePreset::None => D2D1_COLOR_F { r: 0.94, g: 0.96, b: 0.99, a: 0.14 },
                    };
                    if let Ok(fbr) = base_rt.CreateSolidColorBrush(&fcol, None) {
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: fr, radiusX: 12.0 * self.zoom, radiusY: 12.0 * self.zoom },
                            &fbr,
                        );
                    }
                    if let Ok(shbr) = base_rt.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.38 }, None) {
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F { left: ox - 2.0, top: oy + 4.0, right: ox + iw + 2.0, bottom: oy + ih + 8.0 },
                                radiusX: 8.0 * self.zoom,
                                radiusY: 8.0 * self.zoom,
                            },
                            &shbr,
                        );
                    }
                }
                if let (Some(bmp), Some((first, end))) = (&self.base_bitmap, region) {
                    let src = D2D_RECT_F { left: 0., top: 0., right: self.img.width as f32, bottom: (end - first) as f32 };
                    let dst = D2D_RECT_F { left: ox, top: oy + first as f32 * self.zoom,
                        right: ox + iw, bottom: oy + end as f32 * self.zoom };
                    target.DrawBitmap(bmp, Some(&dst), 1., D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, Some(&src));
                }
                target.DrawRectangle(
                    &D2D_RECT_F { left: ox - 0.5, top: oy - 0.5, right: ox + iw + 0.5, bottom: oy + ih + 0.5 },
                    &b_border,
                    1.0,
                    None,
                );
            }

            Self::draw_layers_onto(
                &base_rt,
                self.img.width as f32,
                self.img.height as f32,
                ox,
                oy,
                self.zoom,
                &self.layers,
                self.selected_layer,
                &step_fmt,
                &text_layer_fmt,
            );

            // Live drag preview
            if self.dragging {
                let (x0, y0) = self.drag_start;
                let (x1, y1) = self.drag_cur;
                let preview = match self.tool {
                    ShotTool::Arrow => Some(LayerKind::Arrow { x0, y0, x1, y1 }),
                    ShotTool::Line => Some(LayerKind::Line { x0, y0, x1, y1 }),
                    ShotTool::Rect | ShotTool::Blur | ShotTool::Crop => Some(LayerKind::Rect { x0, y0, x1, y1 }),
                    ShotTool::Oval => Some(LayerKind::Oval { x0, y0, x1, y1 }),
                    ShotTool::Focus => Some(LayerKind::Focus { x0, y0, x1, y1 }),
                    ShotTool::Pen => Some(LayerKind::Pen { points: self.active_pen.clone(), is_marker: false }),
                    ShotTool::Marker => Some(LayerKind::Pen { points: self.active_pen.clone(), is_marker: true }),
                    _ => None,
                };
                if let Some(kind) = preview {
                    let prev_layer = ShotLayer {
                        kind,
                        color: PALETTE[self.color_idx],
                        stroke: self.stroke,
                    };
                    Self::draw_layers_onto(
                        &base_rt,
                        self.img.width as f32,
                        self.img.height as f32,
                        ox,
                        oy,
                        self.zoom,
                        &[prev_layer],
                        None,
                        &step_fmt,
                        &text_layer_fmt,
                    );
                }
            }
            target.PopAxisAlignedClip();

            // Top Toolbar Background
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: TOOLBAR_H }, &b_bar);
            target.DrawLine(D2D_POINT_2F { x: 0.0, y: TOOLBAR_H }, D2D_POINT_2F { x: w, y: TOOLBAR_H }, &b_border, 1.0, None);
        }

        // Row 1: Vector Tools
        let tools: [(&str, ShotTool, f32); 12] = [
            ("Выбор", ShotTool::Select, 56.0),
            ("Стрелка", ShotTool::Arrow, 66.0),
            ("Линия", ShotTool::Line, 54.0),
            ("Рамка", ShotTool::Rect, 56.0),
            ("Овал", ShotTool::Oval, 50.0),
            ("Перо", ShotTool::Pen, 48.0),
            ("Маркер", ShotTool::Marker, 60.0),
            ("Шаг ①", ShotTool::Step, 58.0),
            ("Текст", ShotTool::Text, 52.0),
            ("Фокус", ShotTool::Focus, 56.0),
            ("Блюр", ShotTool::Blur, 50.0),
            ("Обрезка", ShotTool::Crop, 64.0),
        ];
        let mut tx = 10.0;
        for (lbl, t, bw) in tools {
            let r = D2D_RECT_F { left: tx, top: 8.0, right: tx + bw, bottom: 36.0 };
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 7.0, radiusY: 7.0 }, if self.tool == t { &b_soft } else { &b_pill });
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 7.0, radiusY: 7.0 }, if self.tool == t { &b_accent } else { &b_border }, 1.0, None);
            }
            self.draw_str(&base_rt, lbl, &center_fmt, r, &b_text);
            self.hits.push(EdHit { left: r.left, top: r.top, right: r.right, bottom: r.bottom, action: EdAction::Tool(t) });
            tx += bw + 5.0;
        }

        // Row 2: Colors + Stroke + Undo/Redo/Delete + Export Actions
        let mut cx = 10.0;
        for (i, col) in PALETTE.iter().enumerate() {
            let r = D2D_RECT_F { left: cx, top: 46.0, right: cx + 22.0, bottom: 68.0 };
            if let Ok(cbr) = unsafe { base_rt.CreateSolidColorBrush(col, None) } {
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 11.0, radiusY: 11.0 }, &cbr);
                    if self.color_idx == i {
                        target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 11.0, radiusY: 11.0 }, &b_text, 2.0, None);
                    }
                }
            }
            self.hits.push(EdHit { left: r.left, top: r.top, right: r.right, bottom: r.bottom, action: EdAction::Color(i) });
            cx += 26.0;
        }
        cx += 8.0;

        for (lbl, sz) in [("S", 2.0f32), ("M", 4.0), ("L", 7.0)] {
            let r = D2D_RECT_F { left: cx, top: 44.0, right: cx + 28.0, bottom: 70.0 };
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 6.0, radiusY: 6.0 }, if (self.stroke - sz).abs() < 0.5 { &b_soft } else { &b_pill });
            }
            self.draw_str(&base_rt, lbl, &center_fmt, r, &b_text);
            self.hits.push(EdHit { left: r.left, top: r.top, right: r.right, bottom: r.bottom, action: EdAction::Stroke(sz) });
            cx += 32.0;
        }
        cx += 8.0;

        let frame_lbl = self.frame_preset.short_btn();
        let actions: [(&str, EdAction, f32, bool); 9] = [
            ("↶", EdAction::Undo, 28.0, false),
            ("↷", EdAction::Redo, 28.0, false),
            ("Удал.", EdAction::DeleteSel, 46.0, false),
            (frame_lbl, EdAction::CycleFrame, 76.0, self.frame_preset != FramePreset::None),
            ("Копировать", EdAction::Copy, 82.0, true),
            ("Сохранить", EdAction::Save, 78.0, true),
            ("Закрепить", EdAction::Pin, 74.0, false),
            ("OCR", EdAction::Ocr, 48.0, false),
            ("Папка", EdAction::OpenLib, 52.0, false),
        ];
        for (lbl, act, bw, accent) in actions {
            let r = D2D_RECT_F { left: cx, top: 44.0, right: cx + bw, bottom: 70.0 };
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 7.0, radiusY: 7.0 }, if accent { &b_soft } else { &b_pill });
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 7.0, radiusY: 7.0 }, if accent { &b_accent } else { &b_border }, 1.0, None);
            }
            self.draw_str(&base_rt, lbl, &center_fmt, r, &b_text);
            self.hits.push(EdHit { left: r.left, top: r.top, right: r.right, bottom: r.bottom, action: act });
            cx += bw + 4.0;
        }

        // Status Bar
        unsafe {
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: h - STATUS_H, right: w, bottom: h }, &b_bar);
            target.DrawLine(D2D_POINT_2F { x: 0.0, y: h - STATUS_H }, D2D_POINT_2F { x: w, y: h - STATUS_H }, &b_border, 1.0, None);
        }
        let status_txt = format!(
            "{}×{} px  •  Слоёв: {}  •  Масштаб: {:.0}%  •  {}",
            self.img.width,
            self.img.height,
            self.layers.len(),
            self.zoom * 100.0,
            self.toast
        );
        self.draw_str(&base_rt, &status_txt, &small_fmt, D2D_RECT_F { left: 12.0, top: h - STATUS_H, right: w - 12.0, bottom: h }, &b_muted);

        let result = unsafe { target.EndDraw(None, None) };
        if result.is_err() {
            self.target = None;
            self.base_bitmap = None;
        }
        result
    }
}

unsafe extern "system" fn editor_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut EditorState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            if new_dpi > 0 {
                st.dpi = new_dpi as f32;
                if let Some(ref rt) = st.target {
                    rt.SetDpi(st.dpi, st.dpi);
                }
            }
            if lparam.0 != 0 {
                let rc = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    rc.left,
                    rc.top,
                    rc.right - rc.left,
                    rc.bottom - rc.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            st.dragging = false;
            st.active_pen.clear();
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_SIZE => {
            st.width = (lparam.0 & 0xFFFF).max(1) as u32;
            st.height = ((lparam.0 >> 16) & 0xFFFF).max(1) as u32;
            if let Some(ref rt) = st.target {
                if let Ok(window) = rt.cast::<ID2D1HwndRenderTarget>() {
                    let _ = window.Resize(&D2D_SIZE_U { width: st.width, height: st.height });
                }
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_APP_OCR_DONE => {
            if lparam.0 != 0 {
                let res = *Box::from_raw(lparam.0 as *mut std::result::Result<(String, Option<String>), String>);
                match res {
                    Ok((txt, warn)) => {
                        if let Some(wmsg) = warn {
                            st.toast = wmsg;
                        } else if txt.is_empty() {
                            st.toast = "OCR: текст на снимке не найден".to_string();
                        } else {
                            let preview: String = txt.replace('\n', " ").chars().take(55).collect();
                            st.toast = format!("OCR скопирован в буфер: «{}»", preview);
                        }
                    }
                    Err(e) => st.toast = e,
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as f32;
            st.zoom = (st.zoom + if delta > 0.0 { 0.12 } else { -0.12 }).clamp(0.25, 4.0);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let sx = (lparam.0 & 0xFFFF) as i16 as f32 / st.scale();
            let sy = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / st.scale();

            // Check toolbar hits first
            let mut hit_act = None;
            for h in &st.hits {
                if sx >= h.left && sx <= h.right && sy >= h.top && sy <= h.bottom {
                    hit_act = Some(h.action.clone());
                    break;
                }
            }
            if let Some(act) = hit_act {
                st.editing_text = None;
                match act {
                    EdAction::Tool(t) => st.tool = t,
                    EdAction::Color(i) => {
                        st.color_idx = i;
                        if let Some(sel) = st.selected_layer {
                            if let Some(l) = st.layers.get_mut(sel) {
                                l.color = PALETTE[i];
                            }
                        }
                    }
                    EdAction::Stroke(s) => {
                        st.stroke = s;
                        if let Some(sel) = st.selected_layer {
                            if let Some(l) = st.layers.get_mut(sel) {
                                l.stroke = s;
                            }
                        }
                    }
                    EdAction::CycleFrame => {
                        st.frame_preset = st.frame_preset.next();
                        st.toast = format!("Оформление снимка: {}", st.frame_preset.label());
                    }
                    EdAction::Undo => st.undo(),
                    EdAction::Redo => st.redo(),
                    EdAction::DeleteSel => {
                        if let Some(sel) = st.selected_layer.take() {
                            if sel < st.layers.len() {
                                st.push_undo();
                                st.layers.remove(sel);
                            }
                        }
                    }
                    EdAction::Copy => {
                        let (out, has_alpha) = st.export_image();
                        if out.copy_to_clipboard_with_alpha(has_alpha) {
                            st.toast = if has_alpha {
                                "Скопировано в буфер (PNG с прозрачной тенью + DIB)".to_string()
                            } else {
                                "Снимок скопирован в буфер обмена (PNG + DIB, Ctrl+V)".to_string()
                            };
                        }
                    }
                    EdAction::Save => {
                        let (out, _) = st.export_image();
                        let path = next_shot_path("shot", "png");
                        if out.save_png(&path).is_ok() {
                            st.toast = format!("Сохранено: {}", path.file_name().unwrap_or_default().to_string_lossy());
                        } else {
                            st.toast = "Ошибка сохранения PNG".to_string();
                        }
                    }
                    EdAction::Pin => {
                        let (out, _) = st.export_image();
                        let mut rc = RECT::default();
                        let _ = GetWindowRect(hwnd, &mut rc);
                        open_pinned_screenshot(out, rc.left + 40, rc.top + 60);
                        st.toast = "Снимок закреплён поверх всех окон".to_string();
                    }
                    EdAction::Ocr => {
                        let flat = st.flatten_to_image();
                        let h_raw = hwnd.0 as isize;
                        st.toast = "OCR: распознавание текста (Windows)...".to_string();
                        std::thread::spawn(move || {
                            let res = recognize_text_windows_ocr(&flat)
                                .map(|r| (r.text, r.sensitive_warning));
                            let boxed = Box::into_raw(Box::new(res));
                            let h = HWND(h_raw as *mut c_void);
                            if !IsWindow(h).as_bool()
                                || PostMessageW(
                                    h,
                                    WM_APP_OCR_DONE,
                                    WPARAM(0),
                                    LPARAM(boxed as isize),
                                )
                                .is_err()
                            {
                                let _ = Box::from_raw(boxed);
                            }
                        });
                    }
                    EdAction::OpenLib => {
                        let dir = shot_library_root();
                        let _ = std::fs::create_dir_all(&dir);
                        navigate_from_taskbar(st.main_hwnd, dir);
                    }
                }
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }

            // Canvas click
            if sy > TOOLBAR_H && sy < st.log_h() - STATUS_H {
                let (ix, iy) = st.screen_to_img(sx, sy);
                match st.tool {
                    ShotTool::Select => {
                        st.editing_text = None;
                        let mut found = None;
                        for (i, l) in st.layers.iter().enumerate().rev() {
                            let (bl, bt, br, bb) = l.bounds();
                            if ix >= bl && ix <= br && iy >= bt && iy <= bb {
                                found = Some(i);
                                break;
                            }
                        }
                        st.selected_layer = found;
                        if found.is_some() {
                            st.push_undo();
                            st.dragging = true;
                            st.drag_start = (ix, iy);
                            st.drag_cur = (ix, iy);
                            SetCapture(hwnd);
                        }
                    }
                    ShotTool::Step => {
                        st.push_undo();
                        let n = st.next_step;
                        st.next_step += 1;
                        st.layers.push(ShotLayer {
                            kind: LayerKind::Step { x: ix, y: iy, num: n },
                            color: PALETTE[st.color_idx],
                            stroke: st.stroke,
                        });
                        st.selected_layer = Some(st.layers.len() - 1);
                    }
                    ShotTool::Text => {
                        st.push_undo();
                        st.layers.push(ShotLayer {
                            kind: LayerKind::Text { x: ix, y: iy, text: String::new() },
                            color: PALETTE[st.color_idx],
                            stroke: st.stroke,
                        });
                        let idx = st.layers.len() - 1;
                        st.selected_layer = Some(idx);
                        st.editing_text = Some(idx);
                        st.toast = "Печатайте текст (Enter завершает ввод)".to_string();
                    }
                    _ => {
                        st.editing_text = None;
                        st.dragging = true;
                        st.drag_start = (ix, iy);
                        st.drag_cur = (ix, iy);
                        SetCapture(hwnd);
                        if matches!(st.tool, ShotTool::Pen | ShotTool::Marker) {
                            st.active_pen.clear();
                            st.active_pen.push((ix, iy));
                        }
                    }
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if st.dragging {
                let sx = (lparam.0 & 0xFFFF) as i16 as f32 / st.scale();
                let sy = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / st.scale();
                let (ix, iy) = st.screen_to_img(sx, sy);
                if st.tool == ShotTool::Select {
                    if let Some(sel) = st.selected_layer {
                        let dx = ix - st.drag_cur.0;
                        let dy = iy - st.drag_cur.1;
                        if let Some(l) = st.layers.get_mut(sel) {
                            l.translate(dx, dy);
                        }
                    }
                } else if matches!(st.tool, ShotTool::Pen | ShotTool::Marker) {
                    st.active_pen.push((ix, iy));
                }
                st.drag_cur = (ix, iy);
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if st.dragging {
                st.dragging = false;
                let (x0, y0) = st.drag_start;
                let (x1, y1) = st.drag_cur;
                let pen_pts = std::mem::take(&mut st.active_pen);
                let _ = ReleaseCapture();
                let dist = ((x1 - x0).powi(2) + (y1 - y0).powi(2)).sqrt();
                if st.tool != ShotTool::Select && (dist > 4.0 || pen_pts.len() > 2) {
                    st.push_undo();
                    match st.tool {
                        ShotTool::Arrow => st.layers.push(ShotLayer {
                            kind: LayerKind::Arrow { x0, y0, x1, y1 },
                            color: PALETTE[st.color_idx],
                            stroke: st.stroke,
                        }),
                        ShotTool::Line => st.layers.push(ShotLayer {
                            kind: LayerKind::Line { x0, y0, x1, y1 },
                            color: PALETTE[st.color_idx],
                            stroke: st.stroke,
                        }),
                        ShotTool::Rect => st.layers.push(ShotLayer {
                            kind: LayerKind::Rect { x0, y0, x1, y1 },
                            color: PALETTE[st.color_idx],
                            stroke: st.stroke,
                        }),
                        ShotTool::Oval => st.layers.push(ShotLayer {
                            kind: LayerKind::Oval { x0, y0, x1, y1 },
                            color: PALETTE[st.color_idx],
                            stroke: st.stroke,
                        }),
                        ShotTool::Focus => st.layers.push(ShotLayer {
                            kind: LayerKind::Focus { x0, y0, x1, y1 },
                            color: PALETTE[st.color_idx],
                            stroke: st.stroke,
                        }),
                        ShotTool::Pen => st.layers.push(ShotLayer {
                            kind: LayerKind::Pen {
                                points: pen_pts,
                                is_marker: false,
                            },
                            color: PALETTE[st.color_idx],
                            stroke: st.stroke,
                        }),
                        ShotTool::Marker => st.layers.push(ShotLayer {
                            kind: LayerKind::Pen {
                                points: pen_pts,
                                is_marker: true,
                            },
                            color: PALETTE[st.color_idx],
                            stroke: st.stroke,
                        }),
                        ShotTool::Blur => {
                            if let Some(last) = st.undo_stack.last_mut() {
                                last.pixels = super::capture::PixelChange::region(
                                    &st.img, x0 as u32, y0 as u32, x1 as u32, y1 as u32,
                                );
                            }
                            st.img.pixelate_rect(
                                x0.max(0.0) as u32,
                                y0.max(0.0) as u32,
                                x1.max(0.0) as u32,
                                y1.max(0.0) as u32,
                                12,
                            );
                            st.bitmap_dirty = true;
                            st.toast = "Область скрыта пикселизацией".to_string();
                        }
                        ShotTool::Crop => {
                            let lx = x0.min(x1).max(0.0) as u32;
                            let ty = y0.min(y1).max(0.0) as u32;
                            let cw = (x1 - x0).abs().max(16.0) as u32;
                            let ch = (y1 - y0).abs().max(16.0) as u32;
                            if let Some(last) = st.undo_stack.last_mut() {
                                last.pixels = super::capture::PixelChange::Crop(st.img.clone());
                            }
                            st.img = st.img.crop(lx, ty, cw, ch);
                            for l in &mut st.layers {
                                l.translate(-(lx as f32), -(ty as f32));
                            }
                            st.bitmap_dirty = true;
                            st.toast = format!("Обрезано до {}×{}", st.img.width, st.img.height);
                        }
                        _ => {}
                    }
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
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
                let _ = (st,);
                let _ = DestroyWindow(hwnd);
            } else if ctrl && vk == VK_Z.0 {
                st.undo();
                let _ = InvalidateRect(hwnd, None, false);
            } else if ctrl && vk == VK_Y.0 {
                st.redo();
                let _ = InvalidateRect(hwnd, None, false);
            } else if ctrl && vk == VK_C.0 {
                let (out, has_alpha) = st.export_image();
                if out.copy_to_clipboard_with_alpha(has_alpha) {
                    st.toast = "Снимок скопирован в буфер обмена (PNG + DIB, Ctrl+V)".to_string();
                    let _ = InvalidateRect(hwnd, None, false);
                }
            } else if ctrl && vk == VK_S.0 {
                let (out, _) = st.export_image();
                let path = next_shot_path("shot", "png");
                if out.save_png(&path).is_ok() {
                    st.toast = format!("Сохранено: {}", path.file_name().unwrap_or_default().to_string_lossy());
                    let _ = InvalidateRect(hwnd, None, false);
                }
            } else if !ctrl && vk == VK_G.0 {
                st.frame_preset = st.frame_preset.next();
                st.toast = format!("Оформление снимка: {}", st.frame_preset.label());
                let _ = InvalidateRect(hwnd, None, false);
            } else if vk == VK_DELETE.0 || vk == VK_BACK.0 {
                if let Some(sel) = st.selected_layer.take() {
                    if sel < st.layers.len() {
                        st.push_undo();
                        st.layers.remove(sel);
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            } else if !ctrl {
                let next_tool = match vk as u8 as char {
                    'V' => Some(ShotTool::Select),
                    'A' => Some(ShotTool::Arrow),
                    'L' => Some(ShotTool::Line),
                    'R' => Some(ShotTool::Rect),
                    'O' => Some(ShotTool::Oval),
                    'P' => Some(ShotTool::Pen),
                    'H' => Some(ShotTool::Marker),
                    'N' => Some(ShotTool::Step),
                    'T' => Some(ShotTool::Text),
                    'F' => Some(ShotTool::Focus),
                    'B' => Some(ShotTool::Blur),
                    'C' => Some(ShotTool::Crop),
                    _ => None,
                };
                if let Some(t) = next_tool {
                    st.tool = t;
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let _ = st.render();
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_DESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let main = st.main_hwnd;
            drop(Box::from_raw(ptr));
            crate::window::shot_closed(main);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
