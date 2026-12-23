use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, GetUpdateRect, InvalidateRect, MonitorFromPoint, ValidateRect, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetActiveWindow, SetCapture, SetFocus, VK_BACK, VK_C, VK_CONTROL,
    VK_DELETE, VK_ESCAPE, VK_G, VK_RETURN, VK_S, VK_SHIFT, VK_Z,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::punto::copy_text_to_clipboard;
use crate::shot::capture::{
    capture_scrolling_region, capture_overlay, collect_visible_window_rects, format_css_rgb,
    format_hex_rgb, next_shot_path, CapturedImage, FramePreset,
};
use crate::shot::editor::{
    draw_shot_layers, flatten_layers_to_image, open_shot_editor_with_layers_and_frame, LayerKind,
    ShotLayer, ShotTool, PALETTE,
};
use crate::shot::ocr::recognize_text_windows_ocr;
use crate::shot::pin::open_pinned_screenshot;
use crate::shot::recorder::start_screen_recording;
use crate::tray_host::notify_shell_toast;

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
    CycleFrame,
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
    pixels: Option<super::screen::Screen>,
    layers: Vec<ShotLayer>,
    next_step: u32,
}

struct OverlayState {
    hwnd: HWND,
    main_hwnd: HWND,
    mode: OverlayMode,
    vx: i32,
    vy: i32,
    img: super::screen::Screen,
    factory: std::rc::Rc<ID2D1Factory>,
    target: Option<ID2D1RenderTarget>,
    strip: Option<crate::strip::Strip>,
    legacy: bool,
    bitmap: Option<ID2D1Bitmap>,
    bitmap_dirty: bool,
    fmt: IDWriteTextFormat,
    tiny_fmt: IDWriteTextFormat,
    step_fmt: IDWriteTextFormat,
    text_fmt: IDWriteTextFormat,
    b_dim: Option<ID2D1SolidColorBrush>,
    b_accent: Option<ID2D1SolidColorBrush>,
    b_bar: Option<ID2D1SolidColorBrush>,
    b_pill: Option<ID2D1SolidColorBrush>,
    b_soft: Option<ID2D1SolidColorBrush>,
    b_text: Option<ID2D1SolidColorBrush>,
    b_border: Option<ID2D1SolidColorBrush>,
    window_rects: Vec<RECT>,
    cursor_pos: (f32, f32),
    loupe: Option<CapturedImage>,
    hover_win: Option<(f32, f32, f32, f32)>,
    dragging_sel: bool,
    has_sel: bool,
    sel_start: (f32, f32),
    sel_end: (f32, f32),
    // Inline ShareX-style annotation state (coords are relative to selection top-left!)
    tool: ShotTool,
    color_idx: usize,
    stroke: f32,
    frame_preset: FramePreset,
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

struct OverlayOpeningGuard;
impl Drop for OverlayOpeningGuard {
    fn drop(&mut self) {
        OVERLAY_OPENING.store(false, Ordering::SeqCst);
    }
}

fn finish_copy_or_backup_save(out: &CapturedImage, has_alpha: bool) {
    if out.copy_to_clipboard_with_alpha(has_alpha) {
        notify_shell_toast(
            "Rust Shot",
            &format!("Скопировано в буфер ({} × {})", out.width, out.height),
        );
    } else {
        let path = next_shot_path("shot", "png");
        if out.save_png(&path).is_ok() {
            let fname = path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "shot.png".to_string());
            notify_shell_toast("Rust Shot", &format!("Буфер занят — сохранено в {}", fname));
        } else {
            notify_shell_toast("Rust Shot", "Не удалось получить доступ к буферу обмена");
        }
    }
}

fn finish_save_and_copy(out: &CapturedImage, has_alpha: bool) {
    let _ = out.copy_to_clipboard_with_alpha(has_alpha);
    let path = next_shot_path("shot", "png");
    if out.save_png(&path).is_ok() {
        let fname = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "shot.png".to_string());
        notify_shell_toast("Rust Shot", &format!("Сохранено: {}", fname));
    } else {
        notify_shell_toast("Rust Shot", "Ошибка сохранения PNG файла");
    }
}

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
                let cur_tid = GetCurrentThreadId();
                let win_tid = GetWindowThreadProcessId(existing_hwnd, None);
                if win_tid == cur_tid {
                    let _ = DestroyWindow(existing_hwnd);
                } else {
                    let mut dummy: usize = 0;
                    let _ = SendMessageTimeoutW(
                        existing_hwnd,
                        WM_CLOSE,
                        WPARAM(0),
                        LPARAM(0),
                        SMTO_ABORTIFHUNG,
                        200,
                        Some(&mut dummy),
                    );
                }
                let _ = DwmFlush();
            }
            OVERLAY_HWND.store(0, Ordering::SeqCst);
        } else {
            OVERLAY_HWND.store(0, Ordering::SeqCst);
        }
    }
    if OVERLAY_OPENING.swap(true, Ordering::SeqCst) {
        return;
    }
    let _opening_guard = OverlayOpeningGuard;
    LAST_OVERLAY_OPEN_MS.store(now_ms, Ordering::Relaxed);

    let Some((vx, vy, img)) = capture_overlay() else {
        return;
    };
    let window_rects = collect_visible_window_rects();
    let init_cursor = unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        (
            ((pt.x - vx) as f32).clamp(0.0, img.width.saturating_sub(1) as f32),
            ((pt.y - vy) as f32).clamp(0.0, img.height.saturating_sub(1) as f32),
        )
    };

    let Ok(instance) = (unsafe { GetModuleHandleW(None) }) else {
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

    let Ok(factory) = crate::graphics::frame_factory() else {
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
    let (Some(fmt), Some(tiny_fmt), Some(step_fmt), Some(text_fmt)) = (
        mk_fmt(12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER),
        mk_fmt(10.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER),
        mk_fmt(14.0, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER),
        mk_fmt(16.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING),
    ) else {
        return;
    };

    let w = img.width as i32;
    let h = img.height as i32;
    let mut st = Box::new(OverlayState {
        hwnd: HWND::default(),
        main_hwnd,
        mode,
        vx,
        vy,
        img,
        factory,
        target: None,
        strip: None,
        legacy: std::env::var("RUST_EXPLORER_RENDERER").as_deref() == Ok("auto"),
        bitmap: None,
        bitmap_dirty: true,
        fmt,
        tiny_fmt,
        step_fmt,
        text_fmt,
        b_dim: None,
        b_accent: None,
        b_bar: None,
        b_pill: None,
        b_soft: None,
        b_text: None,
        b_border: None,
        window_rects,
        cursor_pos: init_cursor,
        loupe: None,
        hover_win: None,
        dragging_sel: false,
        has_sel: false,
        sel_start: (0.0, 0.0),
        sel_end: (0.0, 0.0),
        tool: ShotTool::Arrow,
        color_idx: 0,
        stroke: 4.0,
        frame_preset: FramePreset::None,
        next_step: 1,
        layers: Vec::new(),
        undo_stack: Vec::new(),
        selected_layer: None,
        editing_text: None,
        drawing: false,
        draw_start: (0.0, 0.0),
        draw_cur: (0.0, 0.0),
        active_pen: Vec::new(),
        hits: Vec::with_capacity(56),
        hover_hit: None,
        utf16_buf: Vec::with_capacity(64),
    });
    st.update_hover_win();
    let ptr = Box::into_raw(st);

    if let Ok(hwnd) = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cls,
            w!("Rust Shot Overlay"),
            WS_POPUP,
            vx,
            vy,
            w,
            h,
            None,
            None,
            instance,
            None,
        )
    } {
        unsafe {
            (*ptr).hwnd = hwnd;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        }
        OVERLAY_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
        drop(_opening_guard);
        unsafe {
            // Explicitly enforce full virtual-screen physical bounds across mixed-DPI multi-monitor & RDP!
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, vx, vy, w, h, SWP_SHOWWINDOW);
        }
        force_foreground_window(hwnd, true);
    } else {
        unsafe {
            let _ = Box::from_raw(ptr);
        }
    }
}

const LOUPE_HEIGHT: f32 = 186.0;

fn loupe_top(cursor: f32, height: f32) -> f32 {
    if cursor + 24.0 + LOUPE_HEIGHT + 12.0 > height {
        (cursor - LOUPE_HEIGHT - 24.0).max(8.0)
    } else {
        cursor + 24.0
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

    fn exported_selection(&self) -> (CapturedImage, bool) {
        let flat = self.flattened_selection();
        flat.apply_frame_preset(self.frame_preset)
    }

    fn update_hover_win(&mut self) {
        let sx = self.vx + self.cursor_pos.0.round() as i32;
        let sy = self.vy + self.cursor_pos.1.round() as i32;
        let max_w = self.img.width as f32;
        let max_h = self.img.height as f32;
        let mut found = None;
        for rc in &self.window_rects {
            if sx >= rc.left && sx < rc.right && sy >= rc.top && sy < rc.bottom {
                let l = ((rc.left - self.vx) as f32).clamp(0.0, max_w);
                let t = ((rc.top - self.vy) as f32).clamp(0.0, max_h);
                let r = ((rc.right - self.vx) as f32).clamp(0.0, max_w);
                let b = ((rc.bottom - self.vy) as f32).clamp(0.0, max_h);
                if (r - l) >= 24.0 && (b - t) >= 24.0 {
                    found = Some((l, t, r, b));
                    break;
                }
            }
        }
        self.hover_win = found;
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
            pixels: None,
            layers: self.layers.clone(),
            next_step: self.next_step,
        });
        if self.undo_stack.len() > 20 {
            self.undo_stack.remove(0);
        }
    }

    fn undo(&mut self) {
        if let Some(prev) = self.undo_stack.pop() {
            if let Some(old) = prev.pixels { self.img = old; }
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
            let band = if self.legacy { None } else {
                crate::strip::Strip::new(&self.factory, &rt_props, self.img.width, self.img.height.min(super::screen::BAND)).ok()
            };
            let rt: ID2D1RenderTarget = if let Some((strip, target)) = band {
                self.strip = Some(strip);
                target
            } else {
                self.strip = None;
                crate::graphics::hwnd_target(&self.factory, &rt_props, &hwnd_props)?.cast()?
            };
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
        if self.bitmap_dirty && self.strip.is_none() {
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
                let full = self.img.full();
                self.bitmap = unsafe {
                    base.CreateBitmap(
                        D2D_SIZE_U { width: self.img.width, height: self.img.height },
                        Some(full.bgra.as_ptr() as *const c_void),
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

    fn draw_str(&mut self, rt: &ID2D1RenderTarget, text: &str, rect: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
        self.utf16_buf.clear();
        self.utf16_buf.extend(text.encode_utf16());
        unsafe {
            rt.DrawText(&self.utf16_buf, &self.fmt, &rect, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    fn draw_tiny_str(&mut self, rt: &ID2D1RenderTarget, text: &str, rect: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
        self.utf16_buf.clear();
        self.utf16_buf.extend(text.encode_utf16());
        unsafe {
            rt.DrawText(&self.utf16_buf, &self.tiny_fmt, &rect, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    /// Renders the 13×13 Pixel Magnifier Loupe + live HEX/RGB Eyedropper card near the cursor
    /// (ported from Шот v1.2.0: `C` copies `#RRGGBB`, `Shift+C` copies `rgb(R, G, B)`).
    fn draw_pixel_loupe(
        &mut self,
        rt: &ID2D1RenderTarget,
        base_rt: &ID2D1RenderTarget,
        bmp: Option<&ID2D1Bitmap>,
        y: u32,
        rows: u32,
        b_bar: &ID2D1SolidColorBrush,
        b_accent: &ID2D1SolidColorBrush,
        b_text: &ID2D1SolidColorBrush,
        b_border: &ID2D1SolidColorBrush,
    ) {
        let w = self.img.width as f32;
        let h = self.img.height as f32;
        let cx_px = (self.cursor_pos.0.round() as i32).clamp(0, self.img.width.saturating_sub(1) as i32);
        let cy_px = (self.cursor_pos.1.round() as i32).clamp(0, self.img.height.saturating_sub(1) as i32);

        let card_w = 146.0f32;
        let grid_sz = 130.0f32; // 13 × 13 pixels @ 10x magnification
        let card_h = LOUPE_HEIGHT;

        let mut lx = self.cursor_pos.0 + 24.0;
        let ly = loupe_top(self.cursor_pos.1, h);
        if lx + card_w + 12.0 > w {
            lx = (self.cursor_pos.0 - card_w - 24.0).max(8.0);
        }

        if ly > (y + rows) as f32 + 2. || ly + card_h + 2. < y as f32 { return; }
        let card_r = D2D_RECT_F { left: lx, top: ly, right: lx + card_w, bottom: ly + card_h };
        let grid_l = lx + 8.0;
        let grid_t = ly + 8.0;
        let grid_r = D2D_RECT_F {
            left: grid_l,
            top: grid_t,
            right: grid_l + grid_sz,
            bottom: grid_t + grid_sz,
        };

        // Clamp 13×13 source window inside bitmap bounds
        let max_sx = (self.img.width as i32 - 13).max(0);
        let max_sy = (self.img.height as i32 - 13).max(0);
        let sx0 = (cx_px - 6).clamp(0, max_sx);
        let sy0 = (cy_px - 6).clamp(0, max_sy);
        let focus_col = (cx_px - sx0).clamp(0, 12) as f32;
        let focus_row = (cy_px - sy0).clamp(0, 12) as f32;
        let mut src_r = D2D_RECT_F {
            left: sx0 as f32,
            top: sy0 as f32,
            right: (sx0 + 13).min(self.img.width as i32) as f32,
            bottom: (sy0 + 13).min(self.img.height as i32) as f32,
        };

        // The loupe can sample pixels far outside the band being painted.
        let sample = self.loupe.get_or_insert_with(|| self.img.crop(sx0 as u32, sy0 as u32, 13, 13));
        let small;
        let bmp = match bmp {
            Some(full) => full,
            None => {
                let x = sx0 as u32;
                let y = sy0 as u32;
                let width = (self.img.width - x).min(13);
                let height = (self.img.height - y).min(13);
                let props = D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                    dpiX: 96., dpiY: 96.,
                };
                let Ok(tile) = (unsafe { rt.CreateBitmap(D2D_SIZE_U { width, height },
                    Some(sample.bgra.as_ptr().cast()), width * 4, &props) }) else { return };
                small = tile;
                src_r = D2D_RECT_F { left: 0., top: 0., right: width as f32, bottom: height as f32 };
                &small
            }
        };
        let (pr, pg, pb) = sample.pixel_rgb(focus_col as u32, focus_row as u32);
        let hex = format_hex_rgb(pr, pg, pb);
        let coord_hex = format!("{}, {}  {}", self.vx + cx_px, self.vy + cy_px, hex);

        unsafe {
            rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 10.0, radiusY: 10.0 }, b_bar);
            rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 10.0, radiusY: 10.0 }, b_accent, 1.1, None);

            rt.PushAxisAlignedClip(&grid_r, D2D1_ANTIALIAS_MODE_ALIASED);
            rt.DrawBitmap(
                bmp,
                Some(&grid_r),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                Some(&src_r),
            );
            // Subtle 10px pixel grid lines
            for i in 1..13 {
                let off = i as f32 * 10.0;
                rt.DrawLine(
                    D2D_POINT_2F { x: grid_l + off, y: grid_t },
                    D2D_POINT_2F { x: grid_l + off, y: grid_t + grid_sz },
                    b_border,
                    0.5,
                    None,
                );
                rt.DrawLine(
                    D2D_POINT_2F { x: grid_l, y: grid_t + off },
                    D2D_POINT_2F { x: grid_l + grid_sz, y: grid_t + off },
                    b_border,
                    0.5,
                    None,
                );
            }
            rt.PopAxisAlignedClip();
            rt.DrawRectangle(&grid_r, b_border, 1.0, None);

            // Highlight exact center pixel under cursor
            let px_box = D2D_RECT_F {
                left: grid_l + focus_col * 10.0,
                top: grid_t + focus_row * 10.0,
                right: grid_l + focus_col * 10.0 + 10.0,
                bottom: grid_t + focus_row * 10.0 + 10.0,
            };
            rt.DrawRectangle(&px_box, b_accent, 1.8, None);

            // Color swatch + coordinates + #HEX
            let sw_r = D2D_RECT_F {
                left: lx + 8.0,
                top: grid_r.bottom + 7.0,
                right: lx + 24.0,
                bottom: grid_r.bottom + 23.0,
            };
            if let Ok(sw_br) = base_rt.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: pr as f32 / 255.0,
                    g: pg as f32 / 255.0,
                    b: pb as f32 / 255.0,
                    a: 1.0,
                },
                None,
            ) {
                rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: sw_r, radiusX: 4.0, radiusY: 4.0 }, &sw_br);
            }
            rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: sw_r, radiusX: 4.0, radiusY: 4.0 }, b_text, 1.0, None);
        }

        self.draw_tiny_str(
            rt,
            &coord_hex,
            D2D_RECT_F {
                left: lx + 26.0,
                top: grid_r.bottom + 5.0,
                right: lx + card_w - 6.0,
                bottom: grid_r.bottom + 25.0,
            },
            b_text,
        );
        self.draw_tiny_str(
            rt,
            "C: #HEX • Shift+C: RGB",
            D2D_RECT_F {
                left: lx + 6.0,
                top: grid_r.bottom + 24.0,
                right: lx + card_w - 6.0,
                bottom: ly + card_h - 4.0,
            },
            b_accent,
        );
    }

    fn render(&mut self) -> Result<()> {
        self.loupe = None;
        let mut dirty = RECT::default();
        let partial = self.strip.is_some() && self.target.is_some() && !self.has_sel
            && !self.dragging_sel && unsafe { GetUpdateRect(self.hwnd, Some(&mut dirty), false).as_bool() };
        self.ensure_target()?;
        if let Some(strip) = self.strip.take() {
            let result = (|| -> Result<()> {
                let dc = crate::strip::WindowDc::new(self.hwnd)?;
                for y in (0..self.img.height).step_by(strip.height as usize) {
                    let rows = strip.height.min(self.img.height - y);
                    if partial && (dirty.top >= (y+rows) as i32 || dirty.bottom <= y as i32) {
                        continue;
                    }
                    strip.fill_band(rows, |dst| self.img.band(y, dst))?;
                    crate::strip::Strip::position(self.target.as_ref().unwrap(), y as f32);
                    self.paint(None, y, rows)?;
                    strip.present(dc.1, y, rows)?;
                }
                Ok(())
            })();
            if result.is_ok() {
                self.strip = Some(strip);
                return Ok(());
            }
            // Repaint the entire frame on the original target if WIC fails.
            self.target = None;
            self.legacy = true;
            self.ensure_target()?;
        }
        let Some(bitmap) = self.bitmap.clone() else {
            self.target = None;
            self.bitmap_dirty = true;
            return Err(E_FAIL.into());
        };
        self.paint(Some(&bitmap), 0, self.img.height)
    }

    fn paint(&mut self, bmp: Option<&ID2D1Bitmap>, y: u32, rows: u32) -> Result<()> {
        self.hits.clear();
        let rt = self.target.as_ref().unwrap().clone();
        let base_rt = rt.clone();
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
            if let Some(bmp) = bmp {
                rt.DrawBitmap(
                    bmp,
                    Some(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    None,
                );
            }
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
                if self.frame_preset != FramePreset::None {
                    rt.DrawRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F { left: l - 3.0, top: t - 3.0, right: r + 3.0, bottom: b + 3.0 },
                            radiusX: 8.0,
                            radiusY: 8.0,
                        },
                        &b_soft,
                        3.5,
                        None,
                    );
                }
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
                let bar_w = 824.0_f32.min(mon_w - 16.0);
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

                // Row 2: 8 Colors + Thickness + Frame Preset + Export Actions
                let mut cx = bar_x + 8.0;
                for (i, col) in PALETTE.iter().enumerate() {
                    let cr = D2D_RECT_F { left: cx, top: bar_y + 45.0, right: cx + 19.0, bottom: bar_y + 64.0 };
                    if let Ok(cbr) = unsafe { base_rt.CreateSolidColorBrush(col, None) } {
                        unsafe {
                            rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: cr, radiusX: 9.5, radiusY: 9.5 }, &cbr);
                            if self.color_idx == i {
                                rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: cr, radiusX: 9.5, radiusY: 9.5 }, &b_text, 2.0, None);
                            }
                        }
                    }
                    self.hits.push(OvHit { left: cr.left, top: cr.top, right: cr.right, bottom: cr.bottom, action: OvAction::Color(i) });
                    cx += 22.0;
                }
                cx += 3.0;
                for (lbl, sz) in [("S", 2.0f32), ("M", 4.0), ("L", 7.0)] {
                    let sr = D2D_RECT_F { left: cx, top: bar_y + 42.0, right: cx + 23.0, bottom: bar_y + 68.0 };
                    unsafe {
                        rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: sr, radiusX: 6.0, radiusY: 6.0 }, if (self.stroke - sz).abs() < 0.5 { &b_soft } else { &b_pill });
                    }
                    self.draw_str(&rt, lbl, sr, &b_text);
                    self.hits.push(OvHit { left: sr.left, top: sr.top, right: sr.right, bottom: sr.bottom, action: OvAction::Stroke(sz) });
                    cx += 26.0;
                }
                cx += 5.0;

                let frame_lbl = self.frame_preset.short_btn();
                let acts: [(&str, OvAction, f32, bool); 8] = [
                    (frame_lbl, OvAction::CycleFrame, 74.0, self.frame_preset != FramePreset::None),
                    ("Копировать", OvAction::Copy, 82.0, true),
                    ("Сохранить", OvAction::Save, 76.0, true),
                    ("Закрепить", OvAction::Pin, 70.0, false),
                    ("Длинный", OvAction::Scroll, 64.0, false),
                    ("OCR", OvAction::Ocr, 42.0, false),
                    ("Редактор", OvAction::Edit, 68.0, false),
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
                    cx += bw + 4.0;
                }
            } else if self.dragging_sel {
                self.draw_pixel_loupe(&rt, &base_rt, bmp, y, rows, &b_bar, &b_accent, &b_text, &b_border);
            }
        } else {
            if let Some((wl, wt, wr, wb)) = self.hover_win {
                unsafe {
                    rt.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: wt }, &b_dim);
                    rt.FillRectangle(&D2D_RECT_F { left: 0.0, top: wb, right: w, bottom: h }, &b_dim);
                    rt.FillRectangle(&D2D_RECT_F { left: 0.0, top: wt, right: wl, bottom: wb }, &b_dim);
                    rt.FillRectangle(&D2D_RECT_F { left: wr, top: wt, right: w, bottom: wb }, &b_dim);
                    rt.DrawRectangle(&D2D_RECT_F { left: wl, top: wt, right: wr, bottom: wb }, &b_accent, 2.2, None);
                }
                let win_lbl = format!(
                    "Окно: {} × {}  (клик — выбрать)",
                    (wr - wl).round() as i32,
                    (wb - wt).round() as i32
                );
                let bx = wl.clamp(8.0, (w - 236.0).max(8.0));
                let by = if wt >= 34.0 { wt - 30.0 } else { (wt + 8.0).min(h - 32.0) };
                let br = D2D_RECT_F { left: bx, top: by, right: bx + 228.0, bottom: by + 24.0 };
                unsafe {
                    rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: br, radiusX: 6.0, radiusY: 6.0 }, &b_bar);
                    rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: br, radiusX: 6.0, radiusY: 6.0 }, &b_accent, 1.0, None);
                }
                self.draw_str(&rt, &win_lbl, br, &b_text);
            } else {
                unsafe {
                    rt.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, &b_dim);
                }
            }
            let hint = if self.mode == OverlayMode::Record {
                "Кликните по окну или выделите область для записи GIF / MP4 (Esc — отмена)"
            } else {
                "Клик по окну или выделите область • C — пипетка #HEX (Shift+C — RGB) • Enter — весь экран • Esc — отмена"
            };
            let hr = D2D_RECT_F { left: (w - 780.0) * 0.5, top: 24.0, right: (w + 780.0) * 0.5, bottom: 58.0 };
            unsafe {
                rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: hr, radiusX: 10.0, radiusY: 10.0 }, &b_bar);
            }
            self.draw_str(&rt, hint, hr, &b_text);
            self.draw_pixel_loupe(&rt, &base_rt, bmp, y, rows, &b_bar, &b_accent, &b_text, &b_border);
        }

        let result = unsafe { rt.EndDraw(None, None) };
        if result.is_err() {
            self.target = None;
            self.bitmap = None;
            self.bitmap_dirty = true;
        }
        result
    }
}

unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut OverlayState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_CAPTURECHANGED => {
            st.dragging_sel = false;
            st.drawing = false;
            st.active_pen.clear();
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            let _ = (st,);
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
                let _ = (st,);
                let _ = DestroyWindow(hwnd);
            } else if !ctrl && vk == VK_C.0 && (!st.has_sel || st.dragging_sel) {
                let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                let px = (st.cursor_pos.0.round() as i32).clamp(0, st.img.width.saturating_sub(1) as i32) as u32;
                let py = (st.cursor_pos.1.round() as i32).clamp(0, st.img.height.saturating_sub(1) as i32) as u32;
                let (r, g, b) = st.img.pixel_rgb(px, py);
                let val = if shift { format_css_rgb(r, g, b) } else { format_hex_rgb(r, g, b) };
                let _ = (st,);
                let _ = DestroyWindow(hwnd);
                copy_text_to_clipboard(&val);
                notify_shell_toast("Пипетка Rust Shot", &format!("Цвет скопирован: {}", val));
            } else if !ctrl && vk == VK_G.0 && st.has_sel {
                st.frame_preset = st.frame_preset.next();
                let _ = InvalidateRect(hwnd, None, false);
            } else if ctrl && vk == VK_Z.0 && st.has_sel {
                st.undo();
                let _ = InvalidateRect(hwnd, None, false);
            } else if ctrl && vk == VK_C.0 && st.has_sel {
                let (out, has_alpha) = st.exported_selection();
                let _ = (st,);
                let _ = DestroyWindow(hwnd);
                finish_copy_or_backup_save(&out, has_alpha);
            } else if ctrl && vk == VK_S.0 && st.has_sel {
                let (out, has_alpha) = st.exported_selection();
                let _ = (st,);
                let _ = DestroyWindow(hwnd);
                finish_save_and_copy(&out, has_alpha);
            } else if vk == VK_RETURN.0 {
                if st.has_sel {
                    let (out, has_alpha) = st.exported_selection();
                    let _ = (st,);
                    let _ = DestroyWindow(hwnd);
                    finish_copy_or_backup_save(&out, has_alpha);
                } else {
                    let img = st.img.full();
                    let main = st.main_hwnd;
                    let fp = st.frame_preset;
                    let _ = (st,);
                    let _ = DestroyWindow(hwnd);
                    open_shot_editor_with_layers_and_frame(img, Vec::new(), 1, fp, main);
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
                        OvAction::CycleFrame => {
                            st.frame_preset = st.frame_preset.next();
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
                            let fp = st.frame_preset;
                            let _ = (st,);
                            let _ = DestroyWindow(hwnd);
                            open_shot_editor_with_layers_and_frame(raw, layers, ns, fp, main);
                            return LRESULT(0);
                        }
                        OvAction::Copy => {
                            let (out, has_alpha) = st.exported_selection();
                            let _ = (st,);
                            let _ = DestroyWindow(hwnd);
                            finish_copy_or_backup_save(&out, has_alpha);
                            return LRESULT(0);
                        }
                        OvAction::Save => {
                            let (out, has_alpha) = st.exported_selection();
                            let _ = (st,);
                            let _ = DestroyWindow(hwnd);
                            finish_save_and_copy(&out, has_alpha);
                            return LRESULT(0);
                        }
                        OvAction::Pin => {
                            let (out, _) = st.exported_selection();
                            let srect = st.screen_sel_rect();
                            let _ = (st,);
                            let _ = DestroyWindow(hwnd);
                            open_pinned_screenshot(out, srect.left, srect.top);
                            return LRESULT(0);
                        }
                        OvAction::Scroll => {
                            let main_raw = st.main_hwnd.0 as isize;
                            let srect = st.screen_sel_rect();
                            let fp = st.frame_preset;
                            let _ = (st,);
                            let _ = ShowWindow(hwnd, SW_HIDE);
                            let _ = DwmFlush();
                            let _ = DestroyWindow(hwnd);
                            std::thread::spawn(move || {
                                std::thread::sleep(std::time::Duration::from_millis(60));
                                if let Some(long_img) = capture_scrolling_region(srect) {
                                    let h = HWND(main_raw as *mut c_void);
                                    if main_raw != 0 && IsWindow(h).as_bool() {
                                        let boxed = Box::into_raw(Box::new((long_img, fp)));
                                        if PostMessageW(
                                            h,
                                            crate::window::WM_APP_SCROLL_SHOT_DONE,
                                            WPARAM(0),
                                            LPARAM(boxed as isize),
                                        )
                                        .is_err()
                                        {
                                            let _ = Box::from_raw(boxed);
                                        }
                                    } else {
                                        finish_copy_or_backup_save(&long_img, false);
                                    }
                                }
                            });
                            return LRESULT(0);
                        }
                        OvAction::Ocr => {
                            let flat = st.flattened_selection();
                            let _ = (st,);
                            let _ = DestroyWindow(hwnd);
                            notify_shell_toast("Rust Shot OCR", "Распознавание текста на снимке...");
                            std::thread::spawn(move || {
                                match recognize_text_windows_ocr(&flat) {
                                    Ok(res) => {
                                        if let Some(warn) = res.sensitive_warning {
                                            notify_shell_toast("Rust Shot OCR", &warn);
                                        } else if res.text.is_empty() {
                                            notify_shell_toast("Rust Shot OCR", "Текст на снимке не найден");
                                        } else {
                                            let preview: String =
                                                res.text.replace('\n', " ").chars().take(48).collect();
                                            notify_shell_toast(
                                                "Rust Shot OCR — скопировано",
                                                &format!("«{}»", preview),
                                            );
                                        }
                                    }
                                    Err(err) => {
                                        notify_shell_toast("Ошибка Windows OCR", &err);
                                    }
                                }
                            });
                            return LRESULT(0);
                        }
                        OvAction::Cancel => {
                            let _ = (st,);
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
                                SetCapture(hwnd);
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
                            SetCapture(hwnd);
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
            SetCapture(hwnd);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let old_y = st.cursor_pos.1;
            st.cursor_pos = (x, y);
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
            } else {
                let previous = st.hover_win;
                st.update_hover_win();
                if previous == st.hover_win && st.strip.is_some() {
                    // Erase the old magnifier and paint the new one. The window
                    // outline and dimming outside these rows are unchanged.
                    for cy in [old_y, y] {
                        let top = loupe_top(cy, st.img.height as f32) as i32;
                        let area = RECT { left: 0, right: st.img.width as i32,
                            top: top - 3, bottom: top + LOUPE_HEIGHT as i32 + 3 };
                        let _ = InvalidateRect(hwnd, Some(&area), false);
                    }
                } else {
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if st.dragging_sel {
                st.dragging_sel = false;
                let (l, t, r, b) = st.sel_rect();
                let hover_win = st.hover_win;
                let _ = ReleaseCapture();
                if (r - l) > 10.0 && (b - t) > 10.0 {
                    st.has_sel = true;
                } else if let Some((wl, wt, wr, wb)) = hover_win {
                    // Single click without drag -> snap immediately to the highlighted window under cursor!
                    st.sel_start = (wl, wt);
                    st.sel_end = (wr, wb);
                    st.has_sel = true;
                }
                if st.has_sel && st.mode == OverlayMode::Record {
                    let srect = st.screen_sel_rect();
                    let main = st.main_hwnd;
                    let _ = (st,);
                    let _ = DestroyWindow(hwnd);
                    start_screen_recording(srect, main);
                    return LRESULT(0);
                }
                let _ = InvalidateRect(hwnd, None, false);
            } else if st.drawing {
                st.drawing = false;
                let (x0, y0) = st.draw_start;
                let (x1, y1) = st.draw_cur;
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
                            let (l, t, _, _) = st.sel_rect();
                            let ax0 = (l + x0).max(0.0) as u32;
                            let ay0 = (t + y0).max(0.0) as u32;
                            let ax1 = (l + x1).max(0.0) as u32;
                            let ay1 = (t + y1).max(0.0) as u32;
                            if let Some(last) = st.undo_stack.last_mut() {
                                last.pixels = Some(st.img.clone());
                            }
                            st.img.pixelate_rect(ax0, ay0, ax1, ay1, 12);
                            st.bitmap_dirty = true;
                        }
                        _ => {}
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
        WM_CLOSE => {
            let _ = (st,);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let cur = hwnd.0 as isize;
            let _ = OVERLAY_HWND.compare_exchange(cur, 0, Ordering::SeqCst, Ordering::SeqCst);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let main = st.main_hwnd;
            drop(Box::from_raw(ptr));
            crate::window::shot_closed(main);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
