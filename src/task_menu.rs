pub mod close;
use std::ffi::c_void;
use std::path::PathBuf;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, ValidateRect, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::punto::trigger_convert_selection_or_word;
use crate::settings::{AppSettings, ThemeId};
use crate::sys_controls::{cycle_keyboard_layout, kill_process_by_pid, open_shell_target};
use crate::taskbar::{
    add_divider_at_x_from_menu, clear_all_dividers_from_menu, insert_divider_after_from_menu,
    remove_divider_from_menu, set_weather_city_from_menu, toggle_pin_from_taskbar_menu,
    toggle_show_desktop,
};
use crate::window::{
    navigate_from_taskbar, toggle_punto_auto_from_taskbar, toggle_settings_from_taskbar,
    toggle_taskbar_compact_from_taskbar, toggle_taskbar_style_from_taskbar,
    trigger_region_shot_from_taskbar, trigger_relaunch_admin_from_taskbar,
    trigger_restore_desktop_icons, trigger_rollback_from_taskbar, trigger_save_desktop_icons,
};

#[derive(Clone)]
pub enum TmAction {
    Restore(HWND),
    WindowRow(close::Target),
    Minimize(HWND),
    ToggleTopMost(HWND),
    TogglePin(String),
    OpenExeFolder(PathBuf),
    Close(Vec<close::Target>),
    KillProcess(u32),
    LaunchExe(PathBuf),
    LaunchShot,
    OpenTaskManager,
    ShowDesktop,
    SaveDesktopIcons,
    RestoreDesktopIcons,
    ToggleDockStyle,
    ToggleCompact,
    OpenSettings,
    RelaunchAsAdmin,
    Rollback,
    SwitchLanguage(HWND),
    PuntoConvert(HWND),
    TogglePuntoAuto,
    SetWeatherCity(String),
    AddDividerAtX(f32),
    InsertDividerAfterSlot(usize),
    RemoveDivider(u32),
    ClearAllDividers,
}

#[derive(Clone)]
pub struct TmItem {
    pub label: String,
    pub danger: bool,
    pub action: TmAction,
}

struct TaskMenuState {
    hwnd: HWND,
    main_hwnd: HWND,
    tb_hwnd: HWND,
    factory: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    dpi: f32,
    loaded_theme: Option<ThemeId>,
    small_fmt: IDWriteTextFormat,
    b_card: Option<ID2D1SolidColorBrush>,
    b_soft: Option<ID2D1SolidColorBrush>,
    b_border: Option<ID2D1SolidColorBrush>,
    b_text: Option<ID2D1SolidColorBrush>,
    b_danger: Option<ID2D1SolidColorBrush>,
    settings: AppSettings,
    items: Vec<TmItem>,
    hover: Option<(usize, bool)>,
    width: u32,
    height: u32,
    utf16_buf: Vec<u16>,
}

const TM_W: i32 = 272;
const TM_ROW_H: i32 = 30;
const CLOSE_RIGHT: f32 = 6.0;
const CLOSE_WIDTH: f32 = 30.0;

impl TaskMenuState {
    fn hit(&self, pos: LPARAM) -> Option<(usize, bool)> {
        let scale = (self.dpi / 96.0).max(1.0);
        let x = pos.0 as i16 as f32 / scale;
        let y = (pos.0 >> 16) as i16 as f32 / scale;
        let w = self.width as f32 / scale;
        if x < 0.0 || x >= w || y < 7.0 { return None; }
        let i = ((y - 7.0) / TM_ROW_H as f32) as usize;
        let row = self.items.get(i)?;
        let right = w - CLOSE_RIGHT;
        let close = matches!(row.action, TmAction::WindowRow(_))
            && (right - CLOSE_WIDTH..right).contains(&x);
        Some((i, close))
    }
}

pub fn create_task_menu(main_hwnd: HWND, tb_hwnd: HWND, settings: &AppSettings) -> Result<HWND> {
    let instance = unsafe { GetModuleHandleW(None)? };
    let cls = w!("RustShellTaskMenuClass");
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(tm_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: cls,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }

    let factory = crate::graphics::shell_factory()?;
    let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
    let small_fmt = unsafe {
        let f = dwrite.CreateTextFormat(
            w!("Segoe UI Variable Text"),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            12.5,
            w!("ru-ru"),
        )?;
        f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        f
    };

    let init_dpi = unsafe {
        let d = GetDpiForWindow(tb_hwnd);
        if d > 0 { d as f32 } else { 96.0 }
    };
    let scale = (init_dpi / 96.0).max(1.0);
    let init_w = ((TM_W as f32) * scale).round().max(1.0) as i32;
    let init_h = (180.0 * scale).round().max(1.0) as i32;

    let state = Box::new(TaskMenuState {
        hwnd: HWND::default(),
        main_hwnd,
        tb_hwnd,
        factory,
        target: None,
        dpi: init_dpi,
        loaded_theme: None,
        small_fmt,
        b_card: None,
        b_soft: None,
        b_border: None,
        b_text: None,
        b_danger: None,
        settings: settings.clone(),
        items: Vec::new(),
        hover: None,
        width: init_w as u32,
        height: init_h as u32,
        utf16_buf: Vec::with_capacity(128),
    });
    let ptr = Box::into_raw(state);

    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cls,
            w!("Rust Taskbar Menu"),
            WS_POPUP,
            0,
            0,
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
    apply_tm_backdrop(hwnd, settings);
    Ok(hwnd)
}

pub fn update_task_menu_settings(tm_hwnd: HWND, settings: &AppSettings) {
    if tm_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(tm_hwnd, GWLP_USERDATA) as *mut TaskMenuState;
        if !ptr.is_null() {
            (*ptr).settings = settings.clone();
            (*ptr).loaded_theme = None;
            apply_tm_backdrop(tm_hwnd, settings);
        }
    }
}

pub fn show_task_menu(tm_hwnd: HWND, screen_x: i32, tb_top: i32, items: Vec<TmItem>) {
    if tm_hwnd.0.is_null() || items.is_empty() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(tm_hwnd, GWLP_USERDATA) as *mut TaskMenuState;
        if ptr.is_null() {
            return;
        }
        let st = &mut *ptr;
        let d = GetDpiForWindow(st.tb_hwnd);
        if d > 0 {
            st.dpi = d as f32;
        }
        let scale = (st.dpi / 96.0).max(1.0);
        let log_h = 14 + (items.len() as i32) * TM_ROW_H;
        let phys_w = ((TM_W as f32) * scale).round() as i32;
        let phys_h = ((log_h as f32) * scale).round() as i32;
        st.items = items;
        st.hover = None;
        st.width = phys_w.max(1) as u32;
        st.height = phys_h.max(1) as u32;
        if let Some(ref target) = st.target {
            target.SetDpi(st.dpi, st.dpi);
            let _ = target.Resize(&D2D_SIZE_U { width: st.width, height: st.height });
        }

        let hmon = MonitorFromPoint(
            POINT {
                x: screen_x,
                y: tb_top,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: GetSystemMetrics(SM_CXSCREEN).max(800),
                bottom: GetSystemMetrics(SM_CYSCREEN).max(600),
            }
        };
        let min_x = work.left + 8;
        let max_x = (work.right - phys_w - 8).max(min_x);
        let x = (screen_x - phys_w / 2).clamp(min_x, max_x);
        let min_y = work.top + 8;
        let max_y = (work.bottom - phys_h - 8).max(min_y);
        let y = (tb_top - phys_h - 8).clamp(min_y, max_y);
        let _ = SetWindowPos(tm_hwnd, HWND_TOPMOST, x, y, phys_w, phys_h, SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(tm_hwnd);
        let _ = InvalidateRect(tm_hwnd, None, false);
    }
}

fn apply_tm_backdrop(hwnd: HWND, settings: &AppSettings) {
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

impl TaskMenuState {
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
        }
        if self.loaded_theme != Some(self.settings.theme) {
            let rt: ID2D1RenderTarget = self.target.as_ref().unwrap().cast()?;
            let p = self.settings.theme.palette();
            let mk = |col: D2D1_COLOR_F| -> Result<ID2D1SolidColorBrush> {
                unsafe { rt.CreateSolidColorBrush(&col, None) }
            };
            self.b_card = Some(mk(p.dock)?);
            self.b_soft = Some(mk(p.accent_soft)?);
            self.b_border = Some(mk(p.border)?);
            self.b_text = Some(mk(p.text)?);
            self.b_danger = Some(mk(p.danger)?);
            self.loaded_theme = Some(self.settings.theme);
        }
        Ok(())
    }

    fn render(&mut self) -> Result<()> {
        self.ensure_target()?;
        let target = self.target.as_ref().unwrap().clone();
        let scale = (self.dpi / 96.0).max(1.0);
        let w = self.width as f32 / scale;
        let h = self.height as f32 / scale;
        let b_card = self.b_card.as_ref().unwrap().clone();
        let b_soft = self.b_soft.as_ref().unwrap().clone();
        let b_border = self.b_border.as_ref().unwrap().clone();
        let b_text = self.b_text.as_ref().unwrap().clone();
        let b_danger = self.b_danger.as_ref().unwrap().clone();
        let fmt = self.small_fmt.clone();

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, &b_card);
            target.DrawRectangle(&D2D_RECT_F { left: 0.5, top: 0.5, right: w - 0.5, bottom: h - 0.5 }, &b_border, 1.0, None);
        }

        for (i, it) in self.items.iter().enumerate() {
            let y = 7.0 + (i as f32) * (TM_ROW_H as f32);
            let r = D2D_RECT_F { left: 6.0, top: y, right: w - 6.0, bottom: y + TM_ROW_H as f32 };
            let window = matches!(it.action, TmAction::WindowRow(_));
            let text_right = w - 12.0 - if window { CLOSE_WIDTH } else { 0.0 };
            if self.hover.map(|h| h.0) == Some(i) {
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 7.0, radiusY: 7.0 }, &b_soft);
                    if window {
                        let cx = w - CLOSE_RIGHT - CLOSE_WIDTH / 2.0;
                        let cy = y + TM_ROW_H as f32 / 2.0;
                        let hot = self.hover == Some((i, true));
                        if hot {
                            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F { left: cx - 12.0, top: cy - 12.0, right: cx + 12.0, bottom: cy + 12.0 },
                                radiusX: 6.0, radiusY: 6.0,
                            }, &b_danger);
                        }
                        let ink = if hot { &b_card } else { &b_text };
                        for dy in [-4.0, 4.0] {
                            target.DrawLine(D2D_POINT_2F { x: cx - 4.0, y: cy - dy },
                                D2D_POINT_2F { x: cx + 4.0, y: cy + dy }, ink, 1.6, None);
                        }
                    }
                }
            }
            self.utf16_buf.clear();
            self.utf16_buf.extend(it.label.encode_utf16());
            unsafe {
                target.DrawText(
                    &self.utf16_buf,
                    &fmt,
                    &D2D_RECT_F { left: 14.0, top: y, right: text_right, bottom: y + TM_ROW_H as f32 },
                    if it.danger { &b_danger } else { &b_text },
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        }

        if unsafe { target.EndDraw(None, None) }.is_err() {
            self.target = None;
            self.loaded_theme = None;
        }
        Ok(())
    }
}

unsafe extern "system" fn tm_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TaskMenuState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == 0 {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let hit = st.hit(lparam);
            if hit != st.hover {
                if st.hover.is_none() {
                    let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE, hwndTrack: hwnd, ..Default::default()
                    });
                }
                st.hover = hit;
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            st.hover = None;
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
            if let Some((idx, close)) = st.hit(lparam) {
                let act = st.items[idx].action.clone();
                if let TmAction::WindowRow(ref t) = act {
                    if close && msg == WM_LBUTTONDOWN {
                        let tb = st.tb_hwnd;
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        close::request(tb, std::slice::from_ref(t));
                        return LRESULT(0);
                    }
                }
                if msg == WM_RBUTTONDOWN && !matches!(act, TmAction::Close(_)) {
                    return LRESULT(0);
                }
                match act {
                    TmAction::Restore(t) | TmAction::WindowRow(close::Target { hwnd: t, .. }) => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        let _ = AllowSetForegroundWindow(ASFW_ANY);
                        if !IsWindowVisible(t).as_bool() {
                            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(t, SW_SHOW);
                        }
                        if IsIconic(t).as_bool() {
                            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(t, SW_RESTORE);
                        }
                        crate::taskbar::focus_responsive_window(t);
                    }
                    TmAction::Minimize(t) => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(t, SW_MINIMIZE);
                    }
                    TmAction::ToggleTopMost(t) => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        let ex = GetWindowLongW(t, GWL_EXSTYLE) as u32;
                        let is_top = (ex & WS_EX_TOPMOST.0) != 0;
                        let _ = SetWindowPos(
                            t,
                            if is_top { HWND_NOTOPMOST } else { HWND_TOPMOST },
                            0,
                            0,
                            0,
                            0,
                            SWP_ASYNCWINDOWPOS | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                    }
                    TmAction::TogglePin(exe) => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        toggle_pin_from_taskbar_menu(st.tb_hwnd, exe);
                    }
                    TmAction::OpenExeFolder(path) => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        let dir = if path.is_file() {
                            path.parent().map(|p| p.to_path_buf()).unwrap_or(path)
                        } else {
                            path
                        };
                        navigate_from_taskbar(st.main_hwnd, dir);
                    }
                    TmAction::Close(list) => {
                        let tb = st.tb_hwnd;
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        close::request(tb, &list);
                    }
                    TmAction::KillProcess(pid) => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        kill_process_by_pid(pid);
                    }
                    TmAction::LaunchExe(p) => {
                        open_shell_target(&p.to_string_lossy());
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    TmAction::LaunchShot => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        let _ = DwmFlush();
                        trigger_region_shot_from_taskbar(st.main_hwnd);
                    }
                    TmAction::OpenTaskManager => {
                        open_shell_target("taskmgr.exe");
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    TmAction::ShowDesktop => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        toggle_show_desktop(st.tb_hwnd);
                    }
                    TmAction::SaveDesktopIcons => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        trigger_save_desktop_icons(st.main_hwnd);
                    }
                    TmAction::RestoreDesktopIcons => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        trigger_restore_desktop_icons(st.main_hwnd);
                    }
                    TmAction::ToggleDockStyle => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        toggle_taskbar_style_from_taskbar(st.main_hwnd);
                    }
                    TmAction::ToggleCompact => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        toggle_taskbar_compact_from_taskbar(st.main_hwnd);
                    }
                    TmAction::OpenSettings => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        toggle_settings_from_taskbar(st.main_hwnd);
                    }
                    TmAction::RelaunchAsAdmin => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        trigger_relaunch_admin_from_taskbar(st.main_hwnd);
                    }
                    TmAction::Rollback => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        trigger_rollback_from_taskbar(st.main_hwnd);
                    }
                    TmAction::SwitchLanguage(target) => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        cycle_keyboard_layout(target);
                        let _ = SetTimer(st.tb_hwnd, 3, 140, None);
                    }
                    TmAction::PuntoConvert(target) => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        if !target.0.is_null() && IsWindow(target).as_bool() {
                            crate::taskbar::focus_responsive_window(target);
                        }
                        trigger_convert_selection_or_word();
                        let _ = SetTimer(st.tb_hwnd, 3, 280, None);
                    }
                    TmAction::TogglePuntoAuto => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        toggle_punto_auto_from_taskbar(st.main_hwnd);
                    }
                    TmAction::SetWeatherCity(city) => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        set_weather_city_from_menu(st.tb_hwnd, city);
                    }
                    TmAction::AddDividerAtX(click_x) => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        add_divider_at_x_from_menu(st.tb_hwnd, click_x);
                    }
                    TmAction::InsertDividerAfterSlot(slot_idx) => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        insert_divider_after_from_menu(st.tb_hwnd, slot_idx);
                    }
                    TmAction::RemoveDivider(div_id) => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        remove_divider_from_menu(st.tb_hwnd, div_id);
                    }
                    TmAction::ClearAllDividers => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        clear_all_dividers_from_menu(st.tb_hwnd);
                    }
                }
            }
            LRESULT(0)
        }
        WM_SHOWWINDOW if wparam.0 == 0 => {
            st.target = None;
            st.loaded_theme = None;
            st.b_card = None;
            st.b_soft = None;
            st.b_border = None;
            st.b_text = None;
            st.b_danger = None;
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
            let _ = Box::from_raw(ptr);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
