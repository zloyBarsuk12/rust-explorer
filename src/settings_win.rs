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
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_LCONTROL,
    VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::fan_control::{
    apply_fan_profile, get_snapshot, open_fan_control_ui, trigger_immediate_rescan,
    trigger_install_dataserver_plugin, FanProfile,
};
use crate::punto::set_hotkey_recording;
use crate::settings::{
    format_hotkey_label, AppSettings, BackdropMode, TaskbarStyle, ThemeId,
};
use crate::sys_controls::is_process_elevated;

const SW_LOG_W: i32 = 716;
const SW_LOG_H: i32 = 628;
const NAV_W: f32 = 178.0;
const HDR_H: f32 = 52.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SliderKind {
    Opacity,
    FontScale,
    IconScale,
}

#[derive(Clone)]
enum SwAction {
    Close,
    SelectTab(usize),
    SetTheme(ThemeId),
    SetBackdrop(BackdropMode),
    SetExplorerFont(u8),
    FontStep(i16),
    Slider { kind: SliderKind, track_l: f32, track_r: f32 },
    ToggleShowHidden,
    SetTaskbarStyle(TaskbarStyle),
    ToggleTaskbarEnabled,
    ToggleTaskbarCompact,
    ToggleHideWinTaskbar,
    ToggleWidgetThermal,
    ToggleWidgetCpuRam,
    ToggleWidgetMedia,
    ToggleWidgetWeather,
    ToggleTaskbarNetwork,
    ToggleGuard,
    ToggleWidgetPeriphBattery,
    AddTaskbarDivider,
    ClearTaskbarDividers,
    ToggleDeskClock,
    ToggleAnalog,
    ToggleDeskHw,
    ToggleDeskDrives,
    ToggleDeskNetwork,
    ToggleDeskLocked,
    ResetDeskPositions,
    SaveDesktopIcons,
    RestoreDesktopIcons,
    ToggleAutoRestoreDesktopIcons,
    ApplyFanProfile(FanProfile),
    OpenFanControlUi,
    InstallDataServerPlugin,
    RescanFanControl,
    RecordHotkey(u8),
    TogglePuntoAuto,
    SetRecordingFormat(crate::settings::RecordingFormat),
    ToggleSilentShellStart,
    ToggleExplorerWatchdog,
    ToggleAutoUpdates,
    CheckOrApplyUpdate,
    RelaunchAdmin,
    RollbackShell,
}

struct SwHit {
    l: f32,
    t: f32,
    r: f32,
    b: f32,
    act: SwAction,
}

const SENSOR_REFRESH: usize = 77;
const RELEASE_PAINT: usize = 78;
const PAINT_IDLE_MS: u32 = 850;
// A 96-DIP translation is an integer number of pixels at every Windows DPI.
// Fractional offsets would change text rasterization between strips at 125%.
fn strip_height(dpi: f32) -> u32 {
    (dpi as u32).max(1)
}

// Keep data that can change during a frame consistent across all strips.
struct FrameData {
    sensors: Option<crate::fan_control::ThermalSnapshot>,
    layout: Option<String>,
    restarts: u32,
}

impl FrameData {
    fn new(tab: usize) -> Self {
        Self {
            sensors: (tab == 3).then(get_snapshot),
            layout: (tab == 2).then(crate::desktop_icons::saved_layout_summary),
            restarts: if tab == 5 { crate::sys_controls::explorer_watchdog_restarts() } else { 0 },
        }
    }
}

struct Sample {
    fmt: IDWriteTextFormat,
    face: crate::renderer::paths::ExplorerFace,
    size: u8,
}

struct SettingsWinState {
    sample: Option<Sample>,
    dw: IDWriteFactory,
    hwnd: HWND,
    main_hwnd: HWND,
    target: Option<ID2D1RenderTarget>,
    frame_factory: Option<std::rc::Rc<ID2D1Factory>>,
    strip: Option<crate::strip::Strip>,
    legacy: bool,
    paint_range: (f32, f32),
    last_paint: Option<std::time::Instant>,
    dpi: f32,
    loaded_theme: Option<ThemeId>,
    title_fmt: IDWriteTextFormat,
    h2_fmt: IDWriteTextFormat,
    text_fmt: IDWriteTextFormat,
    sub_fmt: IDWriteTextFormat,
    center_fmt: IDWriteTextFormat,
    mono_fmt: IDWriteTextFormat,
    b_bg: Option<ID2D1SolidColorBrush>,
    b_sidebar: Option<ID2D1SolidColorBrush>,
    b_card: Option<ID2D1SolidColorBrush>,
    b_pill: Option<ID2D1SolidColorBrush>,
    b_soft: Option<ID2D1SolidColorBrush>,
    b_hover: Option<ID2D1SolidColorBrush>,
    b_border: Option<ID2D1SolidColorBrush>,
    b_text: Option<ID2D1SolidColorBrush>,
    b_muted: Option<ID2D1SolidColorBrush>,
    b_accent: Option<ID2D1SolidColorBrush>,
    b_success: Option<ID2D1SolidColorBrush>,
    b_danger: Option<ID2D1SolidColorBrush>,
    b_white: Option<ID2D1SolidColorBrush>,
    settings: AppSettings,
    active_tab: usize,
    recording_hotkey: Option<u8>,
    update_label: String,
    update_available: bool,
    hits: Vec<SwHit>,
    hover_idx: Option<usize>,
    drag_slider: Option<(SliderKind, f32, f32)>,
    width: u32,
    height: u32,
    utf16_buf: Vec<u16>,
}

pub fn create_settings_window(
    main_hwnd: HWND,
    settings: &AppSettings,
    update_label: &str,
) -> Result<HWND> {
    let instance = unsafe { GetModuleHandleW(None)? };
    let cls = w!("RustShellSettingsWindowClass");
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(sw_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: cls,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }

    let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };

    let mk = |font: PCWSTR, size: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT| -> Result<IDWriteTextFormat> {
        let f = unsafe {
            dwrite.CreateTextFormat(
                font,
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
        let d = GetDpiForWindow(main_hwnd);
        if d > 0 { d as f32 } else { 96.0 }
    };
    let scale = (init_dpi / 96.0).max(1.0);
    let phys_w = ((SW_LOG_W as f32) * scale).round() as i32;
    let phys_h = ((SW_LOG_H as f32) * scale).round() as i32;
    let sw = unsafe { GetSystemMetrics(SM_CXSCREEN).max(800) };
    let sh = unsafe { GetSystemMetrics(SM_CYSCREEN).max(600) };
    let x = (sw - phys_w) / 2;
    let y = ((sh - phys_h) / 2).max(20);

    let state = Box::new(SettingsWinState {
        sample: None,
        dw: dwrite.clone(),
        hwnd: HWND::default(),
        main_hwnd,
        target: None,
        frame_factory: None,
        strip: None,
        legacy: std::env::var("RUST_EXPLORER_RENDERER").as_deref() == Ok("auto"),
        paint_range: (f32::MIN, f32::MAX),
        last_paint: None,
        dpi: init_dpi,
        loaded_theme: None,
        title_fmt: mk(w!("Segoe UI Variable Text"), 14.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        h2_fmt: mk(w!("Segoe UI Variable Text"), 15.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        text_fmt: mk(w!("Segoe UI Variable Text"), 12.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        sub_fmt: mk(w!("Segoe UI Variable Text"), 11.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        center_fmt: mk(w!("Segoe UI Variable Text"), 12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER)?,
        mono_fmt: mk(w!("Consolas"), 12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER)?,
        b_bg: None,
        b_sidebar: None,
        b_card: None,
        b_pill: None,
        b_soft: None,
        b_hover: None,
        b_border: None,
        b_text: None,
        b_muted: None,
        b_accent: None,
        b_success: None,
        b_danger: None,
        b_white: None,
        settings: settings.clone(),
        active_tab: 0,
        recording_hotkey: None,
        update_label: update_label.to_string(),
        update_available: false,
        hits: Vec::with_capacity(64),
        hover_idx: None,
        drag_slider: None,
        width: phys_w.max(1) as u32,
        height: phys_h.max(1) as u32,
        utf16_buf: Vec::with_capacity(128),
    });
    let ptr = Box::into_raw(state);

    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_APPWINDOW,
            cls,
            crate::lang::wide(w!("Настройки Rust Shell"),w!("Rust Shell Settings")),
            WS_POPUP,
            x,
            y,
            phys_w,
            phys_h,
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
    apply_sw_backdrop(hwnd, settings);
    Ok(hwnd)
}

pub fn show_settings_window(sw_hwnd: HWND, tab: Option<usize>) {
    if sw_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(sw_hwnd, GWLP_USERDATA) as *mut SettingsWinState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            if let Some(t) = tab {
                st.active_tab = t.min(5);
                if IsWindowVisible(sw_hwnd).as_bool() {
                    st.set_sensor_refresh(true);
                }
            }
            let d = GetDpiForWindow(sw_hwnd);
            if d > 0 && (d as f32 - st.dpi).abs() > 1.0 {
                st.dpi = d as f32;
                let scale = (st.dpi / 96.0).max(1.0);
                let pw = ((SW_LOG_W as f32) * scale).round() as i32;
                let ph = ((SW_LOG_H as f32) * scale).round() as i32;
                st.width = pw.max(1) as u32;
                st.height = ph.max(1) as u32;
                let _ = SetWindowPos(sw_hwnd, HWND_TOP, 0, 0, pw, ph, SWP_NOMOVE | SWP_NOZORDER);
                st.release_surface();
            }
        }
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let _ = ShowWindow(sw_hwnd, SW_SHOW);
        let _ = SetForegroundWindow(sw_hwnd);
        let _ = InvalidateRect(sw_hwnd, None, false);
    }
}

pub fn toggle_settings_window(sw_hwnd: HWND) {
    if sw_hwnd.0.is_null() {
        return;
    }
    unsafe {
        if IsWindowVisible(sw_hwnd).as_bool() {
            let _ = ShowWindow(sw_hwnd, SW_HIDE);
        } else {
            show_settings_window(sw_hwnd, None);
        }
    }
}

pub fn sync_settings_window(
    sw_hwnd: HWND,
    settings: &AppSettings,
    update_label: &str,
    update_available: bool,
) {
    if sw_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(sw_hwnd, GWLP_USERDATA) as *mut SettingsWinState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            st.settings = settings.clone();
            st.update_label = update_label.to_string();
            st.update_available = update_available;
            st.loaded_theme = None;
            apply_sw_backdrop(sw_hwnd, settings);
            if IsWindowVisible(sw_hwnd).as_bool() {
                let _ = InvalidateRect(sw_hwnd, None, false);
            }
        }
    }
}

fn apply_sw_backdrop(hwnd: HWND, settings: &AppSettings) {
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

impl SettingsWinState {
    fn set_sensor_refresh(&self, visible: bool) {
        let enabled = visible && self.active_tab == 3;
        crate::fan_control::set_settings_panel(enabled);
        unsafe {
            if enabled {
                let _ = SetTimer(self.hwnd, SENSOR_REFRESH, 1500, None);
            } else {
                let _ = KillTimer(self.hwnd, SENSOR_REFRESH);
            }
        }
    }

    fn release_surface(&mut self) {
        self.strip = None;
        self.frame_factory = None;
        self.last_paint = None;
        self.target = None;
        self.loaded_theme = None;
        self.b_bg = None;
        self.b_sidebar = None;
        self.b_card = None;
        self.b_pill = None;
        self.b_soft = None;
        self.b_hover = None;
        self.b_border = None;
        self.b_text = None;
        self.b_muted = None;
        self.b_accent = None;
        self.b_success = None;
        self.b_danger = None;
        self.b_white = None;
    }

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
            let factory = crate::graphics::frame_factory()?;
            self.frame_factory = Some(factory.clone());
            if !self.legacy {
                if let Ok((strip, target)) = crate::strip::Strip::new(
                    &factory, &rt_props, self.width, strip_height(self.dpi),
                ) {
                    self.strip = Some(strip);
                    self.target = Some(target);
                }
            }
            if self.target.is_none() {
                self.target = Some(crate::graphics::hwnd_target(&factory, &rt_props, &hwnd_props)?.cast()?);
            }
            self.loaded_theme = None;
        }
        if self.loaded_theme != Some(self.settings.theme) {
            let rt: ID2D1RenderTarget = self.target.as_ref().unwrap().cast()?;
            let p = self.settings.theme.palette();
            let mk = |col: D2D1_COLOR_F| -> Result<ID2D1SolidColorBrush> {
                unsafe { rt.CreateSolidColorBrush(&col, None) }
            };
            let mut bg = p.clear;
            bg.a = (self.settings.taskbar_opacity + 0.16).clamp(0.32, 0.88);
            let mut sb = p.sidebar;
            sb.a = (bg.a + 0.08).clamp(0.36, 0.92);
            self.b_bg = Some(mk(bg)?);
            self.b_sidebar = Some(mk(sb)?);
            self.b_card = Some(mk(p.pill)?);
            self.b_pill = Some(mk(p.pill)?);
            self.b_soft = Some(mk(p.accent_soft)?);
            self.b_hover = Some(mk(p.hover)?);
            self.b_border = Some(mk(p.border)?);
            self.b_text = Some(mk(p.text)?);
            self.b_muted = Some(mk(p.muted)?);
            self.b_accent = Some(mk(p.accent)?);
            self.b_success = Some(mk(p.success)?);
            self.b_danger = Some(mk(p.danger)?);
            self.b_white = Some(mk(D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 })?);
            self.loaded_theme = Some(self.settings.theme);
        }
        Ok(())
    }

    fn draw_str(
        &mut self,
        target: &ID2D1RenderTarget,
        text: &str,
        fmt: &IDWriteTextFormat,
        rect: D2D_RECT_F,
        brush: &ID2D1SolidColorBrush,
    ) {
        if rect.bottom < self.paint_range.0 || rect.top > self.paint_range.1 {
            return;
        }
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

    fn draw_toggle_row(
        &mut self,
        target: &ID2D1RenderTarget,
        x: f32,
        y: f32,
        cw: f32,
        title: &str,
        subtitle: &str,
        checked: bool,
        act: SwAction,
    ) {
        let b_card = self.b_card.as_ref().unwrap().clone();
        let b_border = self.b_border.as_ref().unwrap().clone();
        let b_text = self.b_text.as_ref().unwrap().clone();
        let b_muted = self.b_muted.as_ref().unwrap().clone();
        let b_accent = self.b_accent.as_ref().unwrap().clone();
        let b_hover = self.b_hover.as_ref().unwrap().clone();
        let b_white = self.b_white.as_ref().unwrap().clone();
        let text_fmt = self.text_fmt.clone();
        let sub_fmt = self.sub_fmt.clone();

        let r = D2D_RECT_F { left: x, top: y, right: x + cw, bottom: y + 52.0 };
        let hi = self.hits.len();
        unsafe {
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: r, radiusX: 11.0, radiusY: 11.0 },
                if self.hover_idx == Some(hi) { &b_hover } else { &b_card },
            );
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 11.0, radiusY: 11.0 }, &b_border, 1.0, None);
        }
        self.draw_str(target, title, &text_fmt, D2D_RECT_F { left: x + 14.0, top: y + 6.0, right: x + cw - 68.0, bottom: y + 26.0 }, &b_text);
        self.draw_str(target, subtitle, &sub_fmt, D2D_RECT_F { left: x + 14.0, top: y + 26.0, right: x + cw - 68.0, bottom: y + 46.0 }, &b_muted);

        // Toggle switch pill
        let sw_l = x + cw - 54.0;
        let sw_t = y + 15.0;
        let sw_r = D2D_RECT_F { left: sw_l, top: sw_t, right: sw_l + 40.0, bottom: sw_t + 22.0 };
        let knob_cx = if checked { sw_l + 29.0 } else { sw_l + 11.0 };
        let knob_cy = sw_t + 11.0;
        unsafe {
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: sw_r, radiusX: 11.0, radiusY: 11.0 },
                if checked { &b_accent } else { &b_border },
            );
            target.FillEllipse(
                &D2D1_ELLIPSE { point: D2D_POINT_2F { x: knob_cx, y: knob_cy }, radiusX: 8.0, radiusY: 8.0 },
                &b_white,
            );
        }
        self.hits.push(SwHit { l: r.left, t: r.top, r: r.right, b: r.bottom, act });
    }

    fn draw_slider_row(
        &mut self,
        target: &ID2D1RenderTarget,
        x: f32,
        y: f32,
        cw: f32,
        title: &str,
        value_str: &str,
        ratio: f32,
        kind: SliderKind,
    ) {
        let b_card = self.b_card.as_ref().unwrap().clone();
        let b_border = self.b_border.as_ref().unwrap().clone();
        let b_text = self.b_text.as_ref().unwrap().clone();
        let b_accent = self.b_accent.as_ref().unwrap().clone();
        let b_white = self.b_white.as_ref().unwrap().clone();
        let text_fmt = self.text_fmt.clone();
        let mono_fmt = self.mono_fmt.clone();

        let r = D2D_RECT_F { left: x, top: y, right: x + cw, bottom: y + 54.0 };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 11.0, radiusY: 11.0 }, &b_card);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 11.0, radiusY: 11.0 }, &b_border, 1.0, None);
        }
        self.draw_str(target, title, &text_fmt, D2D_RECT_F { left: x + 14.0, top: y + 6.0, right: x + cw - 72.0, bottom: y + 26.0 }, &b_text);
        self.draw_str(target, value_str, &mono_fmt, D2D_RECT_F { left: x + cw - 70.0, top: y + 6.0, right: x + cw - 12.0, bottom: y + 26.0 }, &b_accent);

        let tl = x + 16.0;
        let tr = x + cw - 16.0;
        let ty = y + 38.0;
        let cl = ratio.clamp(0.0, 1.0);
        let kx = tl + (tr - tl) * cl;
        unsafe {
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: tl, top: ty - 2.5, right: tr, bottom: ty + 2.5 },
                    radiusX: 2.5,
                    radiusY: 2.5,
                },
                &b_border,
            );
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: tl, top: ty - 2.5, right: kx.max(tl + 4.0), bottom: ty + 2.5 },
                    radiusX: 2.5,
                    radiusY: 2.5,
                },
                &b_accent,
            );
            target.FillEllipse(
                &D2D1_ELLIPSE { point: D2D_POINT_2F { x: kx, y: ty }, radiusX: 7.0, radiusY: 7.0 },
                &b_white,
            );
            target.DrawEllipse(
                &D2D1_ELLIPSE { point: D2D_POINT_2F { x: kx, y: ty }, radiusX: 7.0, radiusY: 7.0 },
                &b_accent,
                1.5,
                None,
            );
        }
        self.hits.push(SwHit {
            l: tl - 8.0,
            t: ty - 14.0,
            r: tr + 8.0,
            b: ty + 14.0,
            act: SwAction::Slider { kind, track_l: tl, track_r: tr },
        });
    }

    fn font_controls(&mut self, target: &ID2D1RenderTarget, x: f32, y: f32, width: f32) {
        use crate::lang::t;
        let size = self.settings.explorer_size();
        let id = self.settings.explorer_font;
        let text = self.b_text.as_ref().unwrap().clone();
        let muted = self.b_muted.as_ref().unwrap().clone();
        let rect = |left, top, w, h| D2D_RECT_F {
            left: x + left, top: y + top, right: x + left + w, bottom: y + top + h,
        };
        let normal = self.text_fmt.clone();
        let sub = self.sub_fmt.clone();
        self.draw_str(target, t("Шрифт проводника", "Explorer font"), &normal,
            rect(0.,0.,width-232.,28.), &text);
        self.draw_pill_btn(target,rect(width-223.,0.,32.,28.),"−",false,false,SwAction::FontStep(-1));
        self.draw_str(target,&format!("{size} px"),&self.center_fmt.clone(),
            rect(width-191.,0.,56.,28.),&text);
        self.draw_pill_btn(target,rect(width-135.,0.,32.,28.),"+",false,false,SwAction::FontStep(1));
        self.draw_pill_btn(target,rect(width-96.,0.,96.,28.),t("Авто","Auto"),
            self.settings.explorer_px==0,false,SwAction::FontStep(0));
        let cell = (width-18.)/4.;
        for (i,name) in crate::settings::EXPLORER_FONTS.iter().enumerate() {
            self.draw_pill_btn(target,rect((i%4) as f32*(cell+6.),36.+(i/4) as f32*32.,cell,27.),
                name,id==i as u8,false,SwAction::SetExplorerFont(i as u8));
        }
        let sample = rect(0.,101.,width,31.);
        if sample.bottom >= self.paint_range.0 && sample.top <= self.paint_range.1 {
            if self.sample.as_ref().is_none_or(|s|s.size!=size || s.face.id!=id) {
                let face = crate::renderer::paths::ExplorerFace::new(&self.dw,id);
                self.sample = unsafe {
                    self.dw.CreateTextFormat(&face.name,face.collection.as_ref(),DWRITE_FONT_WEIGHT_NORMAL,
                        DWRITE_FONT_STYLE_NORMAL,DWRITE_FONT_STRETCH_NORMAL,size as f32,w!("ru-ru"))
                        .ok().map(|fmt|{
                            let _=fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
                            let _=fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
                            Sample { fmt,face,size }
                        })
                };
            }
            if let Some(fmt)=self.sample.as_ref().map(|s|s.fmt.clone()) {
                self.draw_str(target,t("Документы   /   Фото 2027   /   Report_01.pdf","Documents   /   Photos 2027   /   Report_01.pdf"),&fmt,sample,&text);
            }
        }
        self.draw_str(target,t("Ctrl + / −   размер     ·     Ctrl 0   авто     ·     Строка пути всегда Play 13 px",
            "Ctrl + / −   size     ·     Ctrl 0   auto     ·     Paths always use Play 13 px"),
            &sub,rect(0.,132.,width,20.),&muted);
    }

    fn draw_pill_btn(
        &mut self,
        target: &ID2D1RenderTarget,
        rect: D2D_RECT_F,
        label: &str,
        active: bool,
        danger: bool,
        act: SwAction,
    ) {
        let b_pill = self.b_pill.as_ref().unwrap().clone();
        let b_soft = self.b_soft.as_ref().unwrap().clone();
        let b_danger = self.b_danger.as_ref().unwrap().clone();
        let b_border = self.b_border.as_ref().unwrap().clone();
        let b_accent = self.b_accent.as_ref().unwrap().clone();
        let b_text = self.b_text.as_ref().unwrap().clone();
        let center_fmt = self.center_fmt.clone();

        let hi = self.hits.len();
        unsafe {
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect, radiusX: 9.0, radiusY: 9.0 },
                if danger { &b_danger } else if active || self.hover_idx == Some(hi) { &b_soft } else { &b_pill },
            );
            target.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect, radiusX: 9.0, radiusY: 9.0 },
                if active { &b_accent } else { &b_border },
                1.0,
                None,
            );
        }
        self.draw_str(target, label, &center_fmt, rect, &b_text);
        self.hits.push(SwHit { l: rect.left, t: rect.top, r: rect.right, b: rect.bottom, act });
    }

    fn render(&mut self) -> Result<()> {
        self.ensure_target()?;
        let data = FrameData::new(self.active_tab);
        if let Some(strip) = self.strip.take() {
            let result = (|| -> Result<()> {
                let dc = crate::strip::WindowDc::new(self.hwnd)?;
                for y in (0..self.height).step_by(strip.height as usize) {
                    let top = y as f32 * 96.0 / self.dpi;
                    crate::strip::Strip::position(self.target.as_ref().unwrap(), top);
                    self.paint_range = (top - 2., (y + strip.height) as f32 * 96. / self.dpi + 2.);
                    self.paint(&data)?;
                    strip.present(dc.1, y, self.height - y)?;
                }
                Ok(())
            })();
            if result.is_ok() {
                self.strip = Some(strip);
                return result;
            }
            self.release_surface();
            self.legacy = true;
            self.ensure_target()?;
        }
        self.paint_range = (f32::MIN, f32::MAX);
        let result = self.paint(&data);
        if result.is_err() { self.release_surface(); }
        result
    }

    fn paint(&mut self, data: &FrameData) -> Result<()> {
        // Preserve the full hit map regardless of the strip containing the cursor.
        self.hits.clear();
        let target = self.target.as_ref().unwrap().clone();
        let scale = (self.dpi / 96.0).max(1.0);
        let w = self.width as f32 / scale;
        let h = self.height as f32 / scale;

        let b_bg = self.b_bg.as_ref().unwrap().clone();
        let b_sidebar = self.b_sidebar.as_ref().unwrap().clone();
        let b_card = self.b_card.as_ref().unwrap().clone();
        let b_pill = self.b_pill.as_ref().unwrap().clone();
        let b_soft = self.b_soft.as_ref().unwrap().clone();
        let b_hover = self.b_hover.as_ref().unwrap().clone();
        let b_border = self.b_border.as_ref().unwrap().clone();
        let b_text = self.b_text.as_ref().unwrap().clone();
        let b_muted = self.b_muted.as_ref().unwrap().clone();
        let b_accent = self.b_accent.as_ref().unwrap().clone();
        let b_success = self.b_success.as_ref().unwrap().clone();

        let title_fmt = self.title_fmt.clone();
        let h2_fmt = self.h2_fmt.clone();
        let text_fmt = self.text_fmt.clone();
        let sub_fmt = self.sub_fmt.clone();
        let center_fmt = self.center_fmt.clone();

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, &b_bg);
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: HDR_H, right: NAV_W, bottom: h }, &b_sidebar);
            target.DrawLine(D2D_POINT_2F { x: 0.0, y: HDR_H }, D2D_POINT_2F { x: w, y: HDR_H }, &b_border, 1.0, None);
            target.DrawLine(D2D_POINT_2F { x: NAV_W, y: HDR_H }, D2D_POINT_2F { x: NAV_W, y: h }, &b_border, 1.0, None);
            target.DrawRectangle(&D2D_RECT_F { left: 0.5, top: 0.5, right: w - 0.5, bottom: h - 0.5 }, &b_border, 1.0, None);
        }

        // Titlebar badge + title + close
        let badge_r = D2D_RECT_F { left: 16.0, top: 13.0, right: 42.0, bottom: 39.0 };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: badge_r, radiusX: 8.0, radiusY: 8.0 }, &b_soft);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: badge_r, radiusX: 8.0, radiusY: 8.0 }, &b_accent, 1.0, None);
        }
        self.draw_str(&target, "R", &center_fmt, badge_r, &b_accent);
        self.draw_str(&target, crate::lang::t("Настройки Rust Shell","Rust Shell Settings"), &title_fmt, D2D_RECT_F { left: 52.0, top: 8.0, right: w - 60.0, bottom: 28.0 }, &b_text);
        self.draw_str(&target, &format!("Cosmic Glass · v{}{}", env!("CARGO_PKG_VERSION"), crate::lang::t(" · независимое окно настроек"," · settings window")), &sub_fmt, D2D_RECT_F { left: 52.0, top: 27.0, right: w - 60.0, bottom: 45.0 }, &b_muted);

        let close_r = D2D_RECT_F { left: w - 42.0, top: 12.0, right: w - 14.0, bottom: 40.0 };
        let close_i = self.hits.len();
        unsafe {
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: close_r, radiusX: 8.0, radiusY: 8.0 },
                if self.hover_idx == Some(close_i) { &b_hover } else { &b_pill },
            );
        }
        self.draw_str(&target, "✕", &center_fmt, close_r, &b_text);
        self.hits.push(SwHit { l: close_r.left, t: close_r.top, r: close_r.right, b: close_r.bottom, act: SwAction::Close });

        // Left Sidebar Navigation (6 Fluent sections)
        let nav_items = [
            crate::lang::t("Внешний вид","Appearance"),
            crate::lang::t("Панель и Трей","Taskbar & tray"),
            crate::lang::t("Рабочий стол","Desktop"),
            "Fan Control",
            crate::lang::t("Клавиши и Шот","Keys & Shot"),
            crate::lang::t("Система","System"),
        ];
        for (i, lbl) in nav_items.iter().enumerate() {
            let ny = HDR_H + 14.0 + (i as f32) * 42.0;
            let nr = D2D_RECT_F { left: 10.0, top: ny, right: NAV_W - 10.0, bottom: ny + 36.0 };
            let hi = self.hits.len();
            let active = self.active_tab == i;
            unsafe {
                if active || self.hover_idx == Some(hi) {
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: nr, radiusX: 9.0, radiusY: 9.0 },
                        if active { &b_soft } else { &b_hover },
                    );
                }
                if active {
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F { left: 13.0, top: ny + 8.0, right: 16.5, bottom: ny + 28.0 },
                            radiusX: 1.8,
                            radiusY: 1.8,
                        },
                        &b_accent,
                    );
                }
            }
            self.draw_str(
                &target,
                lbl,
                &text_fmt,
                D2D_RECT_F { left: 26.0, top: ny, right: NAV_W - 14.0, bottom: ny + 36.0 },
                if active { &b_accent } else { &b_text },
            );
            self.hits.push(SwHit { l: nr.left, t: nr.top, r: nr.right, b: nr.bottom, act: SwAction::SelectTab(i) });
        }

        // Right Content Area
        let cx = NAV_W + 20.0;
        let cw = w - NAV_W - 40.0;
        let mut cy = HDR_H + 16.0;

        match self.active_tab {
            // 0: Внешний вид
            0 => {
                self.draw_str(&target, crate::lang::t("Внешний вид и стекло DWM","Appearance and DWM glass"), &h2_fmt, D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 24.0 }, &b_text);
                cy += 32.0;

                // 5 Theme Swatch Cards
                let gap = 8.0;
                let tw = (cw - gap * 4.0) / 5.0;
                let rt = &target;
                for (idx, th) in ThemeId::ALL.iter().copied().enumerate() {
                    let tx = cx + (idx as f32) * (tw + gap);
                    let tr = D2D_RECT_F { left: tx, top: cy, right: tx + tw, bottom: cy + 56.0 };
                    let active = self.settings.theme == th;
                    let hi = self.hits.len();
                    unsafe {
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: tr, radiusX: 10.0, radiusY: 10.0 },
                            if active || self.hover_idx == Some(hi) { &b_soft } else { &b_card },
                        );
                        target.DrawRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: tr, radiusX: 10.0, radiusY: 10.0 },
                            if active { &b_accent } else { &b_border },
                            if active { 1.5 } else { 1.0 },
                            None,
                        );
                        if let Ok(sw_brush) = rt.CreateSolidColorBrush(&th.swatch_color(), None) {
                            target.FillRoundedRectangle(
                                &D2D1_ROUNDED_RECT {
                                    rect: D2D_RECT_F { left: tx + 8.0, top: cy + 8.0, right: tx + tw - 8.0, bottom: cy + 24.0 },
                                    radiusX: 5.0,
                                    radiusY: 5.0,
                                },
                                &sw_brush,
                            );
                        }
                    }
                    self.draw_str(&target, th.label(), &center_fmt, D2D_RECT_F { left: tx + 4.0, top: cy + 28.0, right: tx + tw - 4.0, bottom: cy + 52.0 }, &b_text);
                    self.hits.push(SwHit { l: tr.left, t: tr.top, r: tr.right, b: tr.bottom, act: SwAction::SetTheme(th) });
                }
                cy += 68.0;

                // DWM Backdrop Material
                self.draw_str(&target, crate::lang::t("Материал стекла DWM:","DWM material"), &sub_fmt, D2D_RECT_F { left: cx, top: cy, right: cx + 170.0, bottom: cy + 32.0 }, &b_muted);
                let bw = (cw - 170.0 - 12.0) / 3.0;
                for (i, bd) in [BackdropMode::Acrylic, BackdropMode::Mica, BackdropMode::MicaAlt].into_iter().enumerate() {
                    let bx = cx + 170.0 + (i as f32) * (bw + 6.0);
                    self.draw_pill_btn(
                        &target,
                        D2D_RECT_F { left: bx, top: cy, right: bx + bw, bottom: cy + 32.0 },
                        bd.label(),
                        self.settings.backdrop == bd,
                        false,
                        SwAction::SetBackdrop(bd),
                    );
                }
                cy += 42.0;

                // Sliders
                let op_ratio = 1.0 - self.settings.taskbar_opacity.clamp(0.0, 1.0);
                let op_str = format!("{:.0}%", op_ratio * 100.0);
                self.draw_slider_row(&target, cx, cy, cw, crate::lang::t("Прозрачность стекла (таскбар, виджеты и окна)","Glass opacity (taskbar, widgets and windows)"), &op_str, op_ratio, SliderKind::Opacity);
                cy += 62.0;

                let fs_ratio = (self.settings.font_scale - 0.85) / (1.50 - 0.85);
                let fs_str = format!("{:.0}%", self.settings.font_scale * 100.0);
                self.draw_slider_row(&target, cx, cy, cw, crate::lang::t("Масштаб шрифта интерфейса","Interface font size"), &fs_str, fs_ratio, SliderKind::FontScale);
                cy += 62.0;

                let is_ratio = (self.settings.icon_scale - 0.85) / (1.65 - 0.85);
                let is_str = format!("{:.0}%", self.settings.icon_scale * 100.0);
                self.draw_slider_row(&target, cx, cy, cw, crate::lang::t("Размер иконок панели задач и проводника","Taskbar and file icon size"), &is_str, is_ratio, SliderKind::IconScale);
                cy += 62.0;

                self.draw_toggle_row(
                    &target,
                    cx,
                    cy,
                    cw,
                    crate::lang::t("Показывать скрытые и системные файлы","Show hidden and system files"),
                    crate::lang::t("Отображать скрытые папки и файлы в окне Rust Explorer","Include hidden files and folders in Rust Explorer"),
                    self.settings.show_hidden,
                    SwAction::ToggleShowHidden,
                );
                self.font_controls(&target, cx, cy + 62., cw);
            }

            // 1: Панель и Трей
            1 => {
                self.draw_str(&target, crate::lang::t("Панель задач (Rust Taskbar) и виджеты","Rust Taskbar and widgets"), &h2_fmt, D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 24.0 }, &b_text);
                cy += 32.0;

                let hw = (cw - 8.0) * 0.5;
                self.draw_pill_btn(
                    &target,
                    D2D_RECT_F { left: cx, top: cy, right: cx + hw, bottom: cy + 34.0 },
                    crate::lang::t("Во всю ширину (Fluent)","Full width (Fluent)"),
                    self.settings.taskbar_style == TaskbarStyle::FullWidth,
                    false,
                    SwAction::SetTaskbarStyle(TaskbarStyle::FullWidth),
                );
                self.draw_pill_btn(
                    &target,
                    D2D_RECT_F { left: cx + hw + 8.0, top: cy, right: cx + cw, bottom: cy + 34.0 },
                    crate::lang::t("Плавающий док по центру","Centered floating dock"),
                    self.settings.taskbar_style == TaskbarStyle::FloatingDock,
                    false,
                    SwAction::SetTaskbarStyle(TaskbarStyle::FloatingDock),
                );
                cy += 44.0;

                self.draw_toggle_row(&target, cx, cy, cw, crate::lang::t("Включить Rust Taskbar","Enable Rust Taskbar"), crate::lang::t("Отображать собственную стеклянную панель задач","Show custom glass taskbar"), self.settings.taskbar_enabled, SwAction::ToggleTaskbarEnabled);
                cy += 58.0;
                self.draw_toggle_row(&target, cx, cy, cw, crate::lang::t("Компактные иконки (Win 11)","Compact icons (Win 11)"), crate::lang::t("Группировка иконок приложений по центру без подписей","Center app icons without labels"), self.settings.taskbar_compact, SwAction::ToggleTaskbarCompact);
                cy += 58.0;
                self.draw_toggle_row(&target, cx, cy, cw, crate::lang::t("Скрыть штатную панель Windows","Hide Windows taskbar"), crate::lang::t("Убирает стандартный таскбар explorer.exe","Hide the explorer.exe taskbar"), self.settings.hide_windows_taskbar, SwAction::ToggleHideWinTaskbar);
                cy += 58.0;
                self.draw_toggle_row(&target, cx, cy, cw, crate::lang::t("Виджет температур и Fan Control на панели","Temperature and Fan Control widget"), crate::lang::t("Показывает °C / RPM и открывает пульт охлаждения","Show °C and RPM and open cooling controls"), self.settings.widget_thermal, SwAction::ToggleWidgetThermal);
                cy += 60.0;

                // Compact row of 4 additional taskbar widgets
                let w4 = (cw - 18.0) / 4.0;
                self.draw_pill_btn(&target, D2D_RECT_F { left: cx, top: cy, right: cx + w4, bottom: cy + 34.0 }, if self.settings.widget_cpu_ram { crate::lang::t("✓ CPU + ОЗУ","✓ CPU + RAM") } else { crate::lang::t("CPU + ОЗУ","CPU + RAM") }, self.settings.widget_cpu_ram, false, SwAction::ToggleWidgetCpuRam);
                self.draw_pill_btn(&target, D2D_RECT_F { left: cx + w4 + 6.0, top: cy, right: cx + w4 * 2.0 + 6.0, bottom: cy + 34.0 }, if self.settings.widget_media { crate::lang::t("✓ Медиа","✓ Media") } else { crate::lang::t("Медиа","Media") }, self.settings.widget_media, false, SwAction::ToggleWidgetMedia);
                self.draw_pill_btn(&target, D2D_RECT_F { left: cx + w4 * 2.0 + 12.0, top: cy, right: cx + w4 * 3.0 + 12.0, bottom: cy + 34.0 }, if self.settings.widget_weather { crate::lang::t("✓ Погода","✓ Weather") } else { crate::lang::t("Погода","Weather") }, self.settings.widget_weather, false, SwAction::ToggleWidgetWeather);
                self.draw_pill_btn(&target, D2D_RECT_F { left: cx + w4 * 3.0 + 18.0, top: cy, right: cx + cw, bottom: cy + 34.0 }, if self.settings.widget_periph_battery { crate::lang::t("✓ Батареи","✓ Batteries") } else { crate::lang::t("Батареи","Batteries") }, self.settings.widget_periph_battery, false, SwAction::ToggleWidgetPeriphBattery);
                cy += 48.0;

                self.draw_pill_btn(&target,D2D_RECT_F{left:cx,top:cy,right:cx+cw*0.5-4.,bottom:cy+36.},
                    if self.settings.taskbar_network{crate::lang::t("✓ Скорость сети","✓ Network speed")}else{crate::lang::t("Скорость сети","Network speed")},self.settings.taskbar_network,false,SwAction::ToggleTaskbarNetwork);
                self.draw_pill_btn(&target,D2D_RECT_F{left:cx+cw*0.5+4.,top:cy,right:cx+cw,bottom:cy+36.},
                    if self.settings.taskbar_guard{"✓ Rust Guard"}else{"Rust Guard"},self.settings.taskbar_guard,false,SwAction::ToggleGuard);
                cy += 56.;
                // Taskbar icon block dividers card
                self.draw_str(&target, crate::lang::t("Разделители блоков значков на панели задач","Taskbar icon separators"), &h2_fmt, D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 22.0 }, &b_text);
                cy += 22.0;
                self.draw_str(
                    &target,
                    crate::lang::t("ПКМ по значку или панели → «Разделитель», перетаскивайте мышью, СКМ — удалить","Right-click the taskbar to add, drag to move, middle-click to remove"),
                    &sub_fmt,
                    D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 18.0 },
                    &b_muted,
                );
                cy += 24.0;
                let div_cnt = self.settings.divider_count();
                self.draw_pill_btn(
                    &target,
                    D2D_RECT_F { left: cx, top: cy, right: cx + hw, bottom: cy + 34.0 },
                    crate::lang::t("➕ Добавить разделитель","➕ Add separator"),
                    true,
                    false,
                    SwAction::AddTaskbarDivider,
                );
                let clear_lbl = if div_cnt > 0 {
                    format!("🗑 Убрать разделители ({})", div_cnt)
                } else {
                    crate::lang::t("Разделителей пока нет","No separators yet").to_string()
                };
                self.draw_pill_btn(
                    &target,
                    D2D_RECT_F { left: cx + hw + 8.0, top: cy, right: cx + cw, bottom: cy + 34.0 },
                    &clear_lbl,
                    false,
                    div_cnt > 0,
                    SwAction::ClearTaskbarDividers,
                );
            }

            // 2: Рабочий стол (Значки и Виджеты)
            2 => {
                self.draw_str(&target, crate::lang::t("Расположение значков рабочего стола","Desktop icon layout"), &h2_fmt, D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 22.0 }, &b_text);
                cy += 22.0;
                let layout_info = data.layout.as_deref().unwrap_or_default();
                let has_saved = layout_info.starts_with(crate::lang::t("Сохранено:","Saved"));
                self.draw_str(
                    &target,
                    layout_info,
                    &sub_fmt,
                    D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 18.0 },
                    if has_saved { &b_success } else { &b_muted },
                );
                cy += 24.0;

                let hw = (cw - 8.0) * 0.5;
                self.draw_pill_btn(
                    &target,
                    D2D_RECT_F { left: cx, top: cy, right: cx + hw, bottom: cy + 34.0 },
                    crate::lang::t("💾 Сохранить значки","💾 Save layout"),
                    true,
                    false,
                    SwAction::SaveDesktopIcons,
                );
                self.draw_pill_btn(
                    &target,
                    D2D_RECT_F { left: cx + hw + 8.0, top: cy, right: cx + cw, bottom: cy + 34.0 },
                    crate::lang::t("↺ Восстановить значки","↺ Restore layout"),
                    has_saved,
                    false,
                    SwAction::RestoreDesktopIcons,
                );
                cy += 42.0;

                self.draw_toggle_row(
                    &target,
                    cx,
                    cy,
                    cw,
                    crate::lang::t("Авто-восстановление значков (старт / RDP)","Restore icons at startup and after RDP"),
                    crate::lang::t("Возвращает значки на места при загрузке и возврате к разрешению монитора","Restore icons on startup and after resolution changes"),
                    self.settings.auto_restore_desktop_icons,
                    SwAction::ToggleAutoRestoreDesktopIcons,
                );
                cy += 62.0;

                self.draw_str(&target, crate::lang::t("Стеклянные виджеты на рабочем столе","Glass desktop widgets"), &h2_fmt, D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 22.0 }, &b_text);
                cy += 28.0;

                self.draw_toggle_row(&target, cx, cy, cw, crate::lang::t("Виджет «Часы, дата и аптайм»","Clock, date and uptime"), crate::lang::t("Выбор циферблата внизу раздела","Choose a clock face below"), self.settings.desk_widget_clock, SwAction::ToggleDeskClock);
                cy += 56.0;
                self.draw_toggle_row(&target, cx, cy, cw, crate::lang::t("Виджет «Монитор железа»","Hardware monitor"), crate::lang::t("CPU %, GPU °C/%, ОЗУ, обороты вентиляторов и профиль Fan Control","CPU %, GPU °C/%, RAM, fan speeds and Fan Control profile"), self.settings.desk_widget_hw, SwAction::ToggleDeskHw);
                cy += 56.0;
                self.draw_toggle_row(&target, cx, cy, cw, crate::lang::t("Виджет «Диски» (C:, D:…)","Drives (C:, D:…)"), crate::lang::t("Свободное место на накопителях — клик открывает диск в Explorer","Show free space and click to open a drive"), self.settings.desk_widget_drives, SwAction::ToggleDeskDrives);
                cy += 56.0;
                self.draw_toggle_row(&target,cx,cy,cw,crate::lang::t("Виджет «Скорость сети»","Network speed widget"),crate::lang::t("Загрузка и отдача за минуту, включая локальную сеть","Download and upload over the last minute, including LAN"),self.settings.desk_network,SwAction::ToggleDeskNetwork);
                cy += 56.0;
                self.draw_toggle_row(&target, cx, cy, cw, crate::lang::t("Закрепить позиции виджетов","Lock widgets"), crate::lang::t("Блокирует перетаскивание, чтобы случайно не сдвинуть карточки","Prevent dragging widgets by accident"), self.settings.desk_widgets_locked, SwAction::ToggleDeskLocked);
                cy += 60.0;

                self.draw_pill_btn(&target, D2D_RECT_F { left: cx, top: cy, right: cx + 240.0, bottom: cy + 34.0 }, crate::lang::t("Сбросить позиции виджетов","Reset widget positions"), false, false, SwAction::ResetDeskPositions);
                self.draw_pill_btn(&target, D2D_RECT_F { left: cx+250., top: cy, right: cx+cw, bottom: cy+34.0 },
                    if self.settings.analog_clock {crate::lang::t("Включить цифровые часы","Use digital clock")} else {crate::lang::t("Включить стрелочные часы","Use analog clock")},
                    true, false, SwAction::ToggleAnalog);
            }

            // 3: Fan Control
            3 => {
                self.draw_str(&target, crate::lang::t("Охлаждение и интеграция с Fan Control","Cooling and Fan Control"), &h2_fmt, D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 24.0 }, &b_text);
                cy += 32.0;

                let snap = data.sensors.as_ref().ok_or(Error::from(E_FAIL))?;
                let st_r = D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 68.0 };
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: st_r, radiusX: 11.0, radiusY: 11.0 }, &b_card);
                    target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: st_r, radiusX: 11.0, radiusY: 11.0 }, if snap.fancontrol_running { &b_success } else { &b_border }, 1.0, None);
                }
                let st_title = if snap.dataserver_connected {
                    crate::lang::t("● Fan Control + DataServer активны","● Fan Control and DataServer are active")
                } else if snap.fancontrol_running {
                    crate::lang::t("● FanControl.exe запущен и подключён","● FanControl.exe is connected")
                } else if snap.fancontrol_exe.is_some() {
                    crate::lang::t("○ FanControl.exe найден (можно запускать профили)","○ FanControl.exe found, profiles available")
                } else {
                    crate::lang::t("○ FanControl.exe не найден автоматически","○ FanControl.exe not detected")
                };
                let st_sub = snap
                    .fancontrol_exe
                    .as_ref()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|| crate::lang::t("Запустите FanControl.exe — Rust Shell подхватит путь автоматически","Launch FanControl.exe for automatic detection").to_string());
                self.draw_str(&target, st_title, &text_fmt, D2D_RECT_F { left: cx + 14.0, top: cy + 10.0, right: cx + cw - 120.0, bottom: cy + 32.0 }, if snap.fancontrol_running { &b_success } else { &b_text });
                self.draw_str(&target, &st_sub, &sub_fmt, D2D_RECT_F { left: cx + 14.0, top: cy + 34.0, right: cx + cw - 120.0, bottom: cy + 56.0 }, &b_muted);
                self.draw_pill_btn(&target, D2D_RECT_F { left: cx + cw - 110.0, top: cy + 18.0, right: cx + cw - 12.0, bottom: cy + 50.0 }, crate::lang::t("Сканир.","Scan"), false, false, SwAction::RescanFanControl);
                cy += 78.0;

                // Live Sensor summary
                let sensor_line = format!(
                    "CPU: {}%{}   ·   GPU: {}{}   ·   Вентиляторы: {}",
                    snap.cpu_pct,
                    snap.cpu_temp_c.map(|t| format!(" ({:.0}°C)", t)).unwrap_or_default(),
                    snap.gpu_temp_c.map(|t| format!("{:.0}°C", t)).unwrap_or_else(|| "—".to_string()),
                    snap.gpu_fan_pct.map(|p| format!(" ({}%)", p)).unwrap_or_default(),
                    snap.primary_rpm().map(|r| format!("{} RPM", r)).unwrap_or_else(|| "—".to_string()),
                );
                self.draw_str(&target, &sensor_line, &sub_fmt, D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 22.0 }, &b_accent);
                cy += 30.0;

                // Discovered Profiles
                self.draw_str(&target, crate::lang::t("Найденные профили Fan Control (мгновенное переключение -c):","Fan Control profiles (instant switch via -c)"), &text_fmt, D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 22.0 }, &b_text);
                cy += 28.0;

                if snap.profiles.is_empty() {
                    self.draw_str(&target, crate::lang::t("Файлы .json в папке Configurations пока не найдены.","No JSON files found in Configurations"), &sub_fmt, D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 24.0 }, &b_muted);
                    cy += 34.0;
                } else {
                    let pw = (cw - 8.0) * 0.5;
                    for (idx, prof) in snap.profiles.iter().take(6).enumerate() {
                        let col = (idx % 2) as f32;
                        let row = (idx / 2) as f32;
                        let px = cx + col * (pw + 8.0);
                        let py = cy + row * 40.0;
                        let active = snap.active_profile.eq_ignore_ascii_case(&prof.name);
                        self.draw_pill_btn(
                            &target,
                            D2D_RECT_F { left: px, top: py, right: px + pw, bottom: py + 34.0 },
                            &prof.name,
                            active,
                            false,
                            SwAction::ApplyFanProfile(prof.clone()),
                        );
                    }
                    let rows = ((snap.profiles.len().min(6) + 1) / 2) as f32;
                    cy += rows * 40.0 + 8.0;
                }

                let hw = (cw - 8.0) * 0.5;
                self.draw_pill_btn(&target, D2D_RECT_F { left: cx, top: cy, right: cx + hw, bottom: cy + 34.0 }, crate::lang::t("Открыть окно Fan Control","Open Fan Control"), false, false, SwAction::OpenFanControlUi);
                self.draw_pill_btn(&target, D2D_RECT_F { left: cx + hw + 8.0, top: cy, right: cx + cw, bottom: cy + 34.0 }, crate::lang::t("Установить плагин DataServer","Install DataServer plugin"), !snap.dataserver_connected, false, SwAction::InstallDataServerPlugin);
                cy += 44.0;
                let tip_str = if !snap.plugin_status.is_empty() {
                    snap.plugin_status.clone()
                } else if snap.dataserver_connected {
                    crate::lang::t("✓ FanControl.DataServer (порт 8765) подключён — датчики и вентиляторы активны.","✓ FanControl.DataServer connected on port 8765. Sensors and fans active.").to_string()
                } else if snap.hwinfo_connected {
                    crate::lang::t("✓ HWiNFO Shared Memory подключён — температуры CPU и обороты RPM активны.","✓ HWiNFO Shared Memory connected. CPU temperature and fans active.").to_string()
                } else {
                    "Для температур CPU и всех корпусных RPM: нажмите «Установить плагин DataServer» или включите Shared Memory в HWiNFO.".to_string()
                };
                self.draw_str(
                    &target,
                    &tip_str,
                    &sub_fmt,
                    D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 28.0 },
                    if snap.dataserver_connected || snap.hwinfo_connected { &b_success } else { &b_muted },
                );
            }

            // 4: Клавиши и Шот
            4 => {
                self.draw_str(&target, crate::lang::t("Горячие клавиши, Punto Switcher и Rust Shot","Shortcuts, Punto Switcher and Rust Shot"), &h2_fmt, D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 24.0 }, &b_text);
                cy += 24.0;
                self.draw_str(&target, crate::lang::t("Кликните по клавише, чтобы записать свою комбинацию (Esc — сбросить)","Click a shortcut to record a new one (Esc to reset)"), &sub_fmt, D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 20.0 }, &b_muted);
                cy += 28.0;

                let hk_rows = [
                    (
                        1u8,
                        crate::lang::t("Смена раскладки клавиатуры","Switch keyboard layout"),
                        format_hotkey_label(self.settings.layout_hotkey_mods, self.settings.layout_hotkey_vk, "Win+Space"),
                    ),
                    (
                        2u8,
                        crate::lang::t("Перевод слова / выделения (Punto)","Convert word or selection (Punto)"),
                        format_hotkey_label(self.settings.punto_hotkey_mods, self.settings.punto_hotkey_vk, "Pause"),
                    ),
                    (
                        3u8,
                        crate::lang::t("Скриншот области (Rust Shot)","Capture area (Rust Shot)"),
                        format_hotkey_label(self.settings.shot_hotkey_mods, self.settings.shot_hotkey_vk, "PrtSc"),
                    ),
                ];

                for (id, title, key_lbl) in hk_rows {
                    let r = D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 48.0 };
                    unsafe {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 11.0, radiusY: 11.0 }, &b_card);
                        target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 11.0, radiusY: 11.0 }, &b_border, 1.0, None);
                    }
                    self.draw_str(&target, title, &text_fmt, D2D_RECT_F { left: cx + 14.0, top: cy, right: cx + cw - 150.0, bottom: cy + 48.0 }, &b_text);
                    let lbl = if self.recording_hotkey == Some(id) { crate::lang::t("Нажмите...","Press…").to_string() } else { key_lbl };
                    self.draw_pill_btn(
                        &target,
                        D2D_RECT_F { left: cx + cw - 142.0, top: cy + 9.0, right: cx + cw - 12.0, bottom: cy + 39.0 },
                        &lbl,
                        self.recording_hotkey == Some(id),
                        false,
                        SwAction::RecordHotkey(id),
                    );
                    cy += 56.0;
                }

                self.draw_toggle_row(
                    &target,
                    cx,
                    cy,
                    cw,
                    crate::lang::t("Punto авто-переключение раскладки","Punto automatic layout"),
                    crate::lang::t("Автоматически исправляет слова, набранные не в той раскладке (RU ↔ EN)","Fix words typed in the wrong keyboard layout (RU ↔ EN)"),
                    self.settings.punto_auto,
                    SwAction::TogglePuntoAuto,
                );
                cy += 64.0;

                use crate::settings::RecordingFormat;
                self.draw_str(&target, crate::lang::t("RustShot · Формат записи экрана (Win+Shift+R)", "RustShot · Screen recording format (Win+Shift+R)"),
                    &h2_fmt, D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 24.0 }, &b_text);
                cy += 30.0;
                let width = (cw - 16.0) / 3.0;
                for (i, (mode, label)) in [
                    (RecordingFormat::Gif, "GIF"), (RecordingFormat::Mp4, "MP4"),
                    (RecordingFormat::Both, "GIF + MP4"),
                ].into_iter().enumerate() {
                    let x = cx + i as f32 * (width + 8.0);
                    self.draw_pill_btn(&target,
                        D2D_RECT_F { left: x, top: cy, right: x + width, bottom: cy + 34.0 },
                        label, self.settings.recording_format == mode, false, SwAction::SetRecordingFormat(mode));
                }
                cy += 40.0;
                self.draw_str(&target, crate::lang::t("Для MP4 нужен FFmpeg. При ошибке останется GIF.", "MP4 requires FFmpeg. If conversion fails, the GIF is kept."),
                    &sub_fmt, D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 24.0 }, &b_muted);
                cy += 36.0;

                self.draw_str(
                    &target,
                    crate::lang::t("Системные:  Win+E (Проводник)  ·  Win+D (Рабочий стол)  ·  Ctrl+Alt+Shift+R (Откат)","Win+E (Explorer)  ·  Win+D (Desktop)  ·  Ctrl+Alt+Shift+R (Restore Windows)"),
                    &sub_fmt,
                    D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 24.0 },
                    &b_muted,
                );
            }

            // 5: Система и Обновления
            _ => {
                self.draw_str(&target, crate::lang::t("Запуск, права Администратора и обновления","Startup, administrator privileges and updates"), &h2_fmt, D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 24.0 }, &b_text);
                cy += 32.0;

                self.draw_toggle_row(
                    &target,
                    cx,
                    cy,
                    cw,
                    crate::lang::t("Тихий запуск в режиме Shell (не показывать Explorer)","Start shell silently"),
                    crate::lang::t("При установке, обновлении и старте Windows открываются только таскбар и виджеты","Show only the taskbar and widgets after install, update and sign-in"),
                    self.settings.silent_shell_start,
                    SwAction::ToggleSilentShellStart,
                );
                cy += 58.0;

                let wd_restarts = data.restarts;
                let wd_sub = if wd_restarts > 0 {
                    format!(
                        "Скрывает штатный таскбар и лечит зависший explorer.exe (перезапусков: {})",
                        wd_restarts
                    )
                } else {
                    crate::lang::t("Скрывает штатный таскбар и мягко перезапускает зависший explorer.exe без потери значков","Hide Windows taskbar and restart unresponsive Explorer while preserving icons").to_string()
                };
                self.draw_toggle_row(
                    &target,
                    cx,
                    cy,
                    cw,
                    crate::lang::t("Автоконтроль explorer.exe","Monitor explorer.exe"),
                    &wd_sub,
                    self.settings.explorer_watchdog,
                    SwAction::ToggleExplorerWatchdog,
                );
                cy += 58.0;

                self.draw_toggle_row(
                    &target,
                    cx,
                    cy,
                    cw,
                    crate::lang::t("Автопроверка обновлений GitHub","Automatically check GitHub for updates"),
                    crate::lang::t("Автоматически ищет новые релизы и проверяет SHA-256 контрольную сумму","Check new releases and verify SHA-256 checksums"),
                    self.settings.auto_check_updates,
                    SwAction::ToggleAutoUpdates,
                );
                cy += 60.0;

                let upd_lbl = self.update_label.clone();
                self.draw_pill_btn(
                    &target,
                    D2D_RECT_F { left: cx, top: cy, right: cx + cw, bottom: cy + 38.0 },
                    &upd_lbl,
                    self.update_available,
                    false,
                    SwAction::CheckOrApplyUpdate,
                );
                cy += 48.0;

                let hw = (cw - 8.0) * 0.5;
                let admin_lbl = if is_process_elevated() {
                    crate::lang::t("✓ Запущено от Администратора","✓ Running as administrator")
                } else {
                    crate::lang::t("Перезапустить от Админа (UAC)","Restart as admin (UAC)")
                };
                self.draw_pill_btn(
                    &target,
                    D2D_RECT_F { left: cx, top: cy, right: cx + hw, bottom: cy + 38.0 },
                    admin_lbl,
                    is_process_elevated(),
                    false,
                    SwAction::RelaunchAdmin,
                );
                self.draw_pill_btn(
                    &target,
                    D2D_RECT_F { left: cx + hw + 8.0, top: cy, right: cx + cw, bottom: cy + 38.0 },
                    crate::lang::t("Откатить Shell (explorer.exe)","Restore Windows shell"),
                    false,
                    true,
                    SwAction::RollbackShell,
                );
            }
        }

        unsafe { target.EndDraw(None, None) }
    }

    fn update_slider_value(&mut self, kind: SliderKind, tl: f32, tr: f32, x: f32) -> bool {
        let ratio = ((x - tl) / (tr - tl).max(1.0)).clamp(0.0, 1.0);
        let changed = match kind {
            SliderKind::Opacity => {
                // Slider moves left->right for MORE transparency (0%..95%)
                let transp = (ratio * 0.95 * 20.0).round() / 20.0;
                let next = (1.0 - transp).clamp(0.05, 1.0);
                if (self.settings.taskbar_opacity - next).abs() > 0.001 {
                    self.settings.taskbar_opacity = next;
                    true
                } else {
                    false
                }
            }
            SliderKind::FontScale => {
                let v = 0.85 + ratio * (1.50 - 0.85);
                let next = ((v * 20.0).round() / 20.0).clamp(0.85, 1.50);
                if (self.settings.font_scale - next).abs() > 0.001 {
                    self.settings.font_scale = next;
                    true
                } else {
                    false
                }
            }
            SliderKind::IconScale => {
                let v = 0.85 + ratio * (1.65 - 0.85);
                let next = ((v * 20.0).round() / 20.0).clamp(0.85, 1.65);
                if (self.settings.icon_scale - next).abs() > 0.001 {
                    self.settings.icon_scale = next;
                    true
                } else {
                    false
                }
            }
        };
        if changed {
            self.loaded_theme = None;
        }
        changed
    }
}

unsafe extern "system" fn sw_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        sw_proc_inner(hwnd, msg, wparam, lparam)
    })) {
        Ok(res) => res,
        Err(_) => {
            if msg == WM_PAINT {
                let _ = ValidateRect(hwnd, None);
            }
            crate::log_fault("RECOVERED_SETTINGS_WNDPROC", &format!("msg=0x{msg:04X}"));
            LRESULT(0)
        }
    }
}

unsafe fn sw_proc_inner(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsWinState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;
    let scale = (st.dpi / 96.0).max(1.0);
    let w = st.width as f32 / scale;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            if new_dpi > 0 {
                st.dpi = new_dpi as f32;
            }
            let new_scale = (st.dpi / 96.0).max(1.0);
            let pw = ((SW_LOG_W as f32) * new_scale).round().max(1.0) as i32;
            let ph = ((SW_LOG_H as f32) * new_scale).round().max(1.0) as i32;
            st.width = pw as u32;
            st.height = ph as u32;
            st.release_surface();
            if lparam.0 != 0 {
                let rc = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(hwnd, HWND_TOP, rc.left, rc.top, pw, ph, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if st.drag_slider.take().is_some() {
                let main = st.main_hwnd;
                let snap_settings = st.settings.clone();
                crate::window::apply_settings_from_window(main, snap_settings);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            // Cancel hotkey recording if user clicks away to another window so global hotkeys never stay paused!
            if (wparam.0 & 0xFFFF) == 0 && st.recording_hotkey.take().is_some() {
                set_hotkey_recording(false);
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            if let Some(rec) = st.recording_hotkey {
                let vk = wparam.0 as u32;
                if matches!(
                    VIRTUAL_KEY(vk as u16),
                    VK_CONTROL | VK_LCONTROL | VK_RCONTROL | VK_MENU | VK_LMENU | VK_RMENU | VK_SHIFT | VK_LSHIFT | VK_RSHIFT | VK_LWIN | VK_RWIN
                ) {
                    return LRESULT(0);
                }
                if vk == VK_ESCAPE.0 as u32 {
                    match rec {
                        1 => { st.settings.layout_hotkey_mods = 0; st.settings.layout_hotkey_vk = 0; }
                        2 => { st.settings.punto_hotkey_mods = 0; st.settings.punto_hotkey_vk = 0x13; }
                        _ => { st.settings.shot_hotkey_mods = 0; st.settings.shot_hotkey_vk = 0x2C; }
                    }
                } else {
                    let mut mods = 0u32;
                    if (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 { mods |= 1; }
                    if (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 { mods |= 2; }
                    if (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 { mods |= 4; }
                    match rec {
                        1 => { st.settings.layout_hotkey_mods = mods; st.settings.layout_hotkey_vk = vk; }
                        2 => { st.settings.punto_hotkey_mods = mods; st.settings.punto_hotkey_vk = vk; }
                        _ => { st.settings.shot_hotkey_mods = mods; st.settings.shot_hotkey_vk = vk; }
                    }
                }
                st.recording_hotkey = None;
                set_hotkey_recording(false);
                let main = st.main_hwnd;
                let snap_settings = st.settings.clone();
                crate::window::apply_settings_from_window(main, snap_settings);
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }
            if wparam.0 == VK_ESCAPE.0 as usize {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
            if let Some((kind, tl, tr)) = st.drag_slider {
                if st.update_slider_value(kind, tl, tr, x) {
                    let main = st.main_hwnd;
                    let snap_settings = st.settings.clone();
                    crate::window::preview_settings_from_window(main, snap_settings);
                    let _ = InvalidateRect(hwnd, None, false);
                }
                return LRESULT(0);
            }
            let mut hit = None;
            for (i, h) in st.hits.iter().enumerate() {
                if x >= h.l && x <= h.r && y >= h.t && y <= h.b {
                    hit = Some(i);
                    break;
                }
            }
            if hit != st.hover_idx {
                st.hover_idx = hit;
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if st.drag_slider.take().is_some() {
                let main = st.main_hwnd;
                let snap_settings = st.settings.clone();
                let _ = ReleaseCapture();
                crate::window::apply_settings_from_window(main, snap_settings);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;

            // Drag window when grabbing empty titlebar area
            if y < HDR_H && x < w - 48.0 {
                let _ = ReleaseCapture();
                let _ = SendMessageW(hwnd, WM_NCLBUTTONDOWN, WPARAM(HTCAPTION as usize), LPARAM(0));
                return LRESULT(0);
            }

            let mut chosen = None;
            for h in &st.hits {
                if x >= h.l && x <= h.r && y >= h.t && y <= h.b {
                    chosen = Some(h.act.clone());
                    break;
                }
            }
            if let Some(act) = chosen {
                let mut changed = false;
                match act {
                    SwAction::Close => {
                        st.recording_hotkey = None;
                        set_hotkey_recording(false);
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        return LRESULT(0);
                    }
                    SwAction::SelectTab(t) => {
                        st.active_tab = t;
                        st.set_sensor_refresh(true);
                        st.recording_hotkey = None;
                        set_hotkey_recording(false);
                    }
                    SwAction::SetTheme(th) => {
                        st.settings.theme = th;
                        st.loaded_theme = None;
                        apply_sw_backdrop(hwnd, &st.settings);
                        changed = true;
                    }
                    SwAction::SetExplorerFont(id) => {
                        st.settings.explorer_font = id;
                        changed = true;
                    }
                    SwAction::FontStep(step) => {
                        st.settings.resize_text(step);
                        changed = true;
                    }
                    SwAction::SetBackdrop(bd) => {
                        st.settings.backdrop = bd;
                        apply_sw_backdrop(hwnd, &st.settings);
                        changed = true;
                    }
                    SwAction::Slider { kind, track_l, track_r } => {
                        st.drag_slider = Some((kind, track_l, track_r));
                        SetCapture(hwnd);
                        if st.update_slider_value(kind, track_l, track_r, x) {
                            let main = st.main_hwnd;
                            let snap_settings = st.settings.clone();
                            crate::window::preview_settings_from_window(main, snap_settings);
                        }
                    }
                    SwAction::ToggleShowHidden => { st.settings.show_hidden = !st.settings.show_hidden; changed = true; }
                    SwAction::SetTaskbarStyle(s) => { st.settings.taskbar_style = s; changed = true; }
                    SwAction::ToggleTaskbarEnabled => { st.settings.taskbar_enabled = !st.settings.taskbar_enabled; changed = true; }
                    SwAction::ToggleTaskbarCompact => { st.settings.taskbar_compact = !st.settings.taskbar_compact; changed = true; }
                    SwAction::ToggleHideWinTaskbar => { st.settings.hide_windows_taskbar = !st.settings.hide_windows_taskbar; changed = true; }
                    SwAction::ToggleWidgetThermal => { st.settings.widget_thermal = !st.settings.widget_thermal; changed = true; }
                    SwAction::ToggleWidgetCpuRam => { st.settings.widget_cpu_ram = !st.settings.widget_cpu_ram; changed = true; }
                    SwAction::ToggleWidgetMedia => { st.settings.widget_media = !st.settings.widget_media; changed = true; }
                    SwAction::ToggleGuard => { st.settings.taskbar_guard = !st.settings.taskbar_guard; changed = true; }
                    SwAction::ToggleTaskbarNetwork => { st.settings.taskbar_network = !st.settings.taskbar_network; changed = true; }
                    SwAction::ToggleWidgetWeather => { st.settings.widget_weather = !st.settings.widget_weather; changed = true; }
                    SwAction::ToggleWidgetPeriphBattery => { st.settings.widget_periph_battery = !st.settings.widget_periph_battery; changed = true; }
                    SwAction::AddTaskbarDivider => {
                        crate::window::trigger_add_taskbar_divider(st.main_hwnd);
                    }
                    SwAction::ClearTaskbarDividers => {
                        if st.settings.divider_count() > 0 {
                            crate::window::trigger_clear_taskbar_dividers(st.main_hwnd);
                        }
                    }
                    SwAction::ToggleAnalog => { st.settings.analog_clock = !st.settings.analog_clock; changed = true; }
                    SwAction::ToggleDeskClock => { st.settings.desk_widget_clock = !st.settings.desk_widget_clock; changed = true; }
                    SwAction::ToggleDeskHw => { st.settings.desk_widget_hw = !st.settings.desk_widget_hw; changed = true; }
                    SwAction::ToggleDeskNetwork => { st.settings.desk_network = !st.settings.desk_network; changed = true; }
                    SwAction::ToggleDeskDrives => { st.settings.desk_widget_drives = !st.settings.desk_widget_drives; changed = true; }
                    SwAction::ToggleDeskLocked => { st.settings.desk_widgets_locked = !st.settings.desk_widgets_locked; changed = true; }
                    SwAction::ResetDeskPositions => {
                        st.settings.desk_clock_pos = (24, 24);
                        st.settings.desk_hw_pos = (24, 168);
                        st.settings.desk_drives_pos = (24, 376);
                        st.settings.desk_network_pos = (24, 544);
                        changed = true;
                    }
                    SwAction::SaveDesktopIcons => {
                        crate::window::trigger_save_desktop_icons(st.main_hwnd);
                    }
                    SwAction::RestoreDesktopIcons => {
                        crate::window::trigger_restore_desktop_icons(st.main_hwnd);
                    }
                    SwAction::ToggleAutoRestoreDesktopIcons => {
                        st.settings.auto_restore_desktop_icons = !st.settings.auto_restore_desktop_icons;
                        changed = true;
                    }
                    SwAction::ApplyFanProfile(prof) => {
                        let snap = get_snapshot();
                        if let Some(exe) = snap.fancontrol_exe {
                            if apply_fan_profile(&exe, &prof) {
                                st.settings.fan_active_profile = prof.name;
                                changed = true;
                            }
                        }
                    }
                    SwAction::OpenFanControlUi => {
                        let snap = get_snapshot();
                        if let Some(exe) = snap.fancontrol_exe {
                            let _ = AllowSetForegroundWindow(ASFW_ANY);
                            open_fan_control_ui(&exe);
                        }
                    }
                    SwAction::InstallDataServerPlugin => {
                        trigger_install_dataserver_plugin();
                    }
                    SwAction::RescanFanControl => {
                        trigger_immediate_rescan();
                    }
                    SwAction::RecordHotkey(id) => {
                        st.recording_hotkey = Some(id);
                        set_hotkey_recording(true);
                    }
                    SwAction::SetRecordingFormat(format) => {
                        st.settings.recording_format = format;
                        changed = true;
                    }
                    SwAction::TogglePuntoAuto => { st.settings.punto_auto = !st.settings.punto_auto; changed = true; }
                    SwAction::ToggleSilentShellStart => { st.settings.silent_shell_start = !st.settings.silent_shell_start; changed = true; }
                    SwAction::ToggleExplorerWatchdog => { st.settings.explorer_watchdog = !st.settings.explorer_watchdog; changed = true; }
                    SwAction::ToggleAutoUpdates => { st.settings.auto_check_updates = !st.settings.auto_check_updates; changed = true; }
                    SwAction::CheckOrApplyUpdate => {
                        crate::window::trigger_update_from_settings(st.main_hwnd);
                    }
                    SwAction::RelaunchAdmin => {
                        if !is_process_elevated() {
                            crate::window::trigger_relaunch_admin_from_taskbar(st.main_hwnd);
                        }
                    }
                    SwAction::RollbackShell => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        crate::window::trigger_rollback_from_taskbar(st.main_hwnd);
                        return LRESULT(0);
                    }
                }
                let main = st.main_hwnd;
                if changed {
                    let snap_settings = st.settings.clone();
                    crate::window::apply_settings_from_window(main, snap_settings);
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_SHOWWINDOW if wparam.0 != 0 => {
            st.set_sensor_refresh(true);
            let _ = InvalidateRect(hwnd, None, false);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_TIMER if wparam.0 == RELEASE_PAINT => {
            let _ = KillTimer(hwnd, RELEASE_PAINT);
            if let Some(last) = st.last_paint {
                let elapsed = last.elapsed().as_millis();
                if elapsed < PAINT_IDLE_MS as u128 {
                    let _ = SetTimer(hwnd, RELEASE_PAINT, PAINT_IDLE_MS - elapsed as u32, None);
                } else {
                    // DWM retains the pixels. Hit testing and slider state stay live.
                    st.release_surface();
                    crate::window::release_idle_heap();
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == SENSOR_REFRESH => {
            if st.active_tab == 3 {
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_SHOWWINDOW if wparam.0 == 0 => {
            st.set_sensor_refresh(false);
            let _ = KillTimer(hwnd, RELEASE_PAINT);
            st.release_surface();
            st.hits = Vec::new();
            st.hover_idx = None;
            crate::window::settings_hidden(st.main_hwnd);
            crate::window::release_idle_heap();
            LRESULT(0)
        }
        WM_CLOSE => {
            st.recording_hotkey = None;
            set_hotkey_recording(false);
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_PAINT => {
            if IsWindowVisible(hwnd).as_bool() && st.render().is_ok() {
                st.last_paint = Some(std::time::Instant::now());
                let _ = SetTimer(hwnd, RELEASE_PAINT, PAINT_IDLE_MS, None);
            }
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_DESTROY => {
            st.set_sensor_refresh(false);
            let _ = KillTimer(hwnd, RELEASE_PAINT);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_offsets_are_whole_dips() {
        for dpi in 96..=480 {
            let height = strip_height(dpi as f32);
            assert_eq!(height * 96, dpi * 96);
        }
    }

    struct TestWindow(HWND);
    impl Drop for TestWindow {
        fn drop(&mut self) {
            unsafe { let _ = DestroyWindow(self.0); }
        }
    }

    fn hit_map(st: &SettingsWinState) -> Vec<([f32; 4], std::mem::Discriminant<SwAction>)> {
        st.hits.iter().map(|h| ([h.l, h.t, h.r, h.b], std::mem::discriminant(&h.act))).collect()
    }

    #[test]
    fn settings_survive_idle_and_rebuild_at_fractional_dpi() -> Result<()> {
        let _com = crate::shot::ImagingApartment::enter();
        let window = TestWindow(create_settings_window(HWND::default(), &AppSettings::default(), "test")?);
        let hwnd = window.0;
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsWinState };
        assert!(!ptr.is_null());
        for dpi in [96., 120., 144., 168., 192.] {
            let st = unsafe { &mut *ptr };
            st.legacy = false;
            st.dpi = dpi;
            st.width = (SW_LOG_W as f32 * dpi / 96.).round() as u32;
            st.height = (SW_LOG_H as f32 * dpi / 96.).round() as u32;
            for tab in 0..6 {
                let st = unsafe { &mut *ptr };
                st.active_tab = tab;
                st.settings.theme = ThemeId::ALL[tab % ThemeId::ALL.len()];
                st.render()?;
                assert!(st.strip.as_ref().is_some_and(|s| s.height == strip_height(dpi)));
                let hits = hit_map(st);
                assert!(hits.len() >= 7);
                if tab == 0 {
                    for (id, size) in [(1, 10), (2, 20)] {
                        st.settings.explorer_font = id;
                        st.settings.explorer_px = size;
                        st.render()?;
                        let preview = st.sample.as_ref().unwrap();
                        assert_eq!((preview.face.id, preview.size), (id, size));
                        let controls: Vec<_> = st.hits.iter().filter(|h| matches!(h.act,
                            SwAction::SetExplorerFont(_) | SwAction::FontStep(_))).collect();
                        assert_eq!(controls.len(), 11);
                        assert!(controls.iter().all(|h| h.t > HDR_H && h.b <= SW_LOG_H as f32));
                    }
                }
                if tab == 4 {
                    let buttons: Vec<_> = st.hits.iter().filter(|h| matches!(h.act, SwAction::SetRecordingFormat(_))).collect();
                    assert_eq!(buttons.len(), 3);
                    assert!(buttons.iter().all(|h| h.t > HDR_H && h.b < SW_LOG_H as f32));
                    assert!(buttons.windows(2).all(|b| b[0].r < b[1].l));
                    let clicks: Vec<_> = buttons.iter().map(|b| {
                        let x = ((b.l + b.r) * 0.5 * dpi / 96.).round() as isize;
                        let y = ((b.t + b.b) * 0.5 * dpi / 96.).round() as isize;
                        LPARAM((y << 16) | x)
                    }).collect();
                    use crate::settings::RecordingFormat::{Gif, Mp4, Both};
                    for (pos, expected) in clicks.into_iter().zip([Gif, Mp4, Both]) {
                        unsafe {
                            SendMessageW(hwnd, WM_LBUTTONDOWN, WPARAM(0), pos);
                            assert_eq!((*ptr).settings.recording_format, expected);
                        }
                    }
                }
                let st = unsafe { &mut *ptr };
                if tab==1{
                    let toggle=st.hits.iter().find(|h|matches!(h.act,SwAction::ToggleTaskbarNetwork)).unwrap();
                    assert!(toggle.t>HDR_H && toggle.b<SW_LOG_H as f32);
                    assert!(st.hits.iter().all(|h|h.b<=SW_LOG_H as f32));
                }
                assert_eq!(st.hits.iter().filter(|h| matches!(h.act, SwAction::SelectTab(_))).count(), 6);
                st.last_paint = Some(std::time::Instant::now() - std::time::Duration::from_secs(2));
                unsafe { SendMessageW(hwnd, WM_TIMER, WPARAM(RELEASE_PAINT), LPARAM(0)); }
                let st = unsafe { &mut *ptr };
                assert!(st.target.is_none() && st.strip.is_none() && st.b_text.is_none());
                assert_eq!(hits, hit_map(st));
                st.render()?;
                assert_eq!(hits, hit_map(st));
                st.release_surface();
            }
        }
        Ok(())
    }
}
