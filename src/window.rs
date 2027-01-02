use std::collections::HashSet;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{InvalidateRect, ScreenToClient, ValidateRect};
use windows::Win32::Storage::FileSystem::{
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, RegisterHotKey, ReleaseCapture, SetCapture, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT,
    MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, VK_0, VK_A, VK_BACK, VK_C, VK_CONTROL, VK_D, VK_DELETE,
    VK_DOWN, VK_ESCAPE, VK_F, VK_F1, VK_F2, VK_F3, VK_F5, VK_F6, VK_H, VK_LEFT, VK_MENU, VK_N, VK_NEXT,
    VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PLUS, VK_ADD, VK_SUBTRACT, VK_NUMPAD0, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SNAPSHOT, VK_T,
    VK_TAB, VK_UP, VK_V, VK_W, VK_X,
};
use windows::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, DragQueryPoint, ShellExecuteW, HDROP,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::fan_control::{configure_fan_control, start_telemetry_poller};
use crate::icons::{clear_async_media_cache, WM_APP_THUMB_READY};
use crate::listing::{
    extract_drive_letter, format_date, format_size, is_drive_known_sleeping,
    is_this_pc_path, load_quick_preview, scan_drives, scan_drives_fast, scan_local_drives,
    DirListing, DriveInfo, FavoriteItem, SortColumn, THIS_PC_SENTINEL,
};
use crate::ops::*;
use crate::punto::{
    ensure_punto_hook_alive, install_punto_hook, refresh_punto_hook, set_custom_hotkeys,
    set_hotkey_recording, set_punto_auto_enabled, shot_hook_fired_recently,
    trigger_convert_selection_or_word, uninstall_punto_hook, WM_APP_TRIGGER_FULL_SHOT,
    WM_APP_TRIGGER_SHOT,
};
use crate::renderer::*;
use crate::settings::{
    format_hotkey_label, AppSettings, BackdropMode, TaskbarStyle, ThemeId, ViewMode,
};
use crate::settings_win::{
    create_settings_window, show_settings_window, sync_settings_window, toggle_settings_window,
};
use crate::shot::{start_fullscreen_shot, start_record_overlay, start_region_shot};
use crate::taskbar::{
    create_taskbar, rollback_shell, set_windows_taskbar_visible, toggle_show_desktop,
    update_taskbar_settings,
};
use crate::updater::{
    check_latest_release, download_and_stage_update, spawn_staged_update, ReleaseInfo,
    CURRENT_VERSION,
};
use crate::widgets::{
    create_desktop_widgets, destroy_desktop_widgets, sync_desktop_widgets, DesktopWidgets,
    WidgetKind,
};

struct CachedInspector {
    full_path: PathBuf,
    name: String,
    kind_label: String,
    is_dir: bool,
    size_str: String,
    date_str: String,
    preview_text: String,
}

#[derive(Clone)]
enum PromptKind {
    TabName,Space,Icon(PathBuf),Batch(bool),Except,Clips,Recipe,
    Path,
    Mask,
    Rename(PathBuf),
    DriveName(String),
    NewFolder,
    NewTextFile,
}

struct PromptState {
    kind: PromptKind,
    title: &'static str,
    input: String,
}

struct ContextMenuState {
    x: f32,
    y: f32,
    target_path: Option<PathBuf>,
    target_is_dir: bool,
    items: Vec<ContextMenuItem>,
    hover_idx: Option<usize>,
}

static NEXT_TAB_ID: AtomicU64 = AtomicU64::new(1);
static NETWORK_DRIVES_CHANGED: AtomicBool = AtomicBool::new(false);
static DRIVES_REFRESH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

struct AsyncDirLoaded {
    tab_id: u64,
    pane_idx: usize,
    req_id: u64,
    listing: DirListing,
    is_reload: bool,
    woke_sleeping_drive: bool,
}

struct ActiveFileOp {
    id: u64,
    progress: Arc<FileOpProgress>,
    cancellable: bool,
}

struct AsyncFileOpOutcome {
    op_id: u64,
    toast_msg: Option<String>,
    clipboard_text: Option<String>,
    clear_clipboard_hdrop: Option<u32>,
    reload_active: bool,
    reload_other_pane: Option<(usize, usize, PathBuf)>,
    refresh_drives: bool,
}

enum DirLoadHandoff {
    Waiting,
    SyncTimedOut,
    Ready(DirListing),
}

struct PaneState {
    suspended: Option<(HashSet<String>, Option<String>, f32)>,
    listing: DirListing,
    visible_indices: Vec<usize>,
    saved_path: PathBuf,
    back_stack: Vec<PathBuf>,
    forward_stack: Vec<PathBuf>,
    in_benchmark: bool,
    loading: bool,
    loading_ticks: u32,
    needs_initial_load: bool,
    load_req_id: u64,
    preserve_sel_on_load: Option<(Option<usize>, f32)>,
    focus_child_on_load: Option<String>,
    scroll_y: f32,
    selected_vis: Option<usize>,
    selected_set: HashSet<usize>,
    hover_vis: Option<usize>,
}

impl PaneState {
    fn suspend_large(&mut self) {
        if self.needs_initial_load || self.in_benchmark || self.loading {
            return;
        }
        // Keep small folders and large selections immediately usable, but
        // discard spare capacity left by filtering and Select All.
        if self.listing.entries.len() < 1024 || self.selected_set.len() > 512 {
            self.listing.compact_idle();
            self.selected_set.shrink_to_fit();
            self.visible_indices.shrink_to_fit();
            return;
        }
        let name = |vi: usize| {
            self.visible_indices
                .get(vi)
                .and_then(|&ei| self.listing.entries.get(ei))
                .map(|e| self.listing.name_of(e).to_owned())
        };
        self.suspended = Some((
            self.selected_set.iter().copied().filter_map(name).collect(),
            self.selected_vis.and_then(name),
            self.scroll_y,
        ));
        self.load_req_id = self.load_req_id.wrapping_add(1);
        self.needs_initial_load = true;
        self.listing = DirListing::new_empty(self.saved_path.clone());
        self.selected_set = HashSet::new();
        self.visible_indices = Vec::new();
        self.selected_vis = None;
        self.hover_vis = None;
    }

    fn restore_selection(&mut self) {
        let Some((names, focus, scroll)) = self.suspended.take() else {
            return;
        };
        self.scroll_y = scroll;
        self.selected_set.clear();
        self.selected_vis = None;
        for (vi, &ei) in self.visible_indices.iter().enumerate() {
            let name = self.listing.name_of(&self.listing.entries[ei]);
            if names.contains(name) {
                self.selected_set.insert(vi);
            }
            if focus.as_deref() == Some(name) {
                self.selected_vis = Some(vi);
            }
        }
    }

    #[cfg(test)]
    fn new(path: PathBuf, show_hidden: bool) -> Self {
        let listing = DirListing::load_dir(&path);
        let mut p = Self {
            suspended: None,
            listing,
            visible_indices: Vec::new(),
            saved_path: path,
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            in_benchmark: false,
            loading: false,
            loading_ticks: 0,
            needs_initial_load: false,
            load_req_id: 0,
            preserve_sel_on_load: None,
            focus_child_on_load: None,
            scroll_y: 0.0,
            selected_vis: None,
            selected_set: HashSet::new(),
            hover_vis: None,
        };
        p.apply_filter("", show_hidden);
        p
    }

    /// Zero-disk-I/O constructor so creating tabs or starting on a sleeping HDD never blocks the UI thread!
    fn new_placeholder(path: PathBuf, show_hidden: bool) -> Self {
        let is_tpc = is_this_pc_path(&path);
        let listing = DirListing::new_empty(path.clone());
        let mut p = Self {
            suspended: None,
            listing,
            visible_indices: Vec::new(),
            saved_path: path,
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            in_benchmark: false,
            loading: false,
            loading_ticks: 0,
            needs_initial_load: !is_tpc,
            load_req_id: 0,
            preserve_sel_on_load: None,
            focus_child_on_load: None,
            scroll_y: 0.0,
            selected_vis: None,
            selected_set: HashSet::new(),
            hover_vis: None,
        };
        if is_tpc {
            p.apply_filter("", show_hidden);
        }
        p
    }

    fn drag_selection(&self, idx: usize, icon: bool) -> (bool, bool) {
        let selected = self.selected_set.contains(&idx)
            || (self.selected_set.is_empty() && self.selected_vis == Some(idx));
        (selected, (selected || icon) && !self.in_benchmark)
    }

    fn click_row(&mut self, visible_idx: usize, ctrl: bool, shift: bool) {
        let p = self;
        if shift {
            let anchor = p.selected_vis.unwrap_or(visible_idx);
            let lo = anchor.min(visible_idx);
            let hi = anchor.max(visible_idx);
            if !ctrl {
                p.selected_set.clear();
            }
            for idx in lo..=hi {
                p.selected_set.insert(idx);
            }
            p.selected_vis = Some(visible_idx);
        } else if ctrl {
            if p.selected_set.contains(&visible_idx) {
                p.selected_set.remove(&visible_idx);
                if p.selected_vis == Some(visible_idx) {
                    p.selected_vis = p.selected_set.iter().next().copied();
                }
            } else {
                p.selected_set.insert(visible_idx);
                p.selected_vis = Some(visible_idx);
            }
        } else {
            p.select_single(visible_idx);
        }
    }

    fn render_data(&self, active_pane: bool, view_mode: ViewMode) -> PaneRenderData<'_> {
        PaneRenderData {
            listing: &self.listing,
            visible_indices: &self.visible_indices,
            scroll_y: self.scroll_y,
            selected_vis: self.selected_vis,
            selected_set: &self.selected_set,
            hover_vis: self.hover_vis,
            active_pane,
            view_mode,
            loading: self.loading,
            loading_ticks: self.loading_ticks,
            can_back: !self.back_stack.is_empty(),
            can_forward: !self.forward_stack.is_empty(),
        }
    }

    fn select_all(&mut self) {
        self.selected_set.clear();
        self.selected_set.extend(0..self.visible_indices.len());
        if self.selected_vis.is_none() && !self.visible_indices.is_empty() {
            self.selected_vis = Some(0);
        }
    }

    // Sorting permutes entries, but not the backing arena. Use offsets only
    // within this listing, never across folder loads. Keep each pane's filter.
    fn sort_preserving_selection(&mut self, col: SortColumn, asc: bool, view: Option<crate::views::View>) {
        let offset = |vi: usize| self.visible_indices.get(vi)
            .and_then(|&ei| self.listing.entries.get(ei)).map(|e| e.name_offset);
        let anchor = self.selected_vis.and_then(offset);
        let all = self.selected_set.len() == self.visible_indices.len();
        let selected = (!all).then(|| self.selected_set.iter().copied()
            .filter_map(offset).collect::<HashSet<_>>());
        let visible = (self.visible_indices.len() != self.listing.entries.len()).then(||
            (0..self.visible_indices.len()).filter_map(offset).collect::<HashSet<_>>());
        self.listing.sort_view(col, asc, view);
        self.visible_indices.clear();
        self.selected_vis = None;
        self.hover_vis = None;
        if !all { self.selected_set.clear(); }
        for (ei, entry) in self.listing.entries.iter().enumerate() {
            if visible.as_ref().is_some_and(|v| !v.contains(&entry.name_offset)) { continue; }
            let vi = self.visible_indices.len();
            self.visible_indices.push(ei);
            if Some(entry.name_offset) == anchor { self.selected_vis = Some(vi); }
            if selected.as_ref().is_some_and(|set| set.contains(&entry.name_offset)) {
                self.selected_set.insert(vi);
            }
        }
    }

    fn select_single(&mut self, vi: usize) {
        self.selected_vis = Some(vi);
        self.selected_set.clear();
        self.selected_set.insert(vi);
    }

    fn apply_filter(&mut self, query: &str, show_hidden: bool) {
        self.visible_indices.clear();
        if self.visible_indices.capacity() > self.listing.entries.len().saturating_mul(4).max(4096) {
            self.visible_indices.shrink_to(self.listing.entries.len());
        }
        let q = query.to_lowercase();
        let masks=q.contains(['*','?']).then(||crate::selection::patterns(&q));
        let color=q.strip_prefix("tag:").and_then(|s|s.parse::<u8>().ok()).filter(|n|(1..=5).contains(n));
        let lib=color.map(|_|crate::library::read());
        for (i, e) in self.listing.entries.iter().enumerate() {
            if !show_hidden && e.is_hidden {
                continue;
            }
            if let (Some(n),Some(lib))=(color,lib.as_ref()){
                if lib.tag(&self.listing.current_path,self.listing.name_of(e))==n{self.visible_indices.push(i);}
            }else if let Some(masks)=&masks{
                if crate::selection::matches(masks,self.listing.name_of(e)){self.visible_indices.push(i);}
            }else if q.is_empty()
                || self.listing.name_of(e).contains(&q)
                || self.listing.name_of(e).to_lowercase().contains(&q)
            {
                self.visible_indices.push(i);
            }
        }
        self.scroll_y = 0.0;
        self.selected_set.clear();
        if is_this_pc_path(&self.listing.current_path) || !self.visible_indices.is_empty() {
            self.selected_vis = Some(0);
            self.selected_set.insert(0);
        } else {
            self.selected_vis = None;
        }
        self.hover_vis = None;
    }

    #[cfg(test)]
    fn reload(&mut self, query: &str, show_hidden: bool, sort_col: SortColumn, sort_asc: bool) {
        if self.in_benchmark {
            return;
        }
        let prev_sel = self.selected_vis;
        let prev_scroll = self.scroll_y;
        self.listing = DirListing::load_dir(&self.saved_path);
        self.listing.sort_by(sort_col, sort_asc);
        self.apply_filter(query, show_hidden);
        if !self.visible_indices.is_empty() {
            let restored = prev_sel
                .map(|s| s.min(self.visible_indices.len() - 1))
                .unwrap_or(0);
            self.select_single(restored);
            self.scroll_y = prev_scroll;
        }
    }
}

struct TabState {
    pinned:bool,label:String,color:u8,
    id: u64,
    panes: [PaneState; 2],
    active_pane: usize,
}

impl TabState {
    fn new(primary_path: PathBuf, show_hidden: bool) -> Self {
        let secondary_path = if is_this_pc_path(&primary_path) {
            std::env::var_os("USERPROFILE")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("C:\\"))
        } else {
            std::env::var_os("USERPROFILE")
                .map(PathBuf::from)
                .unwrap_or_else(|| primary_path.clone())
        };
        Self {
            pinned:false,label:String::new(),color:0,
            id: NEXT_TAB_ID.fetch_add(1, Ordering::Relaxed),
            panes: [
                PaneState::new_placeholder(primary_path, show_hidden),
                PaneState::new_placeholder(secondary_path, show_hidden),
            ],
            active_pane: 0,
        }
    }

    fn title(&self) -> String {
        if !self.label.is_empty(){return self.label.clone()}
        let p = &self.panes[0];
        if p.in_benchmark {
            return "50k Bench".to_string();
        }
        if is_this_pc_path(&p.listing.current_path) {
            return "Этот компьютер".to_string();
        }
        p.listing
            .current_path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| p.listing.current_path.to_string_lossy().into_owned())
    }
}

#[derive(Default)]
struct HotkeyRegState {
    launcher:bool,
    win_e: bool,
    win_d: bool,
    rollback: bool,
    punto_alt: bool,
    punto_custom: bool,
    shot_prt_sc: bool,
    shot_full: bool,
    shot_record: bool,
    shot_custom: bool,
    watchdog_ticks: u32,
}

struct AppState {
    reveal: Option<PathBuf>,
    renderer: Option<Renderer>,
    viewer: Option<Box<viewer::View>>,
    last_paint: Option<std::time::Instant>,
    settings: AppSettings,
    hotkeys: HotkeyRegState,
    favorites: Vec<FavoriteItem>,
    drives: Vec<DriveInfo>,
    tabs: Vec<TabState>,
    shelf:shelf::Shelf,
    visits: visits::Visits,
    active_tab: usize,
    search_query: String,
    search_focused: bool,
    settings_open: bool,
    recording_hotkey: Option<u8>,
    context_menu: Option<ContextMenuState>,
    prompt: Option<PromptState>,
    toast: Option<String>,
    hover_close_btn: bool,
    inspector_cache: Option<CachedInspector>,
    hits: Vec<HitRegion>,
    taskbar_hwnd: HWND,
    settings_hwnd: HWND,
    desktop_widgets: DesktopWidgets,
    main_hwnd: HWND,
    shell_mode: bool,
    force_exit: bool,
    sort_col: SortColumn,
    sort_asc: bool,
    watch_gen: Arc<AtomicU64>,
    update_checking: bool,
    update_label: String,
    pending_release: Option<ReleaseInfo>,
    desktop_restore_retries: u8,
    sidebar_collapsed: bool,
    first_show: bool,
    sidebar_scroll_y: f32,
    dual_split: f32,
    dragging_dual_split: bool,
    sidebar_drag: Option<(f32,u16)>,
    drag_group: bool,
    drag_file: bool,
    drop_registration: Option<crate::dropfiles::Registration>,
    marquee: Option<crate::marquee::Drag>,
    hover_paste_armed: bool,
    loading_anim_tick: u32,
    preview_req_id: u64,
    jobs:queue::Queue,
    active_file_op: Option<ActiveFileOp>,
    file_op_seq: u64,
    file_op_anim_tick: u32,
    width: u32,
    height: u32,
    dpi: f32,
}
mod drag;
mod visits;
mod spaces;
mod shelf;
mod maintenance;
pub(crate) mod integrations;
mod disks;
mod main_menu;
mod network;
mod placement;
pub(crate) use network::ftp::managed as ftp_drive;
pub(crate) use network::remote_key;
pub(crate) use network::cloud::{label as cloud_label,badge as cloud_badge,destination as cloud_destination};
pub(crate) mod viewer;
pub(crate) mod controls;
mod batch;
mod actions;
mod queue;
mod organize;
mod folder_menu;
mod address;
pub(crate) use drag::{drop_site,spring_open,pin_folders,after_drop,receive_files};
const TIMER_DROP_REFRESH:usize=87;

const TIMER_MARQUEE: usize = 86;
const TIMER_SHOT_IDLE: usize = 88;

#[test]
fn main_window_timer_ids_are_distinct() {
    let mut ids = [
        TIMER_TOAST_CLEAR, TIMER_AUTO_UPDATE, TIMER_DIR_RELOAD, TIMER_HOTKEY_WATCHDOG,
        TIMER_DESKTOP_ICONS_RESTORE, TIMER_LOADING_ANIM, TIMER_FILE_OP_UI, TIMER_SUSPEND,
        TIMER_SETTLE, TIMER_MARQUEE, TIMER_DROP_REFRESH, TIMER_SHOT_IDLE,
    ];
    ids.sort_unstable();
    assert!(ids.windows(2).all(|pair| pair[0] != pair[1]));
}

// The exported crop and PNG encoder can outlive WM_DESTROY. Coalesce
// consecutive captures and reclaim their freed heap blocks after export.
pub(crate) unsafe fn shot_closed(main: HWND) {
    release_idle_heap();
    if !main.0.is_null() {
        let _ = SetTimer(main, TIMER_SHOT_IDLE, 3500, None);
    }
}
const TIMER_SUSPEND: usize = 84;
const SUSPEND_MS: u32 = 3500;

// Settings can outlive the main window's one-shot cleanup timer.
pub(crate) unsafe fn settings_hidden(main: HWND) {
    if !main.0.is_null() && !IsWindowVisible(main).as_bool() {
        let _ = SetTimer(main, TIMER_SUSPEND, SUSPEND_MS, None);
    }
}
const TIMER_SETTLE: usize = 85;
const FRAME_IDLE_MS: u32 = 1500;

// Ask the LFH to decommit unused caches once after a window transition.
pub(crate) unsafe fn release_idle_heap() {
    #[link(name = "kernel32")]
    extern "system" {
        fn HeapSetInformation(
            heap: *mut std::ffi::c_void,
            kind: i32,
            info: *mut u32,
            size: usize,
        ) -> i32;
    }
    let mut optimize = [1u32, 0]; // HEAP_OPTIMIZE_RESOURCES_INFORMATION
    HeapSetInformation(std::ptr::null_mut(), 3, optimize.as_mut_ptr(), 8);
}
const TIMER_TOAST_CLEAR: usize = 77;
const TIMER_AUTO_UPDATE: usize = 78;
const TIMER_DIR_RELOAD: usize = 79;
const TIMER_HOTKEY_WATCHDOG: usize = 80;
const TIMER_DESKTOP_ICONS_RESTORE: usize = 81;
const TIMER_LOADING_ANIM: usize = 82;
const TIMER_FILE_OP_UI: usize = 83;
const HOTKEY_LAUNCHER:i32=110;
const HOTKEY_WIN_E: i32 = 101;
const HOTKEY_ROLLBACK: i32 = 102;
const HOTKEY_WIN_D: i32 = 103;
const HOTKEY_PUNTO_PAUSE: i32 = 104;
const HOTKEY_PUNTO_ALT: i32 = 105;
const HOTKEY_SHOT_REGION: i32 = 106;
const HOTKEY_SHOT_FULL: i32 = 107;
const HOTKEY_SHOT_RECORD: i32 = 108;
const HOTKEY_SHOT_CUSTOM: i32 = 109;

unsafe fn register_mod_vk_hotkey(hwnd: HWND, id: i32, mods: u32, vk: u32) -> bool {
    if vk == 0 {
        return false;
    }
    let mut win_mods = MOD_NOREPEAT.0;
    if (mods & 1) != 0 {
        win_mods |= MOD_CONTROL.0;
    }
    if (mods & 2) != 0 {
        win_mods |= MOD_ALT.0;
    }
    if (mods & 4) != 0 {
        win_mods |= MOD_SHIFT.0;
    }
    RegisterHotKey(hwnd, id, HOT_KEY_MODIFIERS(win_mods), vk).is_ok()
}

unsafe fn unregister_all_hotkeys(hwnd: HWND, hk: &mut HotkeyRegState) {
    for id in [
        HOTKEY_LAUNCHER,
        HOTKEY_WIN_E,
        HOTKEY_WIN_D,
        HOTKEY_ROLLBACK,
        HOTKEY_PUNTO_PAUSE,
        HOTKEY_PUNTO_ALT,
        HOTKEY_SHOT_REGION,
        HOTKEY_SHOT_CUSTOM,
        HOTKEY_SHOT_FULL,
        HOTKEY_SHOT_RECORD,
    ] {
        let _ = UnregisterHotKey(hwnd, id);
    }
    *hk = HotkeyRegState::default();
}

/// Ensures all system and user-configured global hotkeys (including custom screenshot keys like
/// `Ctrl+Q`) are registered via Win32 `RegisterHotKey`, automatically retrying any key that was
/// temporarily held by an exiting process during self-update, and syncing `WH_KEYBOARD_LL` fallback.
unsafe fn ensure_all_hotkeys(
    hwnd: HWND,
    st: &AppSettings,
    hk: &mut HotkeyRegState,
    reset_custom: bool,
) {
    if reset_custom {
        let _ = UnregisterHotKey(hwnd, HOTKEY_PUNTO_PAUSE);
        let _ = UnregisterHotKey(hwnd, HOTKEY_SHOT_CUSTOM);
        hk.punto_custom = false;
        hk.shot_custom = false;
    }
    if !hk.launcher && st.launcher_key!=0{hk.launcher=register_mod_vk_hotkey(hwnd,HOTKEY_LAUNCHER,3,st.launcher_key);}
    if !hk.win_e {
        hk.win_e = RegisterHotKey(hwnd, HOTKEY_WIN_E, HOT_KEY_MODIFIERS(MOD_WIN.0 | MOD_NOREPEAT.0), b'E' as u32).is_ok();
    }
    if !hk.win_d {
        hk.win_d = RegisterHotKey(hwnd, HOTKEY_WIN_D, HOT_KEY_MODIFIERS(MOD_WIN.0 | MOD_NOREPEAT.0), b'D' as u32).is_ok();
    }
    if !hk.rollback {
        hk.rollback = RegisterHotKey(
            hwnd,
            HOTKEY_ROLLBACK,
            HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_SHIFT.0 | MOD_NOREPEAT.0),
            b'R' as u32,
        )
        .is_ok();
    }
    if !hk.punto_alt {
        hk.punto_alt = RegisterHotKey(
            hwnd,
            HOTKEY_PUNTO_ALT,
            HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0),
            b'L' as u32,
        )
        .is_ok();
    }
    if !hk.shot_prt_sc {
        hk.shot_prt_sc = RegisterHotKey(
            hwnd,
            HOTKEY_SHOT_REGION,
            HOT_KEY_MODIFIERS(MOD_NOREPEAT.0),
            VK_SNAPSHOT.0 as u32,
        )
        .is_ok();
    }
    if !hk.shot_full {
        hk.shot_full = RegisterHotKey(
            hwnd,
            HOTKEY_SHOT_FULL,
            HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_NOREPEAT.0),
            VK_SNAPSHOT.0 as u32,
        )
        .is_ok();
    }
    if !hk.shot_record {
        hk.shot_record = RegisterHotKey(
            hwnd,
            HOTKEY_SHOT_RECORD,
            HOT_KEY_MODIFIERS(MOD_WIN.0 | MOD_SHIFT.0 | MOD_NOREPEAT.0),
            b'R' as u32,
        )
        .is_ok();
    }
    if !hk.punto_custom && st.punto_hotkey_vk != 0 {
        hk.punto_custom = register_mod_vk_hotkey(
            hwnd,
            HOTKEY_PUNTO_PAUSE,
            st.punto_hotkey_mods,
            st.punto_hotkey_vk,
        );
    }
    let is_default_prtsc = st.shot_hotkey_mods == 0 && st.shot_hotkey_vk == VK_SNAPSHOT.0 as u32;
    let shot_native = if is_default_prtsc {
        hk.shot_prt_sc
    } else {
        if !hk.shot_custom && st.shot_hotkey_vk != 0 {
            hk.shot_custom = register_mod_vk_hotkey(
                hwnd,
                HOTKEY_SHOT_CUSTOM,
                st.shot_hotkey_mods,
                st.shot_hotkey_vk,
            );
        }
        hk.shot_custom
    };
    set_custom_hotkeys(
        hwnd,
        st.layout_hotkey_mods,
        st.layout_hotkey_vk,
        st.punto_hotkey_mods,
        st.punto_hotkey_vk,
        hk.punto_custom,
        st.shot_hotkey_mods,
        st.shot_hotkey_vk,
        shot_native,
    );
}
const WM_APP_UPDATE_CHECKED: u32 = WM_APP + 10;
const WM_APP_UPDATE_APPLIED: u32 = WM_APP + 11;
const WM_APP_DIR_CHANGED: u32 = WM_APP + 12;
const WM_FTP_RESTORE_FAILED:u32=WM_APP+95;
const WM_APP_DRIVES_READY: u32 = WM_APP + 13;
const WM_APP_DESKTOP_ICONS_OP: u32 = WM_APP + 14;
// WM_APP + 15 and WM_APP + 16 are reserved for WM_APP_TRIGGER_SHOT / WM_APP_TRIGGER_FULL_SHOT in punto.rs
pub const WM_APP_SCROLL_SHOT_DONE: u32 = WM_APP + 18;
const WM_APP_DIR_LOADED: u32 = WM_APP + 25;
const WM_APP_PREVIEW_READY: u32 = WM_APP + 26;
const WM_APP_FILE_OP_DONE: u32 = WM_APP + 27;

impl AppState {
    // A hidden or minimized window can forget the entire frame. While visible,
    // release only the surface so hit testing survives the idle interval.
    fn release_frame(&mut self) {
        self.renderer = None;
        self.last_paint = None;
        self.hits = Vec::new();
        clear_async_media_cache(true);
        // Release after dropping *all* frame data, even when the settle
        // timer has already released just the drawing surface.
        unsafe { release_idle_heap(); }
    }

    fn scale(&self) -> f32 {
        self.dpi / 96.0
    }

    fn logical_width(&self) -> f32 {
        self.width as f32 / self.scale()
    }

    fn logical_height(&self) -> f32 {
        self.height as f32 / self.scale()
    }

    unsafe fn bind_launcher(&mut self,hwnd:HWND){
        const KEYS:&str="ABCDEGHLPRSTV";
        let names=[crate::lang::t("Действия","Actions"),crate::lang::t("Переименование","Rename"),crate::lang::t("Пути","Paths"),crate::lang::t("Папки","Folders"),crate::lang::t("Расширения","Extensions"),crate::lang::t("Метки","Tags"),crate::lang::t("История","History"),"Markdown",crate::lang::t("Терминал","Terminal"),crate::lang::t("Недавние","Recent"),"Сеанс",crate::lang::t("Вернуть вкладку","Restore tab"),crate::lang::t("Вид","View")];
        let Ok(menu)=CreatePopupMenu() else{return};
        for (i,key) in [32,75,76,70,71,80,0].into_iter().enumerate(){
            let label=match key{0=>crate::lang::t("Отключить глобальный вызов","Disable global shortcut").into(),32=>"Ctrl+Alt+Space".into(),_=>format!("Ctrl+Alt+{}",key as u8 as char)};
            let _=AppendMenuW(menu,if self.settings.launcher_key==key{MF_CHECKED}else{MF_STRING},i+1,&windows::core::HSTRING::from(label));
        }
        let _=AppendMenuW(menu,MF_SEPARATOR,0,None);
        for (i,key) in self.settings.shortcuts.chars().enumerate(){
            let Ok(sub)=CreatePopupMenu()else{continue};
            for (j,other) in KEYS.chars().enumerate(){
                let _=AppendMenuW(sub,if other==key{MF_CHECKED}else{MF_STRING},100+i*16+j,&windows::core::HSTRING::from(format!("Ctrl+Shift+{other}")));
            }
            let _=AppendMenuW(menu,MF_POPUP,sub.0 as usize,&windows::core::HSTRING::from(format!("{} · Ctrl+Shift+{key}",names[i])));
        }
        let _=AppendMenuW(menu,MF_STRING,9,crate::lang::wide(w!("Сбросить сочетания Ctrl+Shift"),w!("Reset Ctrl+Shift shortcuts")));
        let mut pt=POINT::default();let _=GetCursorPos(&mut pt);
        let id=TrackPopupMenu(menu,TPM_RETURNCMD|TPM_RIGHTBUTTON,pt.x,pt.y,0,hwnd,None).0;
        let _=DestroyMenu(menu);
        if id==0{return}
        if id==9{self.settings.shortcuts=KEYS.to_string();self.settings.save();return}
        if id>=100{
            let code=id as usize-100;
            let mut keys=self.settings.shortcuts.clone().into_bytes();
            if let Some(key)=KEYS.as_bytes().get(code%16){
                if let Some(pos)=keys.iter().position(|k|k==key).filter(|_|code/16<keys.len()){
                    keys.swap(pos,code/16);
                    self.settings.shortcuts=String::from_utf8(keys).unwrap();
                    self.settings.save();
                    self.show_toast(hwnd,crate::lang::t("Сочетания обменены","Shortcuts swapped"));
                }
            }
            return;
        }
        let key=[32,75,76,70,71,80,0][id as usize-1];
        let _=UnregisterHotKey(hwnd,HOTKEY_LAUNCHER);
        self.hotkeys.launcher=register_mod_vk_hotkey(hwnd,HOTKEY_LAUNCHER,3,key);
        if key!=0&&!self.hotkeys.launcher{
            self.hotkeys.launcher=register_mod_vk_hotkey(hwnd,HOTKEY_LAUNCHER,3,self.settings.launcher_key);
            self.show_toast(hwnd,crate::lang::t("Сочетание занято","Shortcut in use"));return
        }
        self.settings.launcher_key=key;self.settings.save();
    }
    fn tab(&self) -> &TabState {
        &self.tabs[self.active_tab]
    }

    fn tab_mut(&mut self) -> &mut TabState {
        &mut self.tabs[self.active_tab]
    }

    fn active_pane_idx(&self) -> usize {
        if self.settings.dual_pane {
            self.tab().active_pane
        } else {
            0
        }
    }

    fn pane_view_mode(&self, pane_idx: usize) -> ViewMode {
        let p = &self.tab().panes[pane_idx.min(1)];
        self.settings.view_for_path(&p.listing.current_path)
    }

    fn active_view_mode(&self) -> ViewMode {
        self.pane_view_mode(self.active_pane_idx())
    }

    fn this_pc_total_items(&self) -> usize {
        self.drives.len() + self.favorites.len()
    }

    fn this_pc_path_at(&self, idx: usize) -> Option<PathBuf> {
        if idx < self.drives.len() {
            Some(self.drives[idx].path.clone())
        } else {
            self.favorites.get(idx - self.drives.len()).map(|f| f.path.clone())
        }
    }

    fn pane(&self) -> &PaneState {
        &self.tab().panes[self.active_pane_idx()]
    }

    fn pane_mut(&mut self) -> &mut PaneState {
        let idx = self.active_pane_idx();
        &mut self.tab_mut().panes[idx]
    }

    fn show_toast(&mut self, hwnd: HWND, msg: impl Into<String>) {
        let msg=msg.into();crate::taskbar::bars::notify(&msg);
        if self.settings.quiet{return}
        self.toast = Some(msg);
        unsafe {
            let _ = SetTimer(hwnd, TIMER_TOAST_CLEAR, 3200, None);
        }
    }

    fn selected_path_and_dir(&self) -> Option<(PathBuf, bool)> {
        let p = self.pane();
        if p.in_benchmark {
            return None;
        }
        let vi = p.selected_vis?;
        if is_this_pc_path(&p.listing.current_path) {
            return self.this_pc_path_at(vi).map(|path| (path, true));
        }
        let &ei = p.visible_indices.get(vi)?;
        let entry = p.listing.entries.get(ei)?;
        let full = p.listing.current_path.join(p.listing.name_of(entry));
        Some((full, entry.is_dir))
    }

    fn selected_paths(&self) -> Vec<PathBuf> {
        let p = self.pane();
        if p.in_benchmark {
            return Vec::new();
        }
        if is_this_pc_path(&p.listing.current_path) {
            return p
                .selected_vis
                .and_then(|vi| self.this_pc_path_at(vi))
                .into_iter()
                .collect();
        }
        let mut vis: Vec<usize> = p.selected_set.iter().copied().collect();
        if vis.is_empty() {
            if let Some(v) = p.selected_vis {
                vis.push(v);
            }
        }
        vis.sort_unstable();
        let mut out = Vec::with_capacity(vis.len());
        for vi in vis {
            if let Some(&ei) = p.visible_indices.get(vi) {
                if let Some(entry) = p.listing.entries.get(ei) {
                    out.push(p.listing.current_path.join(p.listing.name_of(entry)));
                }
            }
        }
        out
    }

    fn viewport_height_for_pane(&self, pane_idx: usize) -> f32 {
        let p_idx = pane_idx.min(1);
        let vm = self.pane_view_mode(p_idx);
        let dual_hdr = if self.settings.dual_pane {
            PANE_DRIVE_BAR_H + PANE_CRUMB_BAR_H
        } else {
            0.0
        };
        let on_tpc = is_this_pc_path(&self.tab().panes[p_idx].listing.current_path);
        let up_row = if on_tpc { 0.0 } else { PANE_UP_ROW_H };
        let extra = if vm == ViewMode::List {
            dual_hdr + COL_HEADER_H + up_row + 6.0
        } else {
            dual_hdr + up_row + 16.0
        };
        (self.logical_height() - HEADER_TOTAL_H - STATUS_H - extra).max(32.0)
    }

    fn sidebar_hit(&self,x:f32,y:f32)->bool{
        let left=self.content_x_bounds().0;
        left>0. && (x-left).abs()<=5. && y>=HEADER_TOTAL_H && y<self.logical_height()-STATUS_H &&
            !self.settings_open && self.prompt.is_none() && self.context_menu.is_none() && self.marquee.is_none() && !self.dragging_dual_split
    }
    fn content_x_bounds(&self) -> (f32, f32) {
        let w = self.logical_width();
        let show_sidebar = !self.sidebar_collapsed && w >= 620.0;

        let min_for_insp = if self.settings.dual_pane { 1060.0 } else { 820.0 };
        let show_insp = self.settings.show_inspector && w >= min_for_insp && self.inspector_cache.is_some();
        let right = if show_insp { w - INSPECTOR_W } else { w };
        let left=if show_sidebar {sidebar_width(self.settings.sidebar_width as f32,right,self.settings.dual_pane)}else{0.};
        (left, right.max(left + 80.0))
    }

    /// Returns `Some(0)` (left pane) or `Some(1)` (right pane) when dual-pane mode is active and
    /// logical coordinates `(lx, ly)` fall inside either pane's canvas (excluding the 5px splitter).
    fn dual_pane_at_point(&self, lx: f32, ly: f32) -> Option<usize> {
        if !self.settings.dual_pane || self.settings_open || self.prompt.is_some() {
            return None;
        }
        if ly < HEADER_TOTAL_H || ly > self.logical_height() - STATUS_H {
            return None;
        }
        let (c_left, c_right) = self.content_x_bounds();
        dual_pane_index_for_x(c_left, c_right, self.dual_split, lx)
    }

    fn dual_pane_under_cursor(&self, hwnd: HWND) -> Option<usize> {
        if !self.settings.dual_pane || hwnd.0.is_null() {
            return None;
        }
        unsafe {
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_err() || !ScreenToClient(hwnd, &mut pt).as_bool() {
                return None;
            }
            let scale = self.scale();
            self.dual_pane_at_point(pt.x as f32 / scale, pt.y as f32 / scale)
        }
    }

    fn begin_marquee(&mut self, pane: usize, point: (f32, f32), flags: usize) {
        if self.settings_open || self.marquee.is_some() || self.tab().panes[pane].loading {
            return;
        }
        let Some(layout) = self.renderer.as_ref().and_then(|r| r.selection_layouts[pane]) else {
            return;
        };
        let c = layout.clip;
        if !(c.left <= point.0 && point.0 < c.right && c.top <= point.1 && point.1 < c.bottom) {
            return;
        }
        let p = &self.tab().panes[pane];
        if p.visible_indices.is_empty() || is_this_pc_path(&p.listing.current_path) {
            return;
        }
        // Snapshot the selection before normal click handling changes the anchor.
        const MK_CONTROL: usize = 0x0008;
        const MK_SHIFT: usize = 0x0004;
        let drag = crate::marquee::Drag::new(
            layout,
            (self.tab().id, pane, p.load_req_id),
            point,
            p.scroll_y,
            p.selected_set.clone(),
            p.selected_vis,
            (flags & MK_CONTROL != 0, flags & MK_SHIFT != 0),
        );
        unsafe {
            SetCapture(self.main_hwnd);
            if windows::Win32::UI::Input::KeyboardAndMouse::GetCapture() == self.main_hwnd {
                self.marquee = Some(drag);
            }
        }
    }

    fn move_marquee(&mut self, point: Option<(f32, f32)>, wheel: f32) {
        let Some(mut drag) = self.marquee.take() else {
            return;
        };
        if let Some(point) = point {
            drag.pointer = point;
        }
        if !drag.active && drag.moved() {
            drag.active = true;
            unsafe {
                let _ = SetTimer(self.main_hwnd, TIMER_MARQUEE, 35, None);
            }
        }
        if drag.active {
            let delta = if point.is_none() && wheel == 0.0 {
                drag.scroll_step()
            } else {
                wheel
            };
            let old = self.pane().scroll_y;
            if delta != 0.0 {
                self.pane_mut().scroll_y += delta;
                self.clamp_scroll_for_pane(drag.pane);
            }
            if point.is_some() || old != self.pane().scroll_y {
                let p = self.pane_mut();
                p.hover_vis = None;
                drag.update(
                    p.scroll_y,
                    p.visible_indices.len(),
                    &mut p.selected_set,
                    &mut p.selected_vis,
                );
                unsafe {
                    let _ = InvalidateRect(self.main_hwnd, None, false);
                }
            }
        }
        self.marquee = Some(drag);
    }

    fn end_marquee(&mut self, cancel: bool) {
        let Some(drag) = self.marquee.take() else { return };
        if cancel && self.tab().id == drag.tab && self.tab().panes[drag.pane].load_req_id == drag.request
        {
            let p = &mut self.tab_mut().panes[drag.pane];
            p.selected_set = drag.original;
            p.selected_vis = drag.focus;
        }
        unsafe {
            let _ = KillTimer(self.main_hwnd, TIMER_MARQUEE);
            let _ = InvalidateRect(self.main_hwnd, None, false);
            if windows::Win32::UI::Input::KeyboardAndMouse::GetCapture() == self.main_hwnd {
                let _ = ReleaseCapture();
            }
        }
        if drag.active && !cancel {
            let set = &mut self.pane_mut().selected_set;
            if set.capacity() > 4096 && set.len() < set.capacity() / 4 {
                set.shrink_to_fit();
            }
        }
        if !cancel {
            if let Some(idx) = drag.pending_click {
                self.pane_mut().click_row(idx, drag.ctrl, drag.shift);
            }
        }
        if drag.active || cancel || drag.pending_click.is_some() {
            self.refresh_inspector();
        }
    }
    fn focus_pane(&mut self, pane_idx: usize, clear_selection: bool) {
        let p_idx = pane_idx.min(1);
        let switched = self.tab().active_pane != p_idx;
        if switched {
            self.tab_mut().active_pane = p_idx;
            self.sync_active_drive_prefs();
            let main_vis = !self.main_hwnd.0.is_null()
                && unsafe { IsWindowVisible(self.main_hwnd).as_bool() };
            if main_vis && !self.pane().loading {
                let wp = self.pane().saved_path.clone();
                self.start_dir_watcher(wp);
            }
        }
        if clear_selection {
            let p = self.pane_mut();
            p.selected_vis = None;
            p.selected_set.clear();
        }
        self.refresh_inspector();
    }

    fn pane_width_for(&self, pane_idx: usize) -> f32 {
        let (left, right) = self.content_x_bounds();
        let span = (right - left).max(80.0);
        if self.settings.dual_pane {
            let split = self.dual_split.clamp(0.24, 0.76);
            if pane_idx == 0 {
                (span * split).max(80.0)
            } else {
                (span * (1.0 - split)).max(80.0)
            }
        } else {
            span
        }
    }

    fn multi_cols_for_pane(&self, pane_idx: usize) -> usize {
        let pw = self.pane_width_for(pane_idx);
        let p = &self.tab().panes[pane_idx.min(1)];
        if is_this_pc_path(&p.listing.current_path) {
            let avail_w = (pw - 44.0).max(160.0);
            return if avail_w >= 820.0 {
                3
            } else if avail_w >= 500.0 {
                2
            } else {
                1
            };
        }
        match self.pane_view_mode(pane_idx) {
            ViewMode::List => 1,
            ViewMode::Grid => {
                let (card_w, _) = grid_card_dims(self.settings.icon_scale);
                (((pw - 28.0) / (card_w + GRID_GAP)).floor() as usize).max(1)
            }
            ViewMode::Tiles => {
                let (min_tw, _) = tile_card_dims(self.settings.explorer_scale(), self.settings.icon_scale);
                (((pw - 28.0) / (min_tw + TILE_GAP)).floor() as usize).max(1)
            }
        }
    }

    fn max_scroll_for_pane(&self, pane_idx: usize) -> f32 {
        let p_idx = pane_idx.min(1);
        let p = &self.tab().panes[p_idx];
        let vh = self.viewport_height_for_pane(p_idx);
        if is_this_pc_path(&p.listing.current_path) {
            let cols = self.multi_cols_for_pane(p_idx).max(1);
            let drv_rows = (self.drives.len() + cols - 1) / cols;
            let fav_rows = (self.favorites.len() + 2) / 3;
            let est_h = 60.0 + (drv_rows as f32) * 108.0 + 50.0 + (fav_rows as f32) * 70.0;
            return (est_h - vh).max(0.0);
        }
        let count = p.visible_indices.len();
        let row_h = row_h_for_scale(self.settings.explorer_scale(), self.settings.icon_scale);
        let content_h = match self.pane_view_mode(p_idx) {
            ViewMode::Grid => {
                let cols = self.multi_cols_for_pane(p_idx);
                let rows = (count + cols - 1) / cols;
                let (_, card_h) = grid_card_dims(self.settings.icon_scale);
                (rows as f32) * (card_h + GRID_GAP)
            }
            ViewMode::Tiles => {
                let cols = self.multi_cols_for_pane(p_idx);
                let rows = (count + cols - 1) / cols;
                let (_, tile_h) = tile_card_dims(self.settings.explorer_scale(), self.settings.icon_scale);
                (rows as f32) * (tile_h + TILE_GAP)
            }
            ViewMode::List => (count as f32) * row_h,
        };
        (content_h - vh).max(0.0)
    }

    fn clamp_scroll_for_pane(&mut self, pane_idx: usize) {
        let p = pane_idx.min(1);
        let m = self.max_scroll_for_pane(p);
        let cur = self.tab().panes[p].scroll_y.clamp(0.0, m);
        self.tab_mut().panes[p].scroll_y = cur;
    }

    fn clamp_scroll(&mut self) {
        self.clamp_scroll_for_pane(self.active_pane_idx());
        self.clamp_sidebar_scroll();
    }

    fn clamp_sidebar_scroll(&mut self) {
        let body_h = (self.logical_height() - HEADER_TOTAL_H - STATUS_H).max(120.0);
        let top_static_h = 10.0 + 34.0 + 34.0 + 26.0 + (self.favorites.len() as f32) * 30.0 + 14.0;
        let drv_avail_h = (body_h - top_static_h - 6.0).max(32.0);
        let drv_content_h = (self.drives.len() as f32) * 33.0;
        let max_sb = (drv_content_h - drv_avail_h).max(0.0);
        self.sidebar_scroll_y = self.sidebar_scroll_y.clamp(0.0, max_sb);
    }

    fn ensure_visible(&mut self, vis_idx: usize) {
        let p_idx = self.active_pane_idx();
        self.ensure_visible_for_pane(p_idx, vis_idx);
    }

    fn ensure_visible_for_pane(&mut self, pane_idx: usize, vis_idx: usize) {
        let p_idx = pane_idx.min(1);
        if is_this_pc_path(&self.tab().panes[p_idx].listing.current_path) {
            return;
        }
        let vh = self.viewport_height_for_pane(p_idx);
        let row_h = row_h_for_scale(self.settings.explorer_scale(), self.settings.icon_scale);
        let (top, bot) = match self.pane_view_mode(p_idx) {
            ViewMode::Grid => {
                let cols = self.multi_cols_for_pane(p_idx);
                let row = vis_idx / cols;
                let (_, card_h) = grid_card_dims(self.settings.icon_scale);
                let step = card_h + GRID_GAP;
                ((row as f32) * step, (row as f32 + 1.0) * step)
            }
            ViewMode::Tiles => {
                let cols = self.multi_cols_for_pane(p_idx);
                let row = vis_idx / cols;
                let (_, tile_h) = tile_card_dims(self.settings.explorer_scale(), self.settings.icon_scale);
                let step = tile_h + TILE_GAP;
                ((row as f32) * step, (row as f32 + 1.0) * step)
            }
            ViewMode::List => ((vis_idx as f32) * row_h, (vis_idx as f32 + 1.0) * row_h),
        };
        let cur = self.tab().panes[p_idx].scroll_y;
        if top < cur {
            self.tab_mut().panes[p_idx].scroll_y = top;
        } else if bot > cur + vh {
            self.tab_mut().panes[p_idx].scroll_y = bot - vh;
        }
        self.clamp_scroll_for_pane(p_idx);
    }

    fn spawn_async_preview(&mut self, full_path: PathBuf, is_dir: bool, size: u64) {
        if !self.settings.show_inspector || self.main_hwnd.0.is_null() {
            return;
        }
        self.preview_req_id = self.preview_req_id.wrapping_add(1);
        let req_id = self.preview_req_id;
        let hwnd_raw = self.main_hwnd.0 as isize;
        crate::memory::PREVIEW.submit(0, move || {
            let text = load_quick_preview(&full_path, is_dir, size);
            let boxed = Box::into_raw(Box::new((req_id, text)));
            let h = HWND(hwnd_raw as *mut c_void);
            unsafe {
                if !IsWindow(h).as_bool()
                    || PostMessageW(h, WM_APP_PREVIEW_READY, WPARAM(0), LPARAM(boxed as isize)).is_err()
                {
                    let _ = Box::from_raw(boxed);
                }
            }
        });
    }

    fn refresh_inspector(&mut self) {
        self.preview_req_id = self.preview_req_id.wrapping_add(1);
        let show_insp = self.settings.show_inspector;
        let p = self.pane();
        let Some(vi) = p.selected_vis else {
            self.inspector_cache = None;
            return;
        };
        if is_this_pc_path(&p.listing.current_path) {
            if vi < self.drives.len() {
                let drv = &self.drives[vi];
                let saved_vm = self.settings.view_for_path(&drv.path);
                let hw_line = if drv.hw_info.is_empty() {
                    crate::lang::t("Локальный накопитель","Local drive").to_string()
                } else {
                    drv.hw_info.clone()
                };
                let sleep_note = if drv.is_sleeping {
                    "\nСтатус: Спящий режим (проснётся при открытии)"
                } else {
                    ""
                };
                let preview_text = format!(
                    "Оборудование и ФС:\n{}{}\n\n{}\nВид файлов для диска {}: {}\n\nДвойной клик или Enter для открытия.",
                    hw_line,
                    sleep_note,
                    drv.free_line,
                    drv.label,
                    saved_vm.label_ru()
                );
                self.inspector_cache = Some(CachedInspector {
                    full_path: drv.path.clone(),
                    name: format!("{} ({})", drv.volume_name, drv.label),
                    kind_label: hw_line,
                    is_dir: true,
                    size_str: drv.stats.clone(),
                    date_str: if drv.is_sleeping {
                        crate::lang::t("Спящий режим","Sleep").to_string()
                    } else {
                        format!("{:.0}% занято", (drv.used_ratio * 100.0).round())
                    },
                    preview_text,
                });
            } else if let Some(fav) = self.favorites.get(vi - self.drives.len()).cloned() {
                self.inspector_cache = Some(CachedInspector {
                    full_path: fav.path.clone(),
                    name: fav.label.to_string(),
                    kind_label: crate::lang::t("Закреплённая папка","Pinned folder").to_string(),
                    is_dir: true,
                    size_str: crate::lang::t("Папка","Folder").to_string(),
                    date_str: crate::lang::t("Быстрый доступ","Quick access").to_string(),
                    preview_text: if show_insp {
                        crate::lang::t("Чтение папки…","Reading folder…").to_string()
                    } else {
                        "Закреплённая папка.\nДвойной клик или Enter для открытия.".to_string()
                    },
                });
                if show_insp {
                    self.spawn_async_preview(fav.path, true, 0);
                }
            } else {
                self.inspector_cache = None;
            }
            return;
        }
        let Some(&ei) = p.visible_indices.get(vi) else {
            self.inspector_cache = None;
            return;
        };
        let Some(entry) = p.listing.entries.get(ei).copied() else {
            self.inspector_cache = None;
            return;
        };
        let in_bench = p.in_benchmark;
        let name = p.listing.name_of(&entry).to_string();
        let full_path = p.listing.current_path.join(&name);
        let kind_label = if entry.is_dir {
            crate::lang::t("Папка с файлами","File folder").to_string()
        } else {
            let ext = full_path
                .extension()
                .map(|e| e.to_string_lossy().to_uppercase())
                .unwrap_or_else(|| "BIN".to_string());
            format!("Файл {}", ext)
        };
        let mut size_str = String::new();
        format_size(entry.size, entry.is_dir, &mut size_str);
        let mut date_str = String::new();
        format_date(entry.modified_secs, &mut date_str);
        let preview_text = if in_bench {
            "Синтетическая запись стресс-теста (50 000 элементов).".to_string()
        } else if show_insp {
            crate::lang::t("Загрузка предпросмотра…","Loading preview…").to_string()
        } else {
            String::new()
        };

        self.inspector_cache = Some(CachedInspector {
            full_path: full_path.clone(),
            name,
            kind_label,
            is_dir: entry.is_dir,
            size_str,
            date_str,
            preview_text,
        });
        if show_insp && !in_bench {
            self.spawn_async_preview(full_path, entry.is_dir, entry.size);
        }
    }

    fn start_dir_watcher(&self, dir: PathBuf) {
        if self.main_hwnd.0.is_null() || network::detaching() {
            return;
        }
        let gen = self.watch_gen.fetch_add(1, Ordering::SeqCst) + 1;
        if is_this_pc_path(&dir) {
            spawn_async_drives_refresh(self.main_hwnd);
            return;
        }
        let gen_arc = self.watch_gen.clone();
        let hwnd_raw = self.main_hwnd.0 as isize;
        std::thread::spawn(move || {
            let wide: Vec<u16> = dir.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
            let mask = FILE_NOTIFY_CHANGE_FILE_NAME
                | FILE_NOTIFY_CHANGE_DIR_NAME
                | FILE_NOTIFY_CHANGE_SIZE
                | FILE_NOTIFY_CHANGE_LAST_WRITE;
            let Ok(h) = (unsafe { FindFirstChangeNotificationW(PCWSTR(wide.as_ptr()), false, mask) }) else {
                return;
            };
            if h.is_invalid() {
                return;
            }
            loop {
                if gen_arc.load(Ordering::Relaxed) != gen {
                    break;
                }
                let wait = unsafe { WaitForSingleObject(h, 700) };
                if gen_arc.load(Ordering::Relaxed) != gen {
                    break;
                }
                if wait == WAIT_OBJECT_0 {
                    unsafe {
                        let _ = PostMessageW(HWND(hwnd_raw as *mut c_void), WM_APP_DIR_CHANGED, WPARAM(0), LPARAM(0));
                        if FindNextChangeNotification(h).is_err() {
                            break;
                        }
                    }
                }
            }
            unsafe {
                let _ = FindCloseChangeNotification(h);
            }
        });
    }

    fn any_pane_loading(&self) -> bool {
        self.tabs
            .iter()
            .any(|t| t.panes[0].loading || t.panes[1].loading)
    }

    fn ensure_visible_panes_started(&mut self) {
        let tab_idx = self.active_tab;
        if tab_idx >= self.tabs.len() {
            return;
        }
        if self.tabs[tab_idx].panes[0].needs_initial_load {
            let p0 = self.tabs[tab_idx].panes[0].saved_path.clone();
            self.request_pane_load(tab_idx, 0, p0, false, false);
        }
        if self.settings.dual_pane && self.tabs[tab_idx].panes[1].needs_initial_load {
            let p1 = self.tabs[tab_idx].panes[1].saved_path.clone();
            self.request_pane_load(tab_idx, 1, p1, false, false);
        }
    }

    fn finish_pane_load(
        &mut self,
        tab_idx: usize,
        p_idx: usize,
        listing: DirListing,
        is_reload: bool,
    ) {
        if tab_idx >= self.tabs.len() {
            return;
        }
        let is_active = tab_idx == self.active_tab && p_idx == self.active_pane_idx();
        let q = if is_active {
            self.search_query.clone()
        } else {
            String::new()
        };
        let sh = self.settings.show_hidden;
        let loaded_path = listing.current_path.clone();
        if tab_idx == self.active_tab && !listing.entries.is_empty() {
            if let Some(reason) = &listing.read_error {
                self.show_toast(self.main_hwnd, format!("Список неполный · {reason}"));
            }
        }
        let mut focus_vis_after_load: Option<usize> = None;
        {
            let pane = &mut self.tabs[tab_idx].panes[p_idx];
            pane.loading = false;
            pane.loading_ticks = 0;
            pane.listing = listing;
            pane.apply_filter(&q, sh);
            pane.restore_selection();
            if let Some(child_name) = pane.focus_child_on_load.take() {
                let found_vi = pane.visible_indices.iter().position(|&ei| {
                    pane.listing
                        .entries
                        .get(ei)
                        .map(|e| pane.listing.name_of(e).eq_ignore_ascii_case(&child_name))
                        .unwrap_or(false)
                });
                if let Some(vi) = found_vi {
                    pane.select_single(vi);
                    focus_vis_after_load = Some(vi);
                }
            } else if let Some((prev_sel, prev_scroll)) = pane.preserve_sel_on_load.take() {
                if !pane.visible_indices.is_empty() {
                    let restored = prev_sel
                        .map(|s| s.min(pane.visible_indices.len() - 1))
                        .unwrap_or(0);
                    pane.select_single(restored);
                    pane.scroll_y = prev_scroll;
                }
            }
        }
        if tab_idx == self.active_tab {
            if let Some(vi) = focus_vis_after_load {
                self.ensure_visible_for_pane(p_idx, vi);
            } else {
                self.clamp_scroll_for_pane(p_idx);
            }
        }
        if is_active && unsafe { IsWindowVisible(self.main_hwnd).as_bool() } {
            if !is_reload || self.active_file_op.is_none() {
                self.refresh_inspector();
            }
            if !is_reload {
                self.start_dir_watcher(loaded_path);
            }
        }
    }

    fn request_pane_load(
        &mut self,
        tab_idx: usize,
        pane_idx: usize,
        path: PathBuf,
        push_history: bool,
        is_reload: bool,
    ) {
        self.request_pane_load_ex(tab_idx, pane_idx, path, push_history, is_reload, false);
    }

    /// Hybrid instant + non-blocking directory loader:
    /// - On NVMe/SATA SSDs (`C:`) and awake drives, `FindFirstFileExW` finishes in ~0.2–2 ms within the
    ///   30 ms fast-path window, populating the pane immediately on frame 1 with ZERO loading flash!
    /// - When `silent_bg == true` (directory watcher auto-refresh during active copy), runs 100% in the
    ///   background (`0 ms` UI wait, `pane.loading` stays `false` so there is zero UI stall or flicker).
    fn request_pane_load_ex(
        &mut self,
        tab_idx: usize,
        pane_idx: usize,
        path: PathBuf,
        push_history: bool,
        is_reload: bool,
        silent_bg: bool,
    ) {
        if tab_idx >= self.tabs.len() {
            return;
        }
        let p_idx = pane_idx.min(1);
        if is_reload || self.tabs[tab_idx].panes[p_idx].listing.current_path != path {
            self.invalidate_media();
        }
        if is_reload && self.tabs[tab_idx].panes[p_idx].in_benchmark {
            return;
        }
        let view=self.settings.folder(&path);
        let (sc, sa) = self.settings.sort_for_path(&path, self.sort_col, self.sort_asc);
        let is_active_target = tab_idx == self.active_tab && p_idx == self.active_pane_idx();
        if is_active_target {
            self.sort_col = sc;
            self.sort_asc = sa;
            if !is_this_pc_path(&path) {
                self.settings.view_mode = self.settings.view_for_path(&path);
            }
        }

        let sh = self.settings.show_hidden;
        let tab_id = self.tabs[tab_idx].id;
        let prev_drive_letter = extract_drive_letter(&self.tabs[tab_idx].panes[p_idx].listing.current_path);
        let auto_focus_child = if is_active_target && self.reveal.as_deref().and_then(Path::parent)==Some(path.as_path()){
            self.reveal.take().and_then(|p|p.file_name().map(|n|n.to_string_lossy().into_owned()))
        } else if !is_reload {
            exited_child_for_target(&self.tabs[tab_idx].panes[p_idx].listing.current_path, &path)
        } else {
            None
        };
        let matching_drive_idx = if is_this_pc_path(&path) {
            prev_drive_letter.and_then(|ch| {
                self.drives
                    .iter()
                    .position(|d| d.label.chars().next().map(|c| c.to_ascii_uppercase()) == Some(ch))
            })
        } else {
            None
        };
        let req_id = {
            let pane = &mut self.tabs[tab_idx].panes[p_idx];
            if !is_reload && push_history && !pane.in_benchmark && pane.listing.current_path != path {
                if !self.settings.disable_visits { self.visits.record(&path,true); }
                pane.back_stack.push(pane.listing.current_path.clone());
                pane.forward_stack.clear();
            }
            pane.in_benchmark = false;
            pane.needs_initial_load = false;
            if pane.saved_path != path {
                pane.suspended = None;
            }
            pane.saved_path = path.clone();
            pane.load_req_id = pane.load_req_id.wrapping_add(1);
            if !silent_bg {
                pane.loading_ticks = 0;
            }
            if is_this_pc_path(&path) {
                pane.loading = false;
                pane.preserve_sel_on_load = None;
                pane.focus_child_on_load = None;
                pane.listing = DirListing::new_empty(path.clone());
                pane.apply_filter("", sh);
                if let Some(di) = matching_drive_idx {
                    pane.select_single(di);
                }
                0
            } else {
                pane.focus_child_on_load = auto_focus_child;
                if is_reload {
                    pane.preserve_sel_on_load = Some((pane.selected_vis, pane.scroll_y));
                } else {
                    pane.preserve_sel_on_load = None;
                }
                pane.load_req_id
            }
        };

        if is_this_pc_path(&path) {
            if is_active_target {
                self.refresh_inspector();
                self.start_dir_watcher(path);
            }
            return;
        }

        let is_unc = path.as_os_str().to_string_lossy().starts_with(r"\\");
        let known_sleeping = extract_drive_letter(&path).is_some_and(is_drive_known_sleeping);
        let skip_sync_wait = silent_bg || is_unc || known_sleeping;

        let handoff = Arc::new((
            Mutex::new(if skip_sync_wait {
                DirLoadHandoff::SyncTimedOut
            } else {
                DirLoadHandoff::Waiting
            }),
            Condvar::new(),
        ));

        let handoff_bg = Arc::clone(&handoff);
        let hwnd_raw = self.main_hwnd.0 as isize;
        let path_bg = path.clone();
        let pool = if is_unc || known_sleeping {
            &crate::memory::REMOTE
        } else {
            &crate::memory::LOCAL
        };
        pool.submit((tab_id << 1) | p_idx as u64, move || {
            let mut listing = DirListing::load_dir(&path_bg);
            listing.sort_view(sc, sa,view);

            let (lock, cvar) = &*handoff_bg;
            let mut guard = match lock.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            if matches!(*guard, DirLoadHandoff::Waiting) {
                *guard = DirLoadHandoff::Ready(listing);
                cvar.notify_one();
                return;
            }
            drop(guard);

            if hwnd_raw != 0 {
                let boxed = Box::into_raw(Box::new(AsyncDirLoaded {
                    tab_id,
                    pane_idx: p_idx,
                    req_id,
                    listing,
                    is_reload,
                    woke_sleeping_drive: known_sleeping,
                }));
                let h = HWND(hwnd_raw as *mut c_void);
                unsafe {
                    if !IsWindow(h).as_bool()
                        || PostMessageW(h, WM_APP_DIR_LOADED, WPARAM(0), LPARAM(boxed as isize))
                            .is_err()
                    {
                        let _ = Box::from_raw(boxed);
                    }
                }
            }
        });

        if !skip_sync_wait {
            let (lock, cvar) = &*handoff;
            let mut guard = match lock.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            if matches!(*guard, DirLoadHandoff::Waiting) {
                let (g2, _) = match cvar.wait_timeout(guard, Duration::from_millis(30)) {
                    Ok(res) => res,
                    Err(p) => p.into_inner(),
                };
                guard = g2;
            }
            if let DirLoadHandoff::Ready(listing) =
                std::mem::replace(&mut *guard, DirLoadHandoff::SyncTimedOut)
            {
                drop(guard);
                self.finish_pane_load(tab_idx, p_idx, listing, is_reload);
                return;
            }
            *guard = DirLoadHandoff::SyncTimedOut;
        }

        if silent_bg {
            return;
        }

        // Took >30ms (or known sleeping HDD / UNC share): enter smooth non-blocking async state!
        {
            let pane = &mut self.tabs[tab_idx].panes[p_idx];
            if !is_reload {
                pane.listing = DirListing::new_empty(path);
                pane.visible_indices.clear();
                pane.selected_vis = None;
                pane.selected_set.clear();
                pane.hover_vis = None;
                pane.scroll_y = 0.0;
            }
            pane.loading = true;
            pane.loading_ticks = 0;
        }

        if is_active_target && !is_reload {
            self.watch_gen.fetch_add(1, Ordering::SeqCst);
            self.refresh_inspector();
        }

        if !self.main_hwnd.0.is_null() {
            unsafe {
                let _ = SetTimer(self.main_hwnd, TIMER_LOADING_ANIM, 85, None);
            }
        }
    }

    fn reload_current(&mut self) {
        let tab_idx = self.active_tab;
        let p_idx = self.active_pane_idx();
        let path = self.pane().saved_path.clone();
        self.request_pane_load_ex(tab_idx, p_idx, path, false, true, false);
    }

    fn reload_current_silent(&mut self) {
        let tab_idx = self.active_tab;
        let p_idx = self.active_pane_idx();
        let path = self.pane().saved_path.clone();
        self.request_pane_load_ex(tab_idx, p_idx, path, false, true, true);
    }

    fn launch_bg_file_op<F>(
        &mut self,
        hwnd: HWND,
        title: &'static str,
        indeterminate: bool,
        cancellable: bool,
        worker: F,
    ) where
        F: FnOnce(u64, Arc<FileOpProgress>) -> AsyncFileOpOutcome + Send + 'static,
    {
        if self.active_file_op.is_some() || network::detaching() || (self.update_checking && self.pending_release.is_some()) {
            self.show_toast(
                hwnd,
                "Дождитесь завершения текущей операции (или нажмите «Отмена»)",
            );
            return;
        }
        self.file_op_seq = self.file_op_seq.wrapping_add(1);
        let op_id = self.file_op_seq;
        let mut progress=FileOpProgress::new(title,indeterminate);
        progress.verify=self.jobs.verify;
        let progress=Arc::new(progress);
        let prog_bg = Arc::clone(&progress);
        self.active_file_op = Some(ActiveFileOp {
            id: op_id,
            progress,
            cancellable,
        });
        self.file_op_anim_tick = 0;
        unsafe {
            let _ = SetTimer(hwnd, TIMER_FILE_OP_UI, 120, None);
            let _ = InvalidateRect(hwnd, None, false);
        }
        let hwnd_raw = hwnd.0 as isize;
        std::thread::spawn(move || {
            crate::history::begin(title);
            let outcome = worker(op_id, prog_bg);
            crate::history::finish();
            if hwnd_raw != 0 {
                let boxed = Box::into_raw(Box::new(outcome));
                let h = HWND(hwnd_raw as *mut c_void);
                unsafe {
                    if !IsWindow(h).as_bool()
                        || PostMessageW(h, WM_APP_FILE_OP_DONE, WPARAM(0), LPARAM(boxed as isize))
                            .is_err()
                    {
                        let _ = Box::from_raw(boxed);
                    }
                }
            }
        });
    }

    fn sync_active_drive_prefs(&mut self) {
        let cur = self.pane().listing.current_path.clone();
        if !is_this_pc_path(&cur) {
            self.settings.view_mode = self.settings.view_for_path(&cur);
            let (sc, sa) = self.settings.sort_for_path(&cur, self.sort_col, self.sort_asc);
            if sc != self.sort_col || sa != self.sort_asc {
                self.sort_col = sc;
                self.sort_asc = sa;
                let view = self.settings.folder(&cur);
                self.pane_mut().sort_preserving_selection(sc, sa, view);
            }
        }
    }

    fn navigate_pane(&mut self, pane_idx: usize, path: PathBuf, push_history: bool) {
        viewer::close(self);
        let p_idx = if self.settings.dual_pane {
            pane_idx.min(1)
        } else {
            0
        };
        if self.settings.dual_pane && self.tab().active_pane != p_idx {
            self.tab_mut().active_pane = p_idx;
            self.sync_active_drive_prefs();
        }
        self.hover_paste_armed = false;
        self.search_query.clear();
        self.search_focused = false;
        self.context_menu = None;
        let tab_idx = self.active_tab;
        self.request_pane_load(tab_idx, p_idx, path, push_history, false);
    }

    fn navigate_active(&mut self, path: PathBuf, push_history: bool) {
        let p_idx = self.active_pane_idx();
        self.navigate_pane(p_idx, path, push_history);
    }

    fn activate_selected(&mut self, hwnd: HWND) {
        let Some((target, is_dir)) = self.selected_path_and_dir() else { return };
        if is_dir {
            self.navigate_active(target, true);
        } else {
            if !self.settings.disable_visits { self.visits.record(&target,false); }
            if self.pane().listing.archive {
                self.show_toast(hwnd,"Перетащите файл в соседнюю папку для извлечения");
            } else if crate::archive::supported(&target) {
                self.navigate_active(target,true);
            } else if viewer::supported(&target){
                viewer::open(self,hwnd,target);
            }else{
                Self::open_external(hwnd,target);
            }
        }
    }

    fn open_external(hwnd:HWND,target:PathBuf){
            let hwnd_raw = hwnd.0 as isize;
            std::thread::spawn(move || {
                let wide: Vec<u16> = target
                    .to_string_lossy()
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                unsafe {
                    let _ = windows::Win32::System::Com::CoInitializeEx(
                        None,
                        windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
                    );
                    ShellExecuteW(
                        HWND(hwnd_raw as *mut c_void),
                        w!("open"),
                        PCWSTR(wide.as_ptr()),
                        None,
                        None,
                        SW_SHOWNORMAL,
                    );
                }
            });
    }

    fn go_back(&mut self) {
        let p_idx = self.active_pane_idx();
        self.go_back_pane(p_idx);
    }

    fn go_back_pane(&mut self, pane_idx: usize) {
        let p_idx = if self.settings.dual_pane {
            pane_idx.min(1)
        } else {
            0
        };
        if let Some(prev) = self.tab_mut().panes[p_idx].back_stack.pop() {
            let cur = self.tab().panes[p_idx].listing.current_path.clone();
            self.tab_mut().panes[p_idx].forward_stack.push(cur);
            self.navigate_pane(p_idx, prev, false);
        }
    }

    fn go_forward(&mut self) {
        let p_idx = self.active_pane_idx();
        self.go_forward_pane(p_idx);
    }

    fn go_forward_pane(&mut self, pane_idx: usize) {
        let p_idx = if self.settings.dual_pane {
            pane_idx.min(1)
        } else {
            0
        };
        if let Some(next) = self.tab_mut().panes[p_idx].forward_stack.pop() {
            let cur = self.tab().panes[p_idx].listing.current_path.clone();
            self.tab_mut().panes[p_idx].back_stack.push(cur);
            self.navigate_pane(p_idx, next, false);
        }
    }

    fn go_up(&mut self) {
        let p_idx = self.active_pane_idx();
        self.go_up_pane(p_idx);
    }

    fn go_up_pane(&mut self, pane_idx: usize) {
        let p_idx = if self.settings.dual_pane {
            pane_idx.min(1)
        } else {
            0
        };
        if self.tab().panes[p_idx].in_benchmark {
            let saved = self.tab().panes[p_idx].saved_path.clone();
            self.navigate_pane(p_idx, saved, false);
            return;
        }
        let cur = self.tab().panes[p_idx].listing.current_path.clone();
        if is_this_pc_path(&cur) {
            return;
        }
        if let Some(parent) = cur.parent() {
            if !parent.as_os_str().is_empty() && parent != cur {
                let pbuf = parent.to_path_buf();
                self.navigate_pane(p_idx, pbuf, true);
                return;
            }
        }
        self.navigate_pane(p_idx, PathBuf::from(THIS_PC_SENTINEL), true);
    }

    fn go_root(&mut self) {
        let p_idx = self.active_pane_idx();
        self.go_root_pane(p_idx);
    }

    fn go_root_pane(&mut self, pane_idx: usize) {
        let p_idx = if self.settings.dual_pane {
            pane_idx.min(1)
        } else {
            0
        };
        if self.tab().panes[p_idx].in_benchmark {
            let saved = self.tab().panes[p_idx].saved_path.clone();
            self.navigate_pane(p_idx, saved, false);
            return;
        }
        let cur = self.tab().panes[p_idx].listing.current_path.clone();
        if let Some(root) = drive_root_of_path(&cur) {
            if root != cur {
                self.navigate_pane(p_idx, root, true);
            }
        }
    }

    fn detach_item(d:&DriveInfo)->Option<ContextMenuItem>{
        let kind=d.detach?;
        let letter=crate::listing::extract_drive_letter(&d.path)?;
        Some(ContextMenuItem{label:kind.label(),shortcut:crate::listing::Detach::letter(letter),
            danger:false,separator_above:false,action:ContextAction::DetachDrive(letter,kind)})
    }
    fn open_context_menu(&mut self, lx: f32, ly: f32, target: Option<(PathBuf, bool)>) {
        let has_clip = clipboard_has_files();
        let mut items = Vec::with_capacity(14);

        if let Some((ref path, true)) = target {
            let drive=path.is_absolute() && path.parent().is_none();
            items.push(ContextMenuItem { label: crate::lang::t("Анализ занятого места","Disk usage"), shortcut: "", danger: false, separator_above: false, action: ContextAction::AnalyzeSpace });
            if drive {
                if let Some(d)=self.drives.iter().find(|d|d.path==*path){
                    if let Some(item)=Self::detach_item(d){items.insert(0,item);items[1].separator_above=true;}
                    if matches!(d.detach,Some(crate::listing::Detach::Network|crate::listing::Detach::Ftp)){
                        if d.alias_key.as_ref().is_some_and(|k|self.settings.drive_names.contains_key(k)){
                            items.insert(0,ContextMenuItem{label:crate::lang::t("Сбросить имя диска","Reset drive name"),shortcut:"",danger:false,separator_above:false,action:ContextAction::DriveName(true)});
                        }
                        items.insert(0,ContextMenuItem{label:crate::lang::t("Задать имя диска…","Set drive name…"),shortcut:"",danger:false,separator_above:false,action:ContextAction::DriveName(false)});
                    }
                }
                if has_clip {
                    items.push(ContextMenuItem { label: crate::lang::t("Вставить на диск","Paste into drive"), shortcut: "", danger: false, separator_above: false, action: ContextAction::PasteIntoFolder });
                }
                items.push(ContextMenuItem { label: crate::lang::t("S.M.A.R.T. и сведения","S.M.A.R.T. and details"), shortcut: "", danger: false, separator_above: false, action: ContextAction::DriveHealth });
                items.push(ContextMenuItem { label: crate::lang::t("Открыть","Open"), shortcut: "", danger: false, separator_above: true, action: ContextAction::OpenDrive });
                items.push(ContextMenuItem { label: crate::lang::t("Открыть в новой вкладке","Open in new tab"), shortcut: "", danger: false, separator_above: false, action: ContextAction::OpenNewTab });
                items.push(ContextMenuItem { label:crate::lang::t("В избранное / убрать","Toggle favorite"), shortcut:"", danger:false, separator_above:false, action:ContextAction::PinFolder });
                items.push(ContextMenuItem { label: crate::lang::t("Открыть здесь Терминал","Open terminal here"), shortcut: "", danger: false, separator_above: false, action: ContextAction::OpenTerminal });
                items.push(ContextMenuItem { label: crate::lang::t("Свойства","Properties"), shortcut: "Alt+Enter", danger: false, separator_above: true, action: ContextAction::Properties });
                self.context_menu=Some(ContextMenuState{x:lx,y:ly,target_path:Some(path.clone()),target_is_dir:true,items,hover_idx:None});
                return;
            }
        }
        if let Some((ref path, is_dir)) = target {
            let other = self.other_destination().is_some();
            if other {
                let right = self.active_pane_idx() == 0;
                let t = crate::lang::t;
                items.push(ContextMenuItem {
                    label: if right { t("Копировать вправо →","Copy to right pane →") } else { t("← Копировать влево","← Copy to left pane") },
                    shortcut: "F5", danger: false, separator_above: false, action: ContextAction::ToOtherPane(false)
                });
                items.push(ContextMenuItem {
                    label: if right { t("Переместить вправо →","Move to right pane →") } else { t("← Переместить влево","← Move to left pane") },
                    shortcut: "F6", danger: false, separator_above: false, action: ContextAction::ToOtherPane(true)
                });
            }
            items.push(ContextMenuItem { label: crate::lang::t("Открыть","Open"), shortcut: "Enter", danger: false, separator_above: other, action: ContextAction::Open });
            if is_dir {
                items.push(ContextMenuItem { label: crate::lang::t("Открыть в новой вкладке","Open in new tab"), shortcut: "", danger: false, separator_above: false, action: ContextAction::OpenNewTab });
                items.push(ContextMenuItem { label:crate::lang::t("В избранное / убрать","Toggle favorite"), shortcut:"", danger:false, separator_above:false, action:ContextAction::PinFolder });
            } else {
                items.push(ContextMenuItem { label: crate::lang::t("Открыть в Блокноте","Open in Notepad"), shortcut: "", danger: false, separator_above: false, action: ContextAction::OpenNotepad });
            }
            items.push(ContextMenuItem { label: crate::lang::t("Открыть здесь Терминал","Open terminal here"), shortcut: "", danger: false, separator_above: false, action: ContextAction::OpenTerminal });

            items.push(ContextMenuItem { label: crate::lang::t("Копировать","Copy"), shortcut: "Ctrl+C", danger: false, separator_above: true, action: ContextAction::Copy });
            items.push(ContextMenuItem { label: crate::lang::t("Вырезать","Cut"), shortcut: "Ctrl+X", danger: false, separator_above: false, action: ContextAction::Cut });
            if has_clip {
                if is_dir {
                    items.push(ContextMenuItem { label: crate::lang::t("Вставить в эту папку","Paste into folder"), shortcut: "", danger: false, separator_above: false, action: ContextAction::PasteIntoFolder });
                }
                items.push(ContextMenuItem { label: crate::lang::t("Вставить сюда","Paste here"), shortcut: "Ctrl+V", danger: false, separator_above: false, action: ContextAction::Paste });
            }
            items.push(ContextMenuItem { label: crate::lang::t("Дублировать","Duplicate"), shortcut: "Ctrl+D", danger: false, separator_above: false, action: ContextAction::Duplicate });
            items.push(ContextMenuItem { label: crate::lang::t("Сжать в .zip","Compress to ZIP"), shortcut: "", danger: false, separator_above: true, action: ContextAction::ZipArchive });
            let is_archive = !is_dir
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| matches!(e.to_ascii_lowercase().as_str(), "zip" | "tar" | "7z" | "gz"))
                    .unwrap_or(false);
            if is_archive {
                items.push(ContextMenuItem { label: crate::lang::t("Распаковать архив","Extract archive"), shortcut: "", danger: false, separator_above: false, action: ContextAction::ZipExtract });
            }
            // Text commands live in the Selection and links menu.
            if self.pane().selected_set.len() > 1 {
                items.retain(|i| !matches!(i.action, ContextAction::OpenNotepad | ContextAction::OpenNewTab | ContextAction::PinFolder | ContextAction::OpenTerminal | ContextAction::ZipExtract | ContextAction::PasteIntoFolder));
            }
            items.push(ContextMenuItem { label: crate::lang::t("Переименовать…","Rename…"), shortcut: "F2", danger: false, separator_above: true, action: ContextAction::Rename });
            items.push(ContextMenuItem { label: crate::lang::t("Создать папку…","New folder…"), shortcut: "Ctrl+N", danger: false, separator_above: false, action: ContextAction::NewFolder });
            items.push(ContextMenuItem { label: crate::lang::t("Удалить в Корзину","Move to Recycle Bin"), shortcut: "Del", danger: true, separator_above: true, action: ContextAction::Trash });
            items.push(ContextMenuItem { label: crate::lang::t("Удалить навсегда","Delete permanently"), shortcut: "Shift+Del", danger: true, separator_above: false, action: ContextAction::DeletePermanent });

            items.push(ContextMenuItem { label: crate::lang::t("Показать в Проводнике Win","Show in Windows Explorer"), shortcut: "", danger: false, separator_above: true, action: ContextAction::RevealWinExplorer });
            items.push(ContextMenuItem { label: crate::lang::t("Свойства Windows","Windows properties"), shortcut: "Alt+Enter", danger: false, separator_above: false, action: ContextAction::Properties });
        } else {
            // Empty space right-click
            if has_clip {
                items.push(ContextMenuItem { label: crate::lang::t("Вставить","Paste"), shortcut: "Ctrl+V", danger: false, separator_above: false, action: ContextAction::Paste });
            }
            items.push(ContextMenuItem { label: crate::lang::t("Создать папку…","New folder…"), shortcut: "Ctrl+N", danger: false, separator_above: false, action: ContextAction::NewFolder });
            items.push(ContextMenuItem { label: crate::lang::t("Создать текстовый файл…","New text file…"), shortcut: "", danger: false, separator_above: false, action: ContextAction::NewTextFile });
            items.push(ContextMenuItem { label: crate::lang::t("Открыть здесь Терминал","Open terminal here"), shortcut: "", danger: false, separator_above: true, action: ContextAction::OpenTerminal });
            items.push(ContextMenuItem { label:crate::lang::t("Выделить по маске…","Select by mask…"), shortcut:"Ctrl+M", danger:false, separator_above:false, action:ContextAction::Mask });
            items.push(ContextMenuItem { label:crate::lang::t("Инверсия выделения","Invert selection"), shortcut:"Ctrl+I", danger:false, separator_above:false, action:ContextAction::Invert });
            items.push(ContextMenuItem { label: crate::lang::t("Обновить папку","Refresh folder"), shortcut: "F5", danger: false, separator_above: false, action: ContextAction::Refresh });
            items.push(ContextMenuItem { label: crate::lang::t("Свойства папки","Folder properties"), shortcut: "", danger: false, separator_above: true, action: ContextAction::Properties });
        }

        if target.as_ref().is_some_and(|(path,_)|network::cloud::shareable(path)) {
            items.push(ContextMenuItem{label:crate::lang::t("Создать публичную ссылку…","Create public link…"),shortcut:"",danger:false,separator_above:true,action:ContextAction::CloudLink});
        }
        if self.pane().listing.archive {
            items.retain(|i|matches!(i.action, ContextAction::Open|ContextAction::OpenNewTab|ContextAction::CopyName|ContextAction::CopyPath|ContextAction::Paste|ContextAction::PasteIntoFolder|ContextAction::Refresh|ContextAction::Mask|ContextAction::Invert|ContextAction::ToOtherPane(false)));
            for item in &mut items {
                if item.action==ContextAction::ToOtherPane(false) {
                    item.label=crate::lang::t("Извлечь в соседнюю панель","Extract to other pane");
                }
            }
        }
        self.context_menu = Some(ContextMenuState {
            x: lx,
            y: ly,
            target_path: target.as_ref().map(|(p, _)| p.clone()),
            target_is_dir: target.as_ref().map(|(_, d)| *d).unwrap_or(false),
            items,
            hover_idx: None,
        });
    }

    fn execute_context_action(&mut self, hwnd: HWND, act: ContextAction) {
        let cm_target = self
            .context_menu
            .as_ref()
            .and_then(|c| c.target_path.clone().map(|p| (p, c.target_is_dir)))
            .or_else(|| self.selected_path_and_dir());
        self.context_menu = None;

        let cur_dir = self.pane().listing.current_path.clone();

        if self.pane().listing.archive && matches!(act,ContextAction::Trash|ContextAction::DeletePermanent|ContextAction::Rename|ContextAction::Cut|ContextAction::Copy|ContextAction::NewFolder|ContextAction::NewTextFile|ContextAction::Duplicate|ContextAction::ToOtherPane(true)|ContextAction::ZipArchive|ContextAction::ZipExtract|ContextAction::RevealWinExplorer|ContextAction::OpenTerminal|ContextAction::OpenNotepad|ContextAction::PinFolder|ContextAction::Properties|ContextAction::ComputeSha256){
            self.show_toast(hwnd,"Для извлечения перетащите файлы или выберите копирование в соседнюю панель");
            return;
        }
        match act {
            ContextAction::PinFolder=>if let Some((path,true))=cm_target{self.toggle_pin(path);},
            ContextAction::Mask=>self.prompt=Some(PromptState{kind:PromptKind::Mask,title:crate::lang::t("Выделить по маске  •  *.jpg; *.png; файл-?.txt","Select by mask  •  *.jpg; *.png; file-?.txt"),input:String::new()}),
            ContextAction::Invert=>self.apply_selection(None),
            ContextAction::DriveName(reset)=>{
                let key=cm_target.and_then(|(path,_)|self.drives.iter().find(|d|d.path==path)?.alias_key.clone());
                if let Some(key)=key{
                    if reset{self.set_drive_name(hwnd,key,"");}
                    else{
                        let input=self.settings.drive_names.get(&key).cloned().unwrap_or_default();
                        self.prompt=Some(PromptState{kind:PromptKind::DriveName(key),title:crate::lang::t("Имя диска в Rust Explorer","Drive name in Rust Explorer"),input});
                    }
                }else{
                    spawn_async_drives_refresh(hwnd);
                    self.show_toast(hwnd,crate::lang::t("Подключение ещё не определено. Повторите после обновления списка","Waiting for the connection. Retry after refresh"));
                }
            }
            ContextAction::PickDetach=>{
                let items=self.drives.iter().filter_map(Self::detach_item).collect::<Vec<_>>();
                if items.is_empty(){self.show_toast(hwnd,crate::lang::t("Нет дисков для отключения","No drives to disconnect"))}
                else{self.context_menu=Some(ContextMenuState{x:18.,y:HEADER_TOTAL_H,target_path:None,target_is_dir:false,items,hover_idx:None});}
            }
            ContextAction::DetachDrive(_,_) if self.active_file_op.is_some() || self.jobs.len()!=0 =>
                self.show_toast(hwnd,crate::lang::t("Дождитесь завершения операций","Wait for transfers to finish")),
            ContextAction::DetachDrive(_,_)=>network::start(self,hwnd,act,None),
            ContextAction::FtpDisconnect if self.active_file_op.is_some() => self.show_toast(hwnd, crate::lang::t("Дождитесь завершения операции","Wait for transfers to finish")),
            ContextAction::Cloud | ContextAction::FtpMount | ContextAction::FtpDisconnect | ContextAction::BrowseNetwork | ContextAction::MapDrive | ContextAction::DisconnectDrive => network::start(self,hwnd,act,None),
            ContextAction::NetworkPath => {
                self.search_focused=false;
                self.prompt=Some(PromptState{kind:PromptKind::Path,title:crate::lang::t(r"Сеть · \\сервер или \\сервер\папка",r"Network · \\server or \\server\share"),input:r"\\".to_owned()});
            }
            ContextAction::Section(i)=>{
                self.search_focused=false;
                self.context_menu=Some(main_menu::main_menu(if i==99{0}else{i},&self.settings.shortcuts));
            }
            ContextAction::CommandKey(vk,ctrl,shift)=>unsafe{
                dispatch_command(self,hwnd,vk,ctrl,shift,false,LPARAM(0),true);
            }
            ContextAction::FocusFilter=>self.search_focused=true,
            ContextAction::Dual=>{
                self.settings.dual_pane=!self.settings.dual_pane;self.settings.save();
                self.ensure_visible_panes_started();self.sync_active_drive_prefs();self.clamp_scroll();self.refresh_inspector();
            }
            ContextAction::Details=>{self.settings.show_inspector=!self.settings.show_inspector;self.settings.save();self.refresh_inspector();}
            ContextAction::DiskTool(id)=>unsafe{self.disk_tool(hwnd,id)},
            ContextAction::Shot(i)=>unsafe{
                let _=InvalidateRect(hwnd,None,false);
                let _=PostMessageW(hwnd,WM_HOTKEY,WPARAM(match i{0=>HOTKEY_SHOT_REGION,1=>HOTKEY_SHOT_FULL,_=>HOTKEY_SHOT_RECORD} as usize),LPARAM(0));
            },
            ContextAction::OpenDrive => if let Some((path,true))=cm_target{self.navigate_active(path,true);},
            ContextAction::AnalyzeSpace | ContextAction::DriveHealth => if let Some((path,true))=cm_target{
                if crate::disk_analysis::launch(&path,matches!(act,ContextAction::DriveHealth)).is_err(){
                    self.show_toast(hwnd,crate::lang::t("Не удалось открыть анализ","Could not open analysis"));
                }
            },
            ContextAction::Open => self.activate_selected(hwnd),
            ContextAction::OpenNewTab => {
                if let Some((p, true)) = cm_target {
                    let sh = self.settings.show_hidden;
                    self.tabs.push(TabState::new(p, sh));
                    self.active_tab = self.tabs.len() - 1;
                    self.ensure_visible_panes_started();
                    self.refresh_inspector();
                }
            }
            ContextAction::OpenNotepad => {
                if let Some((p, false)) = cm_target {
                    open_in_notepad(&p);
                }
            }
            ContextAction::OpenTerminal => {
                if is_this_pc_path(&cur_dir) && cm_target.is_none() {
                    if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
                        open_terminal_at(&home);
                    }
                } else {
                    let dir = match cm_target {
                        Some((ref p, true)) => p.as_path(),
                        _ => cur_dir.as_path(),
                    };
                    open_terminal_at(dir);
                }
            }
            ContextAction::Copy => {
                let paths = self.selected_paths();
                let list = if !paths.is_empty() {
                    paths
                } else if let Some((p, _)) = cm_target {
                    vec![p]
                } else {
                    Vec::new()
                };
                if clipboard_copy_files(hwnd, &list, false) {
                    self.hover_paste_armed = true;
                    if list.len() > 1 {
                        self.show_toast(hwnd, format!("Скопировано объектов: {}", list.len()));
                    } else {
                        self.show_toast(hwnd, crate::lang::t("Скопировано в буфер обмена","Copied to clipboard"));
                    }
                }
            }
            ContextAction::Cut => {
                let paths = self.selected_paths();
                let list = if !paths.is_empty() {
                    paths
                } else if let Some((p, _)) = cm_target {
                    vec![p]
                } else {
                    Vec::new()
                };
                if clipboard_copy_files(hwnd, &list, true) {
                    self.hover_paste_armed = true;
                    if list.len() > 1 {
                        self.show_toast(hwnd, format!("Вырезано объектов: {}", list.len()));
                    } else {
                        self.show_toast(hwnd, crate::lang::t("Вырезано в буфер обмена","Cut to clipboard"));
                    }
                }
            }
            ContextAction::Paste | ContextAction::PasteIntoFolder => {
                self.hover_paste_armed = false;
                let dst_dir = if act == ContextAction::PasteIntoFolder {
                    match cm_target {
                        Some((ref p, true)) if !is_this_pc_path(p) => p.clone(),
                        _ => cur_dir.clone(),
                    }
                } else {
                    cur_dir.clone()
                };
                if is_this_pc_path(&dst_dir) {
                    self.show_toast(hwnd, crate::lang::t("Сначала откройте диск или папку для вставки","Open a drive or folder first"));
                } else {
                    let sequence =
                        unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() };
                    let (clip_paths, is_move) = clipboard_read_drop_files(hwnd);
                    if clip_paths.is_empty() && crate::virtual_paste::available() {
                        let owner=hwnd.0 as isize;
                        self.launch_bg_file_op(hwnd, crate::lang::t("Вставка файлов из буфера","Pasting clipboard files"), true, false, move |op_id,_| {
                            let result=crate::virtual_paste::paste(&dst_dir,sequence,HWND(owner as *mut _));
                            let toast_msg=result.err().map(|e|match e.code(){
                                windows::Win32::Foundation::CLIPBRD_E_BAD_DATA=>crate::lang::t("Буфер обмена изменился. Скопируйте файлы ещё раз","Clipboard changed. Copy the files again").to_owned(),
                                windows::Win32::Foundation::E_ABORT=>crate::lang::t("Вставка отменена","Paste cancelled").to_owned(),
                                _=>format!("{} ({:#010X})",crate::lang::t("Не удалось вставить файлы. Проверьте подключение и повторите копирование","Paste failed. Check the connection and copy again"),e.code().0)
                            });
                            AsyncFileOpOutcome{op_id,toast_msg,clipboard_text:None,clear_clipboard_hdrop:None,reload_active:true,reload_other_pane:None,refresh_drives:true}
                        });
                    } else if clip_paths.is_empty() && clipboard_has_files() {
                        self.show_toast(hwnd,crate::lang::t("Не удалось прочитать буфер. Повторите вставку","Cannot read clipboard. Try pasting again"));
                    } else if clip_paths.is_empty() {
                        self.show_toast(hwnd, crate::lang::t("В буфере обмена нет файлов","No files on clipboard"));
                    } else {
                        let other_pane_reload = if self.settings.dual_pane {
                            let other_idx = 1 - self.active_pane_idx();
                            let other_dir = self.tab().panes[other_idx].listing.current_path.clone();
                            if !is_this_pc_path(&other_dir) {
                                Some((self.active_tab, other_idx, other_dir))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if !is_move&&self.active_file_op.is_some(){self.enqueue(hwnd,clip_paths,dst_dir);return}
                        let op_title = if is_move { crate::lang::t("Перемещение","Moving") } else { crate::lang::t("Копирование","Copying") };
                        self.launch_bg_file_op(hwnd, op_title, false, true, move |op_id, prog| {
                            let rep = copy_or_move_paths_with_progress(
                                &clip_paths,
                                &dst_dir,
                                is_move,
                                Some(&prog),
                            );
                            let toast_msg = if rep.cancelled {
                                Some(format!("Операция отменена (выполнено: {})", rep.completed))
                            } else if rep.completed > 0 && rep.partial_errors > 0 {
                                Some(format!(
                                    "Выполнено {} (пропущено с ошибками: {}) · {}",
                                    rep.completed, rep.partial_errors, rep.first_error.as_deref().unwrap_or_default()
                                ))
                            } else if rep.completed > 0 {
                                Some(if is_move {
                                    format!("Перемещено объектов: {}", rep.completed)
                                } else {
                                    format!("Вставлено объектов: {}", rep.completed)
                                })
                            } else if let Some(err_txt) = rep.first_error {
                                Some(format!("Ошибка: {}", err_txt))
                            } else {
                                Some(crate::lang::t("Не удалось скопировать выбранные объекты","Could not copy selection").to_string())
                            };
                            AsyncFileOpOutcome {
                                op_id,
                                toast_msg,
                                clipboard_text: None,
                                clear_clipboard_hdrop: (is_move
                                    && rep.completed > 0
                                    && rep.partial_errors == 0
                                    && !rep.cancelled)
                                    .then_some(sequence),
                                reload_active: rep.completed > 0,
                                reload_other_pane: if rep.completed > 0 {
                                    other_pane_reload
                                } else {
                                    None
                                },
                                refresh_drives: rep.completed > 0,
                            }
                        });
                    }
                }
            }
            ContextAction::Duplicate => {
                if !is_this_pc_path(&cur_dir) {
                    let paths = self.selected_paths();
                    let list = if !paths.is_empty() {
                        paths
                    } else if let Some((p, _)) = cm_target {
                        vec![p]
                    } else {
                        Vec::new()
                    };
                    if !list.is_empty() {
                        self.launch_bg_file_op(
                            hwnd,
                            crate::lang::t("Дублирование","Duplicating"),
                            false,
                            true,
                            move |op_id, prog| {
                                let rep = duplicate_paths_with_progress(&list, Some(&prog));
                                let ok = rep.completed > 0;
                                let msg = if rep.cancelled {
                                    format!("Дублирование отменено (выполнено: {})", rep.completed)
                                } else if rep.partial_errors > 0 {
                                    format!("Копий: {}, ошибок: {} · {}", rep.completed, rep.partial_errors, rep.first_error.as_deref().unwrap_or_default())
                                } else if rep.completed > 1 {
                                    format!("Создано копий: {}", rep.completed)
                                } else if rep.completed == 1 {
                                    crate::lang::t("Создана копия","Copy created").to_string()
                                } else if let Some(err_txt) = rep.first_error {
                                    format!("Ошибка: {}", err_txt)
                                } else {
                                    crate::lang::t("Не удалось создать копию","Could not create copy").to_string()
                                };
                                AsyncFileOpOutcome {
                                    op_id,
                                    toast_msg: Some(msg),
                                    clipboard_text: None,
                                    clear_clipboard_hdrop: None,
                                    reload_active: ok,
                                    reload_other_pane: None,
                                    refresh_drives: ok,
                                }
                            },
                        );
                    }
                }
            }
            ContextAction::ToOtherPane(moving) => self.transfer_to_other(hwnd, moving),
            ContextAction::CloudLink=>if let Some((path,_))=cm_target{
                network::start(self,hwnd,act,Some(path.to_string_lossy().into_owned()));
            },
            ContextAction::CopyPath => {
                let p = cm_target.map(|(p, _)| p).unwrap_or(cur_dir);
                if clipboard_set_text(hwnd, &p.to_string_lossy()) {
                    self.show_toast(hwnd, crate::lang::t("Путь скопирован в буфер","Path copied"));
                }
            }
            ContextAction::CopyName => {
                if let Some((p, _)) = cm_target {
                    if let Some(n) = p.file_name() {
                        if clipboard_set_text(hwnd, &n.to_string_lossy()) {
                            self.show_toast(hwnd, crate::lang::t("Имя файла скопировано","Name copied"));
                        }
                    }
                }
            }
            ContextAction::ComputeSha256 => {
                if let Some((p, false)) = cm_target {
                    self.launch_bg_file_op(hwnd, crate::lang::t("Расчёт SHA-256","Calculating SHA-256"), false, true, move |op_id, prog| {
                        match compute_sha256_hex_with_progress(&p, Some(&prog)) {
                            Ok(hex) => {
                                let short = hex[..16.min(hex.len())].to_string();
                                AsyncFileOpOutcome {
                                    op_id,
                                    toast_msg: Some(format!("SHA-256: {}… (скопирован)", short)),
                                    clipboard_text: Some(hex),
                                    clear_clipboard_hdrop: None,
                                    reload_active: false,
                                    reload_other_pane: None,
                                    refresh_drives: false,
                                }
                            }
                            Err(_) if prog.is_cancelled() => AsyncFileOpOutcome {
                                op_id,
                                toast_msg: Some(crate::lang::t("Расчёт SHA-256 отменён","SHA-256 cancelled").to_string()),
                                clipboard_text: None,
                                clear_clipboard_hdrop: None,
                                reload_active: false,
                                reload_other_pane: None,
                                refresh_drives: false,
                            },
                            Err(_) => AsyncFileOpOutcome {
                                op_id,
                                toast_msg: Some(crate::lang::t("Не удалось прочитать файл","File read failed").to_string()),
                                clipboard_text: None,
                                clear_clipboard_hdrop: None,
                                reload_active: false,
                                reload_other_pane: None,
                                refresh_drives: false,
                            },
                        }
                    });
                }
            }
            ContextAction::ZipArchive => {
                let paths = self.selected_paths();
                let list = if !paths.is_empty() {
                    paths
                } else if let Some((p, _)) = cm_target {
                    vec![p]
                } else {
                    Vec::new()
                };
                if !list.is_empty() && !is_this_pc_path(&cur_dir) {
                    let dst_dir = cur_dir.clone();
                    self.launch_bg_file_op(hwnd, crate::lang::t("Сжатие в ZIP","Creating ZIP"), true, false, move |op_id, prog| {
                        if let Some(first) = list.first().and_then(|p| p.file_name()).and_then(|n| n.to_str()) {
                            prog.set_current(first);
                        }
                        if let Some(zip_path) = zip_archive_paths(&list, &dst_dir) {
                            let name = zip_path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                            AsyncFileOpOutcome {
                                op_id,
                                toast_msg: Some(format!("Создан архив: {}", name)),
                                clipboard_text: None,
                                clear_clipboard_hdrop: None,
                                reload_active: true,
                                reload_other_pane: None,
                                refresh_drives: true,
                            }
                        } else {
                            AsyncFileOpOutcome {
                                op_id,
                                toast_msg: Some(crate::lang::t("Не удалось создать ZIP-архив","Failed to create ZIP").to_string()),
                                clipboard_text: None,
                                clear_clipboard_hdrop: None,
                                reload_active: false,
                                reload_other_pane: None,
                                refresh_drives: false,
                            }
                        }
                    });
                }
            }
            ContextAction::ZipExtract => {
                if let Some((p, false)) = cm_target {
                    let dst_dir = cur_dir.clone();
                    self.launch_bg_file_op(
                        hwnd,
                        crate::lang::t("Распаковка архива","Extracting archive"),
                        true,
                        false,
                        move |op_id, prog| {
                            if let Some(fname) = p.file_name().and_then(|n| n.to_str()) {
                                prog.set_current(fname);
                            }
                            if let Some(out) = zip_extract_archive(&p, &dst_dir) {
                                let name = out.file_name().unwrap_or_default().to_string_lossy().into_owned();
                                AsyncFileOpOutcome {
                                    op_id,
                                    toast_msg: Some(format!("Распаковано в папку: {}", name)),
                                    clipboard_text: None,
                                    clear_clipboard_hdrop: None,
                                    reload_active: true,
                                    reload_other_pane: None,
                                    refresh_drives: true,
                                }
                            } else {
                                AsyncFileOpOutcome {
                                    op_id,
                                    toast_msg: Some(crate::lang::t("Ошибка распаковки архива","Extraction failed").to_string()),
                                    clipboard_text: None,
                                    clear_clipboard_hdrop: None,
                                    reload_active: false,
                                    reload_other_pane: None,
                                    refresh_drives: false,
                                }
                            }
                        },
                    );
                }
            }
            ContextAction::Rename => {
                if !is_this_pc_path(&cur_dir) {
                    if let Some((p, _)) = cm_target {
                        let cur_name = p
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        self.prompt = Some(PromptState {
                            kind: PromptKind::Rename(p),
                            title: crate::lang::t("Переименовать объект","Rename item"),
                            input: cur_name,
                        });
                    }
                }
            }
            ContextAction::NewFolder => {
                if is_this_pc_path(&cur_dir) {
                    self.show_toast(hwnd, crate::lang::t("Откройте диск или папку, чтобы создать папку","Open a folder or drive first"));
                } else {
                    self.prompt = Some(PromptState {
                        kind: PromptKind::NewFolder,
                        title: crate::lang::t("Создать новую папку","Create folder"),
                        input: suggest_unique_new_name(&cur_dir, crate::lang::t("Новая папка","New folder"), ""),
                    });
                }
            }
            ContextAction::NewTextFile => {
                if is_this_pc_path(&cur_dir) {
                    self.show_toast(hwnd, crate::lang::t("Откройте диск или папку, чтобы создать файл","Open a folder or drive first"));
                } else {
                    self.prompt = Some(PromptState {
                        kind: PromptKind::NewTextFile,
                        title: crate::lang::t("Создать текстовый файл","Create text file"),
                        input: suggest_unique_new_name(&cur_dir, crate::lang::t("заметка","note"), ".txt"),
                    });
                }
            }
            ContextAction::Refresh => {
                spawn_async_drives_refresh(hwnd);
                self.reload_current();
                self.show_toast(hwnd, crate::lang::t("Обновлено","Refreshed"));
            }
            ContextAction::Trash => {
                let paths = self.selected_paths();
                let list = if !paths.is_empty() {
                    paths
                } else if let Some((p, _)) = cm_target {
                    vec![p]
                } else {
                    Vec::new()
                };
                if !list.is_empty() && !is_this_pc_path(&cur_dir) {
                    self.launch_bg_file_op(
                        hwnd,
                        crate::lang::t("Удаление в Корзину","Recycling"),
                        true,
                        false,
                        move |op_id, prog| {
                            prog.files_total.store(list.len() as u32, Ordering::Relaxed);
                            if let Some(first) =
                                list.first().and_then(|p| p.file_name()).and_then(|n| n.to_str())
                            {
                                prog.set_current(first);
                            }
                            crate::history::trash(&list);
                            let result=trash_or_delete_with_progress(&list, false, Some(&prog));
                            if !matches!(&result, Ok((n,false)) if *n==list.len()){crate::history::discard();}
                            let (ok_n, msg) = match result {
                                Ok((n, _)) if n > 1 => (n, Some(format!("В Корзину перемещено: {}", n))),
                                Ok((1, _)) => (1, Some(crate::lang::t("Перемещено в Корзину","Moved to Recycle Bin").to_string())),
                                Ok(_) => (0, Some(crate::lang::t("Объект не найден","Item missing").to_string())),
                                Err(reason) => (0, Some(format!("Удаление: {}", reason))),
                            };
                            AsyncFileOpOutcome {
                                op_id,
                                toast_msg: msg,
                                clipboard_text: None,
                                clear_clipboard_hdrop: None,
                                reload_active: ok_n > 0,
                                reload_other_pane: None,
                                refresh_drives: ok_n > 0,
                            }
                        },
                    );
                }
            }
            ContextAction::DeletePermanent => {
                let paths = self.selected_paths();
                let list = if !paths.is_empty() {
                    paths
                } else if let Some((p, _)) = cm_target {
                    vec![p]
                } else {
                    Vec::new()
                };
                if !list.is_empty() && !is_this_pc_path(&cur_dir) {
                    self.launch_bg_file_op(
                        hwnd,
                        crate::lang::t("Удаление навсегда","Deleting permanently"),
                        false,
                        true,
                        move |op_id, prog| {
                            if let Some(first) =
                                list.first().and_then(|p| p.file_name()).and_then(|n| n.to_str())
                            {
                                prog.set_current(first);
                            }
                            let (ok_n, msg) = match trash_or_delete_with_progress(&list, true, Some(&prog)) {
                                Ok((n, true)) => (n, Some(format!("Удаление отменено (удалено: {})", n))),
                                Ok((n, false)) if n > 1 => (n, Some(format!("Удалено безвозвратно: {}", n))),
                                Ok((1, false)) => (1, Some(crate::lang::t("Удалено безвозвратно","Deleted permanently").to_string())),
                                Ok(_) => (0, Some(crate::lang::t("Объект не найден","Item missing").to_string())),
                                Err(reason) => (0, Some(format!("Удаление: {}", reason))),
                            };
                            AsyncFileOpOutcome {
                                op_id,
                                toast_msg: msg,
                                clipboard_text: None,
                                clear_clipboard_hdrop: None,
                                reload_active: ok_n > 0,
                                reload_other_pane: None,
                                refresh_drives: ok_n > 0,
                            }
                        },
                    );
                }
            }
            ContextAction::RevealWinExplorer => {
                let p = cm_target.map(|(p, _)| p).unwrap_or(cur_dir);
                reveal_in_win_explorer(&p);
            }
            ContextAction::Properties => {
                let p = cm_target.map(|(p, _)| p).unwrap_or(cur_dir);
                show_windows_properties(hwnd, &p);
            }
        }
    }

    fn set_drive_name(&mut self,hwnd:HWND,key:String,input:&str){
        let name:String=input.trim().chars().filter(|c|!c.is_control()).take(64).collect();
        if name.is_empty(){self.settings.drive_names.remove(&key);}
        else{self.settings.drive_names.insert(key.clone(),name.clone());}
        for d in &mut self.drives{
            if d.alias_key.as_ref()==Some(&key){
                d.volume_name=if !name.is_empty(){name.clone()}else if d.detach==Some(crate::listing::Detach::Ftp){"FTP".into()}else{crate::lang::t("Сетевой диск","Network drive").into()};
            }
        }
        self.settings.save();
        self.refresh_inspector();
        unsafe{let _=InvalidateRect(hwnd,None,false);}
    }
    fn confirm_prompt(&mut self, hwnd: HWND) {
        let Some(pr) = self.prompt.take() else { return };
        if let PromptKind::DriveName(key)=pr.kind{self.set_drive_name(hwnd,key,&pr.input);return}
        if matches!(pr.kind,PromptKind::Recipe){unsafe{self.recipe(hwnd,&pr.input)}return}
        if matches!(pr.kind,PromptKind::Clips){unsafe{self.search_clips(hwnd,&pr.input)}return}
        if matches!(pr.kind,PromptKind::Except){
            self.settings.hide_except=pr.input.chars().filter(|c|!c.is_control()).take(512).collect();
            self.settings.save();update_taskbar_settings(self.taskbar_hwnd,&self.settings);return
        }
        if let PromptKind::Batch(create)=pr.kind{self.batch(hwnd,&pr.input,create);return}
        if let PromptKind::Icon(folder)=pr.kind{self.set_icon(hwnd,folder,&pr.input);return}
        if matches!(pr.kind,PromptKind::Space){self.named_space(hwnd,&pr.input);return}
        if matches!(pr.kind,PromptKind::TabName){self.tab_mut().label=pr.input.trim().chars().filter(|c|!c.is_control()).take(48).collect();return}
        if matches!(pr.kind,PromptKind::Path){
            if let Some(server)=network::browse_target(&pr.input){
                network::start(self,hwnd,ContextAction::BrowseNetwork,server);
                return;
            }
            let path=address::expand(&self.pane().saved_path,&pr.input);
            if path.is_absolute(){self.navigate_active(path,true)}else{
                self.prompt=Some(pr);self.show_toast(hwnd,crate::lang::t("Введите полный путь к папке","Enter full folder path"));
            }
            return;
        }
        if matches!(pr.kind,PromptKind::Mask){
            self.apply_selection(Some(&pr.input));
            return;
        }
        let valid_name = match validate_entry_name_ru(&pr.input) {
            Ok(v) => v,
            Err(msg) => {
                self.prompt = Some(pr);
                self.show_toast(hwnd, msg);
                return;
            }
        };
        let cur_dir = self.pane().listing.current_path.clone();
        match pr.kind {
            PromptKind::DriveName(_)|PromptKind::Path|PromptKind::Mask|PromptKind::Space|PromptKind::TabName|PromptKind::Icon(_)|PromptKind::Batch(_)|PromptKind::Except|PromptKind::Clips|PromptKind::Recipe=>return,
            PromptKind::Rename(ref old_path) => {
                let old_name = old_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if old_name == valid_name {
                    return;
                }
                if let Some(parent) = old_path.parent() {
                    let dst = parent.join(&valid_name);
                    let is_case_only = old_name.eq_ignore_ascii_case(&valid_name);
                    if !is_case_only && std::fs::symlink_metadata(&dst).is_ok() {
                        self.prompt = Some(pr);
                        self.show_toast(hwnd, crate::lang::t("Объект с таким именем уже существует","Name already exists"));
                        return;
                    }
                    match crate::history::exclusive(old_path, &dst).map_err(|e|std::io::Error::from_raw_os_error(e.code().0 & 65535)) {
                        Ok(()) => {
                            crate::history::renamed(old_path,&dst);
                            self.reload_current();
                            self.show_toast(hwnd, crate::lang::t("Переименовано","Renamed"));
                        }
                        Err(e) => {
                            self.prompt = Some(pr);
                            self.show_toast(
                                hwnd,
                                format!("Ошибка переименования: {}", explain_io_error_ru(&e)),
                            );
                        }
                    }
                }
            }
            PromptKind::NewFolder => {
                let dst = cur_dir.join(&valid_name);
                if std::fs::symlink_metadata(&dst).is_ok() {
                    self.prompt = Some(pr);
                    self.show_toast(hwnd, crate::lang::t("Папка или файл с таким именем уже существует","Name already exists"));
                    return;
                }
                match std::fs::create_dir(&dst) {
                    Ok(()) => {
                        self.reload_current();
                        self.show_toast(hwnd, crate::lang::t("Папка создана","Folder created"));
                    }
                    Err(e) => {
                        self.prompt = Some(pr);
                        self.show_toast(
                            hwnd,
                            format!("Не удалось создать папку: {}", explain_io_error_ru(&e)),
                        );
                    }
                }
            }
            PromptKind::NewTextFile => {
                let dst = cur_dir.join(&valid_name);
                if std::fs::symlink_metadata(&dst).is_ok() {
                    self.prompt = Some(pr);
                    self.show_toast(hwnd, crate::lang::t("Файл с таким именем уже существует","File exists"));
                    return;
                }
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&dst)
                {
                    Ok(_) => {
                        self.reload_current();
                        self.show_toast(hwnd, crate::lang::t("Файл создан","File created"));
                    }
                    Err(e) => {
                        self.prompt = Some(pr);
                        self.show_toast(
                            hwnd,
                            format!("Не удалось создать файл: {}", explain_io_error_ru(&e)),
                        );
                    }
                }
            }
        }
    }

    fn invalidate_media(&mut self) {
        clear_async_media_cache(false);
        if let Some(r) = &mut self.renderer {
            r.invalidate_media();
        }
    }

    fn ensure_settings(&mut self) {
        if self.settings_hwnd.0.is_null() {
            self.settings_hwnd = create_settings_window(self.main_hwnd, &self.settings, &self.update_label)
                .unwrap_or_default();
        }
    }

    fn sync_settings_core(&mut self, hwnd: HWND) {
        self.settings.save();
        apply_dwm_backdrop(hwnd, self.settings.theme, self.settings.backdrop);
        update_taskbar_settings(self.taskbar_hwnd, &self.settings);
        let hide_native = !self.taskbar_hwnd.0.is_null()
            && self.settings.taskbar_enabled
            && self.settings.hide_windows_taskbar;
        set_windows_taskbar_visible(!hide_native);
        crate::sys_controls::set_explorer_watchdog_config(self.settings.explorer_watchdog, hide_native);
        set_punto_auto_enabled(self.settings.punto_auto);
        unsafe {
            ensure_all_hotkeys(hwnd, &self.settings, &mut self.hotkeys, true);
        }
        crate::fan_control::set_fan_telemetry_needed(&self.settings);
        configure_fan_control(
            &self.settings.fan_control_path,
            &self.settings.fan_active_profile,
            self.settings.fan_dataserver_port,
        );
        sync_desktop_widgets(hwnd, &mut self.desktop_widgets, &self.settings);
    }

    fn sync_settings(&mut self, hwnd: HWND) {
        self.sync_settings_core(hwnd);
        sync_settings_window(
            self.settings_hwnd,
            &self.settings,
            &self.update_label,
            self.pending_release.is_some(),
        );
    }

    fn start_update_check(&mut self, hwnd: HWND, silent: bool) {
        if self.update_checking {
            return;
        }
        self.update_checking = true;
        if !silent {
            self.update_label = crate::lang::t("Проверка обновлений на GitHub...","Checking GitHub for updates…").to_string();
        }
        let hwnd_raw = hwnd.0 as isize;
        std::thread::spawn(move || {
            let res = check_latest_release();
            let boxed = Box::new((silent, res));
            let raw_ptr = Box::into_raw(boxed);
            let h = HWND(hwnd_raw as *mut c_void);
            unsafe {
                if !IsWindow(h).as_bool()
                    || PostMessageW(h, WM_APP_UPDATE_CHECKED, WPARAM(0), LPARAM(raw_ptr as isize)).is_err()
                {
                    let _ = Box::from_raw(raw_ptr);
                }
            }
        });
    }

    fn start_update_download(&mut self, hwnd: HWND) {
        if self.active_file_op.is_some() || crate::shot::recorder::is_recording() {
            self.show_toast(hwnd, "Завершите запись или файловую операцию перед обновлением");
            return;
        }
        let Some(info) = self.pending_release.clone() else {
            return;
        };
        if self.update_checking {
            return;
        }
        self.update_checking = true;
        self.update_label = format!("Скачивание v{}...", info.version);
        let shell_mode = self.shell_mode;
        let hwnd_raw = hwnd.0 as isize;
        std::thread::spawn(move || {
            let res = download_and_stage_update(&info, shell_mode);
            let boxed = Box::new(res);
            let raw_ptr = Box::into_raw(boxed);
            let h = HWND(hwnd_raw as *mut c_void);
            unsafe {
                if !IsWindow(h).as_bool()
                    || PostMessageW(h, WM_APP_UPDATE_APPLIED, WPARAM(0), LPARAM(raw_ptr as isize))
                        .is_err()
                {
                    let _ = Box::from_raw(raw_ptr);
                }
            }
        });
    }
}

pub fn run(
    shell_mode: bool,
    start_hidden: bool,
    explicit_open_window: bool,
    initial_dir: Option<PathBuf>,
    select: bool,
) -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
    }

    crate::library::init();
    let mut settings = AppSettings::load();
    if crate::lang::portable_base().is_some() && !shell_mode {
        settings.taskbar_enabled=false;
        settings.hide_windows_taskbar=false;
        settings.explorer_watchdog=false;
    }
    if shell_mode {
        let dirty = !settings.taskbar_enabled || !settings.hide_windows_taskbar;
        settings.taskbar_enabled = true;
        settings.hide_windows_taskbar = true;
        if dirty {
            settings.save();
        }
    }
    let instance = unsafe { GetModuleHandleW(None)? };
    let class_name = w!("RustExplorerV2WindowClass");

    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
        lpfnWndProc: Some(wnd_proc),
        hInstance: instance.into(),
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        lpszClassName: class_name,
        ..Default::default()
    };

    unsafe {
        RegisterClassExW(&wc);
    }

    let restore_on_start=initial_dir.is_none()&&settings.restore_workspace;
    let reveal = initial_dir.clone().filter(|_|select);
    let initial_dir = reveal.as_deref().and_then(Path::parent).map(Path::to_owned).or(initial_dir);
    let start_dir = initial_dir.unwrap_or_else(|| PathBuf::from(THIS_PC_SENTINEL));

    let (initial, monitor_dpi) = placement::initial(&settings);
    let (init_w, init_h) = (initial.right - initial.left, initial.bottom - initial.top);
    let mut state = Box::new(AppState {
        reveal,
        renderer: None,
        viewer: None,
        last_paint: None,
        settings: settings.clone(),
        hotkeys: HotkeyRegState::default(),
        favorites: crate::selection::favorites(),
        drag_group:false,drag_file:false,drop_registration:None,
        drives: scan_drives_fast(),
        shelf:shelf::Shelf::default(),
        visits: visits::Visits::default(),
        tabs: vec![TabState::new(start_dir.clone(), settings.show_hidden)],
        active_tab: 0,
        search_query: String::new(),
        search_focused: false,
        settings_open: false,
        recording_hotkey: None,
        context_menu: None,
        prompt: None,
        toast: None,
        hover_close_btn: false,
        inspector_cache: None,
        hits: Vec::with_capacity(128),
        taskbar_hwnd: HWND::default(),
        settings_hwnd: HWND::default(),
        desktop_widgets: DesktopWidgets::default(),
        main_hwnd: HWND::default(),
        shell_mode,
        force_exit: false,
        sort_col: SortColumn::Name,
        sort_asc: true,
        watch_gen: Arc::new(AtomicU64::new(0)),
        update_checking: false,
        update_label: format!("Проверить обновления на GitHub (v{})", CURRENT_VERSION),
        pending_release: None,
        desktop_restore_retries: 0,
        sidebar_collapsed: false,
        sidebar_scroll_y: 0.0,
        dual_split: 0.50,
        dragging_dual_split: false,
        sidebar_drag: None,
        marquee: None,
        hover_paste_armed: false,
        loading_anim_tick: 0,
        preview_req_id: 0,
        jobs:queue::Queue::default(),
        active_file_op: None,
        file_op_seq: 0,
        file_op_anim_tick: 0,
        first_show: true,
        width: init_w as u32,
        height: init_h as u32,
        dpi: monitor_dpi as f32,
    });
    state.refresh_inspector();
    let state_ptr = Box::into_raw(state);

    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class_name,
            w!("Rust Explorer"),
            WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 & !WS_SYSMENU.0),
            initial.left,
            initial.top,
            init_w,
            init_h,
            None,
            None,
            instance,
            Some(state_ptr as *const c_void),
        )?
    };

    apply_dwm_backdrop(hwnd, settings.theme, settings.backdrop);

    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED,
        );
        let st = &mut *state_ptr;
        st.main_hwnd = hwnd;
        network::cloud::startup(hwnd);
        network::ftp::startup(hwnd);
        if restore_on_start{st.restore_space(0);}
        st.drop_registration=crate::dropfiles::Registration::install(hwnd).ok();
        if st.drop_registration.is_none(){DragAcceptFiles(hwnd,true);}
        st.taskbar_hwnd = create_taskbar(hwnd, &st.settings).unwrap_or_default();
        let fallback = st.taskbar_hwnd.0.is_null();
        if fallback {
            set_windows_taskbar_visible(true);
            st.settings.taskbar_enabled = false;
            st.settings.hide_windows_taskbar = false;
            crate::log_fault("TASKBAR_INIT", "Restored Windows taskbar");
        }
        let hide_native = st.settings.taskbar_enabled && st.settings.hide_windows_taskbar;
        // Refresh full drive capacities (including network SMB volumes) asynchronously off the UI thread!
        spawn_async_drives_refresh(hwnd);
        if shell_mode || hide_native {
            crate::sys_controls::ensure_windows_desktop_host_async(hide_native);
        }
        start_telemetry_poller(&st.settings);
        crate::sys_controls::monitor_bar(st.taskbar_hwnd);
        crate::sys_controls::start_explorer_watchdog(st.settings.explorer_watchdog, hide_native);
        // Start silently as taskbar/shell without popping the file-manager window unless explicitly requested!
        let hide_on_start = !fallback
            && !explicit_open_window
            && (start_hidden
                || shell_mode
                || (st.settings.taskbar_enabled && st.settings.silent_shell_start));
        st.desktop_widgets = create_desktop_widgets(hwnd, &st.settings);
        if hide_native {
            set_windows_taskbar_visible(false);
        }
        set_punto_auto_enabled(st.settings.punto_auto);
        ensure_all_hotkeys(hwnd, &st.settings, &mut st.hotkeys, true);
        install_punto_hook();
        // Fast 750ms first-tick watchdog reclaims any hotkeys freed by an exiting previous version!
        let _ = SetTimer(hwnd, TIMER_HOTKEY_WATCHDOG, 750, None);
        if st.settings.auto_restore_desktop_icons {
            let _ = SetTimer(hwnd, TIMER_DESKTOP_ICONS_RESTORE, 2800, None);
        }
        if st.settings.auto_check_updates {
            let _ = SetTimer(hwnd, TIMER_AUTO_UPDATE, 6000, None);
        }
        if !hide_on_start {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        if !fallback {
            crate::updater::cleanup_old_binary();
        }
    }

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    Ok(())
}

pub fn schedule_auto_restore_desktop_icons(main_hwnd: HWND, delay_ms: u32) {
    if main_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            (*ptr).desktop_restore_retries = 0;
        }
        let _ = SetTimer(main_hwnd, TIMER_DESKTOP_ICONS_RESTORE, delay_ms.max(400), None);
    }
}

pub fn trigger_save_desktop_icons(main_hwnd: HWND) {
    let raw = main_hwnd.0 as isize;
    std::thread::spawn(move || {
        let outcome = match crate::desktop_icons::save_desktop_icon_layout() {
            Ok((cnt, res)) => (
                true,
                format!("Сохранено расположение {} значков ({})", cnt, res),
            ),
            Err(e) => (false, e),
        };
        if raw != 0 {
            let boxed = Box::into_raw(Box::new(outcome));
            let h = HWND(raw as *mut c_void);
            unsafe {
                if !IsWindow(h).as_bool()
                    || PostMessageW(h, WM_APP_DESKTOP_ICONS_OP, WPARAM(1), LPARAM(boxed as isize))
                        .is_err()
                {
                    let _ = Box::from_raw(boxed);
                }
            }
        }
    });
}

pub fn trigger_restore_desktop_icons(main_hwnd: HWND) {
    let raw = main_hwnd.0 as isize;
    std::thread::spawn(move || {
        let outcome = match crate::desktop_icons::restore_desktop_icon_layout() {
            Ok((cnt, res)) => (
                true,
                format!("Восстановлено значков рабочего стола: {} ({})", cnt, res),
            ),
            Err(e) => (false, e),
        };
        if raw != 0 {
            let boxed = Box::into_raw(Box::new(outcome));
            let h = HWND(raw as *mut c_void);
            unsafe {
                if !IsWindow(h).as_bool()
                    || PostMessageW(h, WM_APP_DESKTOP_ICONS_OP, WPARAM(2), LPARAM(boxed as isize))
                        .is_err()
                {
                    let _ = Box::from_raw(boxed);
                }
            }
        }
    });
}

fn spawn_async_drives_refresh(main_hwnd: HWND) {
    let raw = main_hwnd.0 as isize;
    if raw == 0 {
        return;
    }
    if DRIVES_REFRESH_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    NETWORK_DRIVES_CHANGED.store(false,Ordering::Release);
    std::thread::spawn(move || {
        // Phase 1: Deliver local drives (`C:`, `D:`, `E:`) immediately (<5ms) without waiting on SMB!
        let (local_drives, has_remote) = scan_local_drives();
        let h = HWND(raw as *mut c_void);
        let boxed_local = Box::into_raw(Box::new(local_drives));
        unsafe {
            if !IsWindow(h).as_bool()
                || PostMessageW(h, WM_APP_DRIVES_READY, WPARAM(0), LPARAM(boxed_local as isize))
                    .is_err()
            {
                let _ = Box::from_raw(boxed_local);
                DRIVES_REFRESH_IN_FLIGHT.store(false, Ordering::Release);
                return;
            }
        }

        // Phase 2: Only if mapped SMB network shares exist, probe them with 1.5s timeout cap
        if has_remote {
            let full_drives = scan_drives();
            let boxed_full = Box::into_raw(Box::new(full_drives));
            unsafe {
                if !IsWindow(h).as_bool()
                    || PostMessageW(h, WM_APP_DRIVES_READY, WPARAM(0), LPARAM(boxed_full as isize))
                        .is_err()
                {
                    let _ = Box::from_raw(boxed_full);
                }
            }
        }
        DRIVES_REFRESH_IN_FLIGHT.store(false, Ordering::Release);
        if NETWORK_DRIVES_CHANGED.swap(false,Ordering::AcqRel) {
            spawn_async_drives_refresh(h);
        }
    });
}

pub fn trigger_region_shot_from_taskbar(main_hwnd: HWND) {
    if main_hwnd.0.is_null() {
        start_region_shot(HWND::default());
        return;
    }
    unsafe {
        let _ = PostMessageW(main_hwnd, WM_APP_TRIGGER_SHOT, WPARAM(0), LPARAM(0));
    }
}

pub fn trigger_relaunch_admin_from_taskbar(main_hwnd: HWND) {
    if main_hwnd.0.is_null() {
        return;
    }
    if crate::sys_controls::is_process_elevated() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let should_destroy = {
                let st = &mut *ptr;
                // Release all global hotkeys & single-instance mutex BEFORE spawning elevated instance!
                unregister_all_hotkeys(main_hwnd, &mut st.hotkeys);
                crate::release_single_instance_mutex();
                if crate::sys_controls::relaunch_as_admin(st.shell_mode) {
                    uninstall_punto_hook();
                    st.force_exit = true;
                    true
                } else {
                    crate::reclaim_single_instance_mutex();
                    ensure_all_hotkeys(main_hwnd, &st.settings, &mut st.hotkeys, true);
                    st.show_toast(main_hwnd, crate::lang::t("Запуск от имени администратора отменён","Admin launch cancelled"));
                    let _ = InvalidateRect(main_hwnd, None, false);
                    false
                }
            };
            if should_destroy {
                (*ptr).save_session();
                let _ = DestroyWindow(main_hwnd);
            }
        }
    }
}

pub fn toggle_punto_auto_from_taskbar(main_hwnd: HWND) {
    if main_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            st.settings.punto_auto = !st.settings.punto_auto;
            set_punto_auto_enabled(st.settings.punto_auto);
            st.sync_settings(main_hwnd);
        }
    }
}

pub fn toggle_media_only_patefon_from_taskbar(main_hwnd: HWND) {
    if main_hwnd.0.is_null() {
        let next = !crate::sys_controls::is_media_only_patefon();
        crate::sys_controls::set_media_only_patefon(next);
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            st.settings.media_only_patefon = !st.settings.media_only_patefon;
            crate::sys_controls::set_media_only_patefon(st.settings.media_only_patefon);
            st.sync_settings(main_hwnd);
            let _ = InvalidateRect(main_hwnd, None, false);
        }
    }
}

pub fn save_taskbar_layout_from_taskbar(
    main_hwnd: HWND,
    pinned_apps: Vec<String>,
    taskbar_layout: Vec<String>,
) {
    if main_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            st.settings.pinned_apps = pinned_apps;
            st.settings.taskbar_layout = taskbar_layout;
            st.settings.normalize_taskbar_layout();
            st.settings.save();
            sync_settings_window(
                st.settings_hwnd,
                &st.settings,
                &st.update_label,
                st.pending_release.is_some(),
            );
        }
    }
}

pub fn trigger_add_taskbar_divider(main_hwnd: HWND) {
    if main_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let tb = (*ptr).taskbar_hwnd;
            crate::taskbar::append_divider_from_settings(tb);
        }
    }
}

pub fn trigger_clear_taskbar_dividers(main_hwnd: HWND) {
    if main_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let tb = (*ptr).taskbar_hwnd;
            crate::taskbar::clear_all_dividers_from_menu(tb);
        }
    }
}

pub fn toggle_taskbar_style_from_taskbar(main_hwnd: HWND) {
    if main_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            st.settings.taskbar_style = match st.settings.taskbar_style {
                TaskbarStyle::FullWidth => TaskbarStyle::FloatingDock,
                TaskbarStyle::FloatingDock => TaskbarStyle::FullWidth,
            };
            st.sync_settings(main_hwnd);
            let _ = InvalidateRect(main_hwnd, None, false);
        }
    }
}

pub fn toggle_taskbar_compact_from_taskbar(main_hwnd: HWND) {
    if main_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            st.settings.taskbar_compact = !st.settings.taskbar_compact;
            st.sync_settings(main_hwnd);
            let _ = InvalidateRect(main_hwnd, None, false);
        }
    }
}

pub fn trigger_rollback_from_taskbar(main_hwnd: HWND) {
    if main_hwnd.0.is_null() {
        rollback_shell();
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            // Restore Windows Explorer taskbar & remove autostart WITHOUT poisoning config_v2.ini's
            // hide_native_taskbar=true, and exit cleanly so re-launching Rust Explorer never stacks 2 taskbars!
            rollback_shell();
            st.force_exit = true;
            let _ = PostMessageW(main_hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        } else {
            rollback_shell();
        }
    }
}

pub fn toggle_settings_from_taskbar(main_hwnd: HWND) {
    if main_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            st.settings_open = false;
            st.ensure_settings();
            sync_settings_window(
                st.settings_hwnd,
                &st.settings,
                &st.update_label,
                st.pending_release.is_some(),
            );
            toggle_settings_window(st.settings_hwnd);
        }
    }
}

pub fn open_settings_tab_from_taskbar(main_hwnd: HWND, tab: usize) {
    if main_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            st.settings_open = false;
            st.ensure_settings();
            sync_settings_window(
                st.settings_hwnd,
                &st.settings,
                &st.update_label,
                st.pending_release.is_some(),
            );
            show_settings_window(st.settings_hwnd, Some(tab));
        }
    }
}

/// Live 60 FPS visual preview while dragging settings sliders (no disk save, no hotkey re-register,
/// and no re-entrant callback back into `settings_hwnd`).
pub fn preview_settings_from_window(main_hwnd: HWND, new_settings: AppSettings) {
    if main_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            st.settings = new_settings;
            st.clamp_scroll();
            apply_dwm_backdrop(main_hwnd, st.settings.theme, st.settings.backdrop);
            update_taskbar_settings(st.taskbar_hwnd, &st.settings);
            sync_desktop_widgets(main_hwnd, &mut st.desktop_widgets, &st.settings);
            if IsWindowVisible(main_hwnd).as_bool() {
                let _ = InvalidateRect(main_hwnd, None, false);
            }
        }
    }
}

pub fn apply_settings_from_window(main_hwnd: HWND, new_settings: AppSettings) {
    if main_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            let hidden_changed = st.settings.show_hidden != new_settings.show_hidden;
            st.settings = new_settings;
            if hidden_changed {
                let sh = st.settings.show_hidden;
                let q = st.search_query.clone();
                let cur_tab = st.active_tab;
                let cur_pane = st.active_pane_idx();
                for (ti, tab) in st.tabs.iter_mut().enumerate() {
                    for (pi, pane) in tab.panes.iter_mut().enumerate() {
                        let pq = if ti == cur_tab && pi == cur_pane {
                            q.as_str()
                        } else {
                            ""
                        };
                        pane.apply_filter(pq, sh);
                    }
                }
                st.refresh_inspector();
            }
            st.clamp_scroll();
            st.sync_settings_core(main_hwnd);
            if IsWindowVisible(main_hwnd).as_bool() {
                let _ = InvalidateRect(main_hwnd, None, false);
            }
        }
    }
}

pub fn recording_format(hwnd: HWND) -> crate::settings::RecordingFormat {
    // Read once on the UI thread, before the recorder worker starts.
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const AppState;
        ptr.as_ref().map(|st| st.settings.recording_format)
            .unwrap_or_else(|| AppSettings::load().recording_format)
    }
}

pub fn save_weather_city(main_hwnd:HWND,city:&str){
    unsafe {
        let ptr=GetWindowLongPtrW(main_hwnd,GWLP_USERDATA) as *mut AppState;
        if let Some(st)=ptr.as_mut(){
            st.settings.weather_city=city.to_owned();
            st.settings.save();
            sync_settings_window(st.settings_hwnd,&st.settings,&st.update_label,st.pending_release.is_some());
        }
    }
}

pub fn save_desktop_widget_pos(main_hwnd: HWND, kind: WidgetKind, x: i32, y: i32) {
    if main_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            match kind {
                WidgetKind::Clock => st.settings.desk_clock_pos = (x, y),
                WidgetKind::Hardware => st.settings.desk_hw_pos = (x, y),
                WidgetKind::Drives => st.settings.desk_drives_pos = (x, y),
                WidgetKind::Network => st.settings.desk_network_pos = (x,y),
            }
            st.settings.save();
        }
    }
}

pub fn set_active_fan_profile_from_ui(main_hwnd: HWND, profile_name: String) {
    if main_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            st.settings.fan_active_profile = profile_name;
            st.settings.save();
            sync_desktop_widgets(main_hwnd, &mut st.desktop_widgets, &st.settings);
            sync_settings_window(
                st.settings_hwnd,
                &st.settings,
                &st.update_label,
                st.pending_release.is_some(),
            );
        }
    }
}

pub fn trigger_update_from_settings(main_hwnd: HWND) {
    if main_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            if st.pending_release.is_some() {
                st.start_update_download(main_hwnd);
            } else {
                st.start_update_check(main_hwnd, false);
            }
            sync_settings_window(
                st.settings_hwnd,
                &st.settings,
                &st.update_label,
                st.pending_release.is_some(),
            );
        }
    }
}

pub fn cycle_theme_from_taskbar(main_hwnd: HWND) {
    if main_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            let st = &mut *ptr;
            st.settings.theme = st.settings.theme.next();
            st.sync_settings(main_hwnd);
            let _ = InvalidateRect(main_hwnd, None, false);
        }
    }
}

pub fn navigate_from_taskbar(main_hwnd: HWND, path: PathBuf) {
    if main_hwnd.0.is_null() {
        return;
    }
    unsafe {
        if !IsWindowVisible(main_hwnd).as_bool() {
            let _ = ShowWindow(main_hwnd, SW_SHOW);
        }
        if IsIconic(main_hwnd).as_bool() {
            let _ = ShowWindow(main_hwnd, SW_RESTORE);
        }
        crate::shot::overlay::force_foreground_window(main_hwnd, false);
        let ptr = GetWindowLongPtrW(main_hwnd, GWLP_USERDATA) as *mut AppState;
        if !ptr.is_null() {
            (*ptr).settings_open = false;
            (*ptr).navigate_active(path, true);
            let _ = InvalidateRect(main_hwnd, None, false);
        }
    }
}

fn apply_dwm_backdrop(hwnd: HWND, theme: ThemeId, mode: BackdropMode) {
    unsafe {
        let dark: BOOL = if theme.is_light() { FALSE } else { TRUE };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const c_void,
            std::mem::size_of::<BOOL>() as u32,
        );
        let corner: u32 = 2;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        let backdrop_val: u32 = mode as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop_val as *const _ as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        wnd_proc_inner(hwnd, msg, wparam, lparam)
    })) {
        Ok(res) => res,
        Err(_) => {
            if msg == WM_PAINT {
                let _ = ValidateRect(hwnd, None);
            }
            crate::log_fault(
                "RECOVERED_EXPLORER_WNDPROC",
                &format!("msg=0x{msg:04X} isolated without killing shell taskbar"),
            );
            LRESULT(0)
        }
    }
}

unsafe fn wnd_proc_inner(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    if msg == WM_NCCALCSIZE && wparam.0 != 0 {
        let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
        if IsZoomed(hwnd).as_bool() {
            let pad = GetSystemMetrics(SM_CXSIZEFRAME) + GetSystemMetrics(SM_CXPADDEDBORDER);
            params.rgrc[0].left += pad;
            params.rgrc[0].top += pad;
            params.rgrc[0].right -= pad;
            params.rgrc[0].bottom -= pad;
        }
        return LRESULT(0);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    // SetWindowPos may synchronously send WM_SIZE. Do not retain a state
    // reference across the call, or resize on normal minimize/restore.
    if matches!(msg, WM_EXITSIZEMOVE | WM_CLOSE | WM_QUERYENDSESSION | WM_APP_UPDATE_APPLIED | WM_DESTROY)
        && !(*ptr).first_show && (IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool()) {
        placement::remember(hwnd);
    }
    if msg == WM_SHOWWINDOW && wparam.0 != 0 && lparam.0 == 0 {
        let first = std::mem::take(&mut (*ptr).first_show);
        let mut layout = placement::Layout::from_settings(&(*ptr).settings);
        layout.split = (*ptr).dual_split;
        if (*ptr).sidebar_collapsed { layout.sidebar = 0; }
        placement::on_show(hwnd, layout, first);
    }
    if msg == WM_COPYDATA && lparam.0 != 0 {
        use std::os::windows::ffi::OsStringExt;
        let data = &*(lparam.0 as *const windows::Win32::System::DataExchange::COPYDATASTRUCT);
        if matches!(data.dwData,0x52454449|0x52455345)
            && !data.lpData.is_null()
            && (2..=65534).contains(&data.cbData)
            && data.cbData.is_multiple_of(2)
        {
            let bytes = std::slice::from_raw_parts(data.lpData.cast::<u8>(), data.cbData as usize);
            let wide: Vec<_> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .collect();
            let dir = PathBuf::from(std::ffi::OsString::from_wide(&wide));
            if dir.is_absolute() && !wide.contains(&0) {
                if data.dwData==0x52455345 {
                    let Some(parent)=dir.parent().map(Path::to_owned) else {return LRESULT(0)};
                    (*ptr).reveal=Some(dir);
                    navigate_from_taskbar(hwnd,parent);
                } else { navigate_from_taskbar(hwnd, dir); }
                return LRESULT(1);
            }
        }
        return LRESULT(0);
    }
    let state = &mut *ptr;

    if state.viewer.is_some(){
        if let Some(result)=viewer::handle(state,hwnd,msg,wparam,lparam){return result;}
    }
    if state.sidebar_drag.is_some() && (matches!(msg,WM_CANCELMODE|WM_KILLFOCUS|WM_SIZE|WM_DPICHANGED)
        || (msg==WM_KEYDOWN && wparam.0 as u16==VK_ESCAPE.0)){
        let _=ReleaseCapture();
        if msg==WM_KEYDOWN{return LRESULT(0)}
    }
    if let Some(drag) = state.marquee.as_ref() {
        let invalid = drag.tab != state.tab().id
            || drag.pane != state.active_pane_idx()
            || drag.request != state.pane().load_req_id
            || state.settings_open
            || state.prompt.is_some();
        if invalid
            || matches!(
                msg,
                WM_CAPTURECHANGED
                    | WM_CANCELMODE
                    | WM_SIZE
                    | WM_DPICHANGED
                    | WM_SHOWWINDOW
                    | WM_DESTROY
                    | WM_KILLFOCUS
                    | WM_RBUTTONDOWN
                    | WM_MBUTTONDOWN
                    | WM_XBUTTONDOWN
                    | WM_HOTKEY
                    | WM_LBUTTONDOWN
                    | WM_DROPFILES
            )
            || (msg == WM_ACTIVATE && wparam.0 & 0xffff == 0)
        {
            state.end_marquee(true);
        } else {
            match msg {
                WM_MOUSEMOVE | WM_LBUTTONUP => {
                    let point = (
                        lparam.0 as i16 as f32 / state.scale(),
                        (lparam.0 >> 16) as i16 as f32 / state.scale(),
                    );
                    if state.drag_file && (state.drop_registration.is_none() || state.pane().listing.archive) {
                        if msg==WM_MOUSEMOVE && state.pane().listing.archive {
                            let d=state.marquee.as_mut().unwrap();
                            d.pointer=point;
                            if d.moved(){let _=SetCursor(LoadCursorW(None,IDC_HAND).unwrap_or_default());}
                            return LRESULT(0);
                        }
                        if msg == WM_LBUTTONUP {
                            let d = state.marquee.as_mut().unwrap();
                            d.pointer = point;
                            if d.moved() {
                                let other = 1 - d.pane;
                                let hit = state.hits.iter().rev().find(|h|h.contains(point.0,point.1));
                                let dest=hit.and_then(|h|state.other_drop_folder(&h.action,other));
                                let paths=state.start_drag();
                                if let Some(dest)=dest {
                                    if !paths.is_empty() {state.run_transfer(hwnd,paths,dest,wparam.0 & 12 == 4,Some(other));}
                                }
                                return LRESULT(0);
                            }
                        }
                    } else if state.drag_file && msg==WM_MOUSEMOVE && wparam.0&1!=0 {
                        if let Some(d)=state.marquee.as_mut(){
                            d.pointer=point;
                            if d.moved(){
                                let paths=state.start_drag();
                                if !paths.is_empty() && crate::dropfiles::start(hwnd,&paths).is_err(){
                                    after_drop(hwnd,true);
                                } else {after_drop(hwnd,false);}
                            }
                        }
                        return LRESULT(0);
                    }
                    if !state.drag_file {
                        state.move_marquee(Some(point), 0.0);
                    }
                    if msg == WM_LBUTTONUP {
                        state.end_marquee(false);
                    }
                    return LRESULT(0);
                }
                WM_TIMER if wparam.0 == TIMER_MARQUEE => {
                    if !state.drag_file { state.move_marquee(None, 0.0); }
                    return LRESULT(0);
                }
                WM_TIMER if wparam.0 == TIMER_DIR_RELOAD => return LRESULT(0),
                WM_MOUSEWHEEL if drag.active => {
                    let delta = (wparam.0 >> 16) as i16 as f32;
                    state.move_marquee(None, -delta * 0.75);
                    return LRESULT(0);
                }
                WM_KEYDOWN | WM_SYSKEYDOWN if wparam.0 as u16 == VK_ESCAPE.0 => {
                    state.end_marquee(true);
                    return LRESULT(0);
                }
                WM_KEYDOWN | WM_SYSKEYDOWN | WM_CHAR if drag.active => return LRESULT(0),
                _ => {}
            }
        }
    }
    {
        use windows::Win32::UI::Controls::{WM_MOUSEHOVER, WM_MOUSELEAVE};
        use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TRACKMOUSEEVENT, TME_HOVER, TME_LEAVE};
        if matches!(msg, WM_MOUSEMOVE | WM_MOUSEHOVER | WM_MOUSELEAVE | WM_LBUTTONDOWN |
            WM_RBUTTONDOWN | WM_KEYDOWN | WM_KILLFOCUS | WM_SHOWWINDOW | WM_SIZE | WM_MOUSEWHEEL) {
            let scale = state.scale();
            if let Some(renderer) = state.renderer.as_mut() {
                let x = (lparam.0 & 0xffff) as i16 as f32 / scale;
                let y = ((lparam.0 >> 16) & 0xffff) as i16 as f32 / scale;
                let over = matches!(msg, WM_MOUSEMOVE | WM_MOUSEHOVER) && wparam.0 & 3 == 0
                    && !state.settings_open && state.prompt.is_none() && state.context_menu.is_none()
                    && renderer.over_path(x, y);
                if over && msg == WM_MOUSEMOVE {
                    let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_HOVER | TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 380,
                    });
                } else if renderer.hover_path(over.then_some((x, y))) {
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
        }
    }

    match msg {
        WM_TIMER if wparam.0==TIMER_DROP_REFRESH=>{
            let _=KillTimer(hwnd,TIMER_DROP_REFRESH);
            for i in 0..=usize::from(state.settings.dual_pane){
                let pane=&state.tab().panes[i];
                if !pane.loading && !pane.in_benchmark && !is_this_pc_path(&pane.saved_path){
                    state.request_pane_load_ex(state.active_tab,i,pane.saved_path.clone(),false,true,true);
                }
            }
            LRESULT(0)
        }
        WM_CREATE => {
            let dpi = GetDpiForWindow(hwnd);
            if dpi > 0 {
                state.dpi = dpi as f32;
            }
            let mut rect = RECT::default();
            let _ = GetClientRect(hwnd, &mut rect);
            state.width = (rect.right - rect.left).max(1) as u32;
            state.height = (rect.bottom - rect.top).max(1) as u32;
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_SHOT_IDLE {
                let _ = KillTimer(hwnd, TIMER_SHOT_IDLE);
                release_idle_heap();
            } else if wparam.0 == TIMER_SETTLE {
                let _ = KillTimer(hwnd, TIMER_SETTLE);
                if let Some(last) = state.last_paint {
                    // A queued WM_TIMER may belong to a frame drawn before the latest one.
                    let elapsed = last.elapsed().as_millis();
                    if elapsed < FRAME_IDLE_MS as u128 {
                        let _ = SetTimer(hwnd, TIMER_SETTLE, FRAME_IDLE_MS - elapsed as u32, None);
                    } else {
                        if let Some(renderer) = &mut state.renderer {
                            renderer.release_surface();
                        }
                        state.last_paint = None;
                        release_idle_heap();
                    }
                }
            } else if wparam.0 == TIMER_SUSPEND {
                if !IsWindowVisible(hwnd).as_bool()
                    && state.active_file_op.is_none()
                    && state.prompt.is_none()
                    && !state.any_pane_loading()
                {
                    let _ = KillTimer(hwnd, TIMER_SUSPEND);
                    for tab in &mut state.tabs {
                        for pane in &mut tab.panes {
                            pane.suspend_large();
                        }
                    }
                    clear_async_media_cache(true);
                    if !state.settings_hwnd.0.is_null() && !IsWindowVisible(state.settings_hwnd).as_bool(){
                        let _=DestroyWindow(state.settings_hwnd);
                        state.settings_hwnd=HWND::default();
                    }
                    release_idle_heap();
                }
            } else if wparam.0 == TIMER_TOAST_CLEAR {
                let _ = KillTimer(hwnd, TIMER_TOAST_CLEAR);
                state.toast = None;
                let _ = InvalidateRect(hwnd, None, false);
            } else if wparam.0 == TIMER_AUTO_UPDATE {
                let _ = KillTimer(hwnd, TIMER_AUTO_UPDATE);
                state.start_update_check(hwnd, true);
            } else if wparam.0 == TIMER_DIR_RELOAD {
                let _ = KillTimer(hwnd, TIMER_DIR_RELOAD);
                if IsWindowVisible(hwnd).as_bool() {
                    state.reload_current_silent();
                    let _ = InvalidateRect(hwnd, None, false);
                }
            } else if wparam.0 == TIMER_FILE_OP_UI {
                if state.active_file_op.is_some() {
                    state.file_op_anim_tick = state.file_op_anim_tick.wrapping_add(1);
                    let _ = InvalidateRect(hwnd, None, false);
                } else {
                    let _ = KillTimer(hwnd, TIMER_FILE_OP_UI);
                }
            } else if wparam.0 == TIMER_LOADING_ANIM {
                if state.any_pane_loading() {
                    state.loading_anim_tick = state.loading_anim_tick.wrapping_add(1);
                    for tab in &mut state.tabs {
                        for pane in &mut tab.panes {
                            if pane.loading {
                                pane.loading_ticks = pane.loading_ticks.saturating_add(1);
                            }
                        }
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                } else {
                    let _ = KillTimer(hwnd, TIMER_LOADING_ANIM);
                }
            } else if wparam.0 == TIMER_HOTKEY_WATCHDOG {
                state.hotkeys.watchdog_ticks = state.hotkeys.watchdog_ticks.wrapping_add(1);
                if state.hotkeys.watchdog_ticks == 1 {
                    let _ = SetTimer(hwnd, TIMER_HOTKEY_WATCHDOG, 15000, None);
                }
                if !crate::sys_controls::is_fullscreen_game_active() {
                    // Every 60s re-assert screenshot RegisterHotKey bindings in case Win11/OneDrive/RDP invalidated them
                    if state.hotkeys.watchdog_ticks % 4 == 0 {
                        let _ = UnregisterHotKey(hwnd, HOTKEY_SHOT_REGION);
                        let _ = UnregisterHotKey(hwnd, HOTKEY_SHOT_FULL);
                        let _ = UnregisterHotKey(hwnd, HOTKEY_SHOT_CUSTOM);
                        state.hotkeys.shot_prt_sc = false;
                        state.hotkeys.shot_full = false;
                        state.hotkeys.shot_custom = false;
                    }
                    ensure_all_hotkeys(hwnd, &state.settings, &mut state.hotkeys, false);
                    ensure_punto_hook_alive();
                }
            } else if wparam.0 == TIMER_DESKTOP_ICONS_RESTORE {
                let _ = KillTimer(hwnd, TIMER_DESKTOP_ICONS_RESTORE);
                if state.settings.auto_restore_desktop_icons {
                    if crate::desktop_icons::desktop_listview_icon_count() == 0
                        && state.desktop_restore_retries < 3
                    {
                        state.desktop_restore_retries += 1;
                        let _ = SetTimer(hwnd, TIMER_DESKTOP_ICONS_RESTORE, 3200, None);
                    } else {
                        state.desktop_restore_retries = 0;
                        std::thread::spawn(|| {
                            let _ = crate::desktop_icons::auto_restore_for_current_resolution();
                        });
                    }
                }
            }
            LRESULT(0)
        }
        WM_FTP_RESTORE_FAILED => {
            let letter = wparam.0 as u8 as char;
            if ('D'..='Z').contains(&letter) {
                state.show_toast(hwnd, format!("FTP {letter}: · {}",crate::lang::t("Не удалось восстановить диск. Проверьте сеть и букву в меню «Сеть».","Could not reconnect. Check the network and drive letter in Network.")));
            }
            LRESULT(0)
        }
        WM_APP_DRIVES_READY => {
            if lparam.0 != 0 {
                let drives = *Box::from_raw(lparam.0 as *mut Vec<DriveInfo>);
                state.drives = drives;
                for d in &mut state.drives{
                    if let Some(name)=d.alias_key.as_ref().and_then(|k|state.settings.drive_names.get(k)){
                        d.volume_name.clone_from(name);
                    }else if d.detach==Some(crate::listing::Detach::Ftp){d.volume_name="FTP".into();}
                }
                state.clamp_sidebar_scroll();
                state.refresh_inspector();
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_APP_DESKTOP_ICONS_OP => {
            if lparam.0 != 0 {
                let (_ok, msg_text) = *Box::from_raw(lparam.0 as *mut (bool, String));
                state.show_toast(hwnd, msg_text.clone());
                crate::tray_host::notify_shell_toast_app(
                    "Rust Shell",
                    crate::lang::t("Значки рабочего стола","Desktop icons"),
                    &msg_text,
                );
                if !state.settings_hwnd.0.is_null() {
                    let _ = InvalidateRect(state.settings_hwnd, None, false);
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_APP_SCROLL_SHOT_DONE => {
            if lparam.0 != 0 {
                let (long_img, fp) = *Box::from_raw(
                    lparam.0 as *mut (crate::shot::capture::CapturedImage, crate::shot::capture::FramePreset),
                );
                crate::shot::editor::open_shot_editor_with_layers_and_frame(
                    long_img,
                    Vec::new(),
                    1,
                    fp,
                    hwnd,
                );
            }
            LRESULT(0)
        }
        WM_APP_DIR_CHANGED => {
            // Only reload when the file-manager window is actually visible (never thrash disk/CPU while hidden behind shell/games!)
            if IsWindowVisible(hwnd).as_bool() && !crate::sys_controls::is_fullscreen_game_active() {
                let delay = if state.active_file_op.is_some() { 1100 } else { 300 };
                let _ = SetTimer(hwnd, TIMER_DIR_RELOAD, delay, None);
            }
            LRESULT(0)
        }
        WM_DEVICECHANGE => {
            // Auto-refresh drive list asynchronously when a USB flash drive / external SSD is plugged or unplugged
            if wparam.0 == 0x8000 || wparam.0 == 0x8004 {
                crate::listing::clear_drive_cache();
                NETWORK_DRIVES_CHANGED.store(true,Ordering::Release);
                spawn_async_drives_refresh(hwnd);
            }
            LRESULT(0)
        }
        WM_APP_THUMB_READY => {
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_APP_DIR_LOADED => {
            if lparam.0 != 0 {
                let payload = *Box::from_raw(lparam.0 as *mut AsyncDirLoaded);
                if let Some(tab_pos) = state.tabs.iter().position(|t| t.id == payload.tab_id) {
                    let p_idx = payload.pane_idx.min(1);
                    if state.tabs[tab_pos].panes[p_idx].load_req_id == payload.req_id {
                        state.finish_pane_load(tab_pos, p_idx, payload.listing, payload.is_reload);
                    }
                }
                if payload.woke_sleeping_drive {
                    spawn_async_drives_refresh(hwnd);
                }
                if !state.any_pane_loading() {
                    let _ = KillTimer(hwnd, TIMER_LOADING_ANIM);
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_APP_FILE_OP_DONE => {
            if lparam.0 != 0 {
                let outcome = *Box::from_raw(lparam.0 as *mut AsyncFileOpOutcome);
                if state
                    .active_file_op
                    .as_ref()
                    .is_some_and(|op| op.id == outcome.op_id)
                {
                    state.active_file_op = None;
                    let _ = KillTimer(hwnd, TIMER_FILE_OP_UI);
                }
                if let Some(sequence) = outcome.clear_clipboard_hdrop {
                    clipboard_clear_if_hdrop(hwnd, sequence);
                }
                if let Some(ref txt) = outcome.clipboard_text {
                    let _ = clipboard_set_text(hwnd, txt);
                }
                if outcome.reload_active {
                    state.reload_current_silent();
                    if state.settings.dual_pane && outcome.reload_other_pane.is_none() {
                        let idx = 1 - state.active_pane_idx();
                        let other = &state.tab().panes[idx];
                        if !other.in_benchmark && !other.loading && other.saved_path.is_absolute() {
                            state.request_pane_load_ex(state.active_tab, idx, other.saved_path.clone(), false, true, true);
                        }
                    }
                }
                if let Some((ti, pi, p)) = outcome.reload_other_pane {
                    if state.tabs.get(ti).and_then(|t|t.panes.get(pi)).is_some_and(|pane|pane.saved_path==p) {
                        state.request_pane_load_ex(ti, pi, p, false, true, true);
                    }
                }
                if outcome.refresh_drives {
                    spawn_async_drives_refresh(hwnd);
                }
                if let Some(msg) = outcome.toast_msg {
                    state.jobs.record(&msg);
                    state.show_toast(hwnd, msg);
                }
                state.next_copy(hwnd);
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        network::DONE=>{
            network::finish(state,hwnd);
            let _=InvalidateRect(hwnd,None,false);
            LRESULT(0)
        }
        address::READY=>{
            if let Some((raw,answer))=address::REPLY.lock().unwrap().take(){
                if let Some(pr)=state.prompt.as_mut().filter(|p|matches!(p.kind,PromptKind::Path)&&p.input==raw){
                    if let Some(value)=answer {pr.input=value;}else{state.show_toast(hwnd,crate::lang::t("Папка не найдена","Folder missing"));}
                    let _=InvalidateRect(hwnd,None,false);
                }
            }
            return LRESULT(0);
        }
        WM_APP_PREVIEW_READY => {
            if lparam.0 != 0 {
                let (req_id, text) = *Box::from_raw(lparam.0 as *mut (u64, String));
                if req_id == state.preview_req_id {
                    if let Some(ref mut insp) = state.inspector_cache {
                        insp.preview_text = text;
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_APP_TRIGGER_SHOT => {
            start_region_shot(hwnd);
            LRESULT(0)
        }
        WM_APP_TRIGGER_FULL_SHOT => {
            start_fullscreen_shot(hwnd);
            LRESULT(0)
        }
        WM_HOTKEY => {
            if wparam.0 as i32==HOTKEY_LAUNCHER {
                let _=std::env::current_exe().and_then(|exe|std::process::Command::new(exe).arg("--launcher").spawn());
                return LRESULT(0)
            }
            if wparam.0 as i32 == HOTKEY_WIN_E {
                let _ = ShowWindow(hwnd, SW_SHOW);
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
            } else if wparam.0 as i32 == HOTKEY_WIN_D {
                toggle_show_desktop(state.taskbar_hwnd);
            } else if wparam.0 as i32 == HOTKEY_ROLLBACK {
                rollback_shell();
                state.force_exit = true;
                let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            } else if wparam.0 as i32 == HOTKEY_PUNTO_PAUSE || wparam.0 as i32 == HOTKEY_PUNTO_ALT {
                trigger_convert_selection_or_word();
            } else if wparam.0 as i32 == HOTKEY_SHOT_REGION || wparam.0 as i32 == HOTKEY_SHOT_CUSTOM {
                if !shot_hook_fired_recently() {
                    // WH_KEYBOARD_LL didn't catch this (e.g. UIPI elevated focus or silent Windows unhook) — fire & self-heal hook!
                    refresh_punto_hook();
                    start_region_shot(hwnd);
                }
            } else if wparam.0 as i32 == HOTKEY_SHOT_FULL {
                if !shot_hook_fired_recently() {
                    refresh_punto_hook();
                    start_fullscreen_shot(hwnd);
                }
            } else if wparam.0 as i32 == HOTKEY_SHOT_RECORD {
                start_record_overlay(hwnd);
            }
            LRESULT(0)
        }
        WM_APP_UPDATE_CHECKED => {
            state.update_checking = false;
            let boxed = Box::from_raw(lparam.0 as *mut (bool, std::result::Result<Option<ReleaseInfo>, String>));
            let (silent, result) = *boxed;
            match result {
                Ok(Some(info)) => {
                    state.update_label = format!("Скачать и установить v{} (GitHub)", info.version);
                    state.show_toast(hwnd, format!("Доступно обновление v{} — откройте Настройки", info.version));
                    state.pending_release = Some(info);
                }
                Ok(None) => {
                    state.update_label = format!("Актуальная версия v{} (проверить снова)", CURRENT_VERSION);
                    if !silent {
                        state.show_toast(hwnd, format!("Установлена последняя версия v{}", CURRENT_VERSION));
                    }
                }
                Err(err) => {
                    state.update_label = format!("Проверить обновления на GitHub (v{})", CURRENT_VERSION);
                    if !silent {
                        state.show_toast(hwnd, err);
                    }
                }
            }
            sync_settings_window(
                state.settings_hwnd,
                &state.settings,
                &state.update_label,
                state.pending_release.is_some(),
            );
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_APP_UPDATE_APPLIED => {
            state.update_checking = false;
            let boxed = Box::from_raw(lparam.0 as *mut std::result::Result<(PathBuf, Vec<String>), String>);
            let mut should_destroy = false;
            match *boxed {
                Ok(_) if state.active_file_op.is_some() || crate::shot::recorder::is_recording() => {
                    state.update_label = crate::lang::t("Обновление отложено","Update deferred").into();
                    state.show_toast(hwnd, crate::lang::t("Завершите запись или операцию и повторите обновление","Finish recording or file operation and try again"));
                }
                Ok((exe_path, args)) => {
                    // Keep the singleton until the old tray and graphics resources are gone.
                    uninstall_punto_hook();
                    unregister_all_hotkeys(hwnd, &mut state.hotkeys);
                    match spawn_staged_update(&exe_path, &args) {
                        Ok(()) => {
                            state.force_exit = true;
                            should_destroy = true;
                        }
                        Err(err) => {
                            install_punto_hook();
                            ensure_all_hotkeys(hwnd, &state.settings, &mut state.hotkeys, true);
                            state.update_label =
                                format!("Ошибка обновления — повторить (v{})", CURRENT_VERSION);
                            state.show_toast(hwnd, err);
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                }
                Err(err) => {
                    state.update_label = format!("Ошибка обновления — повторить (v{})", CURRENT_VERSION);
                    state.show_toast(hwnd, err);
                    sync_settings_window(
                        state.settings_hwnd,
                        &state.settings,
                        &state.update_label,
                        state.pending_release.is_some(),
                    );
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            if should_destroy {
                state.save_session();
                let _ = (state,);
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == 0 && state.recording_hotkey.take().is_some() {
                set_hotkey_recording(false);
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            if IsWindowVisible(hwnd).as_bool() {
                state.favorites = crate::selection::favorites();
                let _ = InvalidateRect(hwnd, None, false);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SHOWWINDOW => {
            if wparam.0 != 0 {
                state.favorites = crate::selection::favorites();
                let _ = KillTimer(hwnd, TIMER_SUSPEND);
                let _ = InvalidateRect(hwnd, None, false);
                let initial = state.pane().needs_initial_load;
                state.ensure_visible_panes_started();
                let cur_dir = state.pane().saved_path.clone();
                state.start_dir_watcher(cur_dir.clone());
                if initial {
                    state.refresh_inspector();
                }
                if !initial && !is_this_pc_path(&cur_dir) && state.active_file_op.is_none() {
                    state.reload_current_silent();
                }
            } else {
                let _ = KillTimer(hwnd, TIMER_SETTLE);
                let _ = SetTimer(hwnd, TIMER_SUSPEND, SUSPEND_MS, None);
                state.release_frame();
                state.watch_gen.fetch_add(1, Ordering::SeqCst);
                let _ = KillTimer(hwnd, TIMER_DIR_RELOAD);
                let _ = KillTimer(hwnd, TIMER_LOADING_ANIM);
            }
            LRESULT(0)
        }
        WM_CLIPBOARDUPDATE=>{state.shelf.capture(hwnd);LRESULT(0)}
        shelf::READY=>{state.shelf.receive();LRESULT(0)}
        controls::OPEN=>{state.control_menu(hwnd);LRESULT(0)}
        WM_QUERYENDSESSION=>{state.save_session();LRESULT(1)}
        WM_CLOSE => {
            state.save_session();
            if state.recording_hotkey.take().is_some() {
                set_hotkey_recording(false);
            }
            let hide_only = !state.force_exit
                && (state.shell_mode
                    || (state.settings.taskbar_enabled && state.settings.hide_windows_taskbar));
            if hide_only {
                state.watch_gen.fetch_add(1, Ordering::SeqCst);
                let _ = KillTimer(hwnd, TIMER_DIR_RELOAD);
                let _ = KillTimer(hwnd, TIMER_LOADING_ANIM);
                let _ = ShowWindow(hwnd, SW_HIDE);
                return LRESULT(0);
            }
            let _ = (state,);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_SETCURSOR if lparam.0 as u16==HTCLIENT as u16 => {
            let mut p=POINT::default();
            if state.sidebar_drag.is_some() || (GetCursorPos(&mut p).is_ok() && ScreenToClient(hwnd,&mut p).as_bool()
                && state.sidebar_hit(p.x as f32/state.scale(),p.y as f32/state.scale())){
                if let Ok(cursor)=LoadCursorW(None,IDC_SIZEWE){SetCursor(cursor);return LRESULT(1)}
            }
            DefWindowProcW(hwnd,msg,wparam,lparam)
        }
        WM_NCHITTEST => {
            let sx = (lparam.0 & 0xFFFF) as i16 as i32;
            let sy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut pt = POINT { x: sx, y: sy };
            let _ = ScreenToClient(hwnd, &mut pt);

            if !IsZoomed(hwnd).as_bool() {
                let b = (6.0 * state.scale()) as i32;
                let w = state.width as i32;
                let h = state.height as i32;
                let left = pt.x < b;
                let right = pt.x >= w - b;
                let top = pt.y < b;
                let bottom = pt.y >= h - b;
                if top && left {
                    return LRESULT(HTTOPLEFT as isize);
                }
                if top && right {
                    return LRESULT(HTTOPRIGHT as isize);
                }
                if bottom && left {
                    return LRESULT(HTBOTTOMLEFT as isize);
                }
                if bottom && right {
                    return LRESULT(HTBOTTOMRIGHT as isize);
                }
                if left {
                    return LRESULT(HTLEFT as isize);
                }
                if right {
                    return LRESULT(HTRIGHT as isize);
                }
                if top {
                    return LRESULT(HTTOP as isize);
                }
                if bottom {
                    return LRESULT(HTBOTTOM as isize);
                }
            }

            let lx = pt.x as f32 / state.scale();
            let ly = pt.y as f32 / state.scale();
            if ly < TITLEBAR_H && !state.settings_open && state.context_menu.is_none() && state.prompt.is_none() {
                for hit in &state.hits {
                    if hit.is_titlebar_control && hit.contains(lx, ly) {
                        return LRESULT(HTCLIENT as isize);
                    }
                }
                return LRESULT(HTCAPTION as isize);
            }
            LRESULT(HTCLIENT as isize)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            // SIZE_MINIMIZED == 1: keep valid pre-minimize dimensions and skip minimized 0x0 resize/paint
            if wparam.0 == 1 {
                let _ = KillTimer(hwnd, TIMER_SETTLE);
                state.release_frame();
                return LRESULT(0);
            }
            let nw = (lparam.0 & 0xFFFF) as u32;
            let nh = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if nw > 0 && nh > 0 {
                state.width = nw;
                state.height = nh;
                state.clamp_scroll();
                if let Some(r) = &mut state.renderer {
                    r.resize(state.width, state.height, state.dpi);
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as f32;
            if new_dpi > 0.0 {
                state.dpi = new_dpi;
            }
            let suggested = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                None,
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if let Some(r) = &mut state.renderer {
                r.resize(state.width, state.height, state.dpi);
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            // Re-install low-level keyboard hook & re-assert hotkeys after RDP connect/disconnect or monitor change
            refresh_punto_hook();
            ensure_all_hotkeys(hwnd, &state.settings, &mut state.hotkeys, true);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_PAINT => {
            if !IsWindowVisible(hwnd).as_bool()
                || IsIconic(hwnd).as_bool()
                || state.width == 0
                || state.height == 0
            {
                let _ = ValidateRect(hwnd, None);
                return LRESULT(0);
            }
            if state.renderer.is_none() {
                state.renderer = Renderer::new().ok();
            }
            let tab_views: Vec<TabViewInfo> = state
                .tabs
                .iter()
                .enumerate()
                .map(|(i, t)| TabViewInfo {
                    title: t.title(),pinned:t.pinned,color:t.color,
                    path: t.panes[0].listing.current_path.clone(),
                    active: i == state.active_tab,
                })
                .collect();

            let active_tab = &state.tabs[state.active_tab];
            let dual = state.settings.dual_pane;
            let p0 = &active_tab.panes[0];
            let p1 = &active_tab.panes[1];
            let p0_vm = state.settings.view_for_path(&p0.listing.current_path);
            let p1_vm = state.settings.view_for_path(&p1.listing.current_path);

            let primary_data = p0.render_data(!dual || active_tab.active_pane == 0, p0_vm);
            let secondary_data = dual.then(|| p1.render_data(active_tab.active_pane == 1, p1_vm));
            let insp_data = state.inspector_cache.as_ref().map(|c| InspectorData {
                full_path: &c.full_path,
                name: &c.name,
                kind_label: &c.kind_label,
                is_dir: c.is_dir,
                size_str: &c.size_str,
                date_str: &c.date_str,
                preview_text: &c.preview_text,
            });

            let cm_view = state.context_menu.as_ref().map(|cm| ContextMenuView {
                x: cm.x,
                y: cm.y,
                items: &cm.items,
                hover_idx: cm.hover_idx,
            });

            let pr_view = state.prompt.as_ref().map(|pr| PromptView {
                title: pr.title,
                input: &pr.input,
            });

            let fob_snap = state.active_file_op.as_ref().map(|op| {
                let (mut h, d, r, ind) = op.progress.snapshot_display();
                if state.jobs.len()>0{h=format!("+{} · {}",state.jobs.len(),h)}
                if op.progress.paused.load(Ordering::Relaxed){h=format!("Пауза · Ctrl+Q · {h}")}
                (h, d, r, ind, op.cancellable)
            });
            let fob_view = fob_snap.as_ref().map(|(h, d, r, ind, canc)| FileOpBannerView {
                headline: h,
                detail: d,
                ratio: *r,
                indeterminate: *ind,
                anim_tick: state.file_op_anim_tick,
                cancellable: *canc,
            });

            let cur_pane = &active_tab.panes[if dual { active_tab.active_pane } else { 0 }];
            let frame = RenderFrame {
                viewer:state.viewer.as_deref(),
                marquee: state.marquee.as_ref().and_then(|d|d.overlay(state.pane().scroll_y)),
                settings: &state.settings,
                tabs: &tab_views,
                favorites: &state.favorites,
                drives: &state.drives,
                primary: primary_data,
                secondary: secondary_data,
                inspector: insp_data,
                context_menu: cm_view,
                prompt: pr_view,
                file_op_banner: fob_view,
                toast: state.toast.as_deref(),
                search_query: &state.search_query,
                search_focused: state.search_focused,
                can_back: !cur_pane.back_stack.is_empty(),
                can_forward: !cur_pane.forward_stack.is_empty(),
                settings_open: state.settings_open,
                recording_hotkey: state.recording_hotkey,
                hover_close_btn: state.hover_close_btn,
                sort_col: state.sort_col,
                sort_asc: state.sort_asc,
                update_btn_label: &state.update_label,
                update_available: state.pending_release.is_some(),
                notify_hwnd: hwnd,
                sidebar_collapsed: state.sidebar_collapsed,
                sidebar_resizing: state.sidebar_drag.is_some(),
                sidebar_scroll_y: state.sidebar_scroll_y,
                dual_split: state.dual_split,
                active_view_mode: state.active_view_mode(),
                loading_anim_tick: state.loading_anim_tick,
            };

            if let Some(renderer) = state.renderer.as_mut() {
                let _ = renderer.render(
                    hwnd,
                    state.width,
                    state.height,
                    state.dpi,
                    &frame,
                    &mut state.hits,
                );
                state.last_paint = Some(std::time::Instant::now());
                let _ = SetTimer(hwnd, TIMER_SETTLE, FRAME_IDLE_MS, None);
            }
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if !state.settings_open && state.prompt.is_none() {
                state.context_menu = None;
                let delta = ((wparam.0 >> 16) as i16) as f32;
                if wparam.0 & 8 != 0 {
                    let old=state.settings.icon_scale;
                    state.settings.icon_scale=(old+delta/1200.0).clamp(0.85,1.65);
                    if old!=state.settings.icon_scale {
                        state.clamp_scroll_for_pane(0);
                        if state.settings.dual_pane {state.clamp_scroll_for_pane(1);}
                        if let Some(i)=state.pane().selected_vis {state.ensure_visible(i);}
                        state.settings.save();
                        let _=InvalidateRect(hwnd,None,false);
                    }
                    return LRESULT(0);
                }
                let sx = (lparam.0 & 0xFFFF) as i16 as i32;
                let sy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let mut pt = POINT { x: sx, y: sy };
                let client_lx = if ScreenToClient(hwnd, &mut pt).as_bool() {
                    Some(pt.x as f32 / state.scale())
                } else {
                    None
                };

                let show_sidebar = !state.sidebar_collapsed && state.logical_width() >= 620.0;
                if show_sidebar && client_lx.is_some_and(|lx| lx >= 0.0 && lx < state.content_x_bounds().0) {
                    state.sidebar_scroll_y -= (delta / 120.0) * 66.0;
                    state.clamp_sidebar_scroll();
                    let _ = InvalidateRect(hwnd, None, false);
                    return LRESULT(0);
                }

                let row_h = row_h_for_scale(state.settings.explorer_scale(), state.settings.icon_scale);
                let mut target_pane = state.active_pane_idx();
                if state.settings.dual_pane {
                    if let Some(lx) = client_lx {
                        let (c_left, c_right) = state.content_x_bounds();
                        if lx >= c_left && lx <= c_right {
                            let mid = c_left + (c_right - c_left) * state.dual_split;
                            target_pane = if lx >= mid { 1 } else { 0 };
                        }
                    }
                }
                let step = match state.pane_view_mode(target_pane) {
                    ViewMode::Grid => 96.0,
                    ViewMode::Tiles => 72.0,
                    ViewMode::List => row_h * 3.0,
                };
                state.tab_mut().panes[target_pane].scroll_y -= (delta / 120.0) * step;
                state.clamp_scroll_for_pane(target_pane);
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_DROPFILES => {
            let hdrop = HDROP(wparam.0 as *mut c_void);
            let mut drop_paths: Vec<PathBuf> = Vec::new();
            let mut pt = POINT::default();
            let has_pt = DragQueryPoint(hdrop, &mut pt).as_bool();
            let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len > 0 {
                    let mut buf = vec![0u16; (len + 1) as usize];
                    DragQueryFileW(hdrop, i, Some(&mut buf));
                    if let Some(pos) = buf.iter().position(|&c| c == 0) {
                        buf.truncate(pos);
                    }
                    drop_paths.push(PathBuf::from(String::from_utf16_lossy(&buf)));
                }
            }
            DragFinish(hdrop);

            if !drop_paths.is_empty() && !state.settings_open && state.prompt.is_none() {
                let mut target_pane = state.active_pane_idx();
                if state.settings.dual_pane && has_pt {
                    let lx = pt.x as f32 / state.scale();
                    let (c_left, c_right) = state.content_x_bounds();
                    if lx >= c_left && lx <= c_right {
                        let mid = c_left + (c_right - c_left) * state.dual_split;
                        target_pane = if lx >= mid { 1 } else { 0 };
                    }
                }
                let dst_dir = state.tab().panes[target_pane].listing.current_path.clone();
                if is_this_pc_path(&dst_dir) {
                    state.show_toast(hwnd, crate::lang::t("Откройте папку или диск, чтобы перетащить сюда файлы","Open a folder or drive before dropping files"));
                } else {
                    let tab_idx = state.active_tab;
                    let dst_reload = dst_dir.clone();
                    let is_active_p = target_pane == state.active_pane_idx();
                    state.launch_bg_file_op(
                        hwnd,
                        crate::lang::t("Копирование (Drag&Drop)","Copying dropped files"),
                        false,
                        true,
                        move |op_id, prog| {
                            let rep =
                                copy_or_move_paths_with_progress(&drop_paths, &dst_dir, false, Some(&prog));
                            let toast_msg = if rep.cancelled {
                                Some(format!("Перетаскивание отменено (выполнено: {})", rep.completed))
                            } else if rep.partial_errors > 0 {
                                Some(format!(
                                    "Скопировано: {}, ошибок: {} · {}",
                                    rep.completed, rep.partial_errors, rep.first_error.as_deref().unwrap_or_default()
                                ))
                            } else if rep.completed > 0 {
                                Some(format!("Скопировано перетаскиванием: {}", rep.completed))
                            } else if let Some(err_txt) = rep.first_error {
                                Some(format!("Ошибка: {}", err_txt))
                            } else {
                                Some(crate::lang::t("Не удалось скопировать перетащенные файлы","Could not copy dropped files").to_string())
                            };
                            AsyncFileOpOutcome {
                                op_id,
                                toast_msg,
                                clipboard_text: None,
                                clear_clipboard_hdrop: None,
                                reload_active: is_active_p && rep.completed > 0,
                                reload_other_pane: if !is_active_p && rep.completed > 0 {
                                    Some((tab_idx, target_pane, dst_reload))
                                } else {
                                    None
                                },
                                refresh_drives: rep.completed > 0,
                            }
                        },
                    );
                }
            }
            LRESULT(0)
        }
        WM_XBUTTONDOWN => {
            if !state.settings_open && state.prompt.is_none() {
                state.context_menu = None;
                let target_p = state
                    .dual_pane_under_cursor(hwnd)
                    .unwrap_or_else(|| state.active_pane_idx());
                let xbtn = ((wparam.0 >> 16) & 0xFFFF) as u16;
                if xbtn == 1 {
                    state.go_back_pane(target_p);
                    let _ = InvalidateRect(hwnd, None, false);
                } else if xbtn == 2 {
                    state.go_forward_pane(target_p);
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(1)
        }
        WM_MBUTTONDOWN => {
            if !state.settings_open && state.context_menu.is_none() && state.prompt.is_none() {
                let phys_x = (lparam.0 & 0xFFFF) as i16 as f32;
                let phys_y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let lx = phys_x / state.scale();
                let ly = phys_y / state.scale();
                for h in state.hits.iter().rev() {
                    if h.contains(lx, ly) {
                        match h.action.clone() {
                            ClickAction::SelectTab(i) | ClickAction::CloseTab(i) => {
                                if state.tabs.len() > 1 && i < state.tabs.len() {
                                    if state.tabs[i].pinned{return LRESULT(0)}
                            state.close_at(i);
                                    if state.active_tab >= state.tabs.len() {
                                        state.active_tab = state.tabs.len() - 1;
                                    }
                                    state.ensure_visible_panes_started();
                                    state.sync_active_drive_prefs();
                                    if !state.pane().loading {
                                        let wp = state.pane().saved_path.clone();
                                        state.start_dir_watcher(wp);
                                    }
                                    state.refresh_inspector();
                                    let _ = InvalidateRect(hwnd, None, false);
                                }
                            }
                            ClickAction::NavPath(p) => {
                                let sh = state.settings.show_hidden;
                                state.tabs.push(TabState::new(p, sh));
                                state.active_tab = state.tabs.len() - 1;
                                state.ensure_visible_panes_started();
                                state.refresh_inspector();
                                let _ = InvalidateRect(hwnd, None, false);
                            }
                        ClickAction::SelectEntry { pane, visible_idx } => {
                            let p=&state.tab().panes[pane];
                            let path=if is_this_pc_path(&p.listing.current_path){
                                state.this_pc_path_at(visible_idx)
                            }else{
                                p.visible_indices.get(visible_idx).and_then(|&i|p.listing.entries.get(i))
                                    .filter(|e|e.is_dir).map(|e|p.listing.current_path.join(p.listing.name_of(e)))
                            };
                            if let Some(path)=path{
                                state.tabs.push(TabState::new(path,state.settings.show_hidden));
                                let _=InvalidateRect(hwnd,None,false);
                            }
                        }
                            _ => {}
                        }
                        break;
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let phys_x = (lparam.0 & 0xFFFF) as i16 as f32;
            let phys_y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let lx = phys_x / state.scale();
            let ly = phys_y / state.scale();

            if let Some((offset,_))=state.sidebar_drag{
                let right=state.content_x_bounds().1;
                state.settings.sidebar_width=sidebar_width(lx-offset,right,state.settings.dual_pane) as u16;
                let _=InvalidateRect(hwnd,None,false);
                return LRESULT(0);
            }
            if state.dragging_dual_split {
                let (c_left, c_right) = state.content_x_bounds();
                let span = (c_right - c_left).max(160.0);
                state.dual_split = ((lx - c_left) / span).clamp(0.24, 0.76);
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }

            let mut over_close = false;
            let mut hovered_entry: Option<(usize, usize)> = None;
            let mut hovered_cm_act: Option<ContextAction> = None;

            for h in state.hits.iter().rev() {
                if h.contains(lx, ly) {
                    match h.action {
                        ClickAction::WinClose => over_close = true,
                        ClickAction::ContextItem(act) => hovered_cm_act = Some(act),
                        ClickAction::SelectEntry { pane, visible_idx }
                            if !state.settings_open && state.context_menu.is_none() && state.prompt.is_none() =>
                        {
                            hovered_entry = Some((pane, visible_idx));
                        }
                        _ => {}
                    }
                    break;
                }
            }

            let mut dirty = false;
            // After Copy/Cut in dual-pane mode, simply hovering over the target pane (even an empty
            // folder!) automatically highlights & focuses that pane as the destination for Paste!
            if state.hover_paste_armed && state.context_menu.is_none() {
                if let Some(hov_p) = state.dual_pane_at_point(lx, ly) {
                    if state.tab().active_pane != hov_p {
                        state.focus_pane(hov_p, false);
                        dirty = true;
                    }
                }
            }
            if let Some(ref mut cm) = state.context_menu {
                let new_cm_h = hovered_cm_act.and_then(|act| cm.items.iter().position(|i| i.action == act));
                if cm.hover_idx != new_cm_h {
                    cm.hover_idx = new_cm_h;
                    dirty = true;
                }
            }
            if over_close != state.hover_close_btn {
                state.hover_close_btn = over_close;
                dirty = true;
            }
            for p_idx in 0..2 {
                let new_h = hovered_entry.and_then(|(p, vi)| if p == p_idx { Some(vi) } else { None });
                if state.tab().panes[p_idx].hover_vis != new_h {
                    state.tab_mut().panes[p_idx].hover_vis = new_h;
                    dirty = true;
                }
            }
            if dirty {
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            if state.settings_open || state.prompt.is_some() {
                return LRESULT(0);
            }
            let phys_x = (lparam.0 & 0xFFFF) as i16 as f32;
            let phys_y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let lx = phys_x / state.scale();
            let ly = phys_y / state.scale();

            if ly < HEADER_TOTAL_H {
                return LRESULT(0);
            }

            let mut target_item = None;
            let mut hit_entry = false;
            for h in state.hits.iter().rev() {
                if h.contains(lx, ly) {
                    if let ClickAction::NavPath(path) | ClickAction::PaneNavPath{path,..} = &h.action {
                        if path.is_absolute() && path.parent().is_none(){
                            target_item=Some((path.clone(),true));
                            break;
                        }
                    }
                    if let ClickAction::SelectEntry { pane, visible_idx } = h.action {
                        hit_entry = true;
                        state.focus_pane(pane, false);
                        let already_sel = state.pane().selected_set.contains(&visible_idx);
                        if !already_sel {
                            state.pane_mut().select_single(visible_idx);
                        } else {
                            state.pane_mut().selected_vis = Some(visible_idx);
                        }
                        state.refresh_inspector();
                        target_item = state.selected_path_and_dir();
                        break;
                    }
                }
            }
            if hit_entry && wparam.0&4!=0 {state.system_menu(hwnd);return LRESULT(0);}
            // Right-clicking on empty folder whitespace in Left/Right pane MUST focus that pane
            // so crate::lang::t("Вставить","Paste") / crate::lang::t("Создать папку","New folder") targets the clicked pane instead of the old one!
            if !hit_entry && target_item.is_none() {
                if let Some(p_idx) = state.dual_pane_at_point(lx, ly) {
                    state.focus_pane(p_idx, true);
                } else {
                    let (c_left, c_right) = state.content_x_bounds();
                    if lx >= c_left && lx <= c_right && ly <= state.logical_height() - STATUS_H {
                        state.focus_pane(state.active_pane_idx(), true);
                    }
                }
            }

            state.open_context_menu(lx, ly, target_item);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Some((_,old))=state.sidebar_drag.take(){
                let _=ReleaseCapture();
                if old!=state.settings.sidebar_width{state.settings.save();}
                let _=InvalidateRect(hwnd,None,false);
                return LRESULT(0);
            }
            if state.dragging_dual_split {
                state.dragging_dual_split = false;
                let _ = ReleaseCapture();
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if let Some((_,old))=state.sidebar_drag.take(){
                state.settings.sidebar_width=old;
                let _=InvalidateRect(hwnd,None,false);
            }
            if state.dragging_dual_split {
                state.dragging_dual_split = false;
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let phys_x = (lparam.0 & 0xFFFF) as i16 as f32;
            let phys_y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let lx = phys_x / state.scale();
            let ly = phys_y / state.scale();

            if state.sidebar_hit(lx,ly){
                SetCapture(hwnd);
                if windows::Win32::UI::Input::KeyboardAndMouse::GetCapture()==hwnd{
                    state.sidebar_drag=Some((lx-state.content_x_bounds().0,state.settings.sidebar_width));
                    let _=InvalidateRect(hwnd,None,false);
                }
                return LRESULT(0);
            }
            if state.settings.dual_pane
                && !state.settings_open
                && state.context_menu.is_none()
                && state.prompt.is_none()
                && ly >= HEADER_TOTAL_H
                && ly <= state.logical_height() - STATUS_H
            {
                let (c_left, c_right) = state.content_x_bounds();
                let mid = c_left + (c_right - c_left) * state.dual_split;
                if (lx - mid).abs() <= 5.0 {
                    state.dragging_dual_split = true;
                    SetCapture(hwnd);
                    return LRESULT(0);
                }
            }

            let mut clicked = None;
            for h in state.hits.iter().rev() {
                if h.contains(lx, ly) {
                    clicked = Some(h.action.clone());
                    break;
                }
            }

            // If context menu is open and user clicked outside it, simply close the context menu
            if state.context_menu.is_some() {
                if matches!(clicked,Some(ClickAction::ContextItem(ContextAction::Section(99)))){
                    state.context_menu=None;
                }else if let Some(ClickAction::ContextItem(act)) = clicked {
                    if let Some(cm)=state.context_menu.as_ref(){
                        if !cm.items.iter().any(|it|it.action==act){return LRESULT(0);}
                        if matches!(act,ContextAction::DeletePermanent) && matches!(cm.items.first().map(|i|i.action),Some(ContextAction::Section(_))){
                            if state.selected_paths().is_empty()||is_this_pc_path(&state.pane().listing.current_path){return LRESULT(0);}
                            if MessageBoxW(hwnd,crate::lang::wide(w!("Удалить выделенные объекты без возможности восстановления?"),w!("Permanently delete the selected items?")),w!("Rust Explorer"),MB_YESNO|MB_ICONWARNING|MB_DEFBUTTON2)!=IDYES{return LRESULT(0);}
                        }
                    }
                    state.execute_context_action(hwnd, act);
                } else {
                    state.context_menu = None;
                }
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }

            // If prompt modal is open, only process prompt buttons
            if state.prompt.is_some() {
                match clicked {
                    Some(ClickAction::PromptConfirm) => state.confirm_prompt(hwnd),
                    Some(ClickAction::PromptCancel) => state.prompt = None,
                    _ => {}
                }
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }

            state.search_focused = false;

            state.drag_group=false;
            state.drag_file=false;
            if let Some(ClickAction::SelectEntry{pane,visible_idx})=&clicked {
                let p=&state.tab().panes[*pane];
                let check=state.settings.folder(&p.listing.current_path).is_some_and(|v|v.mode==ViewMode::List&&v.checks);
                if check && state.hits.iter().rev().find(|h|h.contains(lx,ly)).is_some_and(|h|lx<h.left+24.0){
                    state.focus_pane(*pane,false);
                    let p=state.pane_mut();
                    if !p.selected_set.remove(visible_idx){p.selected_set.insert(*visible_idx);p.selected_vis=Some(*visible_idx);}
                    else if p.selected_vis==Some(*visible_idx){p.selected_vis=p.selected_set.iter().next().copied();}
                    state.refresh_inspector();
                    let _=InvalidateRect(hwnd,None,false);return LRESULT(0);
                }
                let icon=state.hits.iter().rev().find(|h|h.contains(lx,ly)).is_some_and(|h|{
                    match state.pane_view_mode(*pane){
                        ViewMode::Grid=>ly<h.top+(h.bottom-h.top)*0.58,
                        _=>lx<h.left+if check{64.0}else{42.0},
                    }
                });
                (state.drag_group, state.drag_file) = p.drag_selection(*visible_idx, icon || p.listing.archive
                    || (state.settings.dual_pane && state.tab().panes[1-*pane].listing.archive));
            }
            match &clicked {
                Some(ClickAction::SelectEntry { pane, .. }) | Some(ClickAction::FocusPaneBody(pane)) => {
                    state.begin_marquee(*pane, (lx, ly), wparam.0);
                }
                _ => {}
            }
            if let Some(action) = clicked {
                // Ensure clicking column-sort headers inside an inactive dual pane focuses that pane first
                if matches!(action, ClickAction::SortBy(_)) {
                    if let Some(p_idx) = state.dual_pane_at_point(lx, ly) {
                        state.focus_pane(p_idx, false);
                    }
                }
                match action {
                    ClickAction::PinHere=> {
                        let path=state.pane().saved_path.clone();
                        state.toggle_pin(path);
                    }
                    ClickAction::SelectTab(i) => {
                        if i < state.tabs.len() {
                            state.active_tab = i;
                            let lazy=state.pane().needs_initial_load;
                            state.ensure_visible_panes_started();
                            if !lazy && !state.search_query.is_empty(){
                                let q=state.search_query.clone();
                                let sh=state.settings.show_hidden;
                                state.pane_mut().apply_filter(&q,sh);
                            }
                            state.sync_active_drive_prefs();
                            if !state.pane().loading {
                                let p = state.pane().saved_path.clone();
                                state.start_dir_watcher(p);
                            }
                            state.refresh_inspector();
                        }
                    }
                    ClickAction::CloseTab(i) => {
                        if state.tabs.len() > 1 && i < state.tabs.len() {
                            if state.tabs[i].pinned{return LRESULT(0)}
                            state.close_at(i);
                            if state.active_tab >= state.tabs.len() {
                                state.active_tab = state.tabs.len() - 1;
                            }
                            state.ensure_visible_panes_started();
                            state.sync_active_drive_prefs();
                            if !state.pane().loading {
                                let wp = state.pane().saved_path.clone();
                                state.start_dir_watcher(wp);
                            }
                            state.refresh_inspector();
                        }
                    }
                    ClickAction::NewTab => {
                        let p = PathBuf::from(THIS_PC_SENTINEL);
                        let sh = state.settings.show_hidden;
                        state.tabs.push(TabState::new(p.clone(), sh));
                        state.active_tab = state.tabs.len() - 1;
                        state.search_query.clear();
                        state.ensure_visible_panes_started();
                        state.start_dir_watcher(p);
                        state.refresh_inspector();
                    }
                    ClickAction::ToggleSettings => {
                        state.settings_open = false;
                        state.ensure_settings();
                        sync_settings_window(
                            state.settings_hwnd,
                            &state.settings,
                            &state.update_label,
                            state.pending_release.is_some(),
                        );
                        toggle_settings_window(state.settings_hwnd);
                    }
                    ClickAction::WinMinimize => {
                        let _ = ShowWindow(hwnd, SW_MINIMIZE);
                    }
                    ClickAction::WinMaximize => {
                        let cmd = if IsZoomed(hwnd).as_bool() { SW_RESTORE } else { SW_MAXIMIZE };
                        let _ = ShowWindow(hwnd, cmd);
                    }
                    ClickAction::WinClose => {
                        let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    ClickAction::NavBack => state.go_back(),
                    ClickAction::NavForward => state.go_forward(),
                    ClickAction::NavUp => state.go_up(),
                    ClickAction::NavRoot => state.go_root(),
                    ClickAction::RefreshBtn => state.execute_context_action(hwnd, ContextAction::Refresh),
                    ClickAction::NavPath(p) => state.navigate_active(p, true),
                    ClickAction::PaneNavBack(p) => state.go_back_pane(p),
                    ClickAction::PaneNavForward(p) => state.go_forward_pane(p),
                    ClickAction::PaneNavUp(p) => state.go_up_pane(p),
                    ClickAction::PaneNavRoot(p) => state.go_root_pane(p),
                    ClickAction::PaneNavPath { pane, path } => state.navigate_pane(pane, path, true),
                    ClickAction::ToggleSidebar => {
                        state.sidebar_collapsed = !state.sidebar_collapsed;
                        state.clamp_scroll();
                    }
                    ClickAction::CycleSort => {
                        state.sort_col = match state.sort_col {
                            SortColumn::Name => SortColumn::Date,
                            SortColumn::Date => SortColumn::Size,
                            SortColumn::Size => SortColumn::Name,
                        };
                        state.sort_asc = state.sort_col == SortColumn::Name;
                        let sc = state.sort_col;
                        let sa = state.sort_asc;
                        let cur_p = state.pane().listing.current_path.clone();
                        state.settings.set_sort_for_path(&cur_p, sc, sa);
                        state.settings.save();
                        let view = state.settings.folder(&cur_p);
                        state.pane_mut().sort_preserving_selection(sc, sa, view);
                        state.refresh_inspector();
                        let lbl = match sc {
                            SortColumn::Name => crate::lang::t("Сортировка: По имени (А–Я)","Sort by name (A–Z)"),
                            SortColumn::Date => crate::lang::t("Сортировка: Сначала новые","Newest first"),
                            SortColumn::Size => crate::lang::t("Сортировка: Сначала крупные","Largest first"),
                        };
                        state.show_toast(hwnd, lbl);
                    }
                    ClickAction::FocusSearch => {
                        state.search_focused = true;
                    }
                    ClickAction::ClearSearch => {
                        state.search_query.clear();
                        let sh = state.settings.show_hidden;
                        state.pane_mut().apply_filter("", sh);
                        state.refresh_inspector();
                    }
                    ClickAction::SetViewMode(vm) => {
                        let cur_p = state.pane().listing.current_path.clone();
                        let target_p = if is_this_pc_path(&cur_p) {
                            state
                                .pane()
                                .selected_vis
                                .and_then(|vi| state.drives.get(vi))
                                .map(|d| d.path.clone())
                                .unwrap_or(cur_p)
                        } else {
                            cur_p
                        };
                        state.settings.set_view_for_path(&target_p, vm);
                        state.settings.save();
                        state.clamp_scroll();
                        state.refresh_inspector();
                        if state.settings.folder(&target_p).is_some(){state.show_toast(hwnd,crate::lang::t("Вид папки сохранён","Folder view saved"));}
                        else if let Some(ch) = AppSettings::drive_letter_of(&target_p) {
                            state.show_toast(
                                hwnd,
                                format!("Диск {}: — сохранён вид «{}»", ch, vm.label_ru()),
                            );
                        }
                    }
                    ClickAction::ToggleDualPane => {
                        state.settings.dual_pane = !state.settings.dual_pane;
                        state.settings.save();
                        state.ensure_visible_panes_started();
                        state.sync_active_drive_prefs();
                        state.clamp_scroll();
                        state.refresh_inspector();
                    }
                    ClickAction::ToggleInspector => {
                        state.settings.show_inspector = !state.settings.show_inspector;
                        state.settings.save();
                        state.refresh_inspector();
                    }
                    ClickAction::OpenSelected => state.activate_selected(hwnd),
                    ClickAction::OpenTerminalHere => {
                        let dir = state.pane().listing.current_path.clone();
                        if is_this_pc_path(&dir) {
                            if let Some((sel_p, _)) = state.selected_path_and_dir() {
                                open_terminal_at(&sel_p);
                            } else if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
                                open_terminal_at(&home);
                            }
                        } else {
                            open_terminal_at(&dir);
                        }
                    }
                    ClickAction::NewFolderBtn => {
                        state.execute_context_action(hwnd, ContextAction::NewFolder);
                    }
                    ClickAction::FocusPane(p) => {
                        state.hover_paste_armed = false;
                        state.focus_pane(p, false);
                    }
                    ClickAction::FocusPaneBody(p) => {
                        state.hover_paste_armed = false;
                        let clear = state.active_pane_idx() == p;
                        state.focus_pane(p, clear);
                    }
                    ClickAction::SelectEntry { pane, visible_idx } => {
                        if !state.settings_open {
                            state.hover_paste_armed = false;
                            state.focus_pane(pane, false);
                            let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                            let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                            // Delay a click on selected rows until mouse-up. Dragging must
                            // never collapse the group, even when Ctrl or Shift is held.
                            if state.drag_group && state.drag_file && state.marquee.is_some() {
                                state.marquee.as_mut().unwrap().pending_click = Some(visible_idx);
                            } else {
                                state.pane_mut().click_row(visible_idx, ctrl, shift);
                                state.refresh_inspector();
                            }
                        }
                    }
                    ClickAction::ContextItem(act) => state.execute_context_action(hwnd, act),
                    ClickAction::PromptConfirm => state.confirm_prompt(hwnd),
                    ClickAction::PromptCancel => state.prompt = None,
                    ClickAction::SetTheme(th) => {
                        state.settings.theme = th;
                        state.sync_settings(hwnd);
                    }
                    ClickAction::SetBackdrop(bd) => {
                        state.settings.backdrop = bd;
                        state.sync_settings(hwnd);
                    }
                    ClickAction::ToggleTaskbarEnabled => {
                        state.settings.taskbar_enabled = !state.settings.taskbar_enabled;
                        state.sync_settings(hwnd);
                    }
                    ClickAction::SetTaskbarStyle(st) => {
                        state.settings.taskbar_style = st;
                        state.sync_settings(hwnd);
                    }
                    ClickAction::ToggleTaskbarCompact => {
                        state.settings.taskbar_compact = !state.settings.taskbar_compact;
                        state.sync_settings(hwnd);
                    }
                    ClickAction::ToggleHideWinTaskbar => {
                        state.settings.hide_windows_taskbar = !state.settings.hide_windows_taskbar;
                        state.sync_settings(hwnd);
                    }
                    ClickAction::FontScaleDown => {
                        state.settings.resize_text(-1);
                        state.sync_settings(hwnd);
                        state.clamp_scroll();
                    }
                    ClickAction::FontScaleUp => {
                        state.settings.resize_text(1);
                        state.sync_settings(hwnd);
                        state.clamp_scroll();
                    }
                    ClickAction::IconScaleDown => {
                        state.settings.icon_scale = (state.settings.icon_scale - 0.10).clamp(0.85, 1.65);
                        state.sync_settings(hwnd);
                        state.clamp_scroll();
                    }
                    ClickAction::IconScaleUp => {
                        state.settings.icon_scale = (state.settings.icon_scale + 0.10).clamp(0.85, 1.65);
                        state.sync_settings(hwnd);
                        state.clamp_scroll();
                    }
                    ClickAction::ToggleShowHidden => {
                        state.settings.show_hidden = !state.settings.show_hidden;
                        state.settings.save();
                        let q = state.search_query.clone();
                        let sh = state.settings.show_hidden;
                        state.pane_mut().apply_filter(&q, sh);
                        state.refresh_inspector();
                        state.show_toast(hwnd, if sh { crate::lang::t("Скрытые файлы: Показаны","Hidden files shown") } else { crate::lang::t("Скрытые файлы: Скрыты","Hidden files hidden") });
                    }
                    ClickAction::TaskbarOpacityDown => {
                        // Decreasing transparency ("−") makes the taskbar more opaque
                        state.settings.taskbar_opacity = ((state.settings.taskbar_opacity * 10.0).round() / 10.0 + 0.10).clamp(0.0, 1.0);
                        state.sync_settings(hwnd);
                    }
                    ClickAction::TaskbarOpacityUp => {
                        // Increasing transparency ("+") makes the taskbar more see-through (wallpaper visible)
                        state.settings.taskbar_opacity = ((state.settings.taskbar_opacity * 10.0).round() / 10.0 - 0.10).clamp(0.0, 1.0);
                        state.sync_settings(hwnd);
                    }
                    ClickAction::ToggleWidgetCpuRam => {
                        state.settings.widget_cpu_ram = !state.settings.widget_cpu_ram;
                        state.sync_settings(hwnd);
                    }
                    ClickAction::ToggleWidgetMedia => {
                        state.settings.widget_media = !state.settings.widget_media;
                        state.sync_settings(hwnd);
                    }
                    ClickAction::ToggleMediaOnlyPatefon => {
                        state.settings.media_only_patefon = !state.settings.media_only_patefon;
                        crate::sys_controls::set_media_only_patefon(state.settings.media_only_patefon);
                        state.sync_settings(hwnd);
                        state.show_toast(
                            hwnd,
                            if state.settings.media_only_patefon {
                                crate::lang::t("Медиа-виджет привязан только к Патефону","Patefon only")
                            } else {
                                crate::lang::t("Медиа-виджет: все аудиоплееры","All audio players")
                            },
                        );
                    }
                    ClickAction::ToggleWidgetWeather => {
                        state.settings.widget_weather = !state.settings.widget_weather;
                        state.sync_settings(hwnd);
                    }
                    ClickAction::RecordLayoutHotkey => {
                        state.recording_hotkey = Some(1);
                        set_hotkey_recording(true);
                        state.show_toast(hwnd, "Нажмите любую клавишу/комбинацию для смены языка (Esc = сброс)");
                    }
                    ClickAction::RecordPuntoHotkey => {
                        state.recording_hotkey = Some(2);
                        set_hotkey_recording(true);
                        state.show_toast(hwnd, "Нажмите любую клавишу/комбинацию для перевода Punto (Esc = сброс)");
                    }
                    ClickAction::RecordShotHotkey => {
                        state.recording_hotkey = Some(3);
                        set_hotkey_recording(true);
                        state.show_toast(hwnd, "Нажмите любую клавишу/комбинацию для скриншота области (например Ctrl+Q, Esc = сброс)");
                    }
                    ClickAction::TogglePuntoAuto => {
                        state.settings.punto_auto = !state.settings.punto_auto;
                        set_punto_auto_enabled(state.settings.punto_auto);
                        state.sync_settings(hwnd);
                    }
                    ClickAction::SortBy(col) => {
                        if state.sort_col == col {
                            state.sort_asc = !state.sort_asc;
                        } else {
                            state.sort_col = col;
                            state.sort_asc = true;
                        }
                        let sc = state.sort_col;
                        let sa = state.sort_asc;
                        let cur_p = state.pane().listing.current_path.clone();
                        state.settings.set_sort_for_path(&cur_p, sc, sa);
                        state.settings.save();
                        let view = state.settings.folder(&cur_p);
                        state.pane_mut().sort_preserving_selection(sc, sa, view);
                        state.refresh_inspector();
                    }
                    ClickAction::CheckOrApplyUpdate => {
                        if state.pending_release.is_some() {
                            state.start_update_download(hwnd);
                        } else {
                            state.start_update_check(hwnd, false);
                        }
                    }
                    ClickAction::RelaunchAsAdmin => {
                        if crate::sys_controls::is_process_elevated() {
                            state.show_toast(hwnd, crate::lang::t("Rust Shell уже работает от имени Администратора","Already running as administrator"));
                        } else {
                            let _ = (state,);
                            trigger_relaunch_admin_from_taskbar(hwnd);
                            return LRESULT(0);
                        }
                    }
                    ClickAction::RollbackShell => {
                        rollback_shell();
                        state.force_exit = true;
                        let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                        return LRESULT(0);
                    }
                    ClickAction::CancelFileOp => {
                        if let Some(ref op) = state.active_file_op {
                            op.progress.cancel.store(true, Ordering::Relaxed);
                            op.progress.set_current(crate::lang::t("отмена…","cancelling…"));
                        }
                    }
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            if !state.settings_open && state.context_menu.is_none() && state.prompt.is_none() {
                let phys_x = (lparam.0 & 0xFFFF) as i16 as f32;
                let phys_y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
                let lx = phys_x / state.scale();
                let ly = phys_y / state.scale();
                if state.sidebar_hit(lx,ly){
                    state.settings.sidebar_width=SIDEBAR_W as u16;
                    state.settings.save();
                    let _=InvalidateRect(hwnd,None,false);
                    return LRESULT(0);
                }
                for h in state.hits.iter().rev() {
                    if h.contains(lx, ly) {
                        match h.action {
                            ClickAction::SelectEntry { pane, visible_idx } => {
                                state.focus_pane(pane, false);
                                state.pane_mut().select_single(visible_idx);
                                state.activate_selected(hwnd);
                                let _ = InvalidateRect(hwnd, None, false);
                            }
                            ClickAction::FocusPaneBody(pane) => {
                                // Double-click on empty folder whitespace -> Go Up (or Ctrl + Double-Click -> Drive Root!)
                                let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                                if ctrl {
                                    state.go_root_pane(pane);
                                } else {
                                    state.go_up_pane(pane);
                                }
                                let _ = InvalidateRect(hwnd, None, false);
                            }
                            _ => {}
                        }
                        break;
                    }
                }
            }
            LRESULT(0)
        }
        WM_CHAR => {
            let ch_code = wparam.0 as u32;
            if let Some(ref mut pr) = state.prompt {
                if ch_code == 8 {
                    pr.input.pop();
                    let _ = InvalidateRect(hwnd, None, false);
                } else if ch_code >= 32 {
                    if let Some(ch) = char::from_u32(ch_code) {
                        if !ch.is_control() && (!matches!(pr.kind,PromptKind::DriveName(_)) || pr.input.chars().count()<64) {
                            pr.input.push(ch);
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                }
                return LRESULT(0);
            }

            if state.search_focused && !state.settings_open {
                let sh = state.settings.show_hidden;
                if ch_code == 8 {
                    state.search_query.pop();
                    let q = state.search_query.clone();
                    state.pane_mut().apply_filter(&q, sh);
                    state.refresh_inspector();
                    let _ = InvalidateRect(hwnd, None, false);
                } else if ch_code >= 32 {
                    if let Some(ch) = char::from_u32(ch_code) {
                        if !ch.is_control() {
                            state.search_query.push(ch);
                            let q = state.search_query.clone();
                            state.pane_mut().apply_filter(&q, sh);
                            state.refresh_inspector();
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam.0 as u16;
            let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
            let alt = (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;

            if let Some(slot) = state.recording_hotkey {
                // Ignore pure modifier presses until the actual key is pressed
                if matches!(vk, 0x10 | 0x11 | 0x12 | 0xA0..=0xA5 | 0x5B | 0x5C) {
                    return LRESULT(0);
                }
                state.recording_hotkey = None;
                set_hotkey_recording(false);
                let mods: u32 = (if ctrl { 1 } else { 0 })
                    | (if alt { 2 } else { 0 })
                    | (if shift { 4 } else { 0 });
                if vk == VK_ESCAPE.0 {
                    if slot == 1 {
                        state.settings.layout_hotkey_mods = 0;
                        state.settings.layout_hotkey_vk = 0;
                        state.show_toast(hwnd, crate::lang::t("Смена языка сброшена на стандарт (Win+Space)","Layout reset to Win+Space"));
                    } else if slot == 2 {
                        state.settings.punto_hotkey_mods = 0;
                        state.settings.punto_hotkey_vk = 0x13;
                        state.show_toast(hwnd, crate::lang::t("Клавиша Punto сброшена на Pause","Punto reset to Pause"));
                    } else {
                        state.settings.shot_hotkey_mods = 0;
                        state.settings.shot_hotkey_vk = 0x2C;
                        state.show_toast(hwnd, crate::lang::t("Клавиша скриншота сброшена на PrintScreen","Capture reset to PrintScreen"));
                    }
                } else if slot == 1 {
                    state.settings.layout_hotkey_mods = mods;
                    state.settings.layout_hotkey_vk = vk as u32;
                    let lbl = format_hotkey_label(mods, vk as u32, "Win+Space");
                    state.show_toast(hwnd, format!("Клавиша смены языка: {}", lbl));
                } else if slot == 2 {
                    state.settings.punto_hotkey_mods = mods;
                    state.settings.punto_hotkey_vk = vk as u32;
                    let lbl = format_hotkey_label(mods, vk as u32, "Pause");
                    state.show_toast(hwnd, format!("Клавиша Punto: {}", lbl));
                } else {
                    state.settings.shot_hotkey_mods = mods;
                    state.settings.shot_hotkey_vk = vk as u32;
                    let lbl = format_hotkey_label(mods, vk as u32, "PrtSc");
                    state.show_toast(hwnd, format!("Клавиша скриншота области: {}", lbl));
                }
                ensure_all_hotkeys(hwnd, &state.settings, &mut state.hotkeys, true);
                state.sync_settings(hwnd);
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }
            if msg == WM_SYSKEYDOWN {
                if alt && !state.settings_open && state.prompt.is_none() {
                    if vk == VK_LEFT.0 {
                        state.go_back();
                        let _ = InvalidateRect(hwnd, None, false);
                        return LRESULT(0);
                    } else if vk == VK_RIGHT.0 {
                        state.go_forward();
                        let _ = InvalidateRect(hwnd, None, false);
                        return LRESULT(0);
                    } else if vk == VK_UP.0 {
                        state.go_up();
                        let _ = InvalidateRect(hwnd, None, false);
                        return LRESULT(0);
                    } else if vk == VK_RETURN.0 {
                        state.execute_context_action(hwnd, ContextAction::Properties);
                        return LRESULT(0);
                    }
                }
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }

            if state.prompt.is_some() {
                if vk==VK_TAB.0 {
                    if let Some(p)=state.prompt.as_ref().filter(|p|matches!(p.kind,PromptKind::Path)){
                        address::complete(hwnd,state.pane().saved_path.clone(),p.input.clone());
                    }
                } else if vk == VK_ESCAPE.0 {
                    state.prompt = None;
                    let _ = InvalidateRect(hwnd, None, false);
                } else if vk == VK_RETURN.0 {
                    state.confirm_prompt(hwnd);
                    let _ = InvalidateRect(hwnd, None, false);
                } else if ctrl && vk == VK_V.0 {
                    if let Some(clip) = clipboard_get_text(hwnd) {
                        if let Some(ref mut pr) = state.prompt {
                            if matches!(pr.kind,PromptKind::Path) && (std::path::Path::new(clip.trim().trim_matches('"')).is_absolute() || network::browse_target(&clip).is_some()){pr.input.clear();}
                            if matches!(pr.kind,PromptKind::DriveName(_)){
                                pr.input.extend(clip.chars().filter(|c|!c.is_control()).take(64usize.saturating_sub(pr.input.chars().count())));
                            }else{pr.input.push_str(&clip);}
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                } else if ctrl && vk == VK_C.0 {
                    if let Some(ref pr) = state.prompt {
                        let _ = clipboard_set_text(hwnd, &pr.input);
                    }
                } else if (ctrl && vk == VK_BACK.0) || vk == VK_DELETE.0 {
                    if let Some(ref mut pr) = state.prompt {
                        pr.input.clear();
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
                return LRESULT(0);
            }

            if vk == VK_ESCAPE.0 {
                if state.context_menu.is_some() {
                    state.context_menu = None;
                } else if state.settings_open {
                    state.settings_open = false;
                    state.recording_hotkey = None;
                    set_hotkey_recording(false);
                } else if state.search_focused || !state.search_query.is_empty() {
                    state.search_focused = false;
                    state.search_query.clear();
                    let sh = state.settings.show_hidden;
                    state.pane_mut().apply_filter("", sh);
                    state.refresh_inspector();
                }
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }

            if state.context_menu.is_some(){state.context_menu=None;let _=InvalidateRect(hwnd,None,false);}
            if ctrl && !shift && vk == VK_F.0 {
                state.search_focused = true;
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }

            if state.search_focused && vk != VK_RETURN.0 && vk != VK_DOWN.0 && vk != VK_UP.0 {
                if ctrl && vk == VK_V.0 {
                    if let Some(clip) = clipboard_get_text(hwnd) {
                        state.search_query.push_str(&clip);
                        let q = state.search_query.clone();
                        let sh = state.settings.show_hidden;
                        state.pane_mut().apply_filter(&q, sh);
                        state.refresh_inspector();
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                } else if (ctrl && vk == VK_BACK.0) || vk == VK_DELETE.0 {
                    state.search_query.clear();
                    let sh = state.settings.show_hidden;
                    state.pane_mut().apply_filter("", sh);
                    state.refresh_inspector();
                    let _ = InvalidateRect(hwnd, None, false);
                }
                return LRESULT(0);
            }

            dispatch_command(state,hwnd,vk,ctrl,shift,alt,lparam,false)
        }
        WM_DESTROY => {

            let _=windows::Win32::System::DataExchange::RemoveClipboardFormatListener(hwnd);
            network::ftp::shutdown();
            drop(state.drop_registration.take());
            let _ = KillTimer(hwnd, TIMER_HOTKEY_WATCHDOG);
            let _ = KillTimer(hwnd, TIMER_SETTLE);
            let _ = KillTimer(hwnd, TIMER_SUSPEND);
            let _ = KillTimer(hwnd, TIMER_SHOT_IDLE);
            let _ = KillTimer(hwnd, TIMER_TOAST_CLEAR);
            let _ = KillTimer(hwnd, TIMER_AUTO_UPDATE);
            let _ = KillTimer(hwnd, TIMER_DIR_RELOAD);
            let _ = KillTimer(hwnd, TIMER_DESKTOP_ICONS_RESTORE);
            let _ = KillTimer(hwnd, TIMER_LOADING_ANIM);
            let _ = KillTimer(hwnd, TIMER_FILE_OP_UI);
            if let Some(ref op) = state.active_file_op {
                op.progress.cancel.store(true, Ordering::Relaxed);
            }
            state.watch_gen.fetch_add(1, Ordering::SeqCst);
            set_hotkey_recording(false);
            uninstall_punto_hook();
            unregister_all_hotkeys(hwnd, &mut state.hotkeys);
            if state.settings.hide_windows_taskbar && !state.force_exit {
                set_windows_taskbar_visible(true);
            }
            destroy_desktop_widgets(&state.desktop_widgets);
            if !state.settings_hwnd.0.is_null() {
                let _ = DestroyWindow(state.settings_hwnd);
            }
            if !state.taskbar_hwnd.0.is_null() {
                let _ = DestroyWindow(state.taskbar_hwnd);
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = Box::from_raw(ptr);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn dispatch_command(state:&mut AppState, hwnd:HWND, vk:u16,ctrl:bool,shift:bool,alt:bool,lparam:LPARAM,from_menu:bool)->LRESULT{
            // Standard File Manager Hotkeys!
            if ctrl&&shift&&vk==0x55{state.maintenance(hwnd);let _=InvalidateRect(hwnd,None,false);return LRESULT(0);}
            if ctrl&&shift&&vk==0x4F{state.integrations(hwnd);let _=InvalidateRect(hwnd,None,false);return LRESULT(0);}
            if ctrl&&shift&&vk==0x49{state.disk_menu(hwnd);return LRESULT(0);}
            if ctrl&&shift&&vk==0x59{state.shelf_menu(hwnd);let _=InvalidateRect(hwnd,None,false);return LRESULT(0);}
            if ctrl&&shift&&vk==0x46{state.control_menu(hwnd);return LRESULT(0);}
            let vk=if !from_menu && ctrl && shift && !alt{
                state.settings.shortcuts.bytes().position(|k|k as u16==vk).map_or(vk,|i|b"ABCDEGHLPRSTV"[i] as u16)
            }else{vk};
            if ctrl && shift && vk==0x4B {
                state.bind_launcher(hwnd);
                return LRESULT(0);
            }
            if ctrl && !shift && vk==0x4B {
                let _=std::env::current_exe().and_then(|exe|std::process::Command::new(exe).arg("--launcher").spawn());
                return LRESULT(0);
            }
            if ctrl && shift && vk==0x41{state.actions(hwnd);let _=InvalidateRect(hwnd,None,false);return LRESULT(0);}
            if ctrl && vk==0x51 {state.queue_menu(hwnd);let _=InvalidateRect(hwnd,None,false);return LRESULT(0);}
            if ctrl && shift && matches!(vk,0x42|0x44) {
                let create=vk==0x44;
                state.prompt=Some(PromptState{kind:PromptKind::Batch(create),title:if create{crate::lang::t("Папки · разделяйте точкой с запятой","Folders · separate with semicolons")}else{"{name}-{n}  ·  старое=>новое  ·  re:шаблон=>замена"},input:String::new()});
                let _=InvalidateRect(hwnd,None,false);return LRESULT(0);
            }
            if ctrl && shift && vk==0x47 {state.organize(hwnd);let _=InvalidateRect(hwnd,None,false);return LRESULT(0);}
            if ctrl && shift && vk==0x53 {state.space_menu(hwnd);let _=InvalidateRect(hwnd,None,false);return LRESULT(0);}
            if ctrl && shift && vk==0x56 {
                state.folder_menu(hwnd);let _=InvalidateRect(hwnd,None,false);return LRESULT(0);
            }
            if ctrl && !shift && vk==0x4C{
                let path=&state.pane().saved_path;
                let input=if is_this_pc_path(path){String::new()}else{format!("{}\\",path.display().to_string().trim_end_matches('\\'))};
                state.prompt=Some(PromptState{kind:PromptKind::Path,title:crate::lang::t("Путь · Tab дополнить · Del очистить","Path · Tab complete · Del clear"),input});
                let _=InvalidateRect(hwnd,None,false);
                return LRESULT(0);
            }
            if ctrl && shift && vk==0x50 {
                if lparam.0 & (1<<30)==0 && !address::terminal(&state.pane().saved_path){
                    state.show_toast(hwnd,crate::lang::t("Не удалось открыть PowerShell в этой папке","Cannot open PowerShell here"));
                }
                return LRESULT(0);
            }
            if ctrl && shift && (vk==VK_T.0 || vk==VK_H.0) {
                if lparam.0 & (1<<30)==0 {
                    if vk==VK_T.0 {state.reopen(hwnd)} else {state.show_visits(hwnd)}
                    let _=InvalidateRect(hwnd,None,false);
                }
                return LRESULT(0);
            }
            if ctrl && shift && matches!(vk,0x45|0x52){
                if lparam.0 & (1<<30)==0 {
                    let msg=if vk==0x45{
                        state.settings.hide_known_extensions^=true;
                        if state.settings.hide_known_extensions{crate::lang::t("Скрыты расширения документов и медиа","Document and media extensions hidden")}else{crate::lang::t("Показаны все расширения","All extensions visible")}
                    }else{
                        state.settings.mark_recent^=true;
                        if state.settings.mark_recent{crate::lang::t("Подсвечены изменения за 24 часа","Changes in last 24h highlighted")}else{crate::lang::t("Подсветка изменений отключена","Highlighting off")}
                    };
                    state.settings.save();
                    state.show_toast(hwnd,msg);
                    let _=InvalidateRect(hwnd,None,false);
                }
                return LRESULT(0);
            }
            if ctrl && shift && matches!(vk,0x43|0x4C){
                let items=state.selected_paths();
                if !items.is_empty() && clipboard_set_text(hwnd,&crate::preview::links(&items,vk==0x4C)){
                    state.show_toast(hwnd,if vk==0x4C{crate::lang::t("Ссылки Markdown скопированы","Markdown links copied")}else{crate::lang::t("Пути в кавычках скопированы","Quoted paths copied")});
                }
                return LRESULT(0);
            }
            if vk==32 && ctrl {
                let items=state.selected_paths();
                if !items.is_empty() && lparam.0 & (1<<30)==0 {
                    state.launch_bg_file_op(hwnd,crate::lang::t("Подсчёт размера","Calculating size"),true,true,move |op_id,prog|AsyncFileOpOutcome{
                        op_id,toast_msg:Some(crate::preview::sizes(&items,&prog)),clipboard_text:None,clear_clipboard_hdrop:None,
                        reload_active:false,reload_other_pane:None,refresh_drives:false,
                    });
                }
                return LRESULT(0);
            }
            if vk==32 && !ctrl {
                if lparam.0 & (1<<30) == 0 {
                    let p=state.pane();
                    if !p.in_benchmark && !is_this_pc_path(&p.listing.current_path) {
                        if let Some(i)=p.selected_vis.filter(|&i|i<p.visible_indices.len()){
                            let start=i.saturating_sub(250);
                            let paths=p.visible_indices.iter().skip(start).take(501).map(|&ei|p.listing.current_path.join(p.listing.name_of(&p.listing.entries[ei]))).collect();
                            if crate::preview::launch(paths,i-start).is_err(){state.show_toast(hwnd,crate::lang::t("Не удалось открыть просмотр","Preview unavailable"))}
                        }
                    }
                }
                return LRESULT(0);
            }
            if ctrl && vk==0x4A {
                let info=windows::core::HSTRING::from(crate::history::summary());
                MessageBoxW(hwnd,&info,crate::lang::wide(w!("Файловые операции"),w!("File operations")),MB_OK|MB_ICONINFORMATION);
                return LRESULT(0);
            }
            if ctrl && matches!(vk,0x5A|0x59){
                let redo=vk==0x59;
                state.launch_bg_file_op(hwnd,if redo{crate::lang::t("Повтор","Redo")}else{crate::lang::t("Отмена","Cancel")},true,false,move |op_id,_|AsyncFileOpOutcome{
                    op_id,toast_msg:Some(crate::history::replay(redo)),clipboard_text:None,clear_clipboard_hdrop:None,
                    reload_active:true,reload_other_pane:None,refresh_drives:false,
                });
                return LRESULT(0);
            }
            if ctrl && matches!(vk,0x4D|0x49) {
                state.execute_context_action(hwnd,if vk==0x4D{ContextAction::Mask}else{ContextAction::Invert});
                let _=InvalidateRect(hwnd,None,false);
                return LRESULT(0);
            }
            if ctrl && vk == VK_A.0 {
                let p = state.pane_mut();
                p.select_all();
                let cnt = p.selected_set.len();
                state.show_toast(hwnd, format!("Выделено объектов: {}", cnt));
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }
            if ctrl && vk == VK_C.0 {
                state.execute_context_action(hwnd, if shift { ContextAction::CopyPath } else { ContextAction::Copy });
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }
            if ctrl && vk == VK_X.0 {
                state.execute_context_action(hwnd, ContextAction::Cut);
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }
            if ctrl && vk == VK_V.0 {
                // In dual-pane mode, hovering over Left or Right pane (even an empty folder without clicking!)
                // automatically focuses that pane and pastes directly into it!
                if let Some(hov_pane) = state.dual_pane_under_cursor(hwnd) {
                    state.focus_pane(hov_pane, false);
                }
                state.execute_context_action(hwnd, ContextAction::Paste);
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }
            if ctrl && vk == VK_D.0 {
                state.execute_context_action(hwnd, ContextAction::Duplicate);
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }
            if ctrl && vk == VK_H.0 {
                state.settings.show_hidden = !state.settings.show_hidden;
                state.settings.save();
                let q = state.search_query.clone();
                let sh = state.settings.show_hidden;
                state.pane_mut().apply_filter(&q, sh);
                state.refresh_inspector();
                state.show_toast(hwnd, if sh { crate::lang::t("Скрытые файлы: Показаны","Hidden files shown") } else { crate::lang::t("Скрытые файлы: Скрыты","Hidden files hidden") });
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }
            if ctrl && vk == 0xDC {
                // Ctrl + \ (VK_OEM_5) -> jump directly to drive root (e.g. F:\)
                if let Some(hov_pane) = state.dual_pane_under_cursor(hwnd) {
                    state.go_root_pane(hov_pane);
                } else {
                    state.go_root();
                }
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }
            if ctrl && vk == VK_N.0 {
                if let Some(hov_pane) = state.dual_pane_under_cursor(hwnd) {
                    state.focus_pane(hov_pane, false);
                }
                state.execute_context_action(hwnd, ContextAction::NewFolder);
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }
            if vk == VK_DELETE.0 {
                state.execute_context_action(
                    hwnd,
                    if shift { ContextAction::DeletePermanent } else { ContextAction::Trash },
                );
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }
            if vk == VK_F2.0 && !ctrl {
                state.execute_context_action(hwnd, ContextAction::Rename);
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }
            if vk == VK_F5.0 || (vk == VK_F6.0 && state.settings.dual_pane) {
                if state.settings.dual_pane {
                    state.transfer_to_other(hwnd, vk == VK_F6.0);
                } else {
                    state.execute_context_action(hwnd, ContextAction::Refresh);
                }
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }
            if alt && vk == VK_RETURN.0 {
                state.execute_context_action(hwnd, ContextAction::Properties);
                return LRESULT(0);
            }

            let total = if is_this_pc_path(&state.pane().listing.current_path) {
                state.this_pc_total_items()
            } else {
                state.pane().visible_indices.len()
            };

            if ctrl && vk == VK_OEM_COMMA.0 {
                state.settings_open = false;
                state.ensure_settings();
                sync_settings_window(
                    state.settings_hwnd,
                    &state.settings,
                    &state.update_label,
                    state.pending_release.is_some(),
                );
                toggle_settings_window(state.settings_hwnd);
            } else if ctrl && (vk == VK_OEM_PLUS.0 || vk == VK_ADD.0) {
                state.settings.resize_text(1);
                state.sync_settings(hwnd);
                state.clamp_scroll();
                state.show_toast(hwnd, format!("{} · {} px", crate::settings::EXPLORER_FONTS[state.settings.explorer_font as usize], state.settings.explorer_size()));
            } else if ctrl && (vk == VK_OEM_MINUS.0 || vk == VK_SUBTRACT.0) {
                state.settings.resize_text(-1);
                state.sync_settings(hwnd);
                state.clamp_scroll();
                state.show_toast(hwnd, format!("{} · {} px", crate::settings::EXPLORER_FONTS[state.settings.explorer_font as usize], state.settings.explorer_size()));
            } else if ctrl && (vk == VK_0.0 || vk == VK_NUMPAD0.0) {
                state.settings.resize_text(0);
                state.sync_settings(hwnd);
                state.clamp_scroll();
                state.show_toast(hwnd, format!("{} · {} px", crate::lang::t("Размер по умолчанию","Default size"),state.settings.explorer_size()));
            } else if ctrl && vk == VK_T.0 {
                let p = PathBuf::from(THIS_PC_SENTINEL);
                let sh = state.settings.show_hidden;
                state.tabs.push(TabState::new(p.clone(), sh));
                state.active_tab = state.tabs.len() - 1;
                state.ensure_visible_panes_started();
                state.start_dir_watcher(p);
                state.refresh_inspector();
            } else if ctrl && vk == VK_W.0 {
                if state.tabs.len() > 1 {
                    if state.tab().pinned{state.show_toast(hwnd,crate::lang::t("Вкладка закреплена","Tab pinned"));return LRESULT(0)}
                    state.close_at(state.active_tab);
                    if state.active_tab >= state.tabs.len() {
                        state.active_tab = state.tabs.len() - 1;
                    }
                    state.ensure_visible_panes_started();
                    state.sync_active_drive_prefs();
                    if !state.pane().loading {
                        let wp = state.pane().saved_path.clone();
                        state.start_dir_watcher(wp);
                    }
                    state.refresh_inspector();
                }
            } else if vk == VK_TAB.0 && state.settings.dual_pane {
                state.tab_mut().active_pane = 1 - state.tab().active_pane;
                state.sync_active_drive_prefs();
                let wp = state.pane().saved_path.clone();
                state.start_dir_watcher(wp);
                state.refresh_inspector();
            } else if vk == VK_F1.0 {
                state.settings.backdrop = state.settings.backdrop.next();
                state.sync_settings(hwnd);
            } else if vk == VK_F3.0 {
                state.settings.theme = state.settings.theme.next();
                state.sync_settings(hwnd);
            } else if ctrl && vk == VK_F2.0 {
                if state.pane().in_benchmark {
                    let p = state.pane().saved_path.clone();
                    state.navigate_active(p, false);
                } else {
                    let p = state.pane_mut();
                    p.in_benchmark = true;
                    p.listing = DirListing::load_benchmark(50_000);
                    p.apply_filter("", true);
                    state.refresh_inspector();
                }
            } else if vk == VK_BACK.0 {
                state.go_up();
            } else if vk == VK_RETURN.0 {
                state.search_focused = false;
                state.activate_selected(hwnd);
            } else if vk == VK_DOWN.0 && total > 0 {
                let p_idx = state.active_pane_idx();
                let step = state.multi_cols_for_pane(p_idx);
                let next = state.pane().selected_vis.map(|i| (i + step).min(total - 1)).unwrap_or(0);
                if shift && !is_this_pc_path(&state.pane().listing.current_path) {
                    let cur = state.pane().selected_vis.unwrap_or(0);
                    let p = state.pane_mut();
                    for idx in cur.min(next)..=cur.max(next) {
                        p.selected_set.insert(idx);
                    }
                    p.selected_vis = Some(next);
                } else {
                    state.pane_mut().select_single(next);
                }
                state.ensure_visible(next);
                state.refresh_inspector();
            } else if vk == VK_UP.0 && total > 0 {
                let p_idx = state.active_pane_idx();
                let step = state.multi_cols_for_pane(p_idx);
                let prev = state.pane().selected_vis.map(|i| i.saturating_sub(step)).unwrap_or(0);
                if shift && !is_this_pc_path(&state.pane().listing.current_path) {
                    let cur = state.pane().selected_vis.unwrap_or(0);
                    let p = state.pane_mut();
                    for idx in cur.min(prev)..=cur.max(prev) {
                        p.selected_set.insert(idx);
                    }
                    p.selected_vis = Some(prev);
                } else {
                    state.pane_mut().select_single(prev);
                }
                state.ensure_visible(prev);
                state.refresh_inspector();
            } else if vk == VK_RIGHT.0 && total > 0 && state.multi_cols_for_pane(state.active_pane_idx()) > 1 {
                let next = state.pane().selected_vis.map(|i| (i + 1).min(total - 1)).unwrap_or(0);
                state.pane_mut().select_single(next);
                state.ensure_visible(next);
                state.refresh_inspector();
            } else if vk == VK_LEFT.0 && total > 0 && state.multi_cols_for_pane(state.active_pane_idx()) > 1 {
                let prev = state.pane().selected_vis.map(|i| i.saturating_sub(1)).unwrap_or(0);
                state.pane_mut().select_single(prev);
                state.ensure_visible(prev);
                state.refresh_inspector();
            } else if vk == VK_NEXT.0 && total > 0 {
                let next = state.pane().selected_vis.map(|i| (i + 18).min(total - 1)).unwrap_or(0);
                state.pane_mut().select_single(next);
                state.ensure_visible(next);
                state.refresh_inspector();
            } else if vk == VK_PRIOR.0 && total > 0 {
                let prev = state.pane().selected_vis.map(|i| i.saturating_sub(18)).unwrap_or(0);
                state.pane_mut().select_single(prev);
                state.ensure_visible(prev);
                state.refresh_inspector();
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }


fn exited_child_for_target(cur_path: &Path, target_path: &Path) -> Option<String> {
    if is_this_pc_path(cur_path) || is_this_pc_path(target_path) || cur_path == target_path {
        return None;
    }
    let rel = cur_path.strip_prefix(target_path).ok()?;
    for comp in rel.components() {
        if let std::path::Component::Normal(os) = comp {
            let s = os.to_string_lossy().into_owned();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

fn dual_pane_index_for_x(c_left: f32, c_right: f32, dual_split: f32, lx: f32) -> Option<usize> {
    if lx < c_left || lx > c_right {
        return None;
    }
    let split = dual_split.clamp(0.24, 0.76);
    let mid = c_left + (c_right - c_left) * split;
    if (lx - mid).abs() <= 5.0 {
        return None;
    }
    Some(if lx < mid { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_from_selected_text_preserves_group_and_click_modifiers() {
        let mut p = PaneState::new_placeholder(PathBuf::from(r"K:\Downloads"), true);
        p.click_row(0, false, false);
        p.click_row(4, false, true);
        for idx in 0..5 {
            assert_eq!(p.drag_selection(idx, false), (true, true));
        }
        assert_eq!(p.drag_selection(5, false), (false, false));
        assert_eq!(p.drag_selection(5, true), (false, true));
        assert_eq!(p.selected_set.len(), 5);
        p.click_row(3, true, false);
        assert_eq!(p.selected_set.len(), 4);
        p.click_row(2, false, false);
        assert_eq!(p.selected_set.len(), 1);
        assert_eq!(p.drag_selection(2, false), (true, true));
    }

    #[test]
    fn dual_pane_hit_mapping_distinguishes_left_right_splitter_and_margins() {
        // Content area 206..1180 with 50% split -> mid = 693.0
        assert_eq!(dual_pane_index_for_x(206.0, 1180.0, 0.50, 120.0), None); // sidebar
        assert_eq!(dual_pane_index_for_x(206.0, 1180.0, 0.50, 350.0), Some(0)); // left empty pane
        assert_eq!(dual_pane_index_for_x(206.0, 1180.0, 0.50, 693.0), None); // splitter grip
        assert_eq!(dual_pane_index_for_x(206.0, 1180.0, 0.50, 920.0), Some(1)); // right pane
        assert_eq!(dual_pane_index_for_x(206.0, 1180.0, 0.50, 1250.0), None); // inspector
    }

    #[test]
    fn hybrid_navigation_breadcrumbs_root_and_exited_folder_memory_work() {
        let deep = PathBuf::from(r"F:\buhlo\data\logs");
        assert_eq!(drive_root_of_path(&deep), Some(PathBuf::from(r"F:\")));
        assert!(!is_at_drive_root(&deep));
        assert!(is_at_drive_root(Path::new(r"F:\")));

        let crumbs = split_path_breadcrumbs(&deep);
        assert_eq!(crumbs.len(), 4);
        assert_eq!(crumbs[0], ("F:".to_string(), PathBuf::from(r"F:\")));
        assert_eq!(crumbs[1], ("buhlo".to_string(), PathBuf::from(r"F:\buhlo")));
        assert_eq!(
            crumbs[2],
            ("data".to_string(), PathBuf::from(r"F:\buhlo\data"))
        );
        assert_eq!(
            crumbs[3],
            ("logs".to_string(), PathBuf::from(r"F:\buhlo\data\logs"))
        );

        // Going Up 1 level remembers "logs"; jumping straight to Root F:\ remembers "buhlo"!
        assert_eq!(
            exited_child_for_target(&deep, Path::new(r"F:\buhlo\data")),
            Some("logs".to_string())
        );
        assert_eq!(
            exited_child_for_target(&deep, Path::new(r"F:\buhlo")),
            Some("data".to_string())
        );
        assert_eq!(
            exited_child_for_target(&deep, Path::new(r"F:\")),
            Some("buhlo".to_string())
        );
        assert_eq!(exited_child_for_target(Path::new(r"F:\buhlo"), &deep), None);
    }

    #[test]
    fn select_all_survives_navigation_in_other_pane_and_sort_on_return() {
        let mut tab = TabState::new(PathBuf::from("left"), true);
        for source in [0, 1] {
            tab.active_pane = source;
            let p = &mut tab.panes[source];
            p.listing = DirListing::load_benchmark(40);
            p.apply_filter("", true);
            p.select_single(3);
            p.select_all();
            tab.active_pane = 1 - source;
            let other = &mut tab.panes[tab.active_pane];
            other.listing = DirListing::load_benchmark(8);
            other.apply_filter("", true);
            other.select_single(5);
            for mode in [ViewMode::List, ViewMode::Tiles, ViewMode::Grid] {
                let inactive = tab.panes[source].render_data(tab.active_pane == source, mode);
                assert!(!inactive.active_pane);
                assert!((0..40).all(|i| inactive.is_selected(i)));
            }
            tab.active_pane = source;
            let p = &mut tab.panes[tab.active_pane];
            p.sort_preserving_selection(SortColumn::Size, false, None);
            assert_eq!(p.selected_set.len(),40);
            assert_eq!(p.listing.name_of(&p.listing.entries[p.visible_indices[p.selected_vis.unwrap()]]), "module_00003.rs");
            assert_eq!(tab.panes[1-source].selected_set, HashSet::from([5]));
        }
    }

    #[test]
    fn filtered_selection_tracks_files_across_pane_sorts() {
        let mut p = PaneState::new_placeholder(PathBuf::from("test"), true);
        p.listing = DirListing::load_benchmark(40);
        p.apply_filter("module_", true);
        p.select_single(1);
        p.click_row(4, true, false);
        let names = |p: &PaneState| p.selected_set.iter().map(|&vi|
            p.listing.name_of(&p.listing.entries[p.visible_indices[vi]]).to_owned()
        ).collect::<HashSet<_>>();
        let before = names(&p);
        p.sort_preserving_selection(SortColumn::Name, false, None);
        assert_eq!(names(&p),before);
        assert_eq!(p.visible_indices.len(),34);
        assert_eq!(p.listing.name_of(&p.listing.entries[p.visible_indices[p.selected_vis.unwrap()]]), "module_00005.rs");
    }

    #[test]
    fn idle_compaction_preserves_small_folder_and_focus() {
        let mut p = PaneState::new_placeholder(PathBuf::from("sample"), true);
        p.needs_initial_load = false;
        p.listing = DirListing::load_benchmark(128);
        p.apply_filter("", true);
        p.select_single(7);
        p.selected_set.reserve(16384);
        p.visible_indices.reserve(16384);
        p.listing.entries.reserve(16384);
        let before = p.listing.arena_bytes();
        p.suspend_large();
        assert!(!p.needs_initial_load);
        assert!(p.listing.arena_bytes() < before);
        assert_eq!(p.visible_indices.len(), 128);
        assert!(p.visible_indices.capacity() < 16384);
        assert!(p.selected_set.capacity() < 16384);
        assert_eq!(p.selected_set, HashSet::from([7]));
        assert_eq!(p.selected_vis, Some(7));
    }

    #[test]
    fn suspended_pane_restores_selection_by_name() {
        let mut p = PaneState::new_placeholder(PathBuf::from("sample"), true);
        p.needs_initial_load = false;
        p.listing = DirListing::load_benchmark(4096);
        p.apply_filter("", true);
        p.select_single(3);
        p.selected_set.insert(7);
        p.scroll_y = 123.;
        p.suspend_large();
        assert!(p.listing.entries.is_empty() && p.visible_indices.capacity() == 0);
        p.listing = DirListing::load_benchmark(4096);
        p.listing.entries.swap(3, 15);
        p.apply_filter("", true);
        p.restore_selection();
        assert_eq!(p.selected_vis, Some(15));
        assert_eq!(p.selected_set, HashSet::from([7, 15]));
        assert_eq!(p.scroll_y, 123.);
    }

    #[test]
    fn pane_reload_keeps_selected_vis_and_selected_set_in_sync() {
        let root = std::env::temp_dir().join(format!("rust_exp_pane_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), b"a").unwrap();
        std::fs::write(root.join("b.txt"), b"b").unwrap();
        std::fs::write(root.join("c.txt"), b"c").unwrap();

        let mut pane = PaneState::new(root.clone(), true);
        assert_eq!(pane.visible_indices.len(), 3);
        pane.select_single(2);
        assert_eq!(pane.selected_vis, Some(2));
        assert!(pane.selected_set.contains(&2));
        assert!(!pane.selected_set.contains(&0));

        // Reloading must preserve index 2 in BOTH `selected_vis` and `selected_set` (never leaving index 0 stale)
        pane.reload("", true, SortColumn::Name, true);
        assert_eq!(pane.selected_vis, Some(2));
        assert_eq!(pane.selected_set.len(), 1);
        assert!(pane.selected_set.contains(&2));
        assert!(!pane.selected_set.contains(&0));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn minimized_or_collapsed_pane_scrollbar_clamp_never_panics() {
        for phys_h in [0u32, 1, 120, 240, 280, 720] {
            let h = (phys_h as f32).max(240.0);
            let body_top = HEADER_TOTAL_H;
            let body_bot = h - STATUS_H;
            let list_top = body_top
                + PANE_DRIVE_BAR_H
                + PANE_CRUMB_BAR_H
                + COL_HEADER_H
                + PANE_UP_ROW_H
                + 2.0;
            let raw_avail_h = body_bot - list_top - 6.0;
            let avail_h = raw_avail_h.max(24.0);
            let content_h = 640.0_f32;
            assert!(avail_h >= 18.0);
            let thumb_h = ((avail_h / content_h) * avail_h).clamp(18.0, avail_h);
            assert!((18.0..=avail_h).contains(&thumb_h));
        }
    }
}
