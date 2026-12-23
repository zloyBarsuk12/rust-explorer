use super::*;
use crate::library;
fn colors()->[&'static str; 6] { [
    crate::lang::t("Без метки","No tag"),
    crate::lang::t("Синий","Blue"),
    crate::lang::t("Зелёный","Green"),
    crate::lang::t("Жёлтый","Yellow"),
    crate::lang::t("Красный","Red"),
    crate::lang::t("Фиолетовый","Purple"),
]}
impl AppState {
    pub(super) unsafe fn organize(&mut self, hwnd: HWND) {
        let Ok(menu) = CreatePopupMenu() else { return };
        let submenu = |label: &str| {
            let item = CreatePopupMenu().unwrap_or_default();
            if !item.0.is_null()
                && AppendMenuW(
                    menu,
                    MF_POPUP,
                    item.0 as usize,
                    &windows::core::HSTRING::from(label),
                )
                .is_ok()
            {
                item
            } else {
                menu
            }
        };
        let tags = submenu(crate::lang::t("Метка выделенных объектов","Tag selection"));
        let filter = submenu(crate::lang::t("Отбор по метке","Filter by tag"));
        let queries = submenu(crate::lang::t("Умные папки","Smart folders"));
        let commands = submenu(crate::lang::t("Команды панели","Toolbar commands"));
        let add = |id: usize, label: &str, on: bool| {
            if id == 0 {
                return;
            }
            let menu = match id {
                1..=6 => tags,
                10..=15 => filter,
                21..=41 => queries,
                50..=55 => commands,
                _ => menu,
            };
            let flags = if id == 0 {
                MF_GRAYED | MF_DISABLED
            } else if on {
                MF_CHECKED
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(
                menu,
                flags,
                id,
                &windows::core::HSTRING::from(label.replace('&', "&&")),
            );
        };
        let lib = library::read();
        add(0, crate::lang::t("Метка выделенных объектов","Tag selection"), false);
        for (i, c) in colors().iter().enumerate() {
            add(i + 1, c, false)
        }
        add(0, crate::lang::t("Показать в папке","Show in folder"), false);
        for (i, c) in colors().iter().enumerate() {
            add(10 + i, if i == 0 { crate::lang::t("Все объекты","All items") } else { c }, false)
        }
        add(20, crate::lang::t("Значок выбранной папки · .ico","Folder icon · .ico"), false);
        add(21, crate::lang::t("Сохранить текущий поиск","Save current search"), false);
        for (i, (path, q)) in lib.queries.iter().enumerate() {
            add(30 + i, &format!("{} · {}", q, path.display()), false);
        }
        add(22, crate::lang::t("Убрать текущий поиск из сохранённых","Remove current saved search"), false);
        add(0, crate::lang::t("Команды панели","Toolbar commands"), false);
        for (i, name) in [
            crate::lang::t("Вырезать","Cut"),
            crate::lang::t("Копировать","Copy"),
            crate::lang::t("Вставить","Paste"),
            crate::lang::t("Имя","Name"),
            crate::lang::t("В ZIP","ZIP"),
            crate::lang::t("Удалить","Delete"),
        ]
        .iter()
        .enumerate()
        {
            add(50 + i, name, lib.commands & (1 << i) == 0);
        }
        drop(lib);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let id = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        )
        .0;
        let _ = DestroyMenu(menu);
        let dir = self.pane().saved_path.clone();
        let ok = match id {
            1..=6 => {
                let files = self.selected_paths();
                if files.is_empty() || files.len() > 2048 {
                    return self.show_toast(hwnd, crate::lang::t("Выберите от 1 до 2048 объектов","Select 1–2048 items"));
                }
                let ok = library::update(|data| {
                    for path in files {
                        if id == 1 {
                            data.tags.remove(&path);
                        } else {
                            data.tags.insert(path, (id - 1) as u8);
                        }
                    }
                });
                if self.search_query.starts_with("tag:") {
                    self.refilter_library();
                }
                ok
            }
            10..=15 => {
                self.search_query = if id == 10 {
                    String::new()
                } else {
                    format!("tag:{}", id - 10)
                };
                self.refilter_library();
                return;
            }
            20 => {
                let Some((folder, true)) = self.selected_path_and_dir() else {
                    return self.show_toast(hwnd, crate::lang::t("Выберите папку","Select folder"));
                };
                self.prompt = Some(PromptState {
                    kind: PromptKind::Icon(folder),
                    input: String::new(),
                    title: crate::lang::t("Полный путь к .ico · пустое для сброса","Full path to .ico · leave blank to reset"),
                });
                return;
            }
            21 | 22 => {
                let q = self.search_query.trim().to_owned();
                if q.is_empty() || q.chars().any(char::is_control) || is_this_pc_path(&dir) {
                    return self.show_toast(hwnd, crate::lang::t("Сначала задайте поиск в папке","Search this folder first"));
                }
                library::update(|lib| {
                    lib.queries.retain(|(p, s)| p != &dir || s != &q);
                    if id == 21 {
                        lib.queries.push((dir, q));
                    }
                })
            }
            30..=41 => {
                let pair = library::read().queries.get(id as usize - 30).cloned();
                if let Some((path, q)) = pair {
                    self.navigate_active(path, true);
                    self.search_query = q;
                    self.refilter_library();
                }
                return;
            }
            50..=55 => library::update(|lib| lib.commands ^= 1 << (id - 50)),
            _ => return,
        };
        if !ok {
            self.show_toast(hwnd, crate::lang::t("Проверьте доступ к настройкам и лимит записей","Check settings access and record limit"))
        } else if id == 21 || id == 22 {
            self.show_toast(hwnd, crate::lang::t("Список поисков обновлён","Saved searches updated"))
        }
    }
    fn refilter_library(&mut self) {
        let q = self.search_query.clone();
        let hidden = self.settings.show_hidden;
        self.pane_mut().apply_filter(&q, hidden);
        self.refresh_inspector();
    }
    pub(super) fn set_icon(&mut self, hwnd: HWND, folder: PathBuf, value: &str) {
        let icon = PathBuf::from(value.trim().trim_matches('"'));
        if !icon.as_os_str().is_empty()
            && (!icon.is_absolute()
                || icon.to_string_lossy().starts_with(r"\\")
                || !icon
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("ico"))
                || !icon.is_file())
        {
            return self.show_toast(hwnd, crate::lang::t("Выберите существующий локальный файл .ico","Select an existing local .ico"));
        }
        if !library::update(|lib| {
            if icon.as_os_str().is_empty() {
                lib.icons.remove(&folder);
            } else {
                lib.icons.insert(folder, icon);
            }
        }) {
            self.show_toast(hwnd, crate::lang::t("Значок не сохранён","Icon not saved"))
        }
    }
}
