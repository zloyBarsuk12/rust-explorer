use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, Ordering};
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
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::icons::{draw_gear_icon, hicon_to_d2d_bitmap_sized};
use crate::settings::{AppSettings, ThemeId};
use crate::sys_controls::{
    extract_hires_exe_hicon, focus_active_media_player, get_process_exe_path,
    is_media_only_patefon, send_media_key, NowPlayingInfo,
};
use crate::task_menu::{show_task_menu, TmAction, TmItem};
use crate::tray_host::{
    get_tray_icons, rebroadcast_taskbar_created, send_tray_icon_click, TrayIconEntry,
    TrayIconSource, TrayToast, WM_APP_TRAY_REFRESH,
};

const TP_W: i32 = 296;
const TP_HDR_H: i32 = 34;
const TP_ROW_H: i32 = 34;
const TP_MAX_VISIBLE: usize = 12;
const TP_REFRESH_TIMER: usize = 91;

struct TrayPopupState {
    hwnd: HWND,
    tb_hwnd: HWND,
    tm_hwnd: HWND,
    factory: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    dpi: f32,
    loaded_theme: Option<ThemeId>,
    icon_cache: HashMap<isize, Option<ID2D1Bitmap>>,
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
    visible_pids: Vec<u32>,
    scroll_offset: usize,
    hover_idx: Option<usize>,
    hover_refresh: bool,
    anchor_x: i32,
    anchor_tb_top: i32,
    width: u32,
    height: u32,
    utf16_buf: Vec<u16>,
}

pub fn create_tray_popup(tb_hwnd: HWND, tm_hwnd: HWND, settings: &AppSettings) -> Result<HWND> {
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

    let factory = crate::graphics::shell_factory()?;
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

    let scale = (init_dpi / 96.0).max(1.0);
    let init_w = ((TP_W as f32) * scale).round().max(1.0) as i32;
    let init_h = (120.0 * scale).round().max(1.0) as i32;

    let state = Box::new(TrayPopupState {
        hwnd: HWND::default(),
        tb_hwnd,
        tm_hwnd,
        factory,
        target: None,
        dpi: init_dpi,
        loaded_theme: None,
        icon_cache: HashMap::with_capacity(48),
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
        visible_pids: Vec::new(),
        scroll_offset: 0,
        hover_idx: None,
        hover_refresh: false,
        anchor_x: 200,
        anchor_tb_top: 600,
        width: init_w as u32,
        height: init_h as u32,
        utf16_buf: Vec::with_capacity(128),
    });
    let ptr = Box::into_raw(state);
    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cls,
            w!("Rust System Tray"),
            WS_POPUP,
            100,
            100,
            init_w,
            init_h,
            None,
            None,
            instance,
            None,
        )
    } {
        Ok(h) => {
            unsafe {
                (*ptr).hwnd = h;
                SetWindowLongPtrW(h, GWLP_USERDATA, ptr as isize);
            }
            h
        }
        Err(e) => {
            unsafe {
                let _ = Box::from_raw(ptr);
            }
            return Err(e);
        }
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

unsafe fn monitor_work_area_at(pt: POINT) -> RECT {
    let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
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
            right: GetSystemMetrics(SM_CXSCREEN).max(800),
            bottom: GetSystemMetrics(SM_CYSCREEN).max(600),
        }
    }
}

unsafe fn resize_and_position_popup(st: &mut TrayPopupState, show: bool) {
    let scale = (st.dpi / 96.0).max(1.0);
    let rows = st.entries.len().clamp(1, TP_MAX_VISIBLE) as i32;
    let log_h = TP_HDR_H + 10 + rows * TP_ROW_H;
    let phys_w = ((TP_W as f32) * scale).round() as i32;
    let phys_h = ((log_h as f32) * scale).round() as i32;
    st.width = phys_w.max(1) as u32;
    st.height = phys_h.max(1) as u32;
    if let Some(ref target) = st.target {
        target.SetDpi(st.dpi, st.dpi);
        let _ = target.Resize(&D2D_SIZE_U { width: st.width, height: st.height });
    }
    let work = monitor_work_area_at(POINT {
        x: st.anchor_x,
        y: st.anchor_tb_top,
    });
    let min_x = work.left + 8;
    let max_x = (work.right - phys_w - 8).max(min_x);
    let x = (st.anchor_x - phys_w / 2).clamp(min_x, max_x);
    let min_y = work.top + 8;
    let max_y = (work.bottom - phys_h - 8).max(min_y);
    let y = (st.anchor_tb_top - phys_h - 8).clamp(min_y, max_y);
    let flags = if show { SWP_SHOWWINDOW } else { SWP_NOACTIVATE };
    let _ = SetWindowPos(st.hwnd, HWND_TOPMOST, x, y, phys_w, phys_h, flags);
    if show {
        let _ = SetForegroundWindow(st.hwnd);
    }
    let _ = InvalidateRect(st.hwnd, None, false);
}

pub fn toggle_tray_popup(
    tp_hwnd: HWND,
    screen_x: i32,
    tb_top: i32,
    entries: Vec<TrayIconEntry>,
    visible_pids: Vec<u32>,
) {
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
        st.anchor_x = screen_x;
        st.anchor_tb_top = tb_top;
        st.visible_pids = visible_pids;
        st.entries = if entries.is_empty() {
            rebroadcast_taskbar_created();
            let _ = SetTimer(tp_hwnd, TP_REFRESH_TIMER, 350, None);
            get_tray_icons(&st.visible_pids)
        } else {
            entries
        };
        st.scroll_offset = 0;
        st.hover_idx = None;
        st.hover_refresh = false;
        resize_and_position_popup(st, true);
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
            self.target = Some(crate::graphics::hwnd_target(&self.factory, &rt_props, &hwnd_props)?);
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

        if self.icon_cache.len() > 64 {
            self.icon_cache.clear();
        }
        let entries = self.entries.clone();
        for e in &entries {
            let key = e.icon_cache_key();
            if key != 0 && !self.icon_cache.contains_key(&key) {
                let mut found: Option<ID2D1Bitmap> = None;
                if e.hicon != 0 {
                    found = unsafe { hicon_to_d2d_bitmap_sized(&target, e.hicon, 48) };
                }
                if found.is_none() {
                    let exe_opt = e.exe_path.clone().or_else(|| {
                        if e.pid != 0 { get_process_exe_path(e.pid) } else { None }
                    });
                    if let Some(exe) = exe_opt {
                        let hi = extract_hires_exe_hicon(&exe, 48);
                        if hi != 0 {
                            found = unsafe { hicon_to_d2d_bitmap_sized(&target, hi, 48) };
                            unsafe {
                                let _ = DestroyIcon(HICON(hi as *mut c_void));
                            }
                        }
                    }
                }
                self.icon_cache.insert(key, found);
            }
        }

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, &b_card);
            target.DrawRectangle(&D2D_RECT_F { left: 0.5, top: 0.5, right: w - 0.5, bottom: h - 0.5 }, &b_border, 1.0, None);
        }

        // Header
        let hdr_lbl = if entries.is_empty() {
            "Фоновые программы (Трей)".to_string()
        } else {
            format!("Трей ({})", entries.len())
        };
        self.draw_str(&target, &hdr_lbl, &bold_fmt, D2D_RECT_F { left: 12.0, top: 4.0, right: w - 76.0, bottom: TP_HDR_H as f32 }, &b_text);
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
                "Нет фоновых программ в трее",
                &small_fmt,
                D2D_RECT_F { left: 14.0, top: (TP_HDR_H + 6) as f32, right: w - 14.0, bottom: h - 6.0 },
                &b_muted,
            );
        } else {
            let max_off = entries.len().saturating_sub(TP_MAX_VISIBLE);
            let off = self.scroll_offset.min(max_off);
            for (vis_i, e) in entries.iter().skip(off).take(TP_MAX_VISIBLE).enumerate() {
                let y = (TP_HDR_H + 5) as f32 + (vis_i as f32) * (TP_ROW_H as f32);
                let r = D2D_RECT_F { left: 8.0, top: y + 1.0, right: w - 8.0, bottom: y + (TP_ROW_H as f32) - 1.0 };
                if self.hover_idx == Some(vis_i) {
                    unsafe {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 7.0, radiusY: 7.0 }, &b_soft);
                    }
                }
                let key = e.icon_cache_key();
                if let Some(Some(bmp)) = self.icon_cache.get(&key) {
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

        if unsafe { target.EndDraw(None, None) }.is_err() {
            self.target = None;
            self.loaded_theme = None;
            self.icon_cache.clear();
        }
        Ok(())
    }
}

pub fn build_background_tray_menu(entry: &TrayIconEntry) -> Vec<TmItem> {
    let mut items = Vec::new();
    let title: String = entry.tooltip.chars().take(26).collect();
    if let Some(ref exe) = entry.exe_path {
        items.push(TmItem {
            label: format!("• {}", if title.is_empty() { "Фоновое приложение" } else { &title }),
            danger: false,
            action: TmAction::LaunchExe(exe.clone()),
        });
        items.push(TmItem {
            label: "Открыть / Показать".to_string(),
            danger: false,
            action: if !entry.hwnd().0.is_null() {
                TmAction::Restore(entry.hwnd())
            } else {
                TmAction::LaunchExe(exe.clone())
            },
        });
        items.push(TmItem {
            label: "Открыть папку программы".to_string(),
            danger: false,
            action: TmAction::OpenExeFolder(exe.clone()),
        });
    } else if !entry.hwnd().0.is_null() {
        items.push(TmItem {
            label: "Открыть / Показать".to_string(),
            danger: false,
            action: TmAction::Restore(entry.hwnd()),
        });
    }
    if entry.pid != 0 {
        items.push(TmItem {
            label: "Завершить процесс (Kill)".to_string(),
            danger: true,
            action: TmAction::KillProcess(entry.pid),
        });
    }
    items
}

unsafe extern "system" fn tp_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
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
                let _ = KillTimer(hwnd, TP_REFRESH_TIMER);
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_APP_TRAY_REFRESH => {
            if IsWindowVisible(hwnd).as_bool() {
                st.entries = get_tray_icons(&st.visible_pids);
                resize_and_position_popup(st, false);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TP_REFRESH_TIMER {
                let _ = KillTimer(hwnd, TP_REFRESH_TIMER);
                if IsWindowVisible(hwnd).as_bool() {
                    st.entries = get_tray_icons(&st.visible_pids);
                    resize_and_position_popup(st, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if st.entries.len() > TP_MAX_VISIBLE {
                let delta = ((wparam.0 >> 16) as i16) as i32;
                let max_off = st.entries.len().saturating_sub(TP_MAX_VISIBLE);
                if delta > 0 {
                    st.scroll_offset = st.scroll_offset.saturating_sub(1);
                } else if delta < 0 {
                    st.scroll_offset = (st.scroll_offset + 1).min(max_off);
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
            let hr = y >= 4.0 && y <= 30.0 && x >= w - 74.0 && x <= w - 8.0;
            let vis_cnt = st.entries.len().min(TP_MAX_VISIBLE);
            let idx = if y > (TP_HDR_H + 5) as f32 {
                let i = ((y - (TP_HDR_H + 5) as f32) / TP_ROW_H as f32).floor() as isize;
                if i >= 0 && (i as usize) < vis_cnt {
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
                st.entries = get_tray_icons(&st.visible_pids);
                let _ = SetTimer(hwnd, TP_REFRESH_TIMER, 350, None);
                resize_and_position_popup(st, false);
                return LRESULT(0);
            }
            if y > (TP_HDR_H + 5) as f32 {
                let vis_i = ((y - (TP_HDR_H + 5) as f32) / TP_ROW_H as f32).floor() as isize;
                let max_off = st.entries.len().saturating_sub(TP_MAX_VISIBLE);
                let idx = st.scroll_offset.min(max_off) + vis_i.max(0) as usize;
                if vis_i >= 0 && (vis_i as usize) < TP_MAX_VISIBLE && idx < st.entries.len() {
                    let entry = st.entries[idx].clone();
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    if msg == WM_RBUTTONDOWN
                        && (entry.source == TrayIconSource::BackgroundApp || entry.callback_msg == 0)
                    {
                        let items = build_background_tray_menu(&entry);
                        show_task_menu(st.tm_hwnd, pt.x, st.anchor_tb_top, items);
                    } else {
                        send_tray_icon_click(
                            &entry,
                            msg == WM_RBUTTONDOWN,
                            msg == WM_LBUTTONDBLCLK,
                            pt.x,
                            pt.y,
                        );
                    }
                }
            }
            LRESULT(0)
        }
        WM_SHOWWINDOW if wparam.0 == 0 => {
            st.target = None;
            st.loaded_theme = None;
            st.icon_cache.clear();
            st.b_card = None;
            st.b_pill = None;
            st.b_soft = None;
            st.b_border = None;
            st.b_text = None;
            st.b_muted = None;
            st.b_accent = None;
            LRESULT(0)
        }
        WM_PAINT => {
            if IsWindowVisible(hwnd).as_bool() {
                let _ = st.render();
            }
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, TP_REFRESH_TIMER);
            let _ = Box::from_raw(ptr);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ---------------- GLASS TRAY TOAST NOTIFICATION (NIF_INFO) ----------------

const TOAST_W: i32 = 344;
const TOAST_H: i32 = 88;
const TOAST_TIMER: usize = 92;
static TOAST_HWND: AtomicIsize = AtomicIsize::new(0);

struct TrayToastState {
    hwnd: HWND,
    factory: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    dpi: f32,
    loaded_theme: Option<ThemeId>,
    title_fmt: IDWriteTextFormat,
    body_fmt: IDWriteTextFormat,
    app_fmt: IDWriteTextFormat,
    b_card: Option<ID2D1SolidColorBrush>,
    b_border: Option<ID2D1SolidColorBrush>,
    b_text: Option<ID2D1SolidColorBrush>,
    b_muted: Option<ID2D1SolidColorBrush>,
    b_accent: Option<ID2D1SolidColorBrush>,
    icon_bmp: Option<ID2D1Bitmap>,
    icon_pid: u32,
    settings: AppSettings,
    toast: TrayToast,
    width: u32,
    height: u32,
    utf16_buf: Vec<u16>,
}

impl TrayToastState {
    fn ensure_target(&mut self) -> Result<()> {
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
                pixelSize: D2D_SIZE_U {
                    width: self.width.max(1),
                    height: self.height.max(1),
                },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            self.target = Some(crate::graphics::hwnd_target(&self.factory, &rt_props, &hwnd_props)?);
            self.loaded_theme = None;
            self.icon_bmp = None;
            self.icon_pid = 0;
        }
        if self.loaded_theme != Some(self.settings.theme) {
            let rt: ID2D1RenderTarget = self.target.as_ref().unwrap().cast()?;
            let p = self.settings.theme.palette();
            let mk = |col: D2D1_COLOR_F| -> Result<ID2D1SolidColorBrush> {
                unsafe { rt.CreateSolidColorBrush(&col, None) }
            };
            self.b_card = Some(mk(p.dock)?);
            self.b_border = Some(mk(p.border)?);
            self.b_text = Some(mk(p.text)?);
            self.b_muted = Some(mk(p.muted)?);
            self.b_accent = Some(mk(p.accent)?);
            self.loaded_theme = Some(self.settings.theme);
        }
        Ok(())
    }

    fn draw_str(
        &mut self,
        target: &ID2D1HwndRenderTarget,
        text: &str,
        fmt: &IDWriteTextFormat,
        rect: D2D_RECT_F,
        brush: &ID2D1SolidColorBrush,
    ) {
        self.utf16_buf.clear();
        self.utf16_buf.extend(text.encode_utf16());
        unsafe {
            target.DrawText(
                &self.utf16_buf,
                fmt,
                &rect,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    fn render(&mut self) -> Result<()> {
        self.ensure_target()?;
        let target = self.target.as_ref().unwrap().clone();
        let scale = (self.dpi / 96.0).max(1.0);
        let w = self.width as f32 / scale;
        let h = self.height as f32 / scale;

        if self.toast.pid != 0 && self.icon_pid != self.toast.pid {
            self.icon_bmp = None;
            if let Some(exe) = get_process_exe_path(self.toast.pid) {
                let hi = extract_hires_exe_hicon(&exe, 48);
                if hi != 0 {
                    self.icon_bmp = unsafe { hicon_to_d2d_bitmap_sized(&target, hi, 48) };
                    unsafe {
                        let _ = DestroyIcon(HICON(hi as *mut c_void));
                    }
                }
            }
            self.icon_pid = self.toast.pid;
        }

        let b_card = self.b_card.as_ref().unwrap().clone();
        let b_border = self.b_border.as_ref().unwrap().clone();
        let b_text = self.b_text.as_ref().unwrap().clone();
        let b_muted = self.b_muted.as_ref().unwrap().clone();
        let b_accent = self.b_accent.as_ref().unwrap().clone();
        let title_fmt = self.title_fmt.clone();
        let body_fmt = self.body_fmt.clone();
        let app_fmt = self.app_fmt.clone();
        let icon_bmp = self.icon_bmp.clone();
        let app_name = self.toast.app_name.clone();
        let title = if self.toast.title.is_empty() {
            app_name.clone()
        } else {
            self.toast.title.clone()
        };
        let body = self.toast.body.clone();

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, &b_card);
            target.DrawRectangle(&D2D_RECT_F { left: 0.5, top: 0.5, right: w - 0.5, bottom: h - 0.5 }, &b_border, 1.0, None);
            // Left accent stripe
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: 6.0, top: 12.0, right: 9.5, bottom: h - 12.0 },
                    radiusX: 2.0,
                    radiusY: 2.0,
                },
                &b_accent,
            );
            if let Some(ref bmp) = icon_bmp {
                target.DrawBitmap(
                    bmp,
                    Some(&D2D_RECT_F { left: 18.0, top: 22.0, right: 50.0, bottom: 54.0 }),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            } else {
                draw_gear_icon(&target, 34.0, 38.0, &b_accent);
            }
        }

        self.draw_str(
            &target,
            &title,
            &title_fmt,
            D2D_RECT_F { left: 60.0, top: 10.0, right: w - 14.0, bottom: 29.0 },
            &b_text,
        );
        self.draw_str(
            &target,
            &body,
            &body_fmt,
            D2D_RECT_F { left: 60.0, top: 30.0, right: w - 14.0, bottom: h - 22.0 },
            &b_muted,
        );
        if !app_name.is_empty() && app_name != title {
            self.draw_str(
                &target,
                &app_name,
                &app_fmt,
                D2D_RECT_F { left: 60.0, top: h - 20.0, right: w - 14.0, bottom: h - 6.0 },
                &b_accent,
            );
        }

        if unsafe { target.EndDraw(None, None) }.is_err() {
            self.target = None;
            self.loaded_theme = None;
            self.icon_bmp = None;
            self.icon_pid = 0;
        }
        Ok(())
    }
}

pub fn show_tray_toast(toast: TrayToast, tb_hwnd: HWND, settings: &AppSettings) {
    unsafe {
        let mut raw = TOAST_HWND.load(Ordering::Relaxed);
        if raw == 0 || !IsWindow(HWND(raw as *mut c_void)).as_bool() {
            let Ok(instance) = GetModuleHandleW(None) else {
                return;
            };
            let cls = w!("RustShellTrayToastClass");
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(toast_proc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
                lpszClassName: cls,
                ..Default::default()
            };
            RegisterClassExW(&wc);

            let Ok(factory) = crate::graphics::shell_factory() else {
                return;
            };
            let Ok(dwrite) = DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) else {
                return;
            };
            let mk_fmt = |size: f32, weight: DWRITE_FONT_WEIGHT, wrap: DWRITE_WORD_WRAPPING| -> Result<IDWriteTextFormat> {
                let f = dwrite.CreateTextFormat(
                    w!("Segoe UI Variable Text"),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("ru-ru"),
                )?;
                f.SetWordWrapping(wrap)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
                f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
                Ok(f)
            };
            let (Ok(title_fmt), Ok(body_fmt), Ok(app_fmt)) = (
                mk_fmt(13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_WORD_WRAPPING_NO_WRAP),
                mk_fmt(11.8, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_WORD_WRAPPING_WRAP),
                mk_fmt(10.2, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_WORD_WRAPPING_NO_WRAP),
            ) else {
                return;
            };

            let d = GetDpiForWindow(tb_hwnd);
            let dpi = if d > 0 { d as f32 } else { 96.0 };
            let st = Box::new(TrayToastState {
                hwnd: HWND::default(),
                factory,
                target: None,
                dpi,
                loaded_theme: None,
                title_fmt,
                body_fmt,
                app_fmt,
                b_card: None,
                b_border: None,
                b_text: None,
                b_muted: None,
                b_accent: None,
                icon_bmp: None,
                icon_pid: 0,
                settings: settings.clone(),
                toast: toast.clone(),
                width: TOAST_W as u32,
                height: TOAST_H as u32,
                utf16_buf: Vec::with_capacity(256),
            });
            let ptr = Box::into_raw(st);
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                cls,
                w!("Rust Tray Notification"),
                WS_POPUP,
                0,
                0,
                TOAST_W,
                TOAST_H,
                None,
                None,
                instance,
                None,
            ) else {
                let _ = Box::from_raw(ptr);
                return;
            };
            (*ptr).hwnd = hwnd;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
            apply_tp_backdrop(hwnd, settings);
            raw = hwnd.0 as isize;
            TOAST_HWND.store(raw, Ordering::Relaxed);
        }

        let hwnd = HWND(raw as *mut c_void);
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayToastState;
        if ptr.is_null() {
            return;
        }
        let st = &mut *ptr;
        let d = GetDpiForWindow(tb_hwnd);
        if d > 0 {
            st.dpi = d as f32;
        }
        let scale = (st.dpi / 96.0).max(1.0);
        let phys_w = ((TOAST_W as f32) * scale).round() as i32;
        let phys_h = ((TOAST_H as f32) * scale).round() as i32;
        st.width = phys_w.max(1) as u32;
        st.height = phys_h.max(1) as u32;
        st.settings = settings.clone();
        st.loaded_theme = None;
        st.toast = toast;
        apply_tp_backdrop(hwnd, settings);
        if let Some(ref target) = st.target {
            target.SetDpi(st.dpi, st.dpi);
            let _ = target.Resize(&D2D_SIZE_U { width: st.width, height: st.height });
        }

        let hmon = if !tb_hwnd.0.is_null() && IsWindow(tb_hwnd).as_bool() {
            MonitorFromWindow(tb_hwnd, MONITOR_DEFAULTTONEAREST)
        } else {
            MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTONEAREST)
        };
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (mon_rc, work_rc) = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            (mi.rcMonitor, mi.rcWork)
        } else {
            let sw = GetSystemMetrics(SM_CXSCREEN).max(800);
            let sh = GetSystemMetrics(SM_CYSCREEN).max(600);
            let r = RECT { left: 0, top: 0, right: sw, bottom: sh };
            (r, r)
        };
        let mut tb_rect = RECT::default();
        let tb_top = if !tb_hwnd.0.is_null()
            && GetWindowRect(tb_hwnd, &mut tb_rect).is_ok()
            && tb_rect.top > mon_rc.top + 100
        {
            tb_rect.top
        } else {
            work_rc.bottom.min(mon_rc.bottom - ((56.0 * scale).round() as i32))
        };
        let margin = (14.0 * scale).round() as i32;
        let x = (work_rc.right - phys_w - margin).max(work_rc.left + 8);
        let y = (tb_top - phys_h - margin).max(work_rc.top + 8);
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            phys_w,
            phys_h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let _ = SetTimer(hwnd, TOAST_TIMER, 5500, None);
        let _ = InvalidateRect(hwnd, None, false);
    }
}

unsafe extern "system" fn toast_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayToastState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER => {
            if wparam.0 == TOAST_TIMER {
                let _ = KillTimer(hwnd, TOAST_TIMER);
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            let _ = KillTimer(hwnd, TOAST_TIMER);
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let _ = KillTimer(hwnd, TOAST_TIMER);
            let _ = ShowWindow(hwnd, SW_HIDE);
            let target = HWND(st.toast.owner_hwnd as *mut c_void);
            if !target.0.is_null() && IsWindow(target).as_bool() {
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(target, SW_SHOW);
                if IsIconic(target).as_bool() {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(target, SW_RESTORE);
                }
                crate::taskbar::focus_responsive_window(target);
            }
            LRESULT(0)
        }
        WM_SHOWWINDOW if wparam.0 == 0 => {
            let _ = KillTimer(hwnd, TOAST_TIMER);
            st.target = None;
            st.loaded_theme = None;
            st.b_card = None;
            st.b_border = None;
            st.b_text = None;
            st.b_muted = None;
            st.b_accent = None;
            st.icon_bmp = None;
            st.icon_pid = 0;
            LRESULT(0)
        }
        WM_PAINT => {
            if IsWindowVisible(hwnd).as_bool() {
                let _ = st.render();
            }
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, TOAST_TIMER);
            TOAST_HWND.store(0, Ordering::Relaxed);
            let _ = Box::from_raw(ptr);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

// ---------------- GLASS MEDIA CARD FLYOUT (VARIANT D) ----------------

const MC_W: i32 = 316;
const MC_H: i32 = 126;
const MC_TIMER: usize = 93;
static MEDIA_CARD_HWND: AtomicIsize = AtomicIsize::new(0);

pub fn hide_media_card() {
    let raw = MEDIA_CARD_HWND.load(Ordering::Relaxed);
    if raw != 0 {
        unsafe {
            let h = HWND(raw as *mut c_void);
            if IsWindow(h).as_bool() && IsWindowVisible(h).as_bool() {
                let _ = KillTimer(h, MC_TIMER);
                let _ = ShowWindow(h, SW_HIDE);
            }
        }
    }
}

pub fn destroy_aux_popups() {
    for atom in [&MEDIA_CARD_HWND, &TOAST_HWND] {
        let raw = atom.swap(0, Ordering::Relaxed);
        if raw != 0 {
            unsafe {
                let h = HWND(raw as *mut c_void);
                if IsWindow(h).as_bool() {
                    let _ = DestroyWindow(h);
                }
            }
        }
    }
}

fn fmt_mm_ss(ms: u64) -> String {
    let secs = ms / 1000;
    format!("{}:{:02}", secs / 60, secs % 60)
}

struct MediaCardState {
    hwnd: HWND,
    main_hwnd: HWND,
    factory: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    dpi: f32,
    loaded_theme: Option<ThemeId>,
    player_fmt: IDWriteTextFormat,
    title_fmt: IDWriteTextFormat,
    artist_fmt: IDWriteTextFormat,
    btn_fmt: IDWriteTextFormat,
    b_card: Option<ID2D1SolidColorBrush>,
    b_pill: Option<ID2D1SolidColorBrush>,
    b_soft: Option<ID2D1SolidColorBrush>,
    b_border: Option<ID2D1SolidColorBrush>,
    b_text: Option<ID2D1SolidColorBrush>,
    b_muted: Option<ID2D1SolidColorBrush>,
    b_accent: Option<ID2D1SolidColorBrush>,
    settings: AppSettings,
    info: NowPlayingInfo,
    hover_btn: Option<u8>,
    width: u32,
    height: u32,
    utf16_buf: Vec<u16>,
}

impl MediaCardState {
    fn ensure_target(&mut self) -> Result<()> {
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
                pixelSize: D2D_SIZE_U {
                    width: self.width.max(1),
                    height: self.height.max(1),
                },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            self.target = Some(crate::graphics::hwnd_target(&self.factory, &rt_props, &hwnd_props)?);
            self.loaded_theme = None;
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

    fn draw_str(
        &mut self,
        target: &ID2D1HwndRenderTarget,
        text: &str,
        fmt: &IDWriteTextFormat,
        rect: D2D_RECT_F,
        brush: &ID2D1SolidColorBrush,
    ) {
        self.utf16_buf.clear();
        self.utf16_buf.extend(text.encode_utf16());
        unsafe {
            target.DrawText(
                &self.utf16_buf,
                fmt,
                &rect,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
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
        let player_fmt = self.player_fmt.clone();
        let title_fmt = self.title_fmt.clone();
        let artist_fmt = self.artist_fmt.clone();
        let btn_fmt = self.btn_fmt.clone();

        let title = if self.info.title.is_empty() {
            "Нет активного трека".to_string()
        } else {
            self.info.title.clone()
        };
        let artist = if self.info.artist.is_empty() {
            self.info.player.clone()
        } else {
            self.info.artist.clone()
        };
        let playing = self.info.playing;

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, &b_card);
            target.DrawRectangle(&D2D_RECT_F { left: 0.5, top: 0.5, right: w - 0.5, bottom: h - 0.5 }, &b_border, 1.0, None);

            // Stylized glass music badge on the left
            let cov = D2D_RECT_F { left: 14.0, top: 14.0, right: 62.0, bottom: 62.0 };
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: cov, radiusX: 11.0, radiusY: 11.0 }, &b_soft);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: cov, radiusX: 11.0, radiusY: 11.0 }, &b_accent, 1.0, None);
            // 3 equalizer bars inside the cover badge
            let bars: [(f32, f32); 3] = if playing {
                [(27.0, 22.0), (36.5, 30.0), (46.0, 18.0)]
            } else {
                [(27.0, 12.0), (36.5, 16.0), (46.0, 12.0)]
            };
            for (bx, bh) in bars {
                target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: bx, top: 52.0 - bh, right: bx + 4.5, bottom: 52.0 },
                        radiusX: 2.0,
                        radiusY: 2.0,
                    },
                    &b_accent,
                );
            }
        }

        let player_lbl = if self.info.player.is_empty() {
            "Плеер".to_string()
        } else {
            self.info.player.clone()
        };
        let only_pat = is_media_only_patefon();
        let lock_lbl = if only_pat { "✓ Патефонъ" } else { "Все плееры" };
        let lock_r = D2D_RECT_F { left: w - 102.0, top: 9.0, right: w - 12.0, bottom: 27.0 };
        unsafe {
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: lock_r, radiusX: 6.0, radiusY: 6.0 },
                if only_pat { &b_soft } else { &b_pill },
            );
        }
        self.draw_str(
            &target,
            lock_lbl,
            &btn_fmt,
            lock_r,
            if only_pat { &b_accent } else { &b_muted },
        );

        self.draw_str(
            &target,
            &player_lbl,
            &player_fmt,
            D2D_RECT_F { left: 74.0, top: 12.0, right: w - 108.0, bottom: 27.0 },
            &b_accent,
        );
        self.draw_str(
            &target,
            &title,
            &title_fmt,
            D2D_RECT_F { left: 74.0, top: 27.0, right: w - 14.0, bottom: 48.0 },
            &b_text,
        );
        self.draw_str(
            &target,
            &artist,
            &artist_fmt,
            D2D_RECT_F { left: 74.0, top: 46.0, right: w - 14.0, bottom: 64.0 },
            &b_muted,
        );

        // Live song progress bar + MM:SS / MM:SS when real SMTC duration exists
        if self.info.duration_ms > 0 {
            let prog = self.info.live_progress();
            let cur_ms = ((self.info.duration_ms as f32) * prog).round() as u64;
            let time_lbl = format!("{} / {}", fmt_mm_ss(cur_ms), fmt_mm_ss(self.info.duration_ms));
            let track_r = D2D_RECT_F { left: 14.0, top: 70.0, right: w - 88.0, bottom: 74.0 };
            let fill_w = (track_r.right - track_r.left) * prog;
            unsafe {
                target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: track_r, radiusX: 2.0, radiusY: 2.0 },
                    &b_pill,
                );
                if fill_w > 1.5 {
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: track_r.left,
                                top: track_r.top,
                                right: (track_r.left + fill_w).min(track_r.right),
                                bottom: track_r.bottom,
                            },
                            radiusX: 2.0,
                            radiusY: 2.0,
                        },
                        &b_accent,
                    );
                }
            }
            self.draw_str(
                &target,
                &time_lbl,
                &player_fmt,
                D2D_RECT_F { left: w - 82.0, top: 64.0, right: w - 12.0, bottom: 80.0 },
                &b_muted,
            );
        }

        // Bottom transport buttons: «  ▶/❚❚  »
        let btn_y0 = 84.0;
        let btn_y1 = h - 10.0;
        let gap = 8.0;
        let bw = (w - 28.0 - gap * 2.0) / 3.0;
        let play_sym = if playing { "❚❚  Пауза" } else { "▶  Играть" };
        for (k, lbl) in [(0u8, "«  Назад"), (1u8, play_sym), (2u8, "Вперед  »")] {
            let bx0 = 14.0 + (k as f32) * (bw + gap);
            let br = D2D_RECT_F { left: bx0, top: btn_y0, right: bx0 + bw, bottom: btn_y1 };
            let active = self.hover_btn == Some(k) || (k == 1 && playing);
            unsafe {
                target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: br, radiusX: 8.0, radiusY: 8.0 },
                    if active { &b_soft } else { &b_pill },
                );
            }
            self.draw_str(&target, lbl, &btn_fmt, br, if k == 1 && playing { &b_accent } else { &b_text });
        }

        if unsafe { target.EndDraw(None, None) }.is_err() {
            self.target = None;
            self.loaded_theme = None;
        }
        Ok(())
    }
}

pub fn update_media_card_info(info: NowPlayingInfo) {
    let raw = MEDIA_CARD_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    unsafe {
        let hwnd = HWND(raw as *mut c_void);
        if !IsWindow(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() {
            return;
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut MediaCardState;
        if !ptr.is_null() {
            (*ptr).info = info;
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

pub fn toggle_media_card(
    info: NowPlayingInfo,
    anchor_x: i32,
    tb_top: i32,
    tb_hwnd: HWND,
    main_hwnd: HWND,
    settings: &AppSettings,
) {
    unsafe {
        let mut raw = MEDIA_CARD_HWND.load(Ordering::Relaxed);
        if raw != 0 && IsWindow(HWND(raw as *mut c_void)).as_bool() {
            let h = HWND(raw as *mut c_void);
            if IsWindowVisible(h).as_bool() {
                let _ = KillTimer(h, MC_TIMER);
                let _ = ShowWindow(h, SW_HIDE);
                return;
            }
        }
        if raw == 0 || !IsWindow(HWND(raw as *mut c_void)).as_bool() {
            let Ok(instance) = GetModuleHandleW(None) else {
                return;
            };
            let cls = w!("RustShellMediaCardClass");
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(media_card_proc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
                lpszClassName: cls,
                ..Default::default()
            };
            RegisterClassExW(&wc);

            let Ok(factory) = crate::graphics::shell_factory() else {
                return;
            };
            let Ok(dwrite) = DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) else {
                return;
            };
            let mk_fmt = |size: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT| -> Result<IDWriteTextFormat> {
                let f = dwrite.CreateTextFormat(
                    w!("Segoe UI Variable Text"),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("ru-ru"),
                )?;
                f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                f.SetTextAlignment(align)?;
                Ok(f)
            };
            let (Ok(player_fmt), Ok(title_fmt), Ok(artist_fmt), Ok(btn_fmt)) = (
                mk_fmt(10.2, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING),
                mk_fmt(13.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING),
                mk_fmt(11.8, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING),
                mk_fmt(11.2, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER),
            ) else {
                return;
            };
            let d = GetDpiForWindow(tb_hwnd);
            let dpi = if d > 0 { d as f32 } else { 96.0 };
            let st = Box::new(MediaCardState {
                hwnd: HWND::default(),
                main_hwnd,
                factory,
                target: None,
                dpi,
                loaded_theme: None,
                player_fmt,
                title_fmt,
                artist_fmt,
                btn_fmt,
                b_card: None,
                b_pill: None,
                b_soft: None,
                b_border: None,
                b_text: None,
                b_muted: None,
                b_accent: None,
                settings: settings.clone(),
                info: info.clone(),
                hover_btn: None,
                width: MC_W as u32,
                height: MC_H as u32,
                utf16_buf: Vec::with_capacity(128),
            });
            let ptr = Box::into_raw(st);
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                cls,
                w!("Rust Media Card"),
                WS_POPUP,
                0,
                0,
                MC_W,
                MC_H,
                None,
                None,
                instance,
                None,
            ) else {
                let _ = Box::from_raw(ptr);
                return;
            };
            (*ptr).hwnd = hwnd;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
            apply_tp_backdrop(hwnd, settings);
            raw = hwnd.0 as isize;
            MEDIA_CARD_HWND.store(raw, Ordering::Relaxed);
        }

        let hwnd = HWND(raw as *mut c_void);
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut MediaCardState;
        if ptr.is_null() {
            return;
        }
        let st = &mut *ptr;
        let d = GetDpiForWindow(tb_hwnd);
        if d > 0 {
            st.dpi = d as f32;
        }
        let scale = (st.dpi / 96.0).max(1.0);
        let phys_w = ((MC_W as f32) * scale).round() as i32;
        let phys_h = ((MC_H as f32) * scale).round() as i32;
        st.width = phys_w.max(1) as u32;
        st.height = phys_h.max(1) as u32;
        st.main_hwnd = main_hwnd;
        st.settings = settings.clone();
        st.loaded_theme = None;
        st.info = info;
        st.hover_btn = None;
        apply_tp_backdrop(hwnd, settings);
        if let Some(ref target) = st.target {
            target.SetDpi(st.dpi, st.dpi);
            let _ = target.Resize(&D2D_SIZE_U { width: st.width, height: st.height });
        }

        let work = monitor_work_area_at(POINT {
            x: anchor_x,
            y: tb_top,
        });
        let min_x = work.left + 8;
        let max_x = (work.right - phys_w - 8).max(min_x);
        let x = (anchor_x - phys_w / 2).clamp(min_x, max_x);
        let min_y = work.top + 8;
        let max_y = (work.bottom - phys_h - 8).max(min_y);
        let y = (tb_top - phys_h - 10).clamp(min_y, max_y);
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, phys_w, phys_h, SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetTimer(hwnd, MC_TIMER, 500, None);
        let _ = InvalidateRect(hwnd, None, false);
    }
}

unsafe extern "system" fn media_card_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut MediaCardState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;
    let scale = (st.dpi / 96.0).max(1.0);
    let w = st.width as f32 / scale;
    let h = st.height as f32 / scale;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == 0 {
                let _ = KillTimer(hwnd, MC_TIMER);
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == MC_TIMER && IsWindowVisible(hwnd).as_bool() && st.info.playing && st.info.duration_ms > 0 {
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
            let hb = if y >= 82.0 && y <= h - 8.0 && x >= 14.0 && x <= w - 14.0 {
                let bw = (w - 28.0 - 16.0) / 3.0;
                let idx = ((x - 14.0) / (bw + 8.0)).floor() as i32;
                if (0..=2).contains(&idx) { Some(idx as u8) } else { None }
            } else {
                None
            };
            if hb != st.hover_btn {
                st.hover_btn = hb;
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
            if y >= 7.0 && y <= 29.0 && x >= w - 104.0 && x <= w - 10.0 {
                crate::window::toggle_media_only_patefon_from_taskbar(st.main_hwnd);
                st.settings.media_only_patefon = is_media_only_patefon();
                let _ = InvalidateRect(hwnd, None, false);
            } else if y >= 82.0 && y <= h - 8.0 && x >= 14.0 && x <= w - 14.0 {
                let bw = (w - 28.0 - 16.0) / 3.0;
                let idx = ((x - 14.0) / (bw + 8.0)).floor() as i32;
                if (0..=2).contains(&idx) {
                    send_media_key(idx as u8);
                    if idx == 1 {
                        let cur_ms = ((st.info.duration_ms as f32) * st.info.live_progress()).round() as u64;
                        st.info.playing = !st.info.playing;
                        st.info.position_ms = cur_ms;
                        st.info.updated_at_ms = if st.info.playing {
                            windows::Win32::System::SystemInformation::GetTickCount64()
                        } else {
                            0
                        };
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            } else {
                let _ = KillTimer(hwnd, MC_TIMER);
                let _ = ShowWindow(hwnd, SW_HIDE);
                focus_active_media_player();
            }
            LRESULT(0)
        }
        WM_SHOWWINDOW if wparam.0 == 0 => {
            st.target = None;
            st.loaded_theme = None;
            st.b_card = None;
            st.b_pill = None;
            st.b_soft = None;
            st.b_border = None;
            st.b_text = None;
            st.b_muted = None;
            st.b_accent = None;
            LRESULT(0)
        }
        WM_PAINT => {
            if IsWindowVisible(hwnd).as_bool() {
                let _ = st.render();
            }
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, MC_TIMER);
            MEDIA_CARD_HWND.store(0, Ordering::Relaxed);
            let _ = Box::from_raw(ptr);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
