use std::collections::HashMap;
use std::ffi::c_void;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::icons::{draw_gear_icon, hicon_to_d2d_bitmap_sized};
use crate::settings::{AppSettings, ThemeId};
use crate::sys_controls::{extract_hires_exe_hicon, get_process_exe_path};
use crate::tray_host::{
    get_tray_icons, rebroadcast_taskbar_created, send_tray_icon_click, TrayIconEntry,
};

const TP_W: i32 = 286;
const TP_HDR_H: i32 = 34;
const TP_ROW_H: i32 = 34;

struct TrayPopupState {
    hwnd: HWND,
    tb_hwnd: HWND,
    factory: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    dpi: f32,
    loaded_theme: Option<ThemeId>,
    icon_cache: HashMap<isize, ID2D1Bitmap>,
    bold_fmt: IDWriteTextFormat,
    small_fmt: IDWriteTextFormat,
    center_fmt: IDWriteTextFormat,
    b_card: Option<ID2D1SolidColorBrush>,
    b_pill: Option<ID2D1SolidColorBrush>,
    b_soft: Option<ID2D1SolidColorBrush>,
    b_border: Option<ID2D1SolidColorBrush>,
    b_text: Option<ID2D1SolidColorBrush>,
    b_muted: Option<ID2D1SolidColorBrush>,
    b_accent: Option<ID2D1SolidColorBrush>,
    settings: AppSettings,
    entries: Vec<TrayIconEntry>,
    hover_idx: Option<usize>,
    hover_refresh: bool,
    width: u32,
    height: u32,
    utf16_buf: Vec<u16>,
}

pub fn create_tray_popup(tb_hwnd: HWND, settings: &AppSettings) -> Result<HWND> {
    let instance = unsafe { GetModuleHandleW(None)? };
    let cls = w!("RustShellTrayPopupClass");
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(tp_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: cls,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }

    let factory: ID2D1Factory =
        unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
    let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };

    let mk_fmt = |size: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT| -> Result<IDWriteTextFormat> {
        let f = unsafe {
            dwrite.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("ru-ru"),
            )?
        };
        unsafe {
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            f.SetTextAlignment(align)?;
        }
        Ok(f)
    };

    let init_dpi = unsafe {
        let d = GetDpiForWindow(tb_hwnd);
        if d > 0 { d as f32 } else { 96.0 }
    };

    let state = Box::new(TrayPopupState {
        hwnd: HWND::default(),
        tb_hwnd,
        factory,
        target: None,
        dpi: init_dpi,
        loaded_theme: None,
        icon_cache: HashMap::with_capacity(32),
        bold_fmt: mk_fmt(12.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        small_fmt: mk_fmt(12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        center_fmt: mk_fmt(11.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER)?,
        b_card: None,
        b_pill: None,
        b_soft: None,
        b_border: None,
        b_text: None,
        b_muted: None,
        b_accent: None,
        settings: settings.clone(),
        entries: Vec::new(),
        hover_idx: None,
        hover_refresh: false,
        width: TP_W as u32,
        height: 120,
        utf16_buf: Vec::with_capacity(128),
    });
    let ptr = Box::into_raw(state);
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cls,
            w!("Rust System Tray"),
            WS_POPUP,
            100,
            100,
            TP_W,
            120,
            None,
            None,
            instance,
            Some(ptr as *const c_void),
        )?
    };
    apply_tp_backdrop(hwnd, settings);
    Ok(hwnd)
}

pub fn update_tray_popup_settings(tp_hwnd: HWND, settings: &AppSettings) {
    if tp_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(tp_hwnd, GWLP_USERDATA) as *mut TrayPopupState;
        if !ptr.is_null() {
            (*ptr).settings = settings.clone();
            (*ptr).loaded_theme = None;
            apply_tp_backdrop(tp_hwnd, settings);
        }
    }
}

pub fn toggle_tray_popup(tp_hwnd: HWND, screen_x: i32, tb_top: i32) {
    if tp_hwnd.0.is_null() {
        return;
    }
    unsafe {
        if IsWindowVisible(tp_hwnd).as_bool() {
            let _ = ShowWindow(tp_hwnd, SW_HIDE);
            return;
        }
        let ptr = GetWindowLongPtrW(tp_hwnd, GWLP_USERDATA) as *mut TrayPopupState;
        if ptr.is_null() {
            return;
        }
        let st = &mut *ptr;
        let d = GetDpiForWindow(st.tb_hwnd);
        if d > 0 {
            st.dpi = d as f32;
        }
        let scale = (st.dpi / 96.0).max(1.0);
        st.entries = get_tray_icons();
        if st.entries.is_empty() {
            rebroadcast_taskbar_created();
            st.entries = get_tray_icons();
        }
        st.hover_idx = None;
        st.hover_refresh = false;

        let rows = st.entries.len().max(1).min(12) as i32;
        let log_h = TP_HDR_H + 10 + rows * TP_ROW_H;
        let phys_w = ((TP_W as f32) * scale).round() as i32;
        let phys_h = ((log_h as f32) * scale).round() as i32;
        st.width = phys_w.max(1) as u32;
        st.height = phys_h.max(1) as u32;
        if let Some(ref target) = st.target {
            target.SetDpi(st.dpi, st.dpi);
            let _ = target.Resize(&D2D_SIZE_U { width: st.width, height: st.height });
        }

        let sw = GetSystemMetrics(SM_CXSCREEN).max(800);
        let x = (screen_x - phys_w / 2).clamp(8, sw - phys_w - 8);
        let y = (tb_top - phys_h - 8).max(8);
        let _ = SetWindowPos(tp_hwnd, HWND_TOPMOST, x, y, phys_w, phys_h, SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(tp_hwnd);
        let _ = InvalidateRect(tp_hwnd, None, false);
    }
}

fn apply_tp_backdrop(hwnd: HWND, settings: &AppSettings) {
    unsafe {
        let dark: BOOL = if settings.theme.is_light() { FALSE } else { TRUE };
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const c_void, 4);
        let corner: u32 = 2;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as *const c_void, 4);
        let margins = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        let val: u32 = settings.backdrop as u32;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &val as *const _ as *const c_void, 4);
    }
}

impl TrayPopupState {
    fn ensure_target(&mut self) -> Result<()> {
        if self.target.is_none() {
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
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
            self.target = Some(unsafe { self.factory.CreateHwndRenderTarget(&rt_props, &hwnd_props)? });
            self.loaded_theme = None;
            self.icon_cache.clear();
        }
        if self.loaded_theme != Some(self.settings.theme) {
            let rt: ID2D1RenderTarget = self.target.as_ref().unwrap().cast()?;
            let p = self.settings.theme.palette();
            let mk = |col: D2D1_COLOR_F| -> Result<ID2D1SolidColorBrush> {
                unsafe { rt.CreateSolidColorBrush(&col, None) }
            };
            self.b_card = Some(mk(p.dock)?);
            self.b_pill = Some(mk(p.pill)?);
            self.b_soft = Some(mk(p.accent_soft)?);
            self.b_border = Some(mk(p.border)?);
            self.b_text = Some(mk(p.text)?);
            self.b_muted = Some(mk(p.muted)?);
            self.b_accent = Some(mk(p.accent)?);
            self.loaded_theme = Some(self.settings.theme);
        }
        Ok(())
    }

    fn draw_str(&mut self, target: &ID2D1HwndRenderTarget, text: &str, fmt: &IDWriteTextFormat, rect: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
        self.utf16_buf.clear();
        self.utf16_buf.extend(text.encode_utf16());
        unsafe {
            target.DrawText(&self.utf16_buf, fmt, &rect, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    fn render(&mut self) -> Result<()> {
        self.ensure_target()?;
        let target = self.target.as_ref().unwrap().clone();
        let scale = (self.dpi / 96.0).max(1.0);
        let w = self.width as f32 / scale;
        let h = self.height as f32 / scale;

        let b_card = self.b_card.as_ref().unwrap().clone();
        let b_pill = self.b_pill.as_ref().unwrap().clone();
        let b_soft = self.b_soft.as_ref().unwrap().clone();
        let b_border = self.b_border.as_ref().unwrap().clone();
        let b_text = self.b_text.as_ref().unwrap().clone();
        let b_muted = self.b_muted.as_ref().unwrap().clone();
        let b_accent = self.b_accent.as_ref().unwrap().clone();

        let bold_fmt = self.bold_fmt.clone();
        let small_fmt = self.small_fmt.clone();
        let center_fmt = self.center_fmt.clone();

        if self.icon_cache.len() > 48 {
            self.icon_cache.clear();
        }
        let entries = self.entries.clone();
        for e in &entries {
            let key = if e.hicon != 0 { e.hicon } else { e.pid as isize };
            if key != 0 && !self.icon_cache.contains_key(&key) {
                if e.hicon != 0 {
                    if let Some(bmp) = unsafe { hicon_to_d2d_bitmap_sized(&target, e.hicon, 48) } {
                        self.icon_cache.insert(key, bmp);
                    }
                } else if e.pid != 0 {
                    if let Some(exe) = get_process_exe_path(e.pid) {
                        let hi = extract_hires_exe_hicon(&exe, 48);
                        if hi != 0 {
                            if let Some(bmp) = unsafe { hicon_to_d2d_bitmap_sized(&target, hi, 48) } {
                                self.icon_cache.insert(key, bmp);
                            }
                            unsafe {
                                let _ = DestroyIcon(HICON(hi as *mut c_void));
                            }
                        }
                    }
                }
            }
        }

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, &b_card);
            target.DrawRectangle(&D2D_RECT_F { left: 0.5, top: 0.5, right: w - 0.5, bottom: h - 0.5 }, &b_border, 1.0, None);
        }

        // Header
        self.draw_str(&target, "Фоновые программы (Трей)", &bold_fmt, D2D_RECT_F { left: 12.0, top: 4.0, right: w - 76.0, bottom: TP_HDR_H as f32 }, &b_text);
        let ref_r = D2D_RECT_F { left: w - 72.0, top: 7.0, right: w - 10.0, bottom: 28.0 };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: ref_r, radiusX: 6.0, radiusY: 6.0 }, if self.hover_refresh { &b_soft } else { &b_pill });
        }
        self.draw_str(&target, "Обнов.", &center_fmt, ref_r, &b_accent);

        unsafe {
            target.DrawLine(D2D_POINT_2F { x: 10.0, y: TP_HDR_H as f32 }, D2D_POINT_2F { x: w - 10.0, y: TP_HDR_H as f32 }, &b_border, 1.0, None);
        }

        if entries.is_empty() {
            self.draw_str(
                &target,
                "Нет скрытых значков (ЛКМ / ПКМ)",
                &small_fmt,
                D2D_RECT_F { left: 14.0, top: (TP_HDR_H + 6) as f32, right: w - 14.0, bottom: h - 6.0 },
                &b_muted,
            );
        } else {
            for (i, e) in entries.iter().take(12).enumerate() {
                let y = (TP_HDR_H + 5) as f32 + (i as f32) * (TP_ROW_H as f32);
                let r = D2D_RECT_F { left: 8.0, top: y + 1.0, right: w - 8.0, bottom: y + (TP_ROW_H as f32) - 1.0 };
                if self.hover_idx == Some(i) {
                    unsafe {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 7.0, radiusY: 7.0 }, &b_soft);
                    }
                }
                let key = if e.hicon != 0 { e.hicon } else { e.pid as isize };
                if let Some(bmp) = self.icon_cache.get(&key) {
                    unsafe {
                        target.DrawBitmap(
                            bmp,
                            Some(&D2D_RECT_F { left: 16.0, top: y + 7.0, right: 36.0, bottom: y + 27.0 }),
                            1.0,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                    }
                } else {
                    draw_gear_icon(&target, 26.0, y + 17.0, &b_accent);
                }
                let lbl = if e.tooltip.is_empty() { "Фоновое приложение" } else { &e.tooltip };
                self.draw_str(&target, lbl, &small_fmt, D2D_RECT_F { left: 44.0, top: y, right: w - 14.0, bottom: y + TP_ROW_H as f32 }, &b_text);
            }
        }

        let _ = unsafe { target.EndDraw(None, None) };
        Ok(())
    }
}

unsafe extern "system" fn tp_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let ptr = cs.lpCreateParams as *mut TrayPopupState;
        (*ptr).hwnd = hwnd;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayPopupState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;
    let scale = (st.dpi / 96.0).max(1.0);
    let w = st.width as f32 / scale;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == 0 {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
            let hr = y >= 4.0 && y <= 30.0 && x >= w - 74.0 && x <= w - 8.0;
            let idx = if y > (TP_HDR_H + 5) as f32 {
                let i = ((y - (TP_HDR_H + 5) as f32) / TP_ROW_H as f32).floor() as isize;
                if i >= 0 && (i as usize) < st.entries.len().min(12) {
                    Some(i as usize)
                } else {
                    None
                }
            } else {
                None
            };
            if hr != st.hover_refresh || idx != st.hover_idx {
                st.hover_refresh = hr;
                st.hover_idx = idx;
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
            if msg == WM_LBUTTONDOWN && y >= 4.0 && y <= 30.0 && x >= w - 74.0 && x <= w - 8.0 {
                rebroadcast_taskbar_created();
                st.entries = get_tray_icons();
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }
            if y > (TP_HDR_H + 5) as f32 {
                let i = ((y - (TP_HDR_H + 5) as f32) / TP_ROW_H as f32).floor() as isize;
                if i >= 0 && (i as usize) < st.entries.len().min(12) {
                    let entry = st.entries[i as usize].clone();
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    send_tray_icon_click(
                        &entry,
                        msg == WM_RBUTTONDOWN,
                        msg == WM_LBUTTONDBLCLK,
                        pt.x,
                        pt.y,
                    );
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
            let _ = Box::from_raw(ptr);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
