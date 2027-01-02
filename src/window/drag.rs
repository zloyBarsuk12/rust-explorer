use super::*;
use crate::dropfiles::Destination;
use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY};

fn state_ptr(hwnd: HWND) -> Option<*mut AppState> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut AppState;
    (!ptr.is_null()).then_some(ptr)
}

pub(crate) fn drop_site(hwnd: HWND, pt: POINTL) -> Option<Destination> {
    let mut client = POINT { x: pt.x, y: pt.y };
    if !unsafe { ScreenToClient(hwnd, &mut client) }.as_bool() {
        return None;
    }
    let s = unsafe { &*state_ptr(hwnd)? };
    if s.settings_open
        || s.prompt.is_some()
        || s.context_menu.is_some()
        || s.active_file_op.is_some()
    {
        return None;
    }
    let x = client.x as f32 / s.scale();
    let y = client.y as f32 / s.scale();
    let h = s.hits.iter().rev().find(|h| h.contains(x, y))?;
    let folder = |p: &Path, pane: Option<usize>| {
        p.is_absolute()
            .then(|| Destination::Folder(p.to_owned(), pane))
    };
    match &h.action {
        ClickAction::PinHere => Some(Destination::Favorites),
        ClickAction::NavPath(path) => folder(path, None),
        ClickAction::PaneNavPath { pane, path } => folder(path, Some(*pane)),
        ClickAction::SelectTab(i) => {
            let t = s.tabs.get(*i)?;
            let p = &t.panes[if s.settings.dual_pane {
                t.active_pane
            } else {
                0
            }];
            let path = &p.saved_path;
            path.is_absolute()
                .then(|| Destination::Tab(*i, path.clone()))
        }
        ClickAction::SelectEntry { pane, visible_idx } => {
            let p = &s.tab().panes[*pane];
            if p.loading || p.in_benchmark {
                return None;
            }
            if is_this_pc_path(&p.listing.current_path) {
                return folder(&s.this_pc_path_at(*visible_idx)?, Some(*pane));
            }
            let e = p
                .listing
                .entries
                .get(*p.visible_indices.get(*visible_idx)?)?;
            if e.is_dir {
                folder(
                    &p.listing.current_path.join(p.listing.name_of(e)),
                    Some(*pane),
                )
            } else {
                folder(&p.listing.current_path, None)
            }
        }
        ClickAction::PaneNavUp(pane) => {
            folder(s.tab().panes[*pane].saved_path.parent()?, Some(*pane))
        }
        ClickAction::FocusPaneBody(pane) => {
            let p = &s.tab().panes[*pane];
            if p.loading || p.in_benchmark {
                return None;
            }
            folder(&p.listing.current_path, None)
        }
        _ => None,
    }
}

pub(crate) fn spring_open(hwnd: HWND, d: &Destination) {
    let Some(ptr) = state_ptr(hwnd) else { return };
    let s = unsafe { &mut *ptr };
    match d {
        Destination::Folder(path, Some(i))
            if !s.tab().panes[*i].loading && *path != s.tab().panes[*i].saved_path =>
        {
            s.navigate_pane(*i, path.clone(), true)
        }
        Destination::Tab(i, _) if *i != s.active_tab && *i < s.tabs.len() => {
            s.active_tab = *i;
            s.ensure_visible_panes_started();
            s.sync_active_drive_prefs();
            if !s.pane().loading {
                s.start_dir_watcher(s.pane().saved_path.clone());
            }
            s.refresh_inspector();
        }
        _ => return,
    }
    s.hits.clear();
    unsafe {
        let _ = InvalidateRect(hwnd, None, false);
    }
}

pub(crate) fn after_drop(hwnd: HWND, error: bool) {
    if let Some(ptr) = state_ptr(hwnd) {
        let s = unsafe { &mut *ptr };
        if error {
            s.show_toast(
                hwnd,
                "Не удалось выполнить перенос. Проверьте папку назначения",
            );
        } else {
            unsafe {
                let _ = SetTimer(hwnd, TIMER_DROP_REFRESH, 650, None);
            }
        }
    }
}

pub(crate) fn pin_folders(hwnd: HWND, paths: Vec<PathBuf>) -> windows::core::Result<DROPEFFECT> {
    let Some(ptr) = state_ptr(hwnd) else {
        return Err(windows::core::Error::from_win32());
    };
    let s = unsafe { &mut *ptr };
    let mut saved = crate::selection::pins();
    for p in paths {
        if !s.favorites.iter().any(|f| f.path == p) && !saved.contains(&p) {
            saved.insert(0, p);
        }
    }
    s.save_pins(saved)?;
    Ok(DROPEFFECT_COPY)
}

impl AppState {
    fn save_pins(&mut self, paths: Vec<PathBuf>) -> windows::core::Result<()> {
        crate::selection::save_pins(&paths).map_err(|_| windows::core::Error::from(E_FAIL))?;
        self.favorites = crate::selection::favorites();
        self.show_toast(
            self.main_hwnd,
            crate::lang::t("Избранное обновлено", "Favorites updated"),
        );
        unsafe {
            let _ = InvalidateRect(self.main_hwnd, None, false);
        }
        Ok(())
    }
    pub(super) fn toggle_pin(&mut self, dir: PathBuf) {
        let mut saved = crate::selection::pins();
        if saved.contains(&dir) {
            saved.retain(|p| p != &dir);
        } else if self.favorites.iter().any(|f| f.path == dir) {
            self.show_toast(
                self.main_hwnd,
                crate::lang::t(
                    "Папка уже в быстром доступе",
                    "Folder already in quick access",
                ),
            );
            return;
        } else if dir.is_absolute() {
            saved.insert(0, dir)
        } else {
            return;
        }
        if self.save_pins(saved).is_err() {
            self.show_toast(
                self.main_hwnd,
                crate::lang::t("Не удалось сохранить избранное", "Could not save favorite"),
            );
        }
    }
    pub(super) fn other_destination(&self) -> Option<(usize, PathBuf)> {
        if !self.settings.dual_pane
            || self.pane().loading
            || self.pane().in_benchmark
            || is_this_pc_path(&self.pane().listing.current_path)
        {
            return None;
        }
        let other = 1 - self.active_pane_idx();
        let p = &self.tab().panes[other];
        let path = &p.listing.current_path;
        (!p.loading && !p.in_benchmark && path.is_absolute() && !is_this_pc_path(path))
            .then(|| (other, path.clone()))
    }
    pub(super) fn transfer_to_other(&mut self, hwnd: HWND, moving: bool) {
        let Some((other, dest)) = self.other_destination() else {
            self.show_toast(
                hwnd,
                crate::lang::t(
                    "Откройте папку в соседней панели",
                    "Open a folder in the other pane",
                ),
            );
            return;
        };
        let paths = self.selected_paths();
        if paths.is_empty() {
            return;
        }
        if paths.iter().all(|p| p.parent() == Some(&dest)) {
            self.show_toast(
                hwnd,
                crate::lang::t("Файлы уже в этой папке", "Files already in this folder"),
            );
            return;
        }
        if !moving && self.active_file_op.is_some() {
            self.enqueue(hwnd, paths, dest);
            return;
        }
        self.run_transfer(hwnd, paths, dest, moving, Some(other));
    }
    pub(super) fn start_drag(&mut self) -> Vec<PathBuf> {
        if self.drag_group {
            self.end_marquee(true);
        } else {
            self.end_marquee(false);
        }
        self.selected_paths()
    }
    pub(super) fn apply_selection(&mut self, mask: Option<&str>) {
        let p = self.pane_mut();
        if is_this_pc_path(&p.listing.current_path) || p.loading {
            return;
        }
        if let Some(query) = mask {
            let masks = crate::selection::patterns(query);
            if masks.is_empty() {
                return;
            }
            p.selected_set.clear();
            for (i, &e) in p.visible_indices.iter().enumerate() {
                if crate::selection::matches(&masks, p.listing.name_of(&p.listing.entries[e])) {
                    p.selected_set.insert(i);
                }
            }
        } else {
            for i in 0..p.visible_indices.len() {
                if !p.selected_set.remove(&i) {
                    p.selected_set.insert(i);
                }
            }
        }
        p.selected_vis = p.selected_set.iter().min().copied();
        let count = p.selected_set.len();
        self.refresh_inspector();
        self.show_toast(self.main_hwnd, format!("Выделено объектов: {count}"));
    }
}

pub(crate) fn receive_files(
    hwnd: HWND,
    paths: Vec<PathBuf>,
    dest: PathBuf,
    effect: DROPEFFECT,
) -> windows::core::Result<DROPEFFECT> {
    use windows::Win32::System::Ole::{DROPEFFECT_MOVE, DROPEFFECT_NONE};
    let Some(ptr) = state_ptr(hwnd) else {
        return Ok(DROPEFFECT_NONE);
    };
    let s = unsafe { &mut *ptr };
    let moving = effect == DROPEFFECT_MOVE;
    if s.active_file_op.is_some()
        || s.prompt.is_some()
        || s.settings_open
        || !dest.is_absolute()
        || paths.is_empty()
    {
        return Ok(DROPEFFECT_NONE);
    }
    if paths.iter().all(|p| p.parent() == Some(&dest)) && moving {
        s.show_toast(
            hwnd,
            crate::lang::t("Файлы уже в этой папке", "Files already in this folder"),
        );
        return Ok(DROPEFFECT_NONE);
    }
    let other = s
        .other_destination()
        .filter(|(_, path)| path == &dest)
        .map(|(i, _)| i);
    s.run_transfer(hwnd, paths, dest, moving, other);
    Ok(if s.active_file_op.is_some() {
        effect
    } else {
        DROPEFFECT_NONE
    })
}

impl AppState {
    pub(super) fn other_drop_folder(&self, action:&ClickAction,other:usize)->Option<PathBuf>{
        let (idx,base)=self.other_destination()?;
        if other!=idx{return None}
        match action{
            ClickAction::FocusPaneBody(i) if *i==idx=>Some(base),
            ClickAction::SelectEntry{pane,visible_idx} if *pane==idx=>{
                let p=&self.tab().panes[idx];
                let e=p.listing.entries.get(*p.visible_indices.get(*visible_idx)?)?;
                Some(if e.is_dir{base.join(p.listing.name_of(e))}else{base})
            }
            _=>None,
        }
    }
    pub(super) fn run_transfer(
        &mut self,
        hwnd: HWND,
        paths: Vec<PathBuf>,
        dest: PathBuf,
        moving: bool,
        other: Option<usize>,
    ) {
        let tab = self.active_tab;
        self.launch_bg_file_op(
            hwnd,
            if moving {
                crate::lang::t("Перемещение", "Moving")
            } else {
                crate::lang::t("Копирование", "Copying")
            },
            false,
            true,
            move |op_id, prog| {
                let rep = copy_or_move_paths_with_progress(&paths, &dest, moving, Some(&prog));
                let status = if rep.cancelled {
                    crate::lang::t("Отменено", "Cancelled")
                } else if moving {
                    crate::lang::t("Перемещено", "Moved")
                } else {
                    crate::lang::t("Скопировано", "Copied")
                };
                let mut msg = format!("{}: {}", status, rep.completed);
                if let Some(err) = rep.first_error {
                    msg.push_str(&format!(" • Ошибок: {} • {}", rep.partial_errors, err));
                }
                AsyncFileOpOutcome {
                    op_id,
                    toast_msg: Some(msg),
                    clipboard_text: None,
                    clear_clipboard_hdrop: None,
                    reload_active: rep.completed > 0,
                    reload_other_pane: other.map(|i| (tab, i, dest)),
                    refresh_drives: rep.completed > 0,
                }
            },
        );
    }
}
