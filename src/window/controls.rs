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
        add(1, "Система · звук, сеть и мониторы", false);
        add(2, "Уведомления Rust Explorer", false);
        add(3, "Тихий режим проводника", self.settings.quiet);
        add(4, "Панели на других мониторах", self.settings.extra_panels);
        for (id, delay, label) in [
            (5, 0, "Показывать панель постоянно"),
            (6, 600, "Скрывать через 0,6 с"),
            (7, 1500, "Скрывать через 1,5 с"),
            (8, 3000, "Скрывать через 3 с"),
        ] {
            add(id, label, self.settings.hide_delay == delay)
        }
        add(9, "Исключения для автоскрытия…", false);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_GRAYED, 0, w!("Стопки · избранные папки"));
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
                    title: "Исключения · app.exe; game.exe",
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
                        let _ = AppendMenuW(stack, MF_STRING, 1, w!("Открыть папку"));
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
