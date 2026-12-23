use super::*;
use std::collections::VecDeque;
#[derive(Default)]
pub(super) struct Visits {
    entries: VecDeque<(PathBuf, bool, u32)>,
    closed: VecDeque<([PathBuf; 2], usize)>,
}
impl Visits {
    fn clear(&mut self) {
        self.entries.clear();
        self.closed.clear()
    }
    pub(super) fn record(&mut self, p: &std::path::Path, dir: bool) {
        if is_this_pc_path(p) {
            return;
        }
        let count = self
            .entries
            .iter()
            .position(|v| v.0 == p)
            .and_then(|i| self.entries.remove(i))
            .map_or(1, |v| v.2.saturating_add(1));
        self.entries.push_front((p.to_owned(), dir, count));
        self.entries.truncate(64);
    }
}
impl AppState {
    pub(super) fn close_at(&mut self, i: usize) {
        let tab = self.tabs.remove(i);
        if !self.settings.disable_visits {
            self.visits
                .closed
                .push_front((tab.panes.map(|p| p.saved_path), tab.active_pane));
            self.visits.closed.truncate(16);
        }
        if i < self.active_tab {
            self.active_tab -= 1
        }
    }
    pub(super) fn reopen(&mut self, hwnd: HWND) {
        let Some(([first, second], active)) = self.visits.closed.pop_front() else {
            self.show_toast(hwnd, crate::lang::t("Нет закрытых вкладок","No closed tabs"));
            return;
        };
        let mut tab = TabState::new(first, self.settings.show_hidden);
        tab.panes[1] = PaneState::new_placeholder(second, self.settings.show_hidden);
        tab.active_pane = if self.settings.dual_pane { active } else { 0 };
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        self.ensure_visible_panes_started();
        self.sync_active_drive_prefs();
        self.start_dir_watcher(self.pane().saved_path.clone());
        self.refresh_inspector();
    }
    pub(super) unsafe fn show_visits(&mut self, hwnd: HWND) {
        let Ok(menu) = CreatePopupMenu() else { return };
        let mut paths = Vec::new();
        let mut frequent = self
            .visits
            .entries
            .iter()
            .filter(|v| v.1 && v.2 > 1)
            .collect::<Vec<_>>();
        frequent.sort_by_key(|v| std::cmp::Reverse(v.2));
        for (title, items) in [
            (
                crate::lang::t("Частые папки","Frequent folders"),
                frequent.into_iter().take(5).collect::<Vec<_>>(),
            ),
            (
                crate::lang::t("Недавние · для файла открыть папку","Recent · show containing folder"),
                self.visits.entries.iter().take(12).collect(),
            ),
        ] {
            if items.is_empty() {
                continue;
            }
            let _ = AppendMenuW(
                menu,
                MF_DISABLED | MF_GRAYED,
                0,
                &windows::core::HSTRING::from(title),
            );
            for (path, dir, n) in items {
                let label = format!("{}  ·  {}", path.display(), n).replace('&', "&&");
                paths.push(if *dir {
                    path.clone()
                } else {
                    path.parent().unwrap_or(path).to_owned()
                });
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    paths.len(),
                    &windows::core::HSTRING::from(label),
                );
            }
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            100,
            crate::lang::wide(w!("Очистить историю и закрытые вкладки"),w!("Clear history and closed tabs")),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            101,
            if self.settings.disable_visits {
                crate::lang::wide(w!("Включить историю сеанса"),w!("Enable session history"))
            } else {
                crate::lang::wide(w!("Отключить и очистить историю сеанса"),w!("Disable and clear session history"))
            },
        );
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
            100 => self.visits.clear(),
            101 => {
                self.visits.clear();
                self.settings.disable_visits ^= true;
                self.settings.save();
            }
            1..=17 => {
                if let Some(p) = paths.get(id as usize - 1) {
                    self.navigate_active(p.clone(), true)
                }
            }
            _ => {}
        }
    }
}
#[test]
fn visits_are_bounded() {
    let mut v = Visits::default();
    for i in 0..100 {
        v.record(&PathBuf::from(i.to_string()), true);
    }
    v.record(&PathBuf::from("75"), true);
    assert_eq!(v.entries.len(), 64);
    assert_eq!(v.entries.front().unwrap().2, 2);
    v.clear();
    assert!(v.entries.is_empty());
}
