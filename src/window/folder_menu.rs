use super::*;
impl AppState {
    pub(super) unsafe fn folder_menu(&mut self, hwnd: HWND) {
        let path = self.pane().listing.current_path.clone();
        if is_this_pc_path(&path) || self.pane().in_benchmark {
            return;
        }
        let mut v = self.settings.folder(&path).unwrap_or_else(|| {
            crate::views::View::new(self.active_view_mode(), self.sort_col, self.sort_asc)
        });
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_DISABLED | MF_GRAYED, 0, w!("Вид текущей папки"));
        for (id, label, on) in [
            (1, "Список", v.mode == ViewMode::List),
            (2, "Плитки", v.mode == ViewMode::Tiles),
            (3, "Сетка", v.mode == ViewMode::Grid),
            (4, "Группы по категории", v.groups),
            (
                5,
                "Второй ключ · имя",
                v.secondary == Some(SortColumn::Name),
            ),
            (
                6,
                "Второй ключ · дата",
                v.secondary == Some(SortColumn::Date),
            ),
            (
                7,
                "Второй ключ · размер",
                v.secondary == Some(SortColumn::Size),
            ),
            (8, "Второй ключ по убыванию", v.descending),
            (9, "Дата изменения", v.date),
            (10, "Тип", v.kind && !v.extension),
            (11, "Расширение вместо типа", v.kind && v.extension),
            (12, "Размер", v.size),
            (13, "Точный размер в байтах", v.bytes),
            (14, "Цвет по расширению", v.colors),
            (15, "Флажки выбора", v.checks),
            (16, "Вернуть настройки диска", false),
        ] {
            if [4, 9, 16].contains(&id) {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            }
            if id == 9 {
                let _ = AppendMenuW(
                    menu,
                    MF_DISABLED | MF_GRAYED,
                    0,
                    w!("Колонки и оформление списка"),
                );
            }
            let _ = AppendMenuW(
                menu,
                if on { MF_CHECKED } else { MF_STRING },
                id,
                &windows::core::HSTRING::from(label),
            );
        }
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
        match id {
            1 => v.mode = ViewMode::List,
            2 => v.mode = ViewMode::Tiles,
            3 => v.mode = ViewMode::Grid,
            4 => v.groups ^= true,
            5..=7 => {
                let col = [SortColumn::Name, SortColumn::Date, SortColumn::Size][id as usize - 5];
                v.secondary = (v.secondary != Some(col)).then_some(col)
            }
            8 => v.descending ^= true,
            9 => v.date ^= true,
            10 => {
                v.kind = !v.kind || v.extension;
                v.extension = false
            }
            11 => {
                v.kind = !v.kind || !v.extension;
                v.extension = true
            }
            12 => v.size ^= true,
            13 => {
                v.size = true;
                v.bytes ^= true
            }
            14 => v.colors ^= true,
            15 => v.checks ^= true,
            16 => {}
            _ => return,
        }
        if (9..=15).contains(&id) {
            v.mode = ViewMode::List
        }
        self.settings.folders.retain(|(p, _)| p != &path);
        if id != 16 {
            if self.settings.folders.len() >= 128 {
                self.settings.folders.remove(0);
            }
            self.settings.folders.push((path, v));
        }
        self.settings.save();
        self.reload_current_silent();
    }
}
