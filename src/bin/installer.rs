#![windows_subsystem = "windows"]

use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ,
};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const WIN_W: i32 = 560;
const WIN_H: i32 = 420;

#[cfg(feature = "installer-payload")]
const EMBEDDED_EXE: &[u8] = include_bytes!("../../target/release/rust-explorer.exe");
#[cfg(not(feature = "installer-payload"))]
const EMBEDDED_EXE: &[u8] = &[];

#[derive(Clone, Copy)]
enum BtnAction {
    ToggleReplace,
    ToggleShortcuts,
    ToggleAutoUpdate,
    Install,
    UninstallRollback,
    Close,
}

struct HitRect {
    l: f32,
    t: f32,
    r: f32,
    b: f32,
    act: BtnAction,
}

struct InstallerState {
    factory: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    title_fmt: IDWriteTextFormat,
    text_fmt: IDWriteTextFormat,
    small_fmt: IDWriteTextFormat,
    center_fmt: IDWriteTextFormat,
    replace_explorer: bool,
    create_shortcuts: bool,
    auto_updates: bool,
    status_msg: String,
    status_is_err: bool,
    installed_done: bool,
    hits: Vec<HitRect>,
    utf16_buf: Vec<u16>,
}

fn install_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\ProgramData"))
        .join("Programs")
        .join("RustExplorer")
}

fn target_exe_path() -> PathBuf {
    install_dir().join("rust-explorer.exe")
}

fn reg_set_sz(hkey: HKEY, name: &str, value: &str) {
    let n_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let v_w: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let bytes = std::slice::from_raw_parts(v_w.as_ptr() as *const u8, v_w.len() * 2);
        let _ = RegSetValueExW(hkey, PCWSTR(n_w.as_ptr()), 0, REG_SZ, Some(bytes));
    }
}

fn create_shortcut(lnk_path: &Path, target: &Path, args: &str, desc: &str) {
    let ps = format!(
        "$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{}');$s.TargetPath='{}';$s.Arguments='{}';$s.Description='{}';$s.Save()",
        lnk_path.to_string_lossy().replace('\'', "''"),
        target.to_string_lossy().replace('\'', "''"),
        args.replace('\'', "''"),
        desc.replace('\'', "''"),
    );
    let _ = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps])
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

fn require_exit() -> std::result::Result<(), String> {
    for _ in 0..15 {
        if unsafe { FindWindowW(w!("RustExplorerV2WindowClass"), None) }.is_err() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err("Сначала завершите Rust Explorer через меню панели задач".into())
}

fn perform_install(
    replace_explorer: bool,
    create_shortcuts: bool,
    auto_updates: bool,
) -> std::result::Result<(), String> {
    let dir = install_dir();
    let dest_exe = target_exe_path();
    std::fs::create_dir_all(&dir).map_err(|e| format!("Не удалось создать папку: {e}"))?;

    require_exit()?;
    let staged = dest_exe.with_extension("exe.new");
    let backup = dest_exe.with_extension("exe.old");

    if !EMBEDDED_EXE.is_empty() {
        std::fs::write(&staged, EMBEDDED_EXE)
            .map_err(|e| format!("Не удалось записать rust-explorer.exe: {e}"))?;
    } else if let Ok(cur) = std::env::current_exe() {
        let sibling = cur.with_file_name("rust-explorer.exe");
        if sibling.exists() {
            std::fs::copy(&sibling, &staged)
                .map_err(|e| format!("Не удалось скопировать rust-explorer.exe: {e}"))?;
        } else {
            return Err("Не найден встроенный или соседний rust-explorer.exe".to_string());
        }
    }
    let existing = dest_exe.exists();
    if existing {
        std::fs::rename(&dest_exe, &backup).map_err(|e| format!("Не удалось сохранить копию: {e}"))?;
    }
    if let Err(e) = std::fs::rename(&staged, &dest_exe) {
        if existing {
            std::fs::rename(&backup, &dest_exe).map_err(|r| format!("Ошибка установки: {e}. Откат: {r}"))?;
        }
        return Err(format!("Ошибка установки: {e}"));
    }
    // Write or sync config_v2.ini defaults so native Windows taskbar is hidden when Rust Taskbar is active
    if let Some(ad) = std::env::var_os("APPDATA") {
        let cfg_dir = PathBuf::from(ad).join("rust-explorer");
        let _ = std::fs::create_dir_all(&cfg_dir);
        let cfg_path = cfg_dir.join("config_v2.ini");
        if !cfg_path.exists() {
            let init_cfg = format!(
                "theme=cosmic_glass\nbackdrop=acrylic\nview_mode=list\nshow_inspector=true\ntaskbar_style=full\ntaskbar_compact=true\ntaskbar_enabled=true\nhide_native_taskbar=true\nsilent_shell_start=true\nauto_check_updates={}\n",
                auto_updates
            );
            let _ = std::fs::write(&cfg_path, init_cfg);
        }
    }

    // Register in Windows Apps & Features (Uninstall registry)
    unsafe {
        let mut hkey = HKEY::default();
        if RegCreateKeyW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\RustExplorer"),
            &mut hkey,
        )
        .is_ok()
        {
            reg_set_sz(hkey, "DisplayName", "Rust Explorer & Shell");
            reg_set_sz(hkey, "DisplayVersion", VERSION);
            reg_set_sz(hkey, "Publisher", "zloyBarsuk12");
            reg_set_sz(hkey, "InstallLocation", &dir.to_string_lossy());
            reg_set_sz(hkey, "DisplayIcon", &dest_exe.to_string_lossy());
            reg_set_sz(hkey, "UninstallString", &format!("\"{}\" --uninstall", dest_exe.to_string_lossy()));
            let _ = RegCloseKey(hkey);
        }
    }

    // Create Start Menu & Emergency Rollback shortcuts
    if create_shortcuts {
        if let Some(ad) = std::env::var_os("APPDATA") {
            let sm = PathBuf::from(ad).join("Microsoft\\Windows\\Start Menu\\Programs");
            create_shortcut(&sm.join("Rust Explorer.lnk"), &dest_exe, "", "Лёгкий проводник на Rust");
            create_shortcut(
                &sm.join("Вернуть стандартный Explorer.lnk"),
                &dest_exe,
                "--rollback-shell",
                "Восстановить стандартный Windows Explorer",
            );
        }
        if let Some(up) = std::env::var_os("USERPROFILE") {
            let dt = PathBuf::from(up).join("Desktop");
            create_shortcut(
                &dt.join("Вернуть стандартный Explorer.lnk"),
                &dest_exe,
                "--rollback-shell",
                "Аварийный откат на стандартный Windows Explorer",
            );
        }
    }

    // Clean up any legacy Winlogon\Shell override so Windows ALWAYS boots explorer.exe desktop icons & wallpaper natively!
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon"),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(hkey, w!("Shell"));
            let _ = RegCloseKey(hkey);
        }
    }

    // Register companion Rust Shell autostart via HKCU\...\CurrentVersion\Run (never hijacking Winlogon\Shell)
    unsafe {
        let mut hkey = HKEY::default();
        if RegCreateKeyW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            &mut hkey,
        )
        .is_ok()
        {
            if replace_explorer {
                let run_cmd = format!("\"{}\" --shell-mode --background", dest_exe.to_string_lossy());
                reg_set_sz(hkey, "RustExplorerShell", &run_cmd);
            } else {
                let _ = RegDeleteValueW(hkey, w!("RustExplorerShell"));
            }
            let _ = RegCloseKey(hkey);
        }
    }

    // Launch newly installed Rust Explorer silently in background (taskbar + tray + widgets without popping Explorer window)
    let mut cmd = std::process::Command::new(&dest_exe);
    if replace_explorer {
        cmd.arg("--shell-mode");
    }
    cmd.arg("--background");
    if let Err(e) = cmd.spawn() {
        if existing {
            std::fs::rename(&backup, &dest_exe).map_err(|r| format!("Ошибка запуска: {e}. Откат: {r}"))?;
        }
        return Err(format!("Не удалось запустить rust-explorer.exe: {e}"));
    }
    Ok(())
}

fn perform_uninstall_and_rollback() {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon"),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(hkey, w!("Shell"));
            let _ = RegCloseKey(hkey);
        }
        let mut run_key = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            0,
            KEY_SET_VALUE,
            &mut run_key,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(run_key, w!("RustExplorerShell"));
            let _ = RegCloseKey(run_key);
        }
        let _ = RegDeleteTreeW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\RustExplorer"),
        );

        if let Ok(hwnd) = FindWindowW(w!("Shell_TrayWnd"), None) {
            if !hwnd.0.is_null() {
                let _ = ShowWindow(hwnd, SW_SHOW);
            } else {
                let _ = std::process::Command::new("explorer.exe").spawn();
            }
        } else {
            let _ = std::process::Command::new("explorer.exe").spawn();
        }
    }

    if let Some(ad) = std::env::var_os("APPDATA") {
        let sm = PathBuf::from(ad).join("Microsoft\\Windows\\Start Menu\\Programs");
        let _ = std::fs::remove_file(sm.join("Rust Explorer.lnk"));
        let _ = std::fs::remove_file(sm.join("Вернуть стандартный Explorer.lnk"));
    }
    if let Some(up) = std::env::var_os("USERPROFILE") {
        let dt = PathBuf::from(up).join("Desktop");
        let _ = std::fs::remove_file(dt.join("Вернуть стандартный Explorer.lnk"));
    }
    let _ = std::fs::remove_dir_all(install_dir());
}

impl InstallerState {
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
            target.DrawText(&self.utf16_buf, fmt, &rect, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    fn render(&mut self, hwnd: HWND) -> Result<()> {
        self.hits.clear();
        if self.target.is_none() {
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: D2D_SIZE_U { width: WIN_W as u32, height: WIN_H as u32 },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            self.target = Some(unsafe { self.factory.CreateHwndRenderTarget(&rt_props, &hwnd_props)? });
        }

        let target = self.target.as_ref().unwrap().clone();
        let rt: ID2D1RenderTarget = target.cast()?;
        let mk = |r, g, b, a| unsafe { rt.CreateSolidColorBrush(&D2D1_COLOR_F { r, g, b, a }, None) };

        let b_bg = mk(0.07, 0.08, 0.14, 0.72)?;
        let b_pill = mk(1.0, 1.0, 1.0, 0.06)?;
        let b_border = mk(1.0, 1.0, 1.0, 0.13)?;
        let b_text = mk(0.97, 0.98, 1.0, 1.0)?;
        let b_muted = mk(0.68, 0.72, 0.84, 0.92)?;
        let b_accent = mk(0.45, 0.52, 0.98, 1.0)?;
        let b_soft = mk(0.45, 0.52, 0.98, 0.28)?;
        let b_ok = mk(0.20, 0.83, 0.60, 1.0)?;
        let b_danger = mk(0.92, 0.28, 0.36, 0.85)?;

        let title_fmt = self.title_fmt.clone();
        let text_fmt = self.text_fmt.clone();
        let small_fmt = self.small_fmt.clone();
        let center_fmt = self.center_fmt.clone();

        let w = WIN_W as f32;
        let h = WIN_H as f32;

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, &b_bg);
        }

        let title = format!("Установка Rust Explorer & Shell v{}", VERSION);
        self.draw_str(&target, &title, &title_fmt, D2D_RECT_F { left: 24.0, top: 18.0, right: w - 60.0, bottom: 48.0 }, &b_text);
        self.draw_str(
            &target,
            "Ультралёгкая замена Проводника и Панели задач Windows (~20 МБ RAM)",
            &small_fmt,
            D2D_RECT_F { left: 24.0, top: 48.0, right: w - 24.0, bottom: 70.0 },
            &b_muted,
        );

        let close_r = D2D_RECT_F { left: w - 44.0, top: 16.0, right: w - 16.0, bottom: 44.0 };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: close_r, radiusX: 8.0, radiusY: 8.0 }, &b_pill);
        }
        self.draw_str(&target, "✕", &center_fmt, close_r, &b_text);
        self.hits.push(HitRect { l: close_r.left, t: close_r.top, r: close_r.right, b: close_r.bottom, act: BtnAction::Close });

        // Install path box
        let path_box = D2D_RECT_F { left: 24.0, top: 82.0, right: w - 24.0, bottom: 114.0 };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: path_box, radiusX: 9.0, radiusY: 9.0 }, &b_pill);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: path_box, radiusX: 9.0, radiusY: 9.0 }, &b_border, 1.0, None);
        }
        let path_txt = format!("Путь установки: {}", install_dir().to_string_lossy());
        self.draw_str(&target, &path_txt, &small_fmt, D2D_RECT_F { left: 36.0, top: 82.0, right: w - 36.0, bottom: 114.0 }, &b_muted);

        // 3 Option Checkboxes
        let options = [
            (
                self.replace_explorer,
                "Заменить стандартный Windows Explorer (оболочка + панель задач + Win+E)",
                BtnAction::ToggleReplace,
            ),
            (
                self.create_shortcuts,
                "Создать ярлыки в «Пуск» и аварийный ярлык отката на Рабочем столе",
                BtnAction::ToggleShortcuts,
            ),
            (
                self.auto_updates,
                "Автоматически проверять обновления на GitHub (zloyBarsuk12/rust-explorer)",
                BtnAction::ToggleAutoUpdate,
            ),
        ];

        let mut cy = 132.0;
        for (checked, label, act) in options {
            let row_r = D2D_RECT_F { left: 24.0, top: cy, right: w - 24.0, bottom: cy + 40.0 };
            let box_r = D2D_RECT_F { left: 34.0, top: cy + 10.0, right: 54.0, bottom: cy + 30.0 };
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: row_r, radiusX: 10.0, radiusY: 10.0 }, &b_pill);
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: box_r, radiusX: 5.0, radiusY: 5.0 }, if checked { &b_accent } else { &b_border });
            }
            if checked {
                self.draw_str(&target, "✓", &center_fmt, box_r, &b_text);
            }
            self.draw_str(&target, label, &text_fmt, D2D_RECT_F { left: 66.0, top: cy, right: w - 32.0, bottom: cy + 40.0 }, &b_text);
            self.hits.push(HitRect { l: row_r.left, t: row_r.top, r: row_r.right, b: row_r.bottom, act });
            cy += 48.0;
        }

        // Status line
        let status = self.status_msg.clone();
        let st_brush = if self.status_is_err { &b_danger } else if self.installed_done { &b_ok } else { &b_muted };
        self.draw_str(&target, &status, &small_fmt, D2D_RECT_F { left: 24.0, top: cy + 6.0, right: w - 24.0, bottom: cy + 36.0 }, st_brush);

        // Action Buttons at bottom
        let by0 = h - 62.0;
        let by1 = h - 22.0;
        let inst_r = D2D_RECT_F { left: 24.0, top: by0, right: 300.0, bottom: by1 };
        let uninst_r = D2D_RECT_F { left: 312.0, top: by0, right: w - 24.0, bottom: by1 };

        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: inst_r, radiusX: 10.0, radiusY: 10.0 }, &b_soft);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: inst_r, radiusX: 10.0, radiusY: 10.0 }, &b_accent, 1.2, None);

            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: uninst_r, radiusX: 10.0, radiusY: 10.0 }, &b_pill);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: uninst_r, radiusX: 10.0, radiusY: 10.0 }, &b_border, 1.0, None);
        }
        let inst_lbl = if self.installed_done { "Закрыть установщик" } else { "Установить и запустить" };
        self.draw_str(&target, inst_lbl, &center_fmt, inst_r, &b_text);
        self.draw_str(&target, "Откатить Explorer / Удалить", &center_fmt, uninst_r, &b_muted);

        self.hits.push(HitRect {
            l: inst_r.left,
            t: inst_r.top,
            r: inst_r.right,
            b: inst_r.bottom,
            act: if self.installed_done { BtnAction::Close } else { BtnAction::Install },
        });
        self.hits.push(HitRect { l: uninst_r.left, t: uninst_r.top, r: uninst_r.right, b: uninst_r.bottom, act: BtnAction::UninstallRollback });

        let _ = unsafe { target.EndDraw(None, None) };
        Ok(())
    }
}

unsafe extern "system" fn setup_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut InstallerState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = st.render(hwnd);
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let mut chosen = None;
            for h in &st.hits {
                if x >= h.l && x <= h.r && y >= h.t && y <= h.b {
                    chosen = Some(h.act);
                    break;
                }
            }
            if let Some(act) = chosen {
                match act {
                    BtnAction::ToggleReplace => st.replace_explorer = !st.replace_explorer,
                    BtnAction::ToggleShortcuts => st.create_shortcuts = !st.create_shortcuts,
                    BtnAction::ToggleAutoUpdate => st.auto_updates = !st.auto_updates,
                    BtnAction::Install => {
                        match perform_install(st.replace_explorer, st.create_shortcuts, st.auto_updates) {
                            Ok(()) => {
                                st.installed_done = true;
                                st.status_is_err = false;
                                st.status_msg = "Успешно установлено! Rust Explorer запущен. Аварийный откат: Ctrl+Alt+Shift+R".to_string();
                            }
                            Err(e) => {
                                st.status_is_err = true;
                                st.status_msg = e;
                            }
                        }
                    }
                    BtnAction::UninstallRollback => {
                        if let Err(e) = require_exit() {
                            st.status_msg = e;
                            st.status_is_err = true;
                            let _ = InvalidateRect(hwnd, None, false);
                            return LRESULT(0);
                        }
                        perform_uninstall_and_rollback();
                        st.installed_done = false;
                        st.status_is_err = false;
                        st.status_msg =
                            "Стандартный Windows Explorer восстановлен, Rust Explorer удалён.".to_string();
                    }
                    BtnAction::Close => {
                        let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = Box::from_raw(ptr);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--uninstall" || a == "--rollback") {
        if require_exit().is_err() {
            std::process::exit(1);
        }
        perform_uninstall_and_rollback();
        return;
    }
    if args.iter().any(|a| a == "--silent" || a == "--silent-update") {
        let replace = args.iter().any(|a| a == "--replace-explorer");
        if perform_install(replace, true, true).is_err() {
            std::process::exit(1);
        }
        return;
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let Ok(instance) = (unsafe { GetModuleHandleW(None) }) else {
        return;
    };
    let class_name = w!("RustExplorerSetupWindowClass");
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(setup_proc),
        hInstance: instance.into(),
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe { RegisterClassExW(&wc); }

    let Ok(factory) = (unsafe { D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }) else { return };
    let Ok(dwrite) = (unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) }) else { return };

    let mk_fmt = |size: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT| -> IDWriteTextFormat {
        let f = unsafe {
            dwrite
                .CreateTextFormat(w!("Segoe UI Variable Text"), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("ru-ru"))
                .unwrap()
        };
        unsafe {
            let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = f.SetTextAlignment(align);
        }
        f
    };

    let state = Box::new(InstallerState {
        factory,
        target: None,
        title_fmt: mk_fmt(18.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING),
        text_fmt: mk_fmt(12.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING),
        small_fmt: mk_fmt(11.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING),
        center_fmt: mk_fmt(12.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER),
        replace_explorer: true,
        create_shortcuts: true,
        auto_updates: true,
        status_msg: "Готово к установке. Откат на стандартный Explorer всегда доступен в 1 клик.".to_string(),
        status_is_err: false,
        installed_done: false,
        hits: Vec::with_capacity(16),
        utf16_buf: Vec::with_capacity(128),
    });
    let ptr = Box::into_raw(state);

    let sw = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(800);
    let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(600);
    let x = (sw - WIN_W) / 2;
    let y = (sh - WIN_H) / 2;

    let Ok(hwnd) = (unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class_name,
            w!("Установка Rust Explorer & Shell"),
            WS_POPUP,
            x,
            y,
            WIN_W,
            WIN_H,
            None,
            None,
            instance,
            Some(ptr as *const c_void),
        )
    }) else {
        return;
    };

    unsafe {
        let dark: BOOL = TRUE;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const c_void, 4);
        let corner: u32 = 2;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as *const c_void, 4);
        let margins = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        let acrylic: u32 = 3;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &acrylic as *const _ as *const c_void, 4);
        let _ = ShowWindow(hwnd, SW_SHOW);
    }

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
