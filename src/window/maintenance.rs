use super::*;
use crate::lang::t;
use std::io::Read;
use windows::core::HSTRING;
fn imported(s: &str, old: &AppSettings) -> Option<AppSettings> {
    if !s.starts_with("theme=")
        || !s.lines().any(|l| l.starts_with("font_scale="))
        || s.contains('\0')
    {
        return None;
    }
    let mut v = AppSettings::parse_ini(s);
    if !v.icon_scale.is_finite() || !v.font_scale.is_finite() || !v.taskbar_opacity.is_finite() {
        return None;
    }
    v.taskbar_enabled = old.taskbar_enabled;
    v.hide_windows_taskbar = old.hide_windows_taskbar;
    v.explorer_watchdog = old.explorer_watchdog;
    v.fan_control_path.clone_from(&old.fan_control_path);
    v.fan_active_profile.clone_from(&old.fan_active_profile);
    v.fan_dataserver_port = old.fan_dataserver_port;
    v.pinned_apps.clone_from(&old.pinned_apps);
    v.taskbar_layout.clone_from(&old.taskbar_layout);
    v.auto_restore_desktop_icons = old.auto_restore_desktop_icons;
    Some(v)
}
unsafe fn confirm(h: HWND, msg: &str) -> bool {
    MessageBoxW(
        h,
        &HSTRING::from(msg),
        w!("Rust Explorer"),
        MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
    ) == IDYES
}
unsafe fn diagnostics() -> String {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetGuiResources, GetProcessTimes, GR_GDIOBJECTS, GR_USEROBJECTS,
    };
    let p = GetCurrentProcess();
    let m = crate::renderer::process_memory();
    let private = if m.PrivateWorkingSetSize > 0 {
        format!("{:.1} MiB", m.PrivateWorkingSetSize as f64 / 1048576.)
    } else {
        "n/a".to_string()
    };
    let gdi = GetGuiResources(p, GR_GDIOBJECTS);
    let user = GetGuiResources(p, GR_USEROBJECTS);
    let mut times = [FILETIME::default(); 4];
    let [a, b, c, d] = &mut times;
    let _ = GetProcessTimes(p, a, b, c, d);
    let ticks = |x: FILETIME| ((x.dwHighDateTime as u64) << 32) + x.dwLowDateTime as u64;
    let secs = (ticks(*c) + ticks(*d)) as f64 / 1e7;
    let mib = |n: usize| n as f64 / 1048576.;
    let log = crate::fault_log_path();
    let size = log.metadata().map_or(0, |m| m.len());
    format!("Rust Explorer {} · PID {}\nPrivate working set   {private}\nGDI / USER   {gdi} / {user}\nPrivate commit   {:.1} MiB\nWorking set   {:.1} MiB\nPeak working set   {:.1} MiB\nCPU time   {:.2} s\nMedia cache   {:.2} MiB\nExplorer restarts   {}\nPortable   {}\n\n{} ({} B)",env!("CARGO_PKG_VERSION"),std::process::id(),mib(m.PrivateUsage),mib(m.WorkingSetSize),mib(m.PeakWorkingSetSize),secs,mib(crate::icons::media_usage()),crate::sys_controls::explorer_watchdog_restarts(),crate::lang::portable_base().is_some(),log.display(),size)
}
impl AppState {
    pub(super) unsafe fn maintenance(&mut self, h: HWND) {
        let Ok(m) = CreatePopupMenu() else { return };
        let startup = crate::taskbar::is_rust_shell_registered();
        let portable = crate::lang::portable_base().is_some();
        for (i, label) in [
            t(
                "Экспорт настроек в текущую папку",
                "Export settings to this folder",
            ),
            t("Импорт из rust-explorer.ini", "Import rust-explorer.ini"),
            t(
                "Портативный режим · инструкция",
                "Portable mode · instructions",
            ),
            t("Switch to English", "Перейти на русский"),
            t(
                "Показать панель Windows до перезапуска",
                "Show Windows taskbar until restart",
            ),
            t("Диагностика процесса", "Process diagnostics"),
            if startup {
                t("Отключить автозапуск", "Disable startup")
            } else {
                t("Запускать при входе в Windows", "Start at sign-in")
            },
            t(
                "Выйти, сохранив автозапуск",
                "Exit and keep startup settings",
            ),
            t("Вернуть предыдущую сборку…", "Restore previous build…"),
            t("Освободить кэш миниатюр", "Release thumbnail cache"),
        ]
        .iter()
        .enumerate()
        {
            let _ = AppendMenuW(
                m,
                if portable && i == 6 {
                    MF_GRAYED
                } else {
                    MF_STRING
                },
                i + 1,
                &HSTRING::from(*label),
            );
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, h, None).0;
        let _ = DestroyMenu(m);
        let path = self.pane().saved_path.join("rust-explorer.ini");
        let ok = t("Готово", "Done");
        let error = t("Не удалось выполнить действие", "Action failed");
        if matches!(id, 1 | 2) && !path.is_absolute() {
            return self.show_toast(h, t("Откройте папку", "Open a folder"));
        }
        if matches!(id, 2 | 8 | 9)
            && (self.update_checking
                || self.active_file_op.is_some()
                || crate::shot::recorder::is_recording())
        {
            return self.show_toast(
                h,
                t(
                    "Дождитесь окончания операции",
                    "Wait for the current operation",
                ),
            );
        }
        match id {
            1 => {
                if !confirm(
                    h,
                    &format!(
                        "{}\n{}",
                        t(
                            "Экспорт содержит пути и названия. Записать с заменой?",
                            "Export includes paths and names. Write and replace?"
                        ),
                        path.display()
                    ),
                ) {
                    return;
                }
                if crate::settings::save_atomic(&path, &self.settings.to_ini_string()).is_ok() {
                    self.show_toast(h, ok);
                    self.reload_current_silent()
                } else {
                    self.show_toast(h, error)
                }
            }
            2 => {
                let mut s = String::new();
                if std::fs::File::open(&path)
                    .and_then(|f| f.take(1048577).read_to_string(&mut s))
                    .is_err()
                    || s.len() > 1048576
                {
                    return self.show_toast(h, error);
                }
                let Some(next) = imported(&s, &self.settings) else {
                    return self.show_toast(h, error);
                };
                if confirm(h,&format!("{}\n{}",t("Применить настройки из доверенного файла? Запуск программ и замена панели сохранят текущие значения.","Apply trusted settings? Current program paths and shell mode will be preserved."),path.display())){
 let changed=self.settings.show_hidden!=next.show_hidden;
 self.settings=next;self.sync_settings(h);
 if changed{for tab in &mut self.tabs{for p in &mut tab.panes{p.apply_filter("",self.settings.show_hidden)}}self.search_query.clear();self.clamp_scroll()}
 self.show_toast(h,ok)}
            }
            3 => {
                MessageBoxW(h,&HSTRING::from(t("Скопируйте rust-explorer.exe в отдельную доступную для записи папку. Создайте рядом пустой portable.flag и запустите после выхода из других экземпляров. Данные хранятся в data\\rust-explorer. Замена панели при обычном запуске отключена.","Copy rust-explorer.exe to a writable folder. Create an empty portable.flag beside it, exit other instances and start the copy. Data stays in data\\rust-explorer. Shell replacement is off for normal launches.")),w!("Portable"),MB_OK);
            }
            4 => self.show_toast(
                h,
                if crate::lang::toggle() {
                    t(
                        "Язык изменён. Перезапустите для всех окон",
                        "Language changed. Restart for all windows",
                    )
                } else {
                    error
                },
            ),
            5 => {
                crate::sys_controls::set_explorer_watchdog_config(false, false);
                set_windows_taskbar_visible(true);
                self.show_toast(h, ok)
            }
            6 => {
                MessageBoxW(h, &HSTRING::from(diagnostics()), w!("Rust Explorer"), MB_OK);
            }
            7 if !portable => {
                if !confirm(
                    h,
                    if startup {
                        t("Отключить запуск при входе?", "Disable startup?")
                    } else {
                        t(
                            "При входе Rust Explorer будет заменять панель Windows. Включить?",
                            "Start Rust Explorer at sign-in and replace the Windows taskbar?",
                        )
                    },
                ) {
                    return;
                }
                if startup {
                    crate::taskbar::disable_startup();
                } else {
                    crate::taskbar::enable_shell_replacement();
                }
                self.show_toast(
                    h,
                    if startup != crate::taskbar::is_rust_shell_registered() {
                        ok
                    } else {
                        error
                    },
                )
            }
            8 => {
                if confirm(
                    h,
                    t(
                        "Выйти и вернуть панель Windows?",
                        "Exit and show the Windows taskbar?",
                    ),
                ) {
                    crate::sys_controls::set_explorer_watchdog_config(false, false);
                    set_windows_taskbar_visible(true);
                    self.force_exit = true;
                    let _ = PostMessageW(h, WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            9 => {
                if !confirm(
                    h,
                    t(
                        "Вернуть предыдущую сборку и перезапустить? Настройки останутся текущими.",
                        "Restore previous build and restart? Current settings will remain.",
                    ),
                ) {
                    return;
                }
                self.update_checking = true;
                let raw = h.0 as isize;
                let shell = self.shell_mode;
                std::thread::spawn(move || {
                    let result = Box::into_raw(Box::new(crate::updater::previous(shell)));
                    if PostMessageW(
                        HWND(raw as *mut _),
                        WM_APP_UPDATE_APPLIED,
                        WPARAM(0),
                        LPARAM(result as isize),
                    )
                    .is_err()
                    {
                        drop(Box::from_raw(result));
                    }
                });
            }
            10 => {
                self.invalidate_media();
                release_idle_heap();
                self.show_toast(h, ok)
            }
            _ => {}
        }
    }
}
#[test]
fn import_preserves_shell_and_programs() {
    let original = AppSettings {
        hide_windows_taskbar: false,
        ..Default::default()
    };
    let foreign = AppSettings {
        font_scale: 1.3,
        fan_control_path: "foreign".into(),
        ..Default::default()
    };
    let x = imported(&foreign.to_ini_string(), &original).unwrap();
    assert!(!x.hide_windows_taskbar);
    assert_eq!(x.fan_control_path, original.fan_control_path);
    assert_eq!(x.font_scale, 1.3);
    assert!(imported("garbage", &original).is_none());
}
#[test]
fn process_report() {
    let s = unsafe { diagnostics() };
    assert!(s.contains("Private working set") && s.contains("GDI / USER"));
    assert!(s.contains("Working set") && !s.contains("Working set   0.0 MiB"));
}
