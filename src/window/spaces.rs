use super::*;
use std::io::Read;
fn file(id: usize) -> Option<PathBuf> {
    Some(
        PathBuf::from(crate::lang::base()?)
            .join("rust-explorer")
            .join(format!("workspace-{id}.txt")),
    )
}
fn read(id: usize) -> Option<String> {
    let mut s = String::new();
    std::fs::File::open(file(id)?)
        .ok()?
        .take(524289)
        .read_to_string(&mut s)
        .ok()?;
    (s.len() <= 524288).then_some(s)
}
fn clean(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(48).collect()
}
fn encode(t: &TabState) -> String {
    let scroll = |p: &PaneState| p.suspended.as_ref().map_or(p.scroll_y, |v| v.2);
    format!(
        "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
        t.active_pane,
        t.pinned as u8,
        t.color,
        clean(&t.label),
        scroll(&t.panes[0]),
        scroll(&t.panes[1]),
        t.panes[0].saved_path.display(),
        t.panes[1].saved_path.display()
    )
}
fn decode(line: &str, hidden: bool) -> Option<TabState> {
    let parts = line.split('\t').collect::<Vec<_>>();
    let [active, pinned, color, label, x, y, left, right] = parts.as_slice() else {
        return None;
    };
    let pane = |s: &str, scroll: &str| -> Option<PaneState> {
        let path = PathBuf::from(s);
        if !path.is_absolute() && !is_this_pc_path(&path) {
            return None;
        }
        let mut p = PaneState::new_placeholder(path, hidden);
        let offset = scroll.parse::<f32>().ok()?;
        if offset.is_finite() && offset > 0.0 {
            p.scroll_y = offset;
            p.suspended = Some((HashSet::new(), None, offset))
        }
        Some(p)
    };
    Some(TabState {
        id: NEXT_TAB_ID.fetch_add(1, Ordering::Relaxed),
        panes: [pane(left, x)?, pane(right, y)?],
        active_pane: active.parse::<usize>().ok()?.min(1),
        pinned: *pinned == "1",
        label: clean(label),
        color: color.parse::<u8>().ok()?.min(5),
    })
}
impl AppState {
    pub(super) fn save_space(&self, id: usize, name: &str) -> bool {
        let Some(path) = file(id) else { return false };
        if self.tabs.len() > 64 {
            return false;
        }
        let mut rect = RECT::default();
        let mut wp = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        unsafe {
            if GetWindowPlacement(self.main_hwnd, &mut wp).is_ok() {
                rect = wp.rcNormalPosition
            }
        }
        let mut s = format!(
            "{}\n{} {} {} {} {} {} {}\n",
            clean(name),
            self.active_tab,
            self.settings.dual_pane as u8,
            self.dual_split,
            rect.left,
            rect.top,
            rect.right,
            rect.bottom
        );
        for t in &self.tabs {
            s.push_str(&encode(t));
        }
        if s.len() > 524288 {
            return false;
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        crate::settings::save_atomic(&path, &s).is_ok()
    }
    pub(super) fn save_session(&self) {
        if self.settings.restore_workspace {
            self.save_space(0, "Сеанс");
        }
    }
    pub(super) fn restore_space(&mut self, id: usize) -> bool {
        let Some(data) = read(id) else { return false };
        let mut lines = data.lines().skip(1);
        let Some(header) = lines.next() else {
            return false;
        };
        let fields = header.split_ascii_whitespace().collect::<Vec<_>>();
        if fields.len() != 7 {
            return false;
        }
        let Some(tabs) = lines
            .take(65)
            .map(|s| decode(s, self.settings.show_hidden))
            .collect::<Option<Vec<_>>>()
        else {
            return false;
        };
        if tabs.is_empty() || tabs.len() > 64 {
            return false;
        }
        self.active_tab = fields[0].parse::<usize>().unwrap_or(0).min(tabs.len() - 1);
        self.tabs = tabs;
        self.settings.dual_pane = fields[1] == "1";
        self.dual_split = fields[2]
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .unwrap_or(0.5)
            .clamp(0.2, 0.8);
        self.search_query.clear();
        self.search_focused = false;
        if let Some(r) = fields[3..]
            .iter()
            .map(|x| x.parse::<i32>().ok())
            .collect::<Option<Vec<_>>>()
        {
            let rect = RECT {
                left: r[0],
                top: r[1],
                right: r[2],
                bottom: r[3],
            };
            let w = rect.right.saturating_sub(rect.left);
            let h = rect.bottom.saturating_sub(rect.top);
            unsafe {
                if (460..=10000).contains(&w)
                    && (300..=10000).contains(&h)
                    && !windows::Win32::Graphics::Gdi::MonitorFromRect(
                        &rect,
                        windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONULL,
                    )
                    .0
                    .is_null()
                {
                    let _ = SetWindowPos(
                        self.main_hwnd,
                        None,
                        rect.left,
                        rect.top,
                        w,
                        h,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    );
                }
            }
        }
        if unsafe { IsWindowVisible(self.main_hwnd).as_bool() } {
            self.ensure_visible_panes_started();
            self.sync_active_drive_prefs();
            self.start_dir_watcher(self.pane().saved_path.clone());
            self.refresh_inspector();
        }
        true
    }
    pub(super) unsafe fn space_menu(&mut self, hwnd: HWND) {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(
            menu,
            if self.tab().pinned {
                MF_CHECKED
            } else {
                MF_STRING
            },
            1,
            crate::lang::wide(w!("Закрепить вкладку"),w!("Pin tab")),
        );
        for (id, label) in [
            (2, crate::lang::t("Имя вкладки","Tab name")),
            (3, crate::lang::t("Сменить цвет вкладки","Change tab color")),
            (4, crate::lang::t("Сдвинуть влево","Move left")),
            (5, crate::lang::t("Сдвинуть вправо","Move right")),
        ] {
            let _ = AppendMenuW(menu, MF_STRING, id, &windows::core::HSTRING::from(label));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(
            menu,
            if self.settings.restore_workspace {
                MF_CHECKED
            } else {
                MF_STRING
            },
            6,
            crate::lang::wide(w!("Восстанавливать сеанс при запуске"),w!("Restore session on startup")),
        );
        let _ = AppendMenuW(menu, MF_STRING, 7, crate::lang::wide(w!("Сохранить пространство…"),w!("Save workspace…")));
        for id in 1..=12 {
            if let Some(s) = read(id) {
                let name = s.lines().next().unwrap_or("").replace('&', "&&");
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    10 + id,
                    &windows::core::HSTRING::from(format!("Открыть · {name}")),
                );
            }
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
        let i = self.active_tab;
        match id {
            1 => self.tab_mut().pinned ^= true,
            2 => {
                self.prompt = Some(PromptState {
                    kind: PromptKind::TabName,
                    title: crate::lang::t("Имя вкладки · пустое для сброса","Tab name · leave blank to reset"),
                    input: self.tab().label.clone(),
                })
            }
            3 => self.tab_mut().color = (self.tab().color + 1) % 6,
            4 | 5 => {
                let j = if id == 4 {
                    i.saturating_sub(1)
                } else {
                    (i + 1).min(self.tabs.len() - 1)
                };
                self.tabs.swap(i, j);
                self.active_tab = j;
            }
            6 => {
                self.settings.restore_workspace ^= true;
                self.settings.save();
                if !self.settings.restore_workspace {
                    if let Some(path) = file(0) {
                        let _ = std::fs::remove_file(path);
                    }
                }
            }
            7 => {
                self.prompt = Some(PromptState {
                    kind: PromptKind::Space,
                    title: crate::lang::t("Название · одинаковое имя заменит пространство","Workspace name · matching names will be replaced"),
                    input: String::new(),
                })
            }
            11..=22 => {
                if !self.restore_space(id as usize - 10) {
                    self.show_toast(hwnd, crate::lang::t("Не удалось открыть пространство","Cannot open workspace"));
                }
            }
            _ => return,
        }
    }
    pub(super) fn named_space(&mut self, hwnd: HWND, raw: &str) {
        let title = clean(raw.trim());
        if title.is_empty() {
            return;
        }
        let mut slot = None;
        for id in 1..=12 {
            match read(id) {
                Some(s) if s.lines().next() == Some(&title) => {
                    slot = Some(id);
                    break;
                }
                None if slot.is_none() => slot = Some(id),
                _ => {}
            }
        }
        self.show_toast(
            hwnd,
            match slot {
                None => "Все 12 мест заняты · введите имя существующего пространства",
                Some(id) if self.save_space(id, &title) => crate::lang::t("Пространство сохранено","Workspace saved"),
                _ => crate::lang::t("Не удалось сохранить пространство","Could not save workspace"),
            },
        );
    }
}
#[test]
fn lazy_session_roundtrip() {
    let mut t = TabState::new(PathBuf::from(r"C:\a"), true);
    t.panes[1] = PaneState::new_placeholder(PathBuf::from(r"\\server\share"), true);
    t.panes[1].scroll_y = 214.;
    t.pinned = true;
    t.label = "Тест".into();
    t.active_pane = 1;
    t.color = 3;
    let line = encode(&t);
    let u = decode(line.trim_end_matches('\n'), true).unwrap();
    assert!(u
        .panes
        .iter()
        .all(|p| p.needs_initial_load && p.listing.entries.is_empty()));
    assert_eq!(encode(&u), line);
    assert!(decode("invalid", true).is_none());
}
