use super::*;
pub(crate) const OPEN: u32 = WM_APP + 432;
impl AppState {
    pub(super) unsafe fn control_menu(&mut self, hwnd: HWND) {
        let Ok(menu) = CreatePopupMenu() else { return };
        let add = |id: usize, text: &str, on: bool| {
            let _ = AppendMenuW(
                menu,
                if on { MF_CHECKED } else { MF_STRING },
                id,
                &windows::core::HSTRING::from(text.replace('&', "&&")),
            );
        };
        add(1, crate::lang::t("Система · звук, сеть и мониторы","System · audio, network and displays"), false);
        add(2, crate::lang::t("Уведомления Rust Explorer","Rust Explorer notifications"), false);
        add(3, crate::lang::t("Тихий режим проводника","Explorer quiet mode"), self.settings.quiet);
        add(4, crate::lang::t("Панели на других мониторах","Taskbars on other monitors"), self.settings.extra_panels);
        for (id, delay, label) in [
            (5, 0, crate::lang::t("Показывать панель постоянно","Always show taskbar")),
            (6, 600, crate::lang::t("Скрывать через 0,6 с","Hide after 0.6 s")),
            (7, 1500, crate::lang::t("Скрывать через 1,5 с","Hide after 1.5 s")),
            (8, 3000, crate::lang::t("Скрывать через 3 с","Hide after 3 s")),
        ] {
            add(id, label, self.settings.hide_delay == delay)
        }
        add(10,crate::lang::t("Обслуживание · Ctrl+Shift+U","Maintenance · Ctrl+Shift+U"),false);
        add(9, crate::lang::t("Исключения для автоскрытия…","Auto-hide exceptions…"), false);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_GRAYED, 0, crate::lang::wide(w!("Стопки · избранные папки"),w!("Stacks · favorite folders")));
        for (i, f) in self.favorites.iter().take(24).enumerate() {
            add(i + 20, &f.label, false)
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let host = if IsWindowVisible(hwnd).as_bool() {
            hwnd
        } else {
            self.taskbar_hwnd
        };
        let _ = SetForegroundWindow(host);
        let id = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            host,
            None,
        )
        .0;
        let _ = DestroyMenu(menu);
        match id {
            10=>{self.maintenance(hwnd);return}
            1 => {
                let _ = std::env::current_exe().and_then(|exe| {
                    std::process::Command::new(exe)
                        .args(["--launcher", ":"])
                        .spawn()
                });
                return;
            }
            2 => {
                crate::taskbar::bars::show_notices(host);
                return;
            }
            3 => {
                self.settings.quiet ^= true;
                self.toast = None;
            }
            4 => self.settings.extra_panels ^= true,
            5..=8 => self.settings.hide_delay = [0, 600, 1500, 3000][id as usize - 5],
            9 => {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
                self.prompt = Some(PromptState {
                    kind: PromptKind::Except,
                    title: crate::lang::t("Исключения · app.exe; game.exe","Exceptions · app.exe; game.exe"),
                    input: self.settings.hide_except.clone(),
                });
                let _ = InvalidateRect(hwnd, None, false);
                return;
            }
            20..=43 => {
                if let Some(f) = self.favorites.get(id as usize - 20) {
                    let root = f.path.clone();
                    let raw = hwnd.0 as isize;
                    std::thread::spawn(move || {
                        let mut files = std::fs::read_dir(&root)
                            .into_iter()
                            .flatten()
                            .flatten()
                            .take(80)
                            .map(|e| e.path())
                            .collect::<Vec<_>>();
                        files.sort();
                        let Ok(stack) = CreatePopupMenu() else { return };
                        let _ = AppendMenuW(stack, MF_STRING, 1, crate::lang::wide(w!("Открыть папку"),w!("Open folder")));
                        for (i, p) in files.iter().enumerate() {
                            let _ = AppendMenuW(
                                stack,
                                MF_STRING,
                                i + 2,
                                &windows::core::HSTRING::from(
                                    p.file_name()
                                        .unwrap_or_default()
                                        .to_string_lossy()
                                        .replace('&', "&&"),
                                ),
                            );
                        }
                        let Ok(owner) = CreateWindowExW(
                            WS_EX_TOOLWINDOW,
                            w!("STATIC"),
                            None,
                            WS_POPUP,
                            pt.x,
                            pt.y,
                            1,
                            1,
                            None,
                            None,
                            None,
                            None,
                        ) else {
                            let _ = DestroyMenu(stack);
                            return;
                        };
                        let _ = SetForegroundWindow(owner);
                        let selected = TrackPopupMenu(
                            stack,
                            TPM_RETURNCMD | TPM_RIGHTBUTTON,
                            pt.x,
                            pt.y,
                            0,
                            owner,
                            None,
                        )
                        .0;
                        let _ = DestroyMenu(stack);
                        let _ = DestroyWindow(owner);
                        if selected > 0 {
                            let p = if selected == 1 {
                                &root
                            } else {
                                &files[selected as usize - 2]
                            };
                            if p.is_dir() {
                                let _ = std::env::current_exe().and_then(|exe| {
                                    std::process::Command::new(exe).arg("--open").arg(p).spawn()
                                });
                            } else {
                                ShellExecuteW(
                                    HWND(raw as *mut _),
                                    w!("open"),
                                    &windows::core::HSTRING::from(p.as_os_str()),
                                    None,
                                    None,
                                    SW_SHOWNORMAL,
                                );
                            }
                        }
                    });
                }
                return;
            }
            _ => return,
        }
        self.settings.save();
        update_taskbar_settings(self.taskbar_hwnd, &self.settings);
    }
}
