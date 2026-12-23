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
        let _ = AppendMenuW(menu, MF_DISABLED | MF_GRAYED, 0, crate::lang::wide(w!("Вид текущей папки"),w!("Current folder view")));
        for (id, label, on) in [
            (1, crate::lang::t("Список","List"), v.mode == ViewMode::List),
            (2, crate::lang::t("Плитки","Tiles"), v.mode == ViewMode::Tiles),
            (3, crate::lang::t("Сетка","Grid"), v.mode == ViewMode::Grid),
            (4, crate::lang::t("Группы по категории","Group by category"), v.groups),
            (
                5,
                crate::lang::t("Второй ключ · имя","Then by name"),
                v.secondary == Some(SortColumn::Name),
            ),
            (
                6,
                crate::lang::t("Второй ключ · дата","Then by date"),
                v.secondary == Some(SortColumn::Date),
            ),
            (
                7,
                crate::lang::t("Второй ключ · размер","Then by size"),
                v.secondary == Some(SortColumn::Size),
            ),
            (8, crate::lang::t("Второй ключ по убыванию","Descending secondary sort"), v.descending),
            (9, crate::lang::t("Дата изменения","Date modified"), v.date),
            (10, crate::lang::t("Тип","Type"), v.kind && !v.extension),
            (11, crate::lang::t("Расширение вместо типа","Extension instead of type"), v.kind && v.extension),
            (12, crate::lang::t("Размер","Size"), v.size),
            (13, crate::lang::t("Точный размер в байтах","Exact size in bytes"), v.bytes),
            (14, crate::lang::t("Цвет по расширению","Color by extension"), v.colors),
            (15, crate::lang::t("Флажки выбора","Selection checkboxes"), v.checks),
            (16, crate::lang::t("Вернуть настройки диска","Restore drive defaults"), false),
        ] {
            if [4, 9, 16].contains(&id) {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            }
            if id == 9 {
                let _ = AppendMenuW(
                    menu,
                    MF_DISABLED | MF_GRAYED,
                    0,
                    crate::lang::wide(w!("Колонки и оформление списка"),w!("Columns and list appearance")),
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
