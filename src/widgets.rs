use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::fan_control::get_snapshot;
use crate::listing::{scan_drives, scan_drives_fast, DriveInfo};
use crate::settings::{AppSettings, ThemeId};
use crate::sys_controls::get_uptime_string;

pub(crate) mod network;
const WM_APP_WIDGET_DRIVES: u32 = WM_APP + 41;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WidgetKind {
    Clock,
    Hardware,
    Drives,
    Network,
}

impl WidgetKind {
    fn logical_size(self, analog:bool) -> (i32, i32) {
        match self {
            Self::Clock if analog => (136,136),
            Self::Clock => (232, 126),
            Self::Hardware => (264, 196),
            Self::Drives => (232, 154),
            Self::Network => (256,132),
        }
    }

    fn timer_ms(self) -> u32 {
        match self {
            Self::Clock => 5000,
            Self::Hardware => 3000,
            Self::Drives => 20000,
            Self::Network => 1000,
        }
    }

    fn is_enabled(self, s: &AppSettings) -> bool {
        match self {
            Self::Clock => s.desk_widget_clock,
            Self::Hardware => s.desk_widget_hw,
            Self::Drives => s.desk_widget_drives,
            Self::Network => s.desk_network,
        }
    }

    fn saved_pos(self, s: &AppSettings) -> (i32, i32) {
        match self {
            Self::Clock => s.desk_clock_pos,
            Self::Hardware => s.desk_hw_pos,
            Self::Drives => s.desk_drives_pos,
            Self::Network => s.desk_network_pos,
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct DesktopWidgets {
    pub clock: HWND,
    pub hw: HWND,
    pub drives: HWND,
    pub network: HWND,
}

struct DriveHit {
    t: f32,
    b: f32,
    path: PathBuf,
}

struct WidgetState {
    hwnd: HWND,
    main_hwnd: HWND,
    kind: WidgetKind,
    factory: ID2D1Factory,
    target: Option<ID2D1RenderTarget>,
    buffer: crate::graphics::ShellBuffer,
    dpi: f32,
    loaded_theme: Option<ThemeId>,
    big_fmt: IDWriteTextFormat,
    hdr_fmt: IDWriteTextFormat,
    text_fmt: IDWriteTextFormat,
    mono_fmt: IDWriteTextFormat,
    badge_fmt: IDWriteTextFormat,
    b_bg: Option<ID2D1SolidColorBrush>,
    b_pill: Option<ID2D1SolidColorBrush>,
    b_soft: Option<ID2D1SolidColorBrush>,
    b_border: Option<ID2D1SolidColorBrush>,
    b_text: Option<ID2D1SolidColorBrush>,
    b_muted: Option<ID2D1SolidColorBrush>,
    b_accent: Option<ID2D1SolidColorBrush>,
    b_success: Option<ID2D1SolidColorBrush>,
    b_amber: Option<ID2D1SolidColorBrush>,
    b_danger: Option<ID2D1SolidColorBrush>,
    settings: AppSettings,
    drives: Vec<DriveInfo>,
    drives_refresh_in_flight: Arc<AtomicBool>,
    drive_hits: Vec<DriveHit>,
    meter:network::Meter,
    dragging: bool,
    moved: bool,
    drag_start_cursor: POINT,
    drag_start_win: POINT,
    width: u32,
    height: u32,
    last_clock_stamp: (u16, u16),
    utf16_buf: Vec<u16>,
}

pub fn create_desktop_widgets(main_hwnd: HWND, settings: &AppSettings) -> DesktopWidgets {
    let mut widgets = DesktopWidgets::default();
    sync_desktop_widgets(main_hwnd, &mut widgets, settings);
    widgets
}

pub fn sync_desktop_widgets(main_hwnd: HWND, dw: &mut DesktopWidgets, settings: &AppSettings) {
    for (slot, kind) in [
        (&mut dw.clock, WidgetKind::Clock),
        (&mut dw.hw, WidgetKind::Hardware),
        (&mut dw.drives, WidgetKind::Drives),
        (&mut dw.network,WidgetKind::Network),
    ] {
        if !kind.is_enabled(settings) {
            if !slot.0.is_null() {
                unsafe {
                    let _ = KillTimer(*slot, 1);
                    let _ = ShowWindow(*slot, SW_HIDE);
                }
            }
            continue;
        }
        if slot.0.is_null() {
            *slot = create_one_widget(main_hwnd, kind, settings).unwrap_or_default();
            continue;
        }
        let hwnd = *slot;
        unsafe {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WidgetState;
            if ptr.is_null() {
                continue;
            }
            let st = &mut *ptr;
            let resize=kind==WidgetKind::Clock && st.settings.analog_clock!=settings.analog_clock;
            let prev_pos = kind.saved_pos(&st.settings);
            let next_pos = kind.saved_pos(settings);
            st.settings = settings.clone();
            st.loaded_theme = None;
            apply_widget_backdrop(hwnd, kind, settings);
            if resize {
                let (w,h)=kind.logical_size(settings.analog_clock);
                let scale=(st.dpi/96.).max(1.);
                st.width=(w as f32*scale).round() as u32;
                st.height=(h as f32*scale).round() as u32;
                st.release_surface();
                let _=SetWindowPos(hwnd,HWND_BOTTOM,0,0,st.width as i32,st.height as i32,SWP_NOMOVE|SWP_NOACTIVATE);
                clock_region(hwnd,settings.analog_clock,st.width,st.height);
            }
            if (resize || next_pos != prev_pos) && !st.dragging {
                let (vx, vy, vw, vh) = virtual_desktop_bounds();
                let nx = next_pos.0.clamp(vx + 8, (vx + vw - st.width as i32 - 8).max(vx + 8));
                let ny = next_pos.1.clamp(vy + 8, (vy + vh - st.height as i32 - 58).max(vy + 8));
                let _ = SetWindowPos(hwnd, HWND_BOTTOM, nx, ny, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
            }
            if !IsWindowVisible(hwnd).as_bool() {
                let _ = SetTimer(hwnd, 1, kind.timer_ms(), None);
                if kind==WidgetKind::Network{st.meter.tick();}
                if kind == WidgetKind::Drives {
                    spawn_widget_drives_refresh(hwnd, &st.drives_refresh_in_flight);
                }
            }
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(hwnd, HWND_BOTTOM, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

pub fn destroy_desktop_widgets(dw: &DesktopWidgets) {
    for h in [dw.clock, dw.hw, dw.drives,dw.network] {
        if !h.0.is_null() {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
    }
}

unsafe fn virtual_desktop_bounds() -> (i32, i32, i32, i32) {
    let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
    let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
    let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
    let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
    if vw >= 640 && vh >= 480 {
        (vx, vy, vw, vh)
    } else {
        (0, 0, GetSystemMetrics(SM_CXSCREEN).max(800), GetSystemMetrics(SM_CYSCREEN).max(600))
    }
}

fn spawn_widget_drives_refresh(hwnd: HWND, in_flight: &Arc<AtomicBool>) {
    if in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let flag = Arc::clone(in_flight);
    let raw_hwnd = hwnd.0 as isize;
    std::thread::spawn(move || {
        let fresh = Box::new(scan_drives());
        let ptr = Box::into_raw(fresh);
        let h = HWND(raw_hwnd as *mut c_void);
        unsafe {
            if !IsWindow(h).as_bool()
                || PostMessageW(h, WM_APP_WIDGET_DRIVES, WPARAM(0), LPARAM(ptr as isize)).is_err()
            {
                let _ = Box::from_raw(ptr);
            }
        }
        flag.store(false, Ordering::Release);
    });
}

fn create_one_widget(main_hwnd: HWND, kind: WidgetKind, settings: &AppSettings) -> Result<HWND> {
    let instance = unsafe { GetModuleHandleW(None)? };
    let cls = w!("RustShellDesktopWidgetClass");
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(widget_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: cls,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }

    let factory: ID2D1Factory = crate::graphics::shell_factory()?;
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
    let (lw, lh) = kind.logical_size(settings.analog_clock);
    let pw = ((lw as f32) * scale).round() as i32;
    let ph = ((lh as f32) * scale).round() as i32;

    let (vx, vy, vw, vh) = unsafe { virtual_desktop_bounds() };
    let (sx, sy) = kind.saved_pos(settings);
    let x = sx.clamp(vx + 8, (vx + vw - pw - 8).max(vx + 8));
    let y = sy.clamp(vy + 8, (vy + vh - ph - 58).max(vy + 8));

    let drives = if kind == WidgetKind::Drives && kind.is_enabled(settings) {
        scan_drives_fast()
    } else {
        Vec::new()
    };
    let drives_refresh_in_flight = Arc::new(AtomicBool::new(false));

    let state = Box::new(WidgetState {
        hwnd: HWND::default(),
        main_hwnd,
        kind,
        factory,
        target: None,
        buffer: Default::default(),
        dpi: init_dpi,
        loaded_theme: None,
        big_fmt: mk(w!("Segoe UI Variable Display"), 32.0, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        hdr_fmt: mk(w!("Segoe UI Variable Text"), 10.5, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        text_fmt: mk(w!("Segoe UI Variable Text"), 12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        mono_fmt: mk(w!("Consolas"), 11.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
        badge_fmt: mk(w!("Segoe UI Variable Text"), 10.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER)?,
        b_bg: None,
        b_pill: None,
        b_soft: None,
        b_border: None,
        b_text: None,
        b_muted: None,
        b_accent: None,
        b_success: None,
        b_amber: None,
        b_danger: None,
        settings: settings.clone(),
        drives,
        drives_refresh_in_flight: Arc::clone(&drives_refresh_in_flight),
        drive_hits: Vec::new(),
        meter:Default::default(),
        dragging: false,
        moved: false,
        drag_start_cursor: POINT::default(),
        drag_start_win: POINT::default(),
        width: pw.max(1) as u32,
        height: ph.max(1) as u32,
        last_clock_stamp: (u16::MAX, u16::MAX),
        utf16_buf: Vec::with_capacity(128),
    });
    let ptr = Box::into_raw(state);

    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            cls,
            w!("Rust Desktop Widget"),
            WS_POPUP,
            x,
            y,
            pw,
            ph,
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
    apply_widget_backdrop(hwnd, kind, settings);
    unsafe {
        if kind==WidgetKind::Clock && settings.analog_clock{clock_region(hwnd,true,pw as u32,ph as u32);}
        let _ = SetTimer(hwnd, 1, kind.timer_ms(), None);
        if kind.is_enabled(settings) {
            if kind==WidgetKind::Network{(*ptr).meter.tick();}
            if kind == WidgetKind::Drives {
                spawn_widget_drives_refresh(hwnd, &drives_refresh_in_flight);
            }
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(hwnd, HWND_BOTTOM, x, y, pw, ph, SWP_NOACTIVATE);
        }
    }
    Ok(hwnd)
}

unsafe fn clock_region(hwnd: HWND, analog:bool, w:u32,h:u32){
    use windows::Win32::Graphics::Gdi::*;
    let region=if analog{CreateEllipticRgn(0,0,w as i32+1,h as i32+1)}else{HRGN::default()};
    // A successful SetWindowRgn transfers ownership to Windows.
    if SetWindowRgn(hwnd,region,false)==0 && !region.is_invalid(){let _=DeleteObject(region);}
}

fn dial_point(center:f32, turns:f32, length:f32)->D2D_POINT_2F{
    let (sin,cos)=(std::f32::consts::TAU*turns).sin_cos();
    D2D_POINT_2F{x:center+sin*length,y:center-cos*length}
}

fn apply_widget_backdrop(hwnd: HWND, kind: WidgetKind, settings: &AppSettings) {
    unsafe {
        // The DWM material extends beyond a custom elliptic window region.
        if kind == WidgetKind::Clock && settings.analog_clock {
            let value = DWMSBT_NONE;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &value as *const _ as _, 4);
            let corner = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as _, 4);
            let _ = DwmExtendFrameIntoClientArea(hwnd, &MARGINS::default());
            return;
        }
        let dark: BOOL = if settings.theme.is_light() { FALSE } else { TRUE };
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const c_void, 4);
        let corner: u32 = 2; // DWMWCP_ROUND
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as *const c_void, 4);
        let margins = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        let val: u32 = settings.backdrop as u32;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &val as *const _ as *const c_void, 4);
    }
}

fn ru_weekday(dow: u16) -> &'static str {
    match dow {
        0 => "Воскресенье",
        1 => "Понедельник",
        2 => "Вторник",
        3 => "Среда",
        4 => "Четверг",
        5 => "Пятница",
        _ => "Суббота",
    }
}

fn ru_month_gen(m: u16) -> &'static str {
    match m {
        1 => "января",
        2 => "февраля",
        3 => "марта",
        4 => "апреля",
        5 => "мая",
        6 => "июня",
        7 => "июля",
        8 => "августа",
        9 => "сентября",
        10 => "октября",
        11 => "ноября",
        _ => "декабря",
    }
}

impl WidgetState {
    fn release_surface(&mut self) {
        self.buffer.clear();
        self.target = None;
        self.loaded_theme = None;
        self.b_bg = None;
        self.b_pill = None;
        self.b_soft = None;
        self.b_border = None;
        self.b_text = None;
        self.b_muted = None;
        self.b_accent = None;
        self.b_success = None;
        self.b_amber = None;
        self.b_danger = None;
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
            self.target = Some(self.buffer.create(&self.factory, &rt_props, &hwnd_props)?);
            self.loaded_theme = None;
        }
        if self.loaded_theme != Some(self.settings.theme) {
            let rt: ID2D1RenderTarget = self.target.as_ref().unwrap().cast()?;
            let p = self.settings.theme.palette();
            let mk = |col: D2D1_COLOR_F| -> Result<ID2D1SolidColorBrush> {
                unsafe { rt.CreateSolidColorBrush(&col, None) }
            };
            let mut bg = p.dock;
            bg.a = (self.settings.taskbar_opacity + 0.08).clamp(0.18, 0.82);
            self.b_bg = Some(mk(bg)?);
            self.b_pill = Some(mk(p.pill)?);
            self.b_soft = Some(mk(p.accent_soft)?);
            self.b_border = Some(mk(p.border)?);
            self.b_text = Some(mk(p.text)?);
            self.b_muted = Some(mk(p.muted)?);
            self.b_accent = Some(mk(p.accent)?);
            self.b_success = Some(mk(p.success)?);
            self.b_amber = Some(mk(D2D1_COLOR_F { r: 0.96, g: 0.68, b: 0.16, a: 1.0 })?);
            self.b_danger = Some(mk(p.danger)?);
            self.loaded_theme = Some(self.settings.theme);
        }
        Ok(())
    }

    fn draw_str(&mut self, target: &ID2D1RenderTarget, text: &str, fmt: &IDWriteTextFormat, rect: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
        self.utf16_buf.clear();
        self.utf16_buf.extend(text.encode_utf16());
        unsafe {
            target.DrawText(&self.utf16_buf, fmt, &rect, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    fn draw_bar(
        target: &ID2D1RenderTarget,
        x: f32,
        y: f32,
        w: f32,
        ratio: f32,
        b_track: &ID2D1SolidColorBrush,
        b_fill: &ID2D1SolidColorBrush,
    ) {
        let cl = ratio.clamp(0.0, 1.0);
        unsafe {
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + 5.0 },
                    radiusX: 2.5,
                    radiusY: 2.5,
                },
                b_track,
            );
            if cl > 0.01 {
                target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: x, top: y, right: x + (w * cl).max(5.0), bottom: y + 5.0 },
                        radiusX: 2.5,
                        radiusY: 2.5,
                    },
                    b_fill,
                );
            }
        }
    }

    fn render(&mut self) -> Result<()> {
        self.ensure_target()?;
        let target = self.target.as_ref().unwrap().clone();
        let scale = (self.dpi / 96.0).max(1.0);
        let w = self.width as f32 / scale;
        let h = self.height as f32 / scale;

        let b_bg = self.b_bg.as_ref().unwrap().clone();
        let b_pill = self.b_pill.as_ref().unwrap().clone();
        let b_soft = self.b_soft.as_ref().unwrap().clone();
        let b_border = self.b_border.as_ref().unwrap().clone();
        let b_text = self.b_text.as_ref().unwrap().clone();
        let b_muted = self.b_muted.as_ref().unwrap().clone();
        let b_accent = self.b_accent.as_ref().unwrap().clone();
        let b_success = self.b_success.as_ref().unwrap().clone();
        let b_amber = self.b_amber.as_ref().unwrap().clone();
        let b_danger = self.b_danger.as_ref().unwrap().clone();

        let big_fmt = self.big_fmt.clone();
        let hdr_fmt = self.hdr_fmt.clone();
        let text_fmt = self.text_fmt.clone();
        let mono_fmt = self.mono_fmt.clone();
        let badge_fmt = self.badge_fmt.clone();

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, &b_bg);
            target.DrawRectangle(&D2D_RECT_F { left: 0.5, top: 0.5, right: w - 0.5, bottom: h - 0.5 }, &b_border, 1.0, None);
        }

        match self.kind {
            WidgetKind::Network => self.draw_network(&target,w),
            WidgetKind::Clock if self.settings.analog_clock => {
                let now=unsafe{GetLocalTime()};
                self.last_clock_stamp=(now.wHour,now.wMinute);
                let r=w.min(h)*0.5;
                let circle=|p,radius| D2D1_ELLIPSE{point:p,radiusX:radius,radiusY:radius};
                let center=D2D_POINT_2F{x:r,y:r};
                unsafe{
                    target.DrawEllipse(&circle(center,r-2.),&b_border,2.,None);
                    for i in 0..60 {
                        let hour=i%5==0;
                        let a=i as f32/60.;
                        target.DrawLine(dial_point(r,a,r-7.),dial_point(r,a,r-if hour{14.}else{10.}),
                            if hour{&b_accent}else{&b_muted},if hour{2.3}else{0.9},None);
                    }
                }
                for (i,label) in ["12","3","6","9"].iter().enumerate(){
                    let p=dial_point(r,i as f32/4.,r-23.);
                    self.draw_str(&target,label,&badge_fmt,D2D_RECT_F{left:p.x-12.,top:p.y-9.,right:p.x+12.,bottom:p.y+9.},&b_text);
                }
                let date=format!("{:02}.{:02}",now.wDay,now.wMonth);
                self.draw_str(&target,&date,&badge_fmt,D2D_RECT_F{left:r-23.,top:r+15.,right:r+23.,bottom:r+31.},&b_muted);
                let minute=now.wMinute as f32/60.;
                let hour=((now.wHour%12) as f32+minute)/12.;
                unsafe {
                    for (turns,length,width,brush) in [(hour,r*0.46,4.4,&b_text),(minute,r*0.73,2.7,&b_accent)] {
                        let end=dial_point(r,turns,length);
                        target.DrawLine(dial_point(r,turns,-5.),end,brush,width,None);
                        target.FillEllipse(&circle(end,width/2.),brush);
                    }
                    target.FillEllipse(&circle(center,4.2),&b_accent);
                    target.FillEllipse(&circle(center,1.8),&b_text);
                }
            }
            WidgetKind::Clock => {
                let st = unsafe { GetLocalTime() };
                self.last_clock_stamp = (st.wHour, st.wMinute);
                self.draw_str(&target, "ЧАСЫ · АПТАЙМ", &hdr_fmt, D2D_RECT_F { left: 16.0, top: 10.0, right: w - 28.0, bottom: 26.0 }, &b_muted);
                unsafe {
                    target.FillEllipse(
                        &D2D1_ELLIPSE { point: D2D_POINT_2F { x: w - 18.0, y: 18.0 }, radiusX: 3.5, radiusY: 3.5 },
                        &b_success,
                    );
                }
                let time_s = format!("{:02}:{:02}", st.wHour, st.wMinute);
                self.draw_str(&target, &time_s, &big_fmt, D2D_RECT_F { left: 16.0, top: 26.0, right: w - 16.0, bottom: 66.0 }, &b_text);
                let date_s = format!("{}, {} {}", ru_weekday(st.wDayOfWeek), st.wDay, ru_month_gen(st.wMonth));
                self.draw_str(&target, &date_s, &text_fmt, D2D_RECT_F { left: 16.0, top: 68.0, right: w - 16.0, bottom: 88.0 }, &b_muted);
                unsafe {
                    target.DrawLine(D2D_POINT_2F { x: 16.0, y: 94.0 }, D2D_POINT_2F { x: w - 16.0, y: 94.0 }, &b_border, 1.0, None);
                }
                let up = get_uptime_string();
                self.draw_str(&target, &up, &text_fmt, D2D_RECT_F { left: 16.0, top: 98.0, right: w - 16.0, bottom: h - 6.0 }, &b_muted);
            }

            WidgetKind::Hardware => {
                let snap = get_snapshot();
                self.draw_str(&target, "МОНИТОР ЖЕЛЕЗА", &hdr_fmt, D2D_RECT_F { left: 16.0, top: 12.0, right: w - 92.0, bottom: 28.0 }, &b_muted);
                let prof_lbl = if !snap.active_profile.is_empty() {
                    snap.active_profile.chars().take(10).collect::<String>()
                } else if snap.fancontrol_running {
                    "FanCtrl".to_string()
                } else {
                    "Live".to_string()
                };
                let pr = D2D_RECT_F { left: w - 86.0, top: 10.0, right: w - 14.0, bottom: 28.0 };
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: pr, radiusX: 9.0, radiusY: 9.0 }, &b_soft);
                }
                self.draw_str(&target, &prof_lbl, &badge_fmt, pr, &b_accent);

                let bw = w - 32.0;
                // CPU
                let cpu_s = match snap.cpu_temp_c {
                    Some(t) => format!("{}% · {:.0}°C", snap.cpu_pct, t),
                    None => format!("{}%", snap.cpu_pct),
                };
                self.draw_str(&target, "CPU", &text_fmt, D2D_RECT_F { left: 16.0, top: 38.0, right: 90.0, bottom: 56.0 }, &b_text);
                self.draw_str(&target, &cpu_s, &mono_fmt, D2D_RECT_F { left: 90.0, top: 38.0, right: w - 16.0, bottom: 56.0 }, &b_accent);
                Self::draw_bar(&target, 16.0, 58.0, bw, snap.cpu_pct as f32 / 100.0, &b_pill, &b_accent);

                // GPU
                let gpu_s = match (snap.gpu_pct, snap.gpu_temp_c) {
                    (Some(u), Some(t)) => format!("{}% · {:.0}°C", u, t),
                    (None, Some(t)) => format!("{:.0}°C", t),
                    _ => "—".to_string(),
                };
                let gpu_ratio = snap.gpu_pct.map(|u| u as f32 / 100.0)
                    .or_else(|| snap.gpu_temp_c.map(|t| (t / 95.0).clamp(0.0, 1.0)))
                    .unwrap_or(0.0);
                self.draw_str(&target, "GPU", &text_fmt, D2D_RECT_F { left: 16.0, top: 74.0, right: 90.0, bottom: 92.0 }, &b_text);
                self.draw_str(&target, &gpu_s, &mono_fmt, D2D_RECT_F { left: 90.0, top: 74.0, right: w - 16.0, bottom: 92.0 }, &b_success);
                Self::draw_bar(&target, 16.0, 94.0, bw, gpu_ratio, &b_pill, &b_success);

                // RAM
                let ram_s = format!("{:.1} / {:.0} ГБ", snap.ram_used_gb, snap.ram_total_gb);
                self.draw_str(&target, "ОЗУ (RAM)", &text_fmt, D2D_RECT_F { left: 16.0, top: 110.0, right: 110.0, bottom: 128.0 }, &b_text);
                self.draw_str(&target, &ram_s, &mono_fmt, D2D_RECT_F { left: 110.0, top: 110.0, right: w - 16.0, bottom: 128.0 }, &b_text);
                Self::draw_bar(&target, 16.0, 130.0, bw, snap.ram_pct as f32 / 100.0, &b_pill, &b_accent);

                unsafe {
                    target.DrawLine(D2D_POINT_2F { x: 16.0, y: 152.0 }, D2D_POINT_2F { x: w - 16.0, y: 152.0 }, &b_border, 1.0, None);
                }
                let fan_s = match (snap.primary_rpm(), snap.primary_fan_pct()) {
                    (Some(r), _) if r > 0 => format!("{} RPM", r),
                    (_, Some(p)) if p > 0 => format!("{}%", p),
                    (Some(0), _) | (_, Some(0)) => "0% (Стоп)".to_string(),
                    _ => "Нет датчика".to_string(),
                };
                self.draw_str(&target, "Вентиляторы", &text_fmt, D2D_RECT_F { left: 16.0, top: 158.0, right: 130.0, bottom: h - 10.0 }, &b_muted);
                self.draw_str(&target, &fan_s, &mono_fmt, D2D_RECT_F { left: 120.0, top: 158.0, right: w - 16.0, bottom: h - 10.0 }, &b_text);
            }

            WidgetKind::Drives => {
                self.drive_hits.clear();
                self.draw_str(&target, "ДИСКИ", &hdr_fmt, D2D_RECT_F { left: 16.0, top: 12.0, right: w - 16.0, bottom: 28.0 }, &b_muted);
                let drives = self.drives.clone();
                let bw = w - 32.0;
                let mut dy = 36.0;
                for d in drives.iter().take(3) {
                    self.draw_str(&target, &d.label, &text_fmt, D2D_RECT_F { left: 16.0, top: dy, right: 102.0, bottom: dy + 18.0 }, &b_text);
                    self.draw_str(&target, &d.stats, &mono_fmt, D2D_RECT_F { left: 96.0, top: dy, right: w - 16.0, bottom: dy + 18.0 }, &b_muted);
                    let fill_b = if d.used_ratio >= 0.90 {
                        &b_danger
                    } else if d.used_ratio >= 0.75 {
                        &b_amber
                    } else {
                        &b_accent
                    };
                    Self::draw_bar(&target, 16.0, dy + 22.0, bw, d.used_ratio, &b_pill, fill_b);
                    self.drive_hits.push(DriveHit { t: dy - 2.0, b: dy + 32.0, path: d.path.clone() });
                    dy += 36.0;
                }
            }
        }

        let result = unsafe { target.EndDraw(None, None) }
            .and_then(|_| self.buffer.present(self.hwnd));
        if result.is_err() {
            self.release_surface();
        }
        result
    }
}

unsafe extern "system" fn widget_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WidgetState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;
    let scale = (st.dpi / 96.0).max(1.0);

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_WINDOWPOSCHANGING => {
            if lparam.0 != 0 {
                let wp = &mut *(lparam.0 as *mut WINDOWPOS);
                #[cfg(test)]
                if wp.hwndInsertAfter==HWND_TOPMOST{return LRESULT(0);}
                wp.hwndInsertAfter = HWND_BOTTOM;
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            if new_dpi > 0 {
                st.dpi = new_dpi as f32;
            }
            let new_scale = (st.dpi / 96.0).max(1.0);
            let (lw, lh) = st.kind.logical_size(st.settings.analog_clock);
            let pw = ((lw as f32) * new_scale).round().max(1.0) as i32;
            let ph = ((lh as f32) * new_scale).round().max(1.0) as i32;
            st.width = pw as u32;
            st.height = ph as u32;
            st.release_surface();
            if st.kind==WidgetKind::Clock && st.settings.analog_clock{clock_region(hwnd,true,st.width,st.height);}
            if lparam.0 != 0 {
                let rc = &*(lparam.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    HWND_BOTTOM,
                    rc.left,
                    rc.top,
                    pw,
                    ph,
                    SWP_NOACTIVATE,
                );
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            st.dragging = false;
            LRESULT(0)
        }
        WM_APP_WIDGET_DRIVES => {
            if lparam.0 != 0 {
                let boxed = Box::from_raw(lparam.0 as *mut Vec<DriveInfo>);
                st.drives = *boxed;
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if IsWindowVisible(hwnd).as_bool() && !crate::sys_controls::is_fullscreen_game_active() {
                match st.kind {
                    WidgetKind::Clock => {
                        let now = GetLocalTime();
                        if (now.wHour, now.wMinute) != st.last_clock_stamp {
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                    WidgetKind::Drives => {
                        spawn_widget_drives_refresh(hwnd, &st.drives_refresh_in_flight);
                    }
                    WidgetKind::Network => {
                        st.meter.tick();
                        let _ = InvalidateRect(hwnd,None,false);
                    }
                    WidgetKind::Hardware => {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            }else if st.kind==WidgetKind::Network{st.meter=Default::default();}
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let mut rc = RECT::default();
            let _ = GetWindowRect(hwnd, &mut rc);
            st.dragging = !st.settings.desk_widgets_locked;
            st.moved = false;
            st.drag_start_cursor = pt;
            st.drag_start_win = POINT { x: rc.left, y: rc.top };
            if st.dragging {
                SetCapture(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if st.dragging {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let dx = pt.x - st.drag_start_cursor.x;
                let dy = pt.y - st.drag_start_cursor.y;
                if dx.abs() > 4 || dy.abs() > 4 {
                    st.moved = true;
                }
                if st.moved {
                    let (vx, vy, vw, vh) = virtual_desktop_bounds();
                    let nx = (st.drag_start_win.x + dx).clamp(vx + 8, (vx + vw - st.width as i32 - 8).max(vx + 8));
                    let ny = (st.drag_start_win.y + dy).clamp(vy + 8, (vy + vh - st.height as i32 - 58).max(vy + 8));
                    let _ = SetWindowPos(hwnd, HWND_BOTTOM, nx, ny, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if st.dragging {
                st.dragging = false;
                let _ = ReleaseCapture();
            }
            if st.moved {
                let mut rc = RECT::default();
                if GetWindowRect(hwnd, &mut rc).is_ok() {
                    crate::window::save_desktop_widget_pos(st.main_hwnd, st.kind, rc.left, rc.top);
                }
            } else if st.kind == WidgetKind::Drives {
                let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
                let w = st.width as f32 / scale;
                if x >= 0.0 && x <= w {
                    for dh in &st.drive_hits {
                        if y >= dh.t && y <= dh.b {
                            crate::window::navigate_from_taskbar(st.main_hwnd, dh.path.clone());
                            break;
                        }
                    }
                }
            }
            st.moved = false;
            LRESULT(0)
        }
        WM_SHOWWINDOW if wparam.0 == 0 => {
            st.meter=Default::default();
            st.release_surface();
            LRESULT(0)
        }
        WM_PAINT => {
            if IsWindowVisible(hwnd).as_bool() && st.render().is_err() {
                let _ = st.render();
            }
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, 1);
            let _ = Box::from_raw(ptr);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[test]
fn disabled_desktop_widgets_allocate_no_windows() {
    let settings = AppSettings {
        desk_widget_clock: false,
        desk_widget_hw: false,
        desk_widget_drives: false,
        ..AppSettings::default()
    };
    let dw = create_desktop_widgets(HWND::default(), &settings);
    assert!(dw.clock.0.is_null() && dw.hw.0.is_null() && dw.drives.0.is_null() && dw.network.0.is_null());
}

#[test]
fn clock_geometry(){
 assert_eq!(WidgetKind::Clock.logical_size(true),(136,136));
 assert_eq!(WidgetKind::Clock.logical_size(false),(232,126));
 for (turn,x,y) in [(0.,68.,18.),(0.25,118.,68.),(0.5,68.,118.),(0.75,18.,68.)]{
 let p=dial_point(68.,turn,50.);
 assert!((p.x-x).abs()<0.001 && (p.y-y).abs()<0.001);
 }
}

#[test]
#[ignore="creates an isolated clock window and switches faces"]
fn live_clock()->Result<()>{
 use windows::Win32::Graphics::Gdi::*;
 let _apt=crate::shot::ImagingApartment::enter();
 let mut settings=AppSettings{desk_widget_clock:false,desk_widget_drives:false,desk_widget_hw:false,analog_clock:true,..Default::default()};
 let h=create_one_widget(HWND::default(),WidgetKind::Clock,&settings)?;
 unsafe{
 let state=GetWindowLongPtrW(h,GWLP_USERDATA)as *mut WidgetState;
 let r=CreateRectRgn(0,0,1,1);
 assert!(GetWindowRgn(h,r).0>0);
 assert!(!PtInRegion(r,0,0).as_bool());assert!(PtInRegion(r,68,68).as_bool());
 (*state).render()?;

 let mut dw=DesktopWidgets{clock:h,..Default::default()};
 settings.desk_widget_clock=true;
 for analog in [false,true]{
 settings.analog_clock=analog;
 sync_desktop_widgets(HWND::default(),&mut dw,&settings);
 assert_eq!(GetWindowRgn(h,r).0>0,analog);
 (*state).render()?;
 }
 let _=DeleteObject(r);destroy_desktop_widgets(&dw);
 }
 Ok(())
}
#[test]
#[ignore = "checks desktop composition on a test background"]
fn composed_clock() -> Result<()> {
    use windows::Win32::Graphics::Gdi::*;
    let _apt = crate::shot::ImagingApartment::enter();
    let settings = AppSettings {
        desk_widget_clock: false,
        analog_clock: true,
        backdrop: crate::settings::BackdropMode::Acrylic,
        ..Default::default()
    };
    let h = create_one_widget(HWND::default(), WidgetKind::Clock, &settings)?;
    unsafe {
        let st = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut WidgetState;
        let w = (*st).width as i32;
        let x = 100;
        let y = 100;
        let bg = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("RustShellDesktopWidgetClass"),
            None,
            WS_POPUP,
            x - 10,
            y - 10,
            w + 20,
            w + 20,
            None,
            None,
            GetModuleHandleW(None)?,
            None,
        )?;
        let flags = SWP_NOACTIVATE | SWP_SHOWWINDOW;
        SetWindowPos(bg, HWND_TOPMOST, x - 10, y - 10, w + 20, w + 20, flags)?;
        let _ = UpdateWindow(bg);
        let dc = GetDC(bg);
        let brush = CreateSolidBrush(COLORREF(0x71412d));
        FillRect(
            dc,
            &RECT {
                left: 0,
                top: 0,
                right: w + 20,
                bottom: w + 20,
            },
            brush,
        );
        let _ = DeleteObject(brush);
        ReleaseDC(bg, dc);

        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        SetWindowPos(h, HWND_TOPMOST, x, y, w, w, flags)?;
        SetWindowPos(bg, h, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE)?;
        let _ = UpdateWindow(h);
        (*st).render()?;
        let _ = DwmFlush();
        std::thread::sleep(std::time::Duration::from_millis(330));

        let middle = WindowFromPoint(POINT {
            x: x + w / 2,
            y: y + w / 2,
        });
        let corner = WindowFromPoint(POINT {
            x: x + 10,
            y: y + 10,
        });

        let visible = middle == h && corner == bg;
        let img = if visible {
            crate::shot::capture::capture_rect(x - 5, y - 5, w + 10, w + 10)
        } else {
            None
        };
        let _ = DestroyWindow(h);
        let _ = DestroyWindow(bg);
        let img = img.expect("test surface obscured");
        if let Some(dir) = std::env::var_os("RUST_WIDGET_PREVIEW") {
            img.save_png(&std::path::Path::new(&dir).join("composed.png"))?;
        }
        let rgb = |x: i32, y: i32| {
            let i = ((y * (w + 10) + x) * 4) as usize;
            &img.bgra[i..i + 3]
        };
        for x in [15, w - 5] {
            for y in [15, w - 5] {
                assert_eq!(rgb(x, y), rgb(1, 1), "outside dial");
            }
        }
        assert_ne!(rgb(5 + w / 2, 5 + w / 2), rgb(1, 1));
    }
    Ok(())
}
#[test]
#[ignore = "renders a demo network widget"]
fn live_network() -> Result<()> {
    let _apt = crate::shot::ImagingApartment::enter();
    let settings = AppSettings {
        desk_network: false,
        ..Default::default()
    };
    let h = create_one_widget(HWND::default(), WidgetKind::Network, &settings)?;
    unsafe {
        let st = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut WidgetState;
        (*st).meter.demo();
        (*st).render()?;
        (*st).buffer.snapshot_network()?;
        let _ = DestroyWindow(h);
    }
    Ok(())
}

#[test]
fn widget_preferences_roundtrip() {
    let old = AppSettings::parse_ini("desk_widget_clock=true\n");
    assert!(!old.desk_network);
    let settings = AppSettings {
        desk_network: true,
        desk_network_pos: (-500, 138),
        ..old
    };
    let new = AppSettings::parse_ini(&settings.to_ini_string());
    assert!(new.desk_network);
    assert_eq!(new.desk_network_pos, (-500, 138));
}
