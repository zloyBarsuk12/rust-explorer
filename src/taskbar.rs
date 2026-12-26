use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::PathBuf;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, InvalidateRect, MonitorFromWindow, ValidateRect, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::SystemInformation::{GetLocalTime, GetTickCount64};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::fan_control::{
    create_fan_popover, get_snapshot, toggle_fan_popover, update_fan_popover_settings,
};
use crate::icons::{
    detect_bgra32_badge_vs_bases, draw_file_icon, draw_folder_icon, draw_gamepad_icon,
    draw_gear_icon, draw_headset_icon, draw_keyboard_icon, draw_mouse_icon, draw_search_icon,
    draw_speaker_icon, draw_wifi_icon, hash_bgra32, hicon_overlay_to_d2d_bitmap,
    hicon_to_d2d_bitmap, hicon_to_d2d_bitmap_sized, render_hicon_bgra32, IconBgra32,
};
use crate::periph_battery::{get_periph_snapshot, trigger_periph_refresh, PeriphKind};
use crate::renderer::current_private_or_ws_mb;
use crate::settings::{AppSettings, TaskbarStyle, ThemeId};
use crate::sys_controls::*;
use crate::task_menu::{
    create_task_menu, show_task_menu, update_task_menu_settings, TmAction, TmItem,
};
use crate::tray_host::{
    canonical_app_family, destroy_tray_host, ensure_taskband_alive, get_overlay_description,
    get_overlay_description_by_exe, get_overlay_description_by_pid, get_overlay_icon,
    get_overlay_icon_by_exe, get_overlay_icon_by_pid, get_tray_icons, init_tray_host,
    notify_taskbar_button_created, send_tray_icon_click, set_tray_host_hide_windows_bar,
    take_pending_toast, TrayIconEntry, TrayIconSource, WM_APP_TRAY_REFRESH, WM_APP_TRAY_TOAST,
};
use crate::tray_popup::{
    build_background_tray_menu, create_tray_popup, destroy_aux_popups, hide_media_card,
    show_tray_toast, toggle_media_card, toggle_tray_popup, update_media_card_info,
    update_tray_popup_settings,
};
use crate::window::{
    cycle_theme_from_taskbar, navigate_from_taskbar, save_taskbar_layout_from_taskbar,
    toggle_settings_from_taskbar, trigger_rollback_from_taskbar,
};
use crate::wpn_badges::{map_primary_id_to_family, poll_wpn_notifications, WpnBadgeState};

#[derive(Clone)]
struct TaskGroup {
    primary_hwnd: HWND,
    pid: u32,
    exe_path: Option<PathBuf>,
    exe_path_low: String,
    exe_name_low: String,
    count: usize,
    title: String,
    windows: Vec<(HWND, String)>,
    active: bool,
    hicon: isize,
    hicon_small: isize,
    hicon_is_dynamic: bool,
    dynamic_icon_hicon: isize,
    dynamic_icon_hash: u64,
    unread_count: u32,
    has_window_icon_badge: bool,
    has_tray_alert: bool,
    is_self: bool,
}

const DIVIDER_SLOT_W: f32 = 16.0;
const SLOT_GAP: f32 = 6.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LiveSlot {
    SelfExplorer,
    Divider(u32),
    Pinned { path: String, path_low: String },
    Running { pid: u32, exe_low: String },
    GhostRun { exe_low: String },
}

impl LiveSlot {
    fn is_visible(&self) -> bool {
        !matches!(self, Self::GhostRun { .. })
    }

    fn slot_width(&self, item_w: f32) -> f32 {
        match self {
            Self::Divider(_) => DIVIDER_SLOT_W,
            _ => item_w,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum AnimKey {
    SelfExplorer,
    Divider(u32),
    Pinned(String),
    Pid(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DragTarget {
    SelfExplorer { hwnd: HWND },
    PinnedUnrunning { path: PathBuf, path_low: String },
    PinnedRunning { path_low: String, pid: u32, hwnd: HWND },
    Running { pid: u32, hwnd: HWND },
    Divider { id: u32 },
}

impl DragTarget {
    fn matches_slot(&self, slot: &LiveSlot) -> bool {
        match (self, slot) {
            (Self::SelfExplorer { .. }, LiveSlot::SelfExplorer) => true,
            (
                Self::PinnedUnrunning { path_low, .. } | Self::PinnedRunning { path_low, .. },
                LiveSlot::Pinned { path_low: s_low, .. },
            ) => path_low == s_low,
            (Self::Running { pid, .. }, LiveSlot::Running { pid: s_pid, .. }) => pid == s_pid,
            (Self::Divider { id }, LiveSlot::Divider(s_id)) => id == s_id,
            _ => false,
        }
    }
}

fn sfera_count(text: &str) -> Option<u32> {
    let text = text.trim();
    if matches!(text, "Сфера" | "Сфера — рабочее пространство") {
        return Some(0);
    }
    text.strip_prefix('(')
        .and_then(|s| s.strip_suffix(") Сфера"))
        .or_else(|| text.strip_prefix("Сфера — Непрочитанных сообщений: "))?
        .parse().ok()
}

fn is_messenger_exe_name(exe_low: &str) -> bool {
    exe_low == "sfera.exe"
        || exe_low.contains("bitrix")
        || exe_low.contains("bdisk")
        || exe_low.contains("telegram")
        || exe_low.contains("discord")
        || exe_low.contains("slack")
        || exe_low.contains("teams")
        || exe_low.contains("whatsapp")
        || exe_low.contains("viber")
        || exe_low.contains("mattermost")
        || exe_low.contains("element")
        || exe_low.contains("skype")
        || exe_low.contains("zulip")
        || exe_low.contains("rocket")
}

/// Parses an `ITaskbarList3::SetOverlayIcon` accessibility description (`WM_USER + 85` Global Atom)
/// into `(unread_count, has_alert)`. Unlike window titles, an overlay description of `"1"` or `"12"`
/// is explicitly a numeric unread counter!
pub(crate) fn parse_overlay_description_badge(desc: &str) -> (u32, bool) {
    let t = desc.trim();
    if t.is_empty() || t == "0" || t.eq_ignore_ascii_case("none") {
        return (0, false);
    }
    let bare = t.trim_end_matches('+');
    if let Ok(n) = bare.parse::<u32>() {
        if (1..=999).contains(&n) {
            return (n, true);
        }
    }
    let parsed = parse_unread_badge(t);
    if parsed > 0 {
        return (parsed, true);
    }
    (0, true)
}

/// Extracts unread message counter from window titles & multiline tray tooltips such as:
/// `(3) Битрикс24`, `Битрикс24 (3)`, `Битрикс24 (3) — В сети`, `(12) Telegram`, `[5] Slack`,
/// `Битрикс24 - Сообщений: 7`, `Битрикс24\nСообщений: 2\nУведомлений: 1` (-> 3),
/// `Непрочитанных: 5`, `2 непрочитанных сообщения`, `Чаты: 4`, `Unread: 4`.
pub(crate) fn parse_unread_badge(title: &str) -> u32 {
    let mut keyword_sum: u32 = 0;

    for raw_line in title.lines() {
        let t = raw_line.trim();
        if t.is_empty() {
            continue;
        }
        // 1. Leading "(N)" or "[N]"
        if let Some(rest) = t.strip_prefix('(').or_else(|| t.strip_prefix('[')) {
            let end_ch = if t.starts_with('(') { ')' } else { ']' };
            if let Some(idx) = rest.find(end_ch) {
                let num_s = rest[..idx].trim().trim_end_matches('+');
                if let Ok(n) = num_s.parse::<u32>() {
                    if (1..=999).contains(&n) {
                        return n;
                    }
                }
            }
        }
        // 2. Trailing "(N)" or "[N]"
        if t.ends_with(')') || t.ends_with(']') {
            let open_ch = if t.ends_with(')') { '(' } else { '[' };
            if let Some(pos) = t.rfind(open_ch) {
                let num_s = t[pos + 1..t.len() - 1].trim().trim_end_matches('+');
                if let Ok(n) = num_s.parse::<u32>() {
                    if (1..=999).contains(&n) {
                        return n;
                    }
                }
            }
        }
        // 3. Mid-line "(N)" or "[N]" (e.g. "Битрикс24 (3) — Онлайн")
        for (open_ch, close_ch) in [('(', ')'), ('[', ']')] {
            let mut search_from = 0usize;
            while let Some(rel_open) = t[search_from..].find(open_ch) {
                let abs_open = search_from + rel_open;
                let after_open = &t[abs_open + 1..];
                if let Some(rel_close) = after_open.find(close_ch) {
                    let num_s = after_open[..rel_close].trim().trim_end_matches('+');
                    if let Ok(n) = num_s.parse::<u32>() {
                        if (1..=999).contains(&n) {
                            return n;
                        }
                    }
                    search_from = abs_open + 1 + rel_close + 1;
                } else {
                    break;
                }
            }
        }

        // 4. Explicit unread / message / notification phrases in Russian & English tray tooltips.
        // Strip brand token "битрикс24" / "bitrix24" first so "24" in the product name is never
        // confused with an unread count, while "Битрикс24 — Сообщений: 24" still yields 24!
        let cleaned_brand = t
            .to_lowercase()
            .replace("битрикс24", "битрикс")
            .replace("битрикс 24", "битрикс")
            .replace("bitrix24", "bitrix")
            .replace("bitrix 24", "bitrix");

        for clause in cleaned_brand.split([',', ';', '|']) {
            let cl = clause.trim();
            let has_kw = cl.contains("непрочитан")
                || cl.contains("сообщен")
                || cl.contains("уведомлен")
                || cl.contains("чаты:")
                || cl.contains("чатов:")
                || cl.contains("линии:")
                || cl.contains("unread")
                || cl.contains("new message")
                || cl.contains("messages:")
                || cl.contains("new notification")
                || cl.contains("notifications:");
            if has_kw {
                for tok in cl.split(|c: char| !c.is_ascii_digit()) {
                    if !tok.is_empty() {
                        if let Ok(n) = tok.parse::<u32>() {
                            if (1..=999).contains(&n) {
                                keyword_sum = keyword_sum.saturating_add(n).min(999);
                                break;
                            }
                        }
                    }
                }
            } else if (cl.starts_with("битрикс:") || cl.starts_with("bitrix:"))
                && cl.chars().any(|c| c.is_ascii_digit())
            {
                if let Some((_, after_colon)) = cl.split_once(':') {
                    let num_s: String = after_colon
                        .trim()
                        .trim_end_matches('+')
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    if let Ok(n) = num_s.parse::<u32>() {
                        if (1..=999).contains(&n) {
                            return n;
                        }
                    }
                }
            }
        }
    }
    keyword_sum
}

#[derive(Clone)]
enum TaskAction {
    ToggleStart,
    ActivateWindow {
        hwnd: HWND,
        pid: u32,
        is_self: bool,
        pinned_path_low: Option<String>,
        live_idx: usize,
    },
    LaunchPinned {
        path: PathBuf,
        live_idx: usize,
    },
    Divider {
        id: u32,
        live_idx: usize,
    },
    OpenSettings,
    OpenTaskMgr,
    MediaKey(u8),
    ToggleMediaCard,
    RefreshWeather,
    NetworkSpeed,
    Guard,
    RefreshPeriphBattery,
    ToggleFanPopover,
    TrayIconClick(TrayIconEntry),
    ToggleTrayPopup,
    SwitchLanguage,
    ToggleControlCenter,
    ToggleCalendar,
    ShowDesktop,
}

const WM_APP_WEATHER: u32 = WM_APP + 20;

mod forecast;

pub fn set_weather_city_from_menu(tb_hwnd: HWND, city: String) {
    if tb_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(tb_hwnd, GWLP_USERDATA) as *mut TaskbarState;
        if ptr.is_null() {
            return;
        }
        let state = &mut *ptr;
        state.settings.weather_city = city.clone();
        crate::window::save_weather_city(state.main_hwnd,&city);
        state.weather.fetch(tb_hwnd,&city);
        let _ = InvalidateRect(tb_hwnd, None, false);
    }
}

pub(crate) fn pinned_matches_exe_low(pin_path_low: &str, exe_path_low: &str) -> bool {
    if pin_path_low.is_empty() || exe_path_low.is_empty() {
        return false;
    }
    if pin_path_low == exe_path_low {
        return true;
    }
    if pin_path_low.ends_with(".lnk") {
        let ps = std::path::Path::new(pin_path_low)
            .file_stem()
            .and_then(|s| s.to_str());
        let es = std::path::Path::new(exe_path_low)
            .file_stem()
            .and_then(|s| s.to_str());
        if let (Some(a), Some(b)) = (ps, es) {
            return a.eq_ignore_ascii_case(b);
        }
    }
    false
}

fn reconcile_slots_core(
    live_slots: &mut Vec<LiveSlot>,
    pinned_bound_pid: &mut HashMap<String, u32>,
    groups: &[TaskGroup],
) {
    if !live_slots.iter().any(|s| matches!(s, LiveSlot::SelfExplorer)) {
        live_slots.insert(0, LiveSlot::SelfExplorer);
    }

    let pinned_keys: Vec<String> = live_slots
        .iter()
        .filter_map(|s| match s {
            LiveSlot::Pinned { path_low, .. } => Some(path_low.clone()),
            _ => None,
        })
        .collect();

    let mut claimed_pids: HashSet<u32> = HashSet::with_capacity(pinned_keys.len());
    pinned_bound_pid.retain(|path_low, &mut bpid| {
        if !pinned_keys.contains(path_low) || claimed_pids.contains(&bpid) {
            return false;
        }
        let ok = groups
            .iter()
            .any(|g| !g.is_self && g.pid == bpid && pinned_matches_exe_low(path_low, &g.exe_path_low));
        if ok {
            claimed_pids.insert(bpid);
        }
        ok
    });

    // Pass 1: exact path match for unbound pinned apps
    for key in &pinned_keys {
        if pinned_bound_pid.contains_key(key) {
            continue;
        }
        if let Some(g) = groups.iter().find(|g| {
            !g.is_self
                && g.pid != 0
                && !claimed_pids.contains(&g.pid)
                && !g.exe_path_low.is_empty()
                && g.exe_path_low == *key
        }) {
            pinned_bound_pid.insert(key.clone(), g.pid);
            claimed_pids.insert(g.pid);
        }
    }

    // Pass 2: .lnk shortcut stem fallback for any still-unbound .lnk pinned entries
    for key in &pinned_keys {
        if pinned_bound_pid.contains_key(key) || !key.ends_with(".lnk") {
            continue;
        }
        if let Some(g) = groups.iter().find(|g| {
            !g.is_self
                && g.pid != 0
                && !claimed_pids.contains(&g.pid)
                && pinned_matches_exe_low(key, &g.exe_path_low)
        }) {
            pinned_bound_pid.insert(key.clone(), g.pid);
            claimed_pids.insert(g.pid);
        }
    }

    // Reconcile existing Running slots in-place (preserving block positions across launches/exits!)
    let mut placed_pids: HashSet<u32> = claimed_pids.clone();
    let mut idx = 0usize;
    while idx < live_slots.len() {
        let action = match &live_slots[idx] {
            LiveSlot::Running { pid, exe_low } => {
                let alive = groups.iter().any(|g| !g.is_self && g.pid == *pid);
                if alive && !placed_pids.contains(pid) {
                    placed_pids.insert(*pid);
                    0u8 // keep
                } else if !claimed_pids.contains(pid) && !exe_low.is_empty() {
                    let low_copy = exe_low.clone();
                    let has_dup = live_slots.iter().enumerate().any(|(j, s)| {
                        j != idx
                            && match s {
                                LiveSlot::Pinned { path_low, .. } => *path_low == low_copy,
                                LiveSlot::GhostRun { exe_low: gl } => *gl == low_copy,
                                LiveSlot::Running { exe_low: rl, .. } => *rl == low_copy,
                                _ => false,
                            }
                    });
                    if has_dup { 2 } else { 1 } // 1 = convert to GhostRun, 2 = remove
                } else {
                    2 // remove
                }
            }
            _ => 0,
        };
        match action {
            1 => {
                if let LiveSlot::Running { exe_low, .. } = &live_slots[idx] {
                    live_slots[idx] = LiveSlot::GhostRun {
                        exe_low: exe_low.clone(),
                    };
                }
                idx += 1;
            }
            2 => {
                live_slots.remove(idx);
            }
            _ => {
                idx += 1;
            }
        }
    }

    // Place newly discovered unplaced running groups into their remembered GhostRun block,
    // next to a sibling process of the same exe, or at the right end of the strip.
    for g in groups {
        if g.is_self || g.pid == 0 || placed_pids.contains(&g.pid) {
            continue;
        }
        placed_pids.insert(g.pid);
        let exe_low = g.exe_path_low.clone();

        if !exe_low.is_empty() {
            if let Some(ghost_i) = live_slots.iter().position(|s| {
                matches!(s, LiveSlot::GhostRun { exe_low: gl } if *gl == exe_low)
            }) {
                live_slots[ghost_i] = LiveSlot::Running {
                    pid: g.pid,
                    exe_low,
                };
                continue;
            }
            if let Some(sib_i) = live_slots.iter().rposition(|s| match s {
                LiveSlot::Pinned { path_low, .. } => *path_low == exe_low,
                LiveSlot::Running { exe_low: rl, .. } => *rl == exe_low,
                _ => false,
            }) {
                live_slots.insert(
                    sib_i + 1,
                    LiveSlot::Running {
                        pid: g.pid,
                        exe_low,
                    },
                );
                continue;
            }
        }

        live_slots.push(LiveSlot::Running {
            pid: g.pid,
            exe_low,
        });
    }
}

fn reconcile_live_slots_with_groups(state: &mut TaskbarState) {
    reconcile_slots_core(
        &mut state.live_slots,
        &mut state.pinned_bound_pid,
        &state.groups,
    );
}

fn sync_live_slots_from_settings(state: &mut TaskbarState) {
    state.settings.normalize_taskbar_layout();
    let mut existing_running: Vec<(u32, String)> = state
        .live_slots
        .iter()
        .filter_map(|s| match s {
            LiveSlot::Running { pid, exe_low } => Some((*pid, exe_low.clone())),
            _ => None,
        })
        .collect();

    let mut next_slots: Vec<LiveSlot> =
        Vec::with_capacity(state.settings.taskbar_layout.len() + existing_running.len() + 2);
    for raw in &state.settings.taskbar_layout {
        let tok = raw.trim();
        if tok.eq_ignore_ascii_case("__SELF__") {
            next_slots.push(LiveSlot::SelfExplorer);
        } else if let Some(div_id) = AppSettings::is_layout_divider_token(tok) {
            if div_id > 0 {
                next_slots.push(LiveSlot::Divider(div_id));
            }
        } else if let Some(pin_path) = tok.strip_prefix("pin:") {
            let p = pin_path.trim().to_string();
            if !p.is_empty() {
                next_slots.push(LiveSlot::Pinned {
                    path_low: p.to_lowercase(),
                    path: p,
                });
            }
        } else if let Some(run_exe) = tok.strip_prefix("run:") {
            let low = run_exe.trim().to_lowercase();
            if !low.is_empty() {
                if let Some(pos) = existing_running.iter().position(|(_, el)| *el == low) {
                    let (pid, el) = existing_running.remove(pos);
                    next_slots.push(LiveSlot::Running { pid, exe_low: el });
                } else {
                    next_slots.push(LiveSlot::GhostRun { exe_low: low });
                }
            }
        }
    }

    for (pid, exe_low) in existing_running {
        next_slots.push(LiveSlot::Running { pid, exe_low });
    }
    state.live_slots = next_slots;
    reconcile_live_slots_with_groups(state);
}

pub(crate) fn serialize_live_slots(live_slots: &[LiveSlot]) -> (Vec<String>, Vec<String>) {
    let mut pins: Vec<String> = Vec::new();
    let mut pins_low: Vec<String> = Vec::new();
    for s in live_slots {
        if let LiveSlot::Pinned { path, path_low } = s {
            if !pins_low.contains(path_low) {
                pins.push(path.clone());
                pins_low.push(path_low.clone());
            }
        }
    }

    let mut layout: Vec<String> = Vec::with_capacity(live_slots.len());
    let mut seen_runs: Vec<String> = Vec::new();
    let mut has_self = false;

    for s in live_slots {
        match s {
            LiveSlot::SelfExplorer => {
                if !has_self {
                    has_self = true;
                    layout.push("__SELF__".to_string());
                }
            }
            LiveSlot::Divider(id) => {
                layout.push(format!("|:{}", (*id).max(1)));
            }
            LiveSlot::Pinned { path, .. } => {
                layout.push(format!("pin:{}", path));
            }
            LiveSlot::Running { exe_low, .. } | LiveSlot::GhostRun { exe_low } => {
                if !exe_low.is_empty()
                    && !pins_low.contains(exe_low)
                    && !seen_runs.contains(exe_low)
                    && seen_runs.len() < 64
                {
                    seen_runs.push(exe_low.clone());
                    layout.push(format!("run:{}", exe_low));
                }
            }
        }
    }

    if !has_self {
        layout.insert(0, "__SELF__".to_string());
    }
    (pins, layout)
}

fn persist_taskbar_layout(state: &mut TaskbarState) {
    let (pins, layout) = serialize_live_slots(&state.live_slots);
    state.settings.pinned_apps = pins;
    state.settings.taskbar_layout = layout;
    state.settings.normalize_taskbar_layout();
    if state.main_hwnd.0.is_null() {
        state.settings.save();
    } else {
        save_taskbar_layout_from_taskbar(
            state.main_hwnd,
            state.settings.pinned_apps.clone(),
            state.settings.taskbar_layout.clone(),
        );
    }
}

fn next_live_divider_id(live_slots: &[LiveSlot], settings: &AppSettings) -> u32 {
    let max_live = live_slots
        .iter()
        .filter_map(|s| match s {
            LiveSlot::Divider(id) => Some(*id),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    max_live.max(settings.next_divider_id().saturating_sub(1)).saturating_add(1).max(1)
}

/// Oscillation-free heterogeneous-width drag reorder across icons (`item_w`) and dividers (`DIVIDER_SLOT_W`).
/// Uses the pair-invariant threshold `pair_left + (w_neighbor + SLOT_GAP) * 0.5 ± 1.5` so swapping
/// wide items (`46px` / `148px`) across thin dividers (`16px`) never jitters or oscillates.
pub(crate) fn reorder_visible_live_slots(
    live_slots: &mut Vec<LiveSlot>,
    strip_start_x: f32,
    max_vis_slots: usize,
    item_w: f32,
    drag_tgt: &DragTarget,
    drag_left: f32,
) -> bool {
    let mut changed = false;
    for _ in 0..64 {
        let vis: Vec<usize> = live_slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.is_visible())
            .take(max_vis_slots)
            .map(|(i, _)| i)
            .collect();
        if vis.len() <= 1 {
            break;
        }
        let Some(cur_v) = vis.iter().position(|&li| drag_tgt.matches_slot(&live_slots[li])) else {
            break;
        };

        let mut slot_lefts = Vec::with_capacity(vis.len());
        let mut acc_x = strip_start_x;
        for &li in &vis {
            slot_lefts.push(acc_x);
            acc_x += live_slots[li].slot_width(item_w) + SLOT_GAP;
        }

        if cur_v + 1 < vis.len() {
            let pair_left = slot_lefts[cur_v];
            let w_right = live_slots[vis[cur_v + 1]].slot_width(item_w);
            let thresh_right = pair_left + (w_right + SLOT_GAP) * 0.5 + 1.5;
            if drag_left > thresh_right {
                let li_cur = vis[cur_v];
                let li_next = vis[cur_v + 1];
                let moved = live_slots.remove(li_cur);
                live_slots.insert(li_next, moved);
                changed = true;
                continue;
            }
        }

        if cur_v > 0 {
            let pair_left = slot_lefts[cur_v - 1];
            let w_left = live_slots[vis[cur_v - 1]].slot_width(item_w);
            let thresh_left = pair_left + (w_left + SLOT_GAP) * 0.5 - 1.5;
            if drag_left < thresh_left {
                let li_cur = vis[cur_v];
                let li_prev = vis[cur_v - 1];
                let moved = live_slots.remove(li_cur);
                live_slots.insert(li_prev, moved);
                changed = true;
                continue;
            }
        }

        break;
    }
    changed
}

unsafe fn start_strip_anim(tb_hwnd: HWND, state: &mut TaskbarState) {
    if !state.anim_active {
        state.anim_active = true;
        let _ = SetTimer(tb_hwnd, 6, 16, None);
    }
    let _ = InvalidateRect(tb_hwnd, None, false);
}

pub fn add_divider_at_x_from_menu(tb_hwnd: HWND, click_x: f32) {
    if tb_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(tb_hwnd, GWLP_USERDATA) as *mut TaskbarState;
        if ptr.is_null() {
            return;
        }
        let state = &mut *ptr;
        let new_id = next_live_divider_id(&state.live_slots, &state.settings);
        let insert_idx = if state.last_vis_slot_bounds.is_empty() {
            state.live_slots.len()
        } else {
            let bounds = &state.last_vis_slot_bounds;
            let last_mid = (bounds[bounds.len() - 1].1 + bounds[bounds.len() - 1].2) * 0.5;
            if click_x >= last_mid {
                (bounds[bounds.len() - 1].0 + 1).min(state.live_slots.len())
            } else if click_x < bounds[0].1 {
                // Clicked on/near Start button: place divider right after the first icon
                (bounds[0].0 + 1).min(state.live_slots.len())
            } else {
                bounds
                    .iter()
                    .find(|&&(_, l, r)| click_x < (l + r) * 0.5)
                    .map(|&(li, _, _)| li)
                    .unwrap_or(state.live_slots.len())
            }
        };
        state.live_slots.insert(insert_idx, LiveSlot::Divider(new_id));
        persist_taskbar_layout(state);
        start_strip_anim(tb_hwnd, state);
    }
}

pub fn append_divider_from_settings(tb_hwnd: HWND) {
    if tb_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(tb_hwnd, GWLP_USERDATA) as *mut TaskbarState;
        if ptr.is_null() {
            return;
        }
        let state = &mut *ptr;
        let new_id = next_live_divider_id(&state.live_slots, &state.settings);
        let insert_idx = state
            .live_slots
            .iter()
            .rposition(|s| s.is_visible())
            .map(|i| i + 1)
            .unwrap_or(state.live_slots.len());
        state.live_slots.insert(insert_idx, LiveSlot::Divider(new_id));
        persist_taskbar_layout(state);
        start_strip_anim(tb_hwnd, state);
    }
}

pub fn insert_divider_after_from_menu(tb_hwnd: HWND, live_idx: usize) {
    if tb_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(tb_hwnd, GWLP_USERDATA) as *mut TaskbarState;
        if ptr.is_null() {
            return;
        }
        let state = &mut *ptr;
        let new_id = next_live_divider_id(&state.live_slots, &state.settings);
        let pos = live_idx.saturating_add(1).min(state.live_slots.len());
        state.live_slots.insert(pos, LiveSlot::Divider(new_id));
        persist_taskbar_layout(state);
        start_strip_anim(tb_hwnd, state);
    }
}

pub fn remove_divider_from_menu(tb_hwnd: HWND, div_id: u32) {
    if tb_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(tb_hwnd, GWLP_USERDATA) as *mut TaskbarState;
        if ptr.is_null() {
            return;
        }
        let state = &mut *ptr;
        let before = state.live_slots.len();
        state.live_slots.retain(|s| *s != LiveSlot::Divider(div_id));
        state.slot_anim_x.remove(&AnimKey::Divider(div_id));
        if state.live_slots.len() != before {
            persist_taskbar_layout(state);
            start_strip_anim(tb_hwnd, state);
        }
    }
}

pub fn clear_all_dividers_from_menu(tb_hwnd: HWND) {
    if tb_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(tb_hwnd, GWLP_USERDATA) as *mut TaskbarState;
        if ptr.is_null() {
            return;
        }
        let state = &mut *ptr;
        let before = state.live_slots.len();
        state
            .live_slots
            .retain(|s| !matches!(s, LiveSlot::Divider(_)));
        state
            .slot_anim_x
            .retain(|k, _| !matches!(k, AnimKey::Divider(_)));
        if state.live_slots.len() != before {
            persist_taskbar_layout(state);
            start_strip_anim(tb_hwnd, state);
        }
    }
}

pub fn toggle_pin_from_taskbar_menu(tb_hwnd: HWND, exe_path: String) {
    if tb_hwnd.0.is_null() {
        return;
    }
    let clean_path = exe_path.trim().to_string();
    if clean_path.is_empty() {
        return;
    }
    let exe_low = clean_path.to_lowercase();
    unsafe {
        let ptr = GetWindowLongPtrW(tb_hwnd, GWLP_USERDATA) as *mut TaskbarState;
        if ptr.is_null() {
            return;
        }
        let state = &mut *ptr;
        if let Some(pin_idx) = state.live_slots.iter().position(|s| {
            matches!(s, LiveSlot::Pinned { path_low, .. } if *path_low == exe_low)
        }) {
            // Unpin in-place: if currently running, keep its running icon in the exact same block!
            let running_pid = state
                .pinned_bound_pid
                .remove(&exe_low)
                .filter(|&bpid| state.groups.iter().any(|g| !g.is_self && g.pid == bpid));
            let prev_x = state.slot_anim_x.remove(&AnimKey::Pinned(exe_low.clone()));
            if let Some(bpid) = running_pid {
                if let Some(px) = prev_x {
                    state.slot_anim_x.insert(AnimKey::Pid(bpid), px);
                }
                state.live_slots[pin_idx] = LiveSlot::Running {
                    pid: bpid,
                    exe_low,
                };
            } else {
                state.live_slots.remove(pin_idx);
            }
        } else {
            // Pin in-place: if already running or remembered in a block, pin right there without jumping!
            if let Some(run_idx) = state.live_slots.iter().position(|s| {
                matches!(s, LiveSlot::Running { exe_low: rl, .. } if *rl == exe_low)
            }) {
                let bpid = match &state.live_slots[run_idx] {
                    LiveSlot::Running { pid, .. } => *pid,
                    _ => 0,
                };
                if bpid != 0 {
                    if let Some(px) = state.slot_anim_x.remove(&AnimKey::Pid(bpid)) {
                        state.slot_anim_x.insert(AnimKey::Pinned(exe_low.clone()), px);
                    }
                    state.pinned_bound_pid.insert(exe_low.clone(), bpid);
                }
                state.live_slots[run_idx] = LiveSlot::Pinned {
                    path: clean_path,
                    path_low: exe_low,
                };
            } else if let Some(ghost_idx) = state.live_slots.iter().position(|s| {
                matches!(s, LiveSlot::GhostRun { exe_low: gl } if *gl == exe_low)
            }) {
                state.live_slots[ghost_idx] = LiveSlot::Pinned {
                    path: clean_path,
                    path_low: exe_low,
                };
            } else {
                let ins = state
                    .live_slots
                    .iter()
                    .rposition(|s| s.is_visible())
                    .map(|i| i + 1)
                    .unwrap_or(state.live_slots.len());
                state.live_slots.insert(
                    ins,
                    LiveSlot::Pinned {
                        path: clean_path,
                        path_low: exe_low,
                    },
                );
            }
        }
        reconcile_live_slots_with_groups(state);
        persist_taskbar_layout(state);
        start_strip_anim(tb_hwnd, state);
    }
}

#[derive(Clone)]
struct TaskHit {
    left: f32,
    right: f32,
    action: TaskAction,
}

// ---------------- START MENU V2 ----------------

#[derive(Clone)]
enum StartAction {
    LaunchApp(PathBuf),
    OpenDir(PathBuf),
    OpenDesktop,
    OpenDownloads,
    OpenShots,
    OpenUri(&'static str),
    LaunchPowerShell,
    OpenSettings,
    PowerLock,
    PowerSleep,
    PowerHibernate,
    PowerRestart,
    PowerShutdown,
    Rollback,
}

#[derive(Clone)]
struct StartHit {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    action: StartAction,
}

struct StartMenuState {
    hwnd: HWND,
    main_hwnd: HWND,
    factory: ID2D1Factory,
    dwrite: IDWriteFactory,
    target: Option<ID2D1HwndRenderTarget>,
    dpi: f32,
    loaded_theme: Option<ThemeId>,
    loaded_font_scale: f32,
    icon_cache: HashMap<isize, ID2D1Bitmap>,
    apps: Vec<StartAppEntry>,
    filtered: Vec<usize>,
    query: String,
    scroll_y: f32,
    selected_idx: usize,
    hover_hit: Option<usize>,
    pending_power: Option<u8>, // 1 = restart confirm, 2 = shutdown confirm
    username: String,
    bold_fmt: IDWriteTextFormat,
    small_fmt: IDWriteTextFormat,
    center_fmt: IDWriteTextFormat,
    tiny_fmt: IDWriteTextFormat,
    b_card: Option<ID2D1SolidColorBrush>,
    b_pill: Option<ID2D1SolidColorBrush>,
    b_soft: Option<ID2D1SolidColorBrush>,
    b_border: Option<ID2D1SolidColorBrush>,
    b_text: Option<ID2D1SolidColorBrush>,
    b_muted: Option<ID2D1SolidColorBrush>,
    b_accent: Option<ID2D1SolidColorBrush>,
    b_ffront: Option<ID2D1SolidColorBrush>,
    b_fback: Option<ID2D1SolidColorBrush>,
    b_danger: Option<ID2D1SolidColorBrush>,
    settings: AppSettings,
    hits: Vec<StartHit>,
    utf16_buf: Vec<u16>,
}

// ---------------- CONTROL CENTER (Wi-Fi / Audio / Quick Tiles) ----------------

#[derive(Clone)]
enum CcAction {
    ToggleMute,
    SetVolumeSlider,
    OpenUri(&'static str),
    LaunchShot,
    LaunchRecord,
    CycleTheme,
}

#[derive(Clone)]
struct CcHit {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    action: CcAction,
}

struct ControlCenterState {
    hwnd: HWND,
    main_hwnd: HWND,
    tb_hwnd: HWND,
    factory: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    dpi: f32,
    loaded_theme: Option<ThemeId>,
    volume: f32,
    muted: bool,
    dragging_vol: bool,
    hover_hit: Option<usize>,
    bold_fmt: IDWriteTextFormat,
    small_fmt: IDWriteTextFormat,
    center_fmt: IDWriteTextFormat,
    right_fmt: IDWriteTextFormat,
    b_card: Option<ID2D1SolidColorBrush>,
    b_pill: Option<ID2D1SolidColorBrush>,
    b_soft: Option<ID2D1SolidColorBrush>,
    b_border: Option<ID2D1SolidColorBrush>,
    b_text: Option<ID2D1SolidColorBrush>,
    b_muted: Option<ID2D1SolidColorBrush>,
    b_accent: Option<ID2D1SolidColorBrush>,
    b_danger: Option<ID2D1SolidColorBrush>,
    settings: AppSettings,
    hits: Vec<CcHit>,
    utf16_buf: Vec<u16>,
}

// ---------------- CALENDAR FLYOUT ----------------

struct CalendarState {
    hwnd: HWND,
    factory: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    dpi: f32,
    loaded_theme: Option<ThemeId>,
    view_year: i32,
    view_month: u32,
    big_clock_fmt: IDWriteTextFormat,
    bold_fmt: IDWriteTextFormat,
    small_fmt: IDWriteTextFormat,
    center_fmt: IDWriteTextFormat,
    b_card: Option<ID2D1SolidColorBrush>,
    b_pill: Option<ID2D1SolidColorBrush>,
    b_soft: Option<ID2D1SolidColorBrush>,
    b_border: Option<ID2D1SolidColorBrush>,
    b_text: Option<ID2D1SolidColorBrush>,
    b_muted: Option<ID2D1SolidColorBrush>,
    b_accent: Option<ID2D1SolidColorBrush>,
    settings: AppSettings,
    utf16_buf: Vec<u16>,
}

// ---------------- MAIN TASKBAR ----------------

pub(crate) mod bars;
pub struct TaskbarState {
    extra:bars::Extra,
    pub hwnd: HWND,
    main_hwnd: HWND,
    start_hwnd: HWND,
    cc_hwnd: HWND,
    cal_hwnd: HWND,
    tm_hwnd: HWND,
    tp_hwnd: HWND,
    fp_hwnd: HWND,
    last_external_fg: HWND,
    factory: ID2D1Factory,
    buffer: crate::graphics::ShellBuffer,
    target: Option<ID2D1RenderTarget>,
    loaded_theme: Option<ThemeId>,
    icon_cache: HashMap<isize, ID2D1Bitmap>,
    dynamic_icon_bitmap_cache: HashMap<u64, ID2D1Bitmap>,
    pid_bitmap_cache: HashMap<u32, ID2D1Bitmap>,
    pid_initial_hicon: HashMap<u32, isize>,
    pinned_icon_cache: HashMap<String, Option<ID2D1Bitmap>>,
    tray_icon_cache: HashMap<isize, ID2D1Bitmap>,
    overlay_icon_cache: HashMap<u64, ID2D1Bitmap>,
    tray_badge_gen_cache: HashMap<(isize, u64), bool>,
    exe_base_icons_cache: HashMap<String, Vec<Box<IconBgra32>>>,
    wpn_badges: HashMap<String, WpnBadgeState>,
    toast_unread_by_family: HashMap<String, u32>,
    seen_popup_notif_hwnds: HashSet<isize>,
    taskbar_button_notified: HashSet<isize>,
    flashing_pids: HashSet<u32>,
    shellhook_msg: u32,
    dpi: f32,
    text_fmt: IDWriteTextFormat,
    small_fmt: IDWriteTextFormat,
    tiny_center_fmt: IDWriteTextFormat,
    right_time_fmt: IDWriteTextFormat,
    right_date_fmt: IDWriteTextFormat,
    media_title_fmt: IDWriteTextFormat,
    media_artist_fmt: IDWriteTextFormat,
    b_dock: Option<ID2D1SolidColorBrush>,
    b_pill: Option<ID2D1SolidColorBrush>,
    b_border: Option<ID2D1SolidColorBrush>,
    b_divider: Option<ID2D1SolidColorBrush>,
    b_text: Option<ID2D1SolidColorBrush>,
    b_muted: Option<ID2D1SolidColorBrush>,
    b_soft: Option<ID2D1SolidColorBrush>,
    b_hover: Option<ID2D1SolidColorBrush>,
    b_accent: Option<ID2D1SolidColorBrush>,
    b_ffront: Option<ID2D1SolidColorBrush>,
    b_fback: Option<ID2D1SolidColorBrush>,
    b_danger: Option<ID2D1SolidColorBrush>,
    b_badge_white: Option<ID2D1SolidColorBrush>,
    b_badge_on_accent: Option<ID2D1SolidColorBrush>,
    b_badge_ring: Option<ID2D1SolidColorBrush>,
    b_media_prog: Option<ID2D1SolidColorBrush>,
    b_media_rail: Option<ID2D1SolidColorBrush>,
    settings: AppSettings,
    groups: Vec<TaskGroup>,
    tray_icons: Vec<TrayIconEntry>,
    pid_order: Vec<u32>,
    pid_hicons: HashMap<u32, isize>,
    pid_exe_cache: HashMap<u32, Option<PathBuf>>,
    live_slots: Vec<LiveSlot>,
    pinned_bound_pid: HashMap<String, u32>,
    last_vis_slot_bounds: Vec<(usize, f32, f32)>,
    show_desktop_saved: Vec<isize>,
    hits: Vec<TaskHit>,
    hover_hit: Option<usize>,
    drag_target: Option<DragTarget>,
    drag_start_x: f32,
    drag_grab_offset_x: f32,
    drag_cur_x: f32,
    drag_strip_x: f32,
    drag_vis_count: usize,
    drag_item_w: f32,
    layout_order_dirty: bool,
    dragging: bool,
    slot_anim_x: HashMap<AnimKey, f32>,
    anim_active: bool,
    tray_rect_x: (f32, f32),
    vol_pct: u32,
    vol_muted: bool,
    audio_playing: bool,
    audio_hold_ticks: u8,
    media_opt_until_ms: u64,
    now_playing: NowPlayingInfo,
    vinyl_angle: f32,
    viz_level: f32,
    viz_timer_active: bool,
    cpu_pct: u32,
    free_ram_gb: f64,
    weather: forecast::Weather,
    network:forecast::Network,
    lang_code: &'static str,
    width: u32,
    height: u32,
    last_screen: (i32, i32),
    hidden_for_fullscreen: bool,
    utf16_buf: Vec<u16>,
}

/// Ensures Windows' desktop WorkArea bottom edge sits at `target_bottom` (the top of
/// Rust Taskbar) so maximized, snapped, and newly opened windows never slide underneath it.
/// Uses non-blocking flag `0` + async `SendNotifyMessageW` so it can NEVER deadlock the UI thread,
/// and never fights `explorer.exe`'s own AppBar reservation when `cur.bottom` is already reserved.
unsafe fn ensure_work_area(sw: i32, target_bottom: i32) {
    let mut cur = RECT::default();
    let got = SystemParametersInfoW(
        SPI_GETWORKAREA,
        0,
        Some(&mut cur as *mut _ as *mut c_void),
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
    )
    .is_ok();
    if got && cur.left == 0 && cur.top == 0 && cur.right == sw && cur.bottom == target_bottom {
        return;
    }
    // If Windows explorer.exe already reserved a bottom taskbar work area within ±24px of our bar,
    // do not fight it with repeated SPI_SETWORKAREA + WM_SETTINGCHANGE broadcasts (which make
    // Windows 11 explorer.exe + shcore.dll spin at 80%+ CPU re-laying out the desktop).
    let sh = GetSystemMetrics(SM_CYSCREEN).max(600);
    if got
        && cur.left == 0
        && cur.top == 0
        && cur.right == sw
        && cur.bottom < sh
        && (cur.bottom - target_bottom).abs() <= 24
    {
        return;
    }
    let mut work = RECT {
        left: 0,
        top: 0,
        right: sw,
        bottom: target_bottom.max(200),
    };
    let _ = SystemParametersInfoW(
        SPI_SETWORKAREA,
        0,
        Some(&mut work as *mut _ as *mut c_void),
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
    );
    let _ = SendNotifyMessageW(
        HWND_BROADCAST,
        WM_SETTINGCHANGE,
        WPARAM(SPI_SETWORKAREA.0 as usize),
        LPARAM(0),
    );
}

/// Restores the primary monitor's desktop WorkArea when Rust Taskbar is disabled, rolled back,
/// or switched to showing the native Windows taskbar.
unsafe fn restore_default_work_area() {
    let sw = GetSystemMetrics(SM_CXSCREEN).max(800);
    let sh = GetSystemMetrics(SM_CYSCREEN).max(600);
    let self_pid = std::process::id();
    let mut target_bottom = sh;
    let mut prev = HWND::default();
    for _ in 0..8 {
        let Ok(tray) = FindWindowExW(HWND::default(), prev, w!("Shell_TrayWnd"), PCWSTR::null()) else {
            break;
        };
        if tray.0.is_null() {
            break;
        }
        prev = tray;
        let mut pid = 0u32;
        GetWindowThreadProcessId(tray, Some(&mut pid));
        if pid != 0 && pid != self_pid && IsWindowVisible(tray).as_bool() {
            let mut rc = RECT::default();
            if GetWindowRect(tray, &mut rc).is_ok() {
                let th = rc.bottom - rc.top;
                if th > 16 && th < 160 && rc.top >= sh - 180 {
                    target_bottom = rc.top;
                    break;
                }
            }
        }
    }
    ensure_work_area(sw, target_bottom);
}

pub fn set_windows_taskbar_visible(visible: bool) {
    let self_pid = std::process::id();
    unsafe {
        let cmd = if visible { SW_SHOW } else { SW_HIDE };
        for cls in [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")] {
            let mut prev = HWND::default();
            for _ in 0..8 {
                let Ok(h) = FindWindowExW(HWND::default(), prev, cls, PCWSTR::null()) else {
                    break;
                };
                if h.0.is_null() {
                    break;
                }
                prev = h;
                let mut pid = 0u32;
                GetWindowThreadProcessId(h, Some(&mut pid));
                if pid != 0 && pid != self_pid {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(h, cmd);
                }
            }
        }
        if visible {
            restore_default_work_area();
        }
    }
}

fn read_hkcu_sz(subkey: PCWSTR, value_name: PCWSTR) -> Option<String> {
    unsafe {
        let mut hkey = windows::Win32::System::Registry::HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut buf = [0u16; 512];
        let mut cb = (buf.len() * 2) as u32;
        let mut reg_type = REG_VALUE_TYPE::default();
        let ok = RegQueryValueExW(
            hkey,
            value_name,
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut cb),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if !ok || cb < 2 {
            return None;
        }
        let wlen = ((cb as usize) / 2).min(buf.len());
        let end = buf[..wlen].iter().position(|&c| c == 0).unwrap_or(wlen);
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

fn delete_legacy_winlogon_shell_if_ours() -> bool {
    let is_ours = read_hkcu_sz(
        w!("Software\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon"),
        w!("Shell"),
    )
    .map(|v| v.to_lowercase().contains("rust-explorer"))
    .unwrap_or(false);
    if is_ours {
        unsafe {
            let mut hkey = windows::Win32::System::Registry::HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon"),
                0,
                KEY_SET_VALUE,
                &mut hkey,
            )
            .is_ok()
            {
                let _ = RegDeleteValueW(hkey, w!("Shell"));
                let _ = RegCloseKey(hkey);
            }
        }
    }
    is_ours
}

/// Self-heals legacy `HKCU\...\Winlogon\Shell` overrides from older versions by migrating them
/// to `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\RustExplorerShell` so Windows ALWAYS
/// boots `explorer.exe` natively (desktop wallpaper, icons, `ShellReadyEvent`, and Startup apps).
pub fn migrate_legacy_winlogon_shell() -> bool {
    if delete_legacy_winlogon_shell_if_ours() {
        enable_shell_replacement();
        true
    } else {
        false
    }
}

pub fn rollback_shell() {
    crate::sys_controls::set_explorer_watchdog_enabled(false);
    destroy_tray_host();
    set_windows_taskbar_visible(true);
    let _ = delete_legacy_winlogon_shell_if_ours();
    unsafe {
        let mut run_key = windows::Win32::System::Registry::HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            0,
            KEY_SET_VALUE,
            &mut run_key,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(run_key, w!("RustExplorerShell"));
            let _ = RegCloseKey(run_key);
        }
        let self_pid = std::process::id();
        let mut has_foreign_tray = false;
        let mut prev = HWND::default();
        for _ in 0..8 {
            let Ok(h) = FindWindowExW(HWND::default(), prev, w!("Shell_TrayWnd"), PCWSTR::null())
            else {
                break;
            };
            if h.0.is_null() {
                break;
            }
            prev = h;
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid != 0 && pid != self_pid {
                has_foreign_tray = true;
                break;
            }
        }
        if !has_foreign_tray || !crate::desktop_icons::is_windows_desktop_alive() {
            let _ = std::process::Command::new("C:\\Windows\\explorer.exe").spawn();
        }
    }
}

pub fn disable_startup()->bool{
 unsafe{
 let mut key=windows::Win32::System::Registry::HKEY::default();
 if RegOpenKeyExW(HKEY_CURRENT_USER,w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),0,KEY_SET_VALUE,&mut key).is_err(){return false}
 let ok=RegDeleteValueW(key,w!("RustExplorerShell")).is_ok();
 let _=RegCloseKey(key);ok
 }
}
pub fn enable_shell_replacement() {
    let _ = delete_legacy_winlogon_shell_if_ours();
    if let Ok(exe) = std::env::current_exe() {
        let cmd_str = format!("\"{}\" --shell-mode --background", exe.to_string_lossy());
        let wide: Vec<u16> = cmd_str.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let mut hkey = windows::Win32::System::Registry::HKEY::default();
            if RegCreateKeyW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
                &mut hkey,
            )
            .is_ok()
            {
                let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
                let _ = RegSetValueExW(hkey, w!("RustExplorerShell"), 0, REG_SZ, Some(bytes));
                let _ = RegCloseKey(hkey);
            }
        }
    }
}

/// Returns `true` when Rust Shell autostart is registered in `HKCU\...\CurrentVersion\Run\RustExplorerShell`
/// (or legacy `Winlogon\Shell`).
pub fn is_rust_shell_registered() -> bool {
    if let Some(val) = read_hkcu_sz(
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
        w!("RustExplorerShell"),
    ) {
        if val.to_lowercase().contains("rust-explorer") {
            return true;
        }
    }
    read_hkcu_sz(
        w!("Software\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon"),
        w!("Shell"),
    )
    .map(|v| v.to_lowercase().contains("rust-explorer"))
    .unwrap_or(false)
}

const START_W: i32 = 548;
const START_H: i32 = 450;
const CC_W: i32 = 340;
const CC_H: i32 = 368;
const CAL_W: i32 = 304;
const CAL_H: i32 = 316;

pub fn create_taskbar(main_hwnd: HWND, settings: &AppSettings) -> Result<HWND> {
    let instance = unsafe { GetModuleHandleW(None)? };
    let tb_class = w!("RustShellTaskbarV3Class");
    let sm_class = w!("RustShellStartV3Class");
    let cc_class = w!("RustShellControlCenterClass");
    let cal_class = w!("RustShellCalendarClass");

    unsafe {
        let cursor = LoadCursorW(None, IDC_ARROW)?;
        for (cls, proc_fn) in [
            (tb_class, taskbar_proc as WndprocFn),
            (sm_class, start_proc as WndprocFn),
            (cc_class, cc_proc as WndprocFn),
            (cal_class, cal_proc as WndprocFn),
        ] {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                lpfnWndProc: Some(proc_fn),
                hInstance: instance.into(),
                hCursor: cursor,
                lpszClassName: cls,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        }
    }

    let factory: ID2D1Factory = crate::graphics::shell_factory()?;
    let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };

    let mk_fmt = |size: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT| -> Result<IDWriteTextFormat> {
        let fmt = unsafe {
            dwrite.CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("ru-ru"),
            )?
        };
        unsafe {
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            fmt.SetTextAlignment(align)?;
        }
        Ok(fmt)
    };

    let init_dpi = unsafe {
        let d = GetDpiForWindow(main_hwnd);
        if d > 0 { d as f32 } else { 96.0 }
    };
    let init_scale = (init_dpi / 96.0).max(1.0);
    let fs = settings.font_scale.clamp(0.85, 1.50);

    // 1. Start Menu V2 Window
    let apps = scan_start_menu_apps();
    let filtered: Vec<usize> = (0..apps.len()).collect();
    let username = std::env::var("USERNAME").unwrap_or_else(|_| "User".to_string());
    let sm_state = Box::new(StartMenuState {
        hwnd: HWND::default(),
        main_hwnd,
        factory: factory.clone(),
        dwrite: dwrite.clone(),
        target: None,
        dpi: init_dpi,
        loaded_theme: None,
        loaded_font_scale: fs,
        icon_cache: HashMap::with_capacity(48),
        apps,
        filtered,
        query: String::new(),
        scroll_y: 0.0,
        selected_idx: 0,
        hover_hit: None,
        pending_power: None,
        username,
        bold_fmt: mk_fmt(13.0 * fs, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        small_fmt: mk_fmt(12.0 * fs, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        center_fmt: mk_fmt(11.5 * fs, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER)?,
        tiny_fmt: mk_fmt(10.5 * fs, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        b_card: None,
        b_pill: None,
        b_soft: None,
        b_border: None,
        b_text: None,
        b_muted: None,
        b_accent: None,
        b_ffront: None,
        b_fback: None,
        b_danger: None,
        settings: settings.clone(),
        hits: Vec::with_capacity(32),
        utf16_buf: Vec::with_capacity(128),
    });
    let sm_ptr = Box::into_raw(sm_state);
    let start_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            sm_class,
            w!("Rust Start Menu"),
            WS_POPUP,
            12,
            100,
            (START_W as f32 * init_scale).round() as i32,
            (START_H as f32 * init_scale).round() as i32,
            None,
            None,
            instance,
            Some(sm_ptr as *const c_void),
        )?
    };
    apply_popup_backdrop(start_hwnd, settings, true);

    // 2. Control Center Flyout Window
    let (vol, muted) = get_cached_master_audio();
    let cc_state = Box::new(ControlCenterState {
        hwnd: HWND::default(),
        main_hwnd,
        tb_hwnd: HWND::default(),
        factory: factory.clone(),
        target: None,
        dpi: init_dpi,
        loaded_theme: None,
        volume: vol,
        muted,
        dragging_vol: false,
        hover_hit: None,
        bold_fmt: mk_fmt(13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        small_fmt: mk_fmt(11.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        center_fmt: mk_fmt(12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER)?,
        right_fmt: mk_fmt(11.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
        b_card: None,
        b_pill: None,
        b_soft: None,
        b_border: None,
        b_text: None,
        b_muted: None,
        b_accent: None,
        b_danger: None,
        settings: settings.clone(),
        hits: Vec::with_capacity(16),
        utf16_buf: Vec::with_capacity(128),
    });
    let cc_ptr = Box::into_raw(cc_state);
    let cc_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cc_class,
            w!("Rust Control Center"),
            WS_POPUP,
            100,
            100,
            (CC_W as f32 * init_scale).round() as i32,
            (CC_H as f32 * init_scale).round() as i32,
            None,
            None,
            instance,
            Some(cc_ptr as *const c_void),
        )?
    };
    apply_popup_backdrop(cc_hwnd, settings, true);

    // 3. Calendar Flyout Window
    let now = unsafe { GetLocalTime() };
    let cal_state = Box::new(CalendarState {
        hwnd: HWND::default(),
        factory: factory.clone(),
        target: None,
        dpi: init_dpi,
        loaded_theme: None,
        view_year: now.wYear as i32,
        view_month: now.wMonth as u32,
        big_clock_fmt: mk_fmt(26.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        bold_fmt: mk_fmt(13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        small_fmt: mk_fmt(11.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        center_fmt: mk_fmt(12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER)?,
        b_card: None,
        b_pill: None,
        b_soft: None,
        b_border: None,
        b_text: None,
        b_muted: None,
        b_accent: None,
        settings: settings.clone(),
        utf16_buf: Vec::with_capacity(128),
    });
    let cal_ptr = Box::into_raw(cal_state);
    let cal_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cal_class,
            w!("Rust Calendar"),
            WS_POPUP,
            100,
            100,
            (CAL_W as f32 * init_scale).round() as i32,
            (CAL_H as f32 * init_scale).round() as i32,
            None,
            None,
            instance,
            Some(cal_ptr as *const c_void),
        )?
    };
    apply_popup_backdrop(cal_hwnd, settings, true);

    // 4. Taskbar Window
    let (x, y, w, h) = compute_taskbar_rect(settings.taskbar_style, settings.hide_windows_taskbar, init_dpi, settings.icon_scale);
    let state = Box::new(TaskbarState {
        extra:bars::Extra::default(),
        hwnd: HWND::default(),
        main_hwnd,
        start_hwnd,
        cc_hwnd,
        cal_hwnd,
        tm_hwnd: HWND::default(),
        tp_hwnd: HWND::default(),
        fp_hwnd: HWND::default(),
        last_external_fg: main_hwnd,
        buffer: Default::default(),
        factory,
        target: None,
        loaded_theme: None,
        icon_cache: HashMap::with_capacity(32),
        dynamic_icon_bitmap_cache: HashMap::with_capacity(16),
        pid_bitmap_cache: HashMap::with_capacity(32),
        pid_initial_hicon: HashMap::with_capacity(32),
        pinned_icon_cache: HashMap::with_capacity(16),
        tray_icon_cache: HashMap::with_capacity(32),
        overlay_icon_cache: HashMap::with_capacity(16),
        tray_badge_gen_cache: HashMap::with_capacity(32),
        exe_base_icons_cache: HashMap::with_capacity(16),
        wpn_badges: HashMap::with_capacity(8),
        toast_unread_by_family: HashMap::with_capacity(8),
        seen_popup_notif_hwnds: HashSet::with_capacity(16),
        taskbar_button_notified: HashSet::with_capacity(32),
        flashing_pids: HashSet::with_capacity(16),
        shellhook_msg: 0,
        dpi: init_dpi,
        text_fmt: mk_fmt(12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        small_fmt: mk_fmt(11.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER)?,
        tiny_center_fmt: mk_fmt(10.0, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER)?,
        right_time_fmt: mk_fmt(12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
        right_date_fmt: mk_fmt(10.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
        media_title_fmt: mk_fmt(11.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        media_artist_fmt: mk_fmt(9.8, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        b_dock: None,
        b_pill: None,
        b_border: None,
        b_divider: None,
        b_text: None,
        b_muted: None,
        b_soft: None,
        b_hover: None,
        b_accent: None,
        b_ffront: None,
        b_fback: None,
        b_danger: None,
        b_badge_white: None,
        b_badge_on_accent: None,
        b_badge_ring: None,
        b_media_prog: None,
        b_media_rail: None,
        settings: {
            let mut s = settings.clone();
            s.normalize_taskbar_layout();
            s
        },
        groups: Vec::new(),
        tray_icons: Vec::new(),
        pid_order: Vec::with_capacity(32),
        pid_hicons: HashMap::with_capacity(32),
        pid_exe_cache: HashMap::with_capacity(32),
        live_slots: Vec::with_capacity(32),
        pinned_bound_pid: HashMap::with_capacity(16),
        last_vis_slot_bounds: Vec::with_capacity(32),
        show_desktop_saved: Vec::new(),
        hits: Vec::new(),
        hover_hit: None,
        drag_target: None,
        drag_start_x: 0.0,
        drag_grab_offset_x: 0.0,
        drag_cur_x: 0.0,
        drag_strip_x: 0.0,
        drag_vis_count: 0,
        drag_item_w: 46.0,
        layout_order_dirty: false,
        dragging: false,
        slot_anim_x: HashMap::with_capacity(32),
        anim_active: false,
        tray_rect_x: (0.0, 0.0),
        vol_pct: (vol * 100.0).round() as u32,
        vol_muted: muted,
        audio_playing: false,
        audio_hold_ticks: 0,
        media_opt_until_ms: 0,
        now_playing: NowPlayingInfo::default(),
        vinyl_angle: 0.0,
        viz_level: 0.0,
        viz_timer_active: false,
        cpu_pct: 0,
        free_ram_gb: get_free_ram_gb().0,
        weather: Default::default(),
        network: Default::default(),
        lang_code: "RU",
        width: w.max(1) as u32,
        height: h.max(1) as u32,
        last_screen: unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) },
        hidden_for_fullscreen: false,
        utf16_buf: Vec::with_capacity(128),
    });
    let state_ptr = Box::into_raw(state);

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            tb_class,
            w!("Rust Shell Taskbar"),
            WS_POPUP,
            x,
            y,
            w,
            h,
            None,
            None,
            instance,
            Some(state_ptr as *const c_void),
        )?
    };

    apply_taskbar_backdrop(hwnd, settings, settings.taskbar_style == TaskbarStyle::FloatingDock);
    unsafe {
        let cptr = GetWindowLongPtrW(cc_hwnd, GWLP_USERDATA) as *mut ControlCenterState;
        if !cptr.is_null() {
            (*cptr).tb_hwnd = hwnd;
        }
        (*state_ptr).tm_hwnd = create_task_menu(main_hwnd, hwnd, settings).unwrap_or_default();
        (*state_ptr).tp_hwnd = create_tray_popup(hwnd, (*state_ptr).tm_hwnd, settings).unwrap_or_default();
        init_tray_host(hwnd, (*state_ptr).tp_hwnd, settings.hide_windows_taskbar);
        let _ = crate::sys_controls::ensure_preloaded_keyboard_layouts_loaded();
        set_media_only_patefon(settings.media_only_patefon);
        crate::sys_controls::set_media_widget_enabled(settings.widget_media);
        start_media_info_poller(hwnd);
        let _ = RegisterShellHookWindow(hwnd);
        (*state_ptr).shellhook_msg = RegisterWindowMessageW(w!("SHELLHOOK"));
        let d = GetDpiForWindow(hwnd);
        if d > 0 {
            (*state_ptr).dpi = d as f32;
        }
        sync_live_slots_from_settings(&mut *state_ptr);
        refresh_windows(&mut *state_ptr);
        bars::setup(&mut *state_ptr);
        let _ = SetTimer(hwnd, 1, 1200, None);
        let _ = SetTimer(hwnd, 4, 1_800_000, None);
        (*state_ptr).network.enable(hwnd,settings.taskbar_enabled && settings.taskbar_network);
        crate::guard::enable(hwnd,settings.taskbar_enabled && settings.taskbar_guard);
        if settings.widget_weather {
            (*state_ptr).weather.fetch(hwnd,&settings.weather_city);
        }
        if settings.taskbar_enabled {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }

    Ok(hwnd)
}

type WndprocFn = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

pub fn update_taskbar_settings(hwnd: HWND, settings: &AppSettings) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TaskbarState;
        if ptr.is_null() {
            return;
        }
        let state = &mut *ptr;
        let weather_changed=state.settings.weather_city!=settings.weather_city||!state.settings.widget_weather||!state.settings.taskbar_enabled;
        state.settings = settings.clone();
        state.settings.normalize_taskbar_layout();
        sync_live_slots_from_settings(state);
        set_tray_host_hide_windows_bar(settings.hide_windows_taskbar);
        set_media_only_patefon(settings.media_only_patefon);
        crate::sys_controls::set_media_widget_enabled(settings.widget_media);
        state.loaded_theme = None;
        state.network.enable(hwnd,settings.taskbar_network && settings.taskbar_enabled && !state.hidden_for_fullscreen);
        crate::guard::enable(hwnd,settings.taskbar_enabled && settings.taskbar_guard);
        state.weather.close(hwnd);
        if settings.widget_weather && settings.taskbar_enabled && weather_changed {
            state.weather.fetch(hwnd,&settings.weather_city);
        }

        if !state.start_hwnd.0.is_null() {
            let sptr = GetWindowLongPtrW(state.start_hwnd, GWLP_USERDATA) as *mut StartMenuState;
            if !sptr.is_null() {
                (*sptr).settings = settings.clone();
                (*sptr).loaded_theme = None;
                apply_popup_backdrop(state.start_hwnd, settings, true);
                let _ = InvalidateRect(state.start_hwnd, None, false);
            }
        }
        if !state.cc_hwnd.0.is_null() {
            let cptr = GetWindowLongPtrW(state.cc_hwnd, GWLP_USERDATA) as *mut ControlCenterState;
            if !cptr.is_null() {
                (*cptr).settings = settings.clone();
                (*cptr).loaded_theme = None;
                apply_popup_backdrop(state.cc_hwnd, settings, true);
                let _ = InvalidateRect(state.cc_hwnd, None, false);
            }
        }
        if !state.cal_hwnd.0.is_null() {
            let kptr = GetWindowLongPtrW(state.cal_hwnd, GWLP_USERDATA) as *mut CalendarState;
            if !kptr.is_null() {
                (*kptr).settings = settings.clone();
                (*kptr).loaded_theme = None;
                apply_popup_backdrop(state.cal_hwnd, settings, true);
                let _ = InvalidateRect(state.cal_hwnd, None, false);
            }
        }

        update_task_menu_settings(state.tm_hwnd, settings);
        update_tray_popup_settings(state.tp_hwnd, settings);
        update_fan_popover_settings(state.fp_hwnd, settings);

        let d = GetDpiForWindow(hwnd);
        if d > 0 {
            state.dpi = d as f32;
        }
        let (x, y, w, h) = compute_taskbar_rect(settings.taskbar_style, settings.hide_windows_taskbar, state.dpi, settings.icon_scale);
        state.width = w.max(1) as u32;
        state.height = h.max(1) as u32;
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
        if let Some(ref target) = state.target {
            let size = target.GetPixelSize();
            if size.width != state.width || size.height != state.height {
                state.release_surface();
            } else {
                target.SetDpi(state.dpi, state.dpi);
            }
        }
        if settings.taskbar_enabled && settings.hide_windows_taskbar {
            let sw = GetSystemMetrics(SM_CXSCREEN).max(800);
            ensure_work_area(sw, y);
        } else {
            restore_default_work_area();
        }
        apply_taskbar_backdrop(hwnd, settings, settings.taskbar_style == TaskbarStyle::FloatingDock);
        bars::setup(state);
        let should_show = settings.taskbar_enabled && !state.hidden_for_fullscreen;
        let _ = ShowWindow(hwnd, if should_show { SW_SHOWNOACTIVATE } else { SW_HIDE });
        let _ = InvalidateRect(hwnd, None, false);
    }
}

fn compute_taskbar_rect(style: TaskbarStyle, win_taskbar_hidden: bool, dpi: f32, icon_scale: f32) -> (i32, i32, i32, i32) {
    let sw = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(800);
    let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(600);
    let scale = (dpi / 96.0).max(1.0);
    let logical_h = (48.0 * (0.76 + 0.24 * icon_scale.clamp(0.85, 1.65))).round().clamp(44.0, 62.0);
    let phys_h = (logical_h * scale).round() as i32;

    let mut work = RECT { left: 0, top: 0, right: sw, bottom: sh };
    if !win_taskbar_hidden {
        unsafe {
            let _ = SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some(&mut work as *mut _ as *mut c_void),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
        }
    }
    let base_bottom = if win_taskbar_hidden { sh } else { work.bottom };

    match style {
        TaskbarStyle::FullWidth => (0, base_bottom - phys_h, sw, phys_h),
        TaskbarStyle::FloatingDock => {
            let w = (sw - 220).clamp((620.0 * scale) as i32, (1100.0 * scale) as i32);
            let x = (sw - w) / 2;
            let y = base_bottom - phys_h - (10.0 * scale) as i32;
            (x, y, w, phys_h)
        }
    }
}

fn apply_taskbar_backdrop(hwnd: HWND, settings: &AppSettings, rounded: bool) {
    unsafe {
        let dark: BOOL = if settings.theme.is_light() { FALSE } else { TRUE };
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const c_void, 4);
        let corner: u32 = if rounded { 2 } else { 1 };
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as *const c_void, 4);
        let margins = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        // Use DWMSBT_NONE (1) on the WS_EX_NOACTIVATE taskbar so Windows 11 DWM never forces
        // an opaque inactive Acrylic fallback and Direct2D per-pixel alpha shows the wallpaper cleanly!
        let none_backdrop: u32 = 1;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &none_backdrop as *const _ as *const c_void, 4);
    }
}

fn apply_popup_backdrop(hwnd: HWND, settings: &AppSettings, rounded: bool) {
    unsafe {
        let dark: BOOL = if settings.theme.is_light() { FALSE } else { TRUE };
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const c_void, 4);
        let corner: u32 = if rounded { 2 } else { 1 };
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as *const c_void, 4);
        let margins = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        let val: u32 = settings.backdrop as u32;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &val as *const _ as *const c_void, 4);
    }
}

unsafe fn get_window_hicons(hwnd: HWND) -> (isize, isize, bool) {
    let cls_icon = GetClassLongPtrW(hwnd, GCLP_HICON) as isize;
    let cls_sm = GetClassLongPtrW(hwnd, GCLP_HICONSM) as isize;

    let responsive = !IsHungAppWindow(hwnd).as_bool();
    let mut res_big: usize = 0;
    let ok_big = if responsive {
        SendMessageTimeoutW(
            hwnd,
            WM_GETICON,
            WPARAM(ICON_BIG as usize),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            30,
            Some(&mut res_big),
        )
    } else {
        LRESULT(0)
    };
    let wm_big = if ok_big.0 != 0 { res_big as isize } else { 0 };

    let mut res_sm: usize = 0;
    let ok_sm2 = if ok_big.0 != 0 {
        SendMessageTimeoutW(
            hwnd,
            WM_GETICON,
            WPARAM(ICON_SMALL2 as usize),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            30,
            Some(&mut res_sm),
        )
    } else {
        LRESULT(0)
    };
    let mut wm_sm = if ok_sm2.0 != 0 && res_sm != 0 {
        res_sm as isize
    } else {
        0
    };
    if wm_sm == 0 && ok_sm2.0 != 0 {
        let ok_sm = SendMessageTimeoutW(
            hwnd,
            WM_GETICON,
            WPARAM(ICON_SMALL as usize),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            30,
            Some(&mut res_sm),
        );
        if ok_sm.0 != 0 && res_sm != 0 {
            wm_sm = res_sm as isize;
        }
    }

    let primary = if wm_big != 0 {
        wm_big
    } else if cls_icon != 0 {
        cls_icon
    } else if wm_sm != 0 {
        wm_sm
    } else {
        cls_sm
    };
    let secondary_sm = if wm_sm != 0 { wm_sm } else { cls_sm };
    let is_dyn = (cls_icon != 0 && wm_big != 0 && wm_big != cls_icon)
        || (cls_sm != 0 && wm_sm != 0 && wm_sm != cls_sm);
    (primary, secondary_sm, is_dyn)
}

unsafe fn is_real_taskbar_window(hwnd: HWND, state: &TaskbarState) -> bool {
    if hwnd == state.hwnd
        || hwnd == state.start_hwnd
        || hwnd == state.cc_hwnd
        || hwnd == state.cal_hwnd
        || hwnd == state.tm_hwnd
        || hwnd == state.tp_hwnd
        || hwnd == state.fp_hwnd
        || !IsWindowVisible(hwnd).as_bool()
    {
        return false;
    }
    let mut cloaked: u32 = 0;
    let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut c_void, 4);
    if cloaked != 0 {
        return false;
    }
    let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    let is_app = (ex_style & WS_EX_APPWINDOW.0) != 0;
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 && !is_app {
        return false;
    }
    if (ex_style & WS_EX_NOACTIVATE.0) != 0 && !is_app {
        return false;
    }
    if (ex_style & WS_EX_LAYERED.0) != 0 {
        let mut alpha: u8 = 255;
        let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
        if GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)).is_ok()
            && (flags.0 & LWA_ALPHA.0) != 0
            && alpha == 0
        {
            return false;
        }
    }
    if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
        if !owner.0.is_null() && !is_app {
            return false;
        }
    }
    // Filter 0x0 or tiny non-minimized ghost/helper windows (e.g. PseudoConsoleWindow / invisible hosts)
    if !IsIconic(hwnd).as_bool() {
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_ok() {
            if (rc.right - rc.left) < 16 || (rc.bottom - rc.top) < 16 {
                return false;
            }
        }
    }
    // Filter known Windows system phantom window classes & internal explorer.exe shell windows
    let mut cls_buf = [0u16; 64];
    let clen = GetClassNameW(hwnd, &mut cls_buf);
    let cls = if clen > 0 {
        String::from_utf16_lossy(&cls_buf[..clen as usize])
    } else {
        String::new()
    };
    if matches!(
        cls.as_str(),
        "PseudoConsoleWindow"
            | "Ghost" // DWM already has an application button for the hung original.
            | "Windows.UI.Core.CoreWindow"
            | "ApplicationManager_ImmersiveShellWindow"
            | "ApplicationManager_DesktopShellWindow"
            | "EdgeUiInputTopWndClass"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Shell_InputSwitchTopLevelWindow"
            | "XamlExplorerHostIslandWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "NotifyIconOverflowWindow"
            | "TaskListThumbnailWnd"
            | "MultitaskingViewFrame"
            | "ForegroundStaging"
            | "NativeHWNDHost"
            | "Windows.UI.Input.InputSite.WindowClass"
            | "DummyDWMListenerWindow"
            | "RustShellDesktopWidgetClass"
            | "RustShellFanPopoverClass"
            | "Progman"
            | "WorkerW"
            | "IME"
            | "MSCTFIME UI"
    ) {
        return false;
    }

    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != 0 {
        // Never leak auxiliary internal popups of rust-explorer.exe onto the taskbar,
        // while allowing standalone Settings and Shot Editor windows when open/minimized!
        if pid == std::process::id()
            && hwnd != state.main_hwnd
            && !matches!(
                cls.as_str(),
                "RustShotEditorWindowClass" | "RustShellSettingsWindowClass"
            )
        {
            return false;
        }
        // Windows explorer.exe hosts many invisible/XAML shell windows that look like a folder
        // icon on the taskbar — only real File Explorer folder windows and standard dialogs belong here.
        if let Some(exe) = get_process_exe_path(pid) {
            if let Some(name) = exe.file_name().and_then(|s| s.to_str()) {
                if name.eq_ignore_ascii_case("explorer.exe")
                    && !matches!(cls.as_str(), "CabinetWClass" | "ExploreWClass" | "#32770")
                {
                    return false;
                }
            }
        }
    }
    true
}

fn refresh_windows(state: &mut TaskbarState) {
    state.groups.clear();
    let fg = unsafe { GetForegroundWindow() };
    if !fg.0.is_null()
        && fg != state.hwnd
        && fg != state.start_hwnd
        && fg != state.cc_hwnd
        && fg != state.cal_hwnd
        && fg != state.tm_hwnd
        && fg != state.tp_hwnd
        && fg != state.fp_hwnd
    {
        state.last_external_fg = fg;
    }

    unsafe {
        let (_, _, hkl) = crate::sys_controls::resolve_window_input_targets_and_hkl(state.last_external_fg);
        let lang_id = (hkl.0 as usize) & 0xFFFF;
        state.lang_code = if lang_id == 0x0419 { "RU" } else { "EN" };
    }

    let (vol, muted) = get_cached_master_audio();
    state.vol_pct = (vol * 100.0).round() as u32;
    state.vol_muted = muted;
    if state.settings.widget_media {
        let now_ms = unsafe { GetTickCount64() };
        if now_ms >= state.media_opt_until_ms {
            let np = get_now_playing();
            let smtc_playing = np.playing;
            let has_np = !np.title.is_empty() || !np.artist.is_empty();
            state.now_playing = np;
            if state.settings.media_only_patefon || has_np {
                // Trust the player's own playback state so sounds from Firefox/Bitrix never
                // falsely spin the vinyl or advance the progress bar while Patefon is paused!
                state.audio_playing = smtc_playing;
                state.audio_hold_ticks = 0;
            } else {
                let peak = get_cached_audio_peak();
                if smtc_playing || peak > 0.0008 {
                    state.audio_playing = true;
                    state.audio_hold_ticks = 2;
                } else if state.audio_hold_ticks > 0 {
                    state.audio_hold_ticks -= 1;
                } else {
                    state.audio_playing = false;
                }
            }
        }
    }
    if state.settings.widget_cpu_ram {
        state.cpu_pct = get_cpu_usage_pct();
        state.free_ram_gb = get_free_ram_gb().0;
    }

    struct EnumCtx<'a> {
        state_ptr: *const TaskbarState,
        groups: &'a mut Vec<TaskGroup>,
        popup_notifs: &'a mut Vec<(isize, String)>,
        sw: i32,
        fg: HWND,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut EnumCtx);
        let st = &*ctx.state_ptr;
        if !is_real_taskbar_window(hwnd, st) {
            // Detect custom topmost notification popup windows of Bitrix24 (`topmost.show.html` /
            // `BXIM.desktop.topmostWindow`) & messengers so incoming background popups increment
            // the numeric counter even before/without WPN notifications!
            if IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
                let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                if (ex_style & WS_EX_TOPMOST.0) != 0 {
                    let mut rc = RECT::default();
                    if GetWindowRect(hwnd, &mut rc).is_ok() {
                        let pw = rc.right - rc.left;
                        let ph = rc.bottom - rc.top;
                        if (200..=540).contains(&pw)
                            && (55..=500).contains(&ph)
                            && rc.right >= ctx.sw - 200
                        {
                            let mut npid: u32 = 0;
                            GetWindowThreadProcessId(hwnd, Some(&mut npid));
                            if npid != 0 && npid != std::process::id() {
                                if let Some(exe_low) = get_process_exe_path(npid).and_then(|p| {
                                    p.file_name().map(|s| s.to_string_lossy().to_lowercase())
                                }) {
                                    if is_messenger_exe_name(&exe_low) {
                                        let fam = canonical_app_family(&exe_low).to_string();
                                        if !fam.is_empty() {
                                            ctx.popup_notifs.push((hwnd.0 as isize, fam));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            return TRUE;
        }
        let mut buf = [0u16; 128];
        let len = GetWindowTextW(hwnd, &mut buf);
        if len <= 0 {
            return TRUE;
        }
        let title = String::from_utf16_lossy(&buf[..len as usize]);
        if title == "Program Manager" || title == "Windows Input Experience" {
            return TRUE;
        }

        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let is_self = hwnd == st.main_hwnd;
        let is_active = hwnd == ctx.fg;
        let (hicon, hicon_small, hicon_is_dynamic) = if is_self {
            (0, 0, false)
        } else {
            get_window_hicons(hwnd)
        };
        let unread = if is_self { 0 } else { parse_unread_badge(&title) };

        if let Some(existing) = ctx.groups.iter_mut().find(|g| g.pid == pid && pid != 0) {
            existing.count += 1;
            existing.unread_count = existing.unread_count.max(unread);
            existing.windows.push((hwnd, title.clone()));
            if is_active {
                existing.active = true;
                existing.primary_hwnd = hwnd;
                existing.title = title;
            }
            if hicon_is_dynamic && hicon != 0 {
                existing.hicon = hicon;
                existing.hicon_is_dynamic = true;
            } else if existing.hicon == 0 && hicon != 0 {
                existing.hicon = hicon;
            }
            if existing.hicon_small == 0 && hicon_small != 0 {
                existing.hicon_small = hicon_small;
            }
        } else {
            ctx.groups.push(TaskGroup {
                primary_hwnd: hwnd,
                pid,
                exe_path: None,
                exe_path_low: String::new(),
                exe_name_low: String::new(),
                count: 1,
                windows: vec![(hwnd, title.clone())],
                title,
                active: is_active,
                hicon,
                hicon_small,
                hicon_is_dynamic,
                dynamic_icon_hicon: 0,
                dynamic_icon_hash: 0,
                unread_count: unread,
                has_window_icon_badge: false,
                has_tray_alert: false,
                is_self,
            });
        }
        TRUE
    }

    let sw_now = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(800);
    let mut local_groups = Vec::with_capacity(16);
    let mut popup_notifs: Vec<(isize, String)> = Vec::new();
    let mut ctx = EnumCtx {
        state_ptr: state as *const TaskbarState,
        groups: &mut local_groups,
        popup_notifs: &mut popup_notifs,
        sw: sw_now,
        fg,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    for g in &mut local_groups {
        if !g.is_self && g.pid != 0 {
            let cached = state
                .pid_exe_cache
                .entry(g.pid)
                .or_insert_with(|| get_process_exe_path(g.pid))
                .clone();
            if let Some(ref p) = cached {
                g.exe_path_low = p.to_string_lossy().to_lowercase();
                g.exe_name_low = p
                    .file_name()
                    .map(|s| s.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
            }
            g.exe_path = cached;
        }
    }
    let live_popup_set: HashSet<isize> = popup_notifs.iter().map(|&(h, _)| h).collect();
    state
        .seen_popup_notif_hwnds
        .retain(|h| live_popup_set.contains(h));
    for (nh, fam) in popup_notifs {
        if state.seen_popup_notif_hwnds.insert(nh) {
            let is_fg = local_groups
                .iter()
                .any(|g| !g.is_self && g.active && canonical_app_family(&g.exe_name_low) == fam);
            if !is_fg {
                let c = state.toast_unread_by_family.entry(fam).or_insert(0);
                *c = c.saturating_add(1).min(999);
            }
        }
    }
    if !local_groups.iter().any(|g| g.is_self) && !state.main_hwnd.0.is_null() {
        local_groups.insert(
            0,
            TaskGroup {
                primary_hwnd: state.main_hwnd,
                pid: 0,
                exe_path: None,
                exe_path_low: String::new(),
                exe_name_low: String::new(),
                count: 0,
                title: "Rust Explorer".to_string(),
                windows: vec![(state.main_hwnd, "Rust Explorer".to_string())],
                active: false,
                hicon: 0,
                hicon_small: 0,
                hicon_is_dynamic: false,
                dynamic_icon_hicon: 0,
                dynamic_icon_hash: 0,
                unread_count: 0,
                has_window_icon_badge: false,
                has_tray_alert: false,
                is_self: true,
            },
        );
    }
    // Keep stable taskbar order (EnumWindows returns Z-order, which jumps on focus/minimize!)
    for g in &mut local_groups {
        if g.is_self || g.pid == 0 {
            continue;
        }
        if !state.pid_order.contains(&g.pid) {
            state.pid_order.push(g.pid);
        }
        if g.hicon != 0 {
            state.pid_hicons.insert(g.pid, g.hicon);
        } else if let Some(&cached_icon) = state.pid_hicons.get(&g.pid) {
            g.hicon = cached_icon;
        }
    }
    state
        .pid_order
        .retain(|pid| local_groups.iter().any(|g| !g.is_self && g.pid == *pid));
    state
        .pid_hicons
        .retain(|pid, _| state.pid_order.contains(pid));
    state
        .pid_exe_cache
        .retain(|pid, _| state.pid_order.contains(pid));
    state
        .pid_initial_hicon
        .retain(|pid, _| state.pid_order.contains(pid));
    state.slot_anim_x.retain(|k, _| match k {
        AnimKey::Pid(pid) => state.pid_order.contains(pid),
        _ => true,
    });
    state
        .flashing_pids
        .retain(|pid| state.pid_order.contains(pid));
    for g in &local_groups {
        if g.active && g.pid != 0 {
            state.flashing_pids.remove(&g.pid);
        }
    }
    ensure_taskband_alive();

    local_groups.sort_by_key(|g| {
        if g.is_self {
            (0usize, 0usize)
        } else {
            let pos = state
                .pid_order
                .iter()
                .position(|&p| p == g.pid)
                .unwrap_or(usize::MAX);
            (1usize, pos)
        }
    });
    state.groups = local_groups;
    state.pid_bitmap_cache.retain(|pid, _| state.pid_order.contains(pid));
    state.icon_cache.retain(|icon, _| state.groups.iter().any(|g| g.hicon == *icon));
    reconcile_live_slots_with_groups(state);
    let mut live_hwnds: HashSet<isize> = HashSet::with_capacity(32);
    for g in &state.groups {
        if g.is_self {
            continue;
        }
        for &(wh, _) in &g.windows {
            let raw = wh.0 as isize;
            live_hwnds.insert(raw);
            if state.taskbar_button_notified.insert(raw) {
                notify_taskbar_button_created(wh);
            }
        }
    }
    state
        .taskbar_button_notified
        .retain(|h| live_hwnds.contains(h));
    let visible_pids: Vec<u32> = state
        .groups
        .iter()
        .filter(|g| !g.is_self && g.pid != 0)
        .map(|g| g.pid)
        .collect();
    state.tray_icons = get_tray_icons(&visible_pids);
    sync_group_tray_alerts(state);
}

fn ensure_exe_base_icons<'a>(
    cache: &'a mut HashMap<String, Vec<Box<IconBgra32>>>,
    family: &str,
    pid: u32,
    fallback_exe: Option<&PathBuf>,
) -> &'a [Box<IconBgra32>] {
    if !cache.contains_key(family) {
        let mut bases = Vec::new();
        let exe_opt = fallback_exe.cloned().or_else(|| get_process_exe_path(pid));
        if let Some(ep) = exe_opt {
            for sz in [32i32, 16i32] {
                let hi = extract_hires_exe_hicon(&ep, sz);
                if hi != 0 {
                    if let Some(px) = unsafe { render_hicon_bgra32(hi) } {
                        bases.push(px);
                    }
                    unsafe {
                        let _ = DestroyIcon(HICON(hi as *mut c_void));
                    }
                }
            }
        }
        cache.insert(family.to_string(), bases);
    }
    cache.get(family).map(|v| v.as_slice()).unwrap_or(&[])
}

fn sync_group_tray_alerts(state: &mut TaskbarState) {
    // Drop obsolete icon generations on refresh instead of waiting for a full cache.
    let tray = &state.tray_icons;
    state.tray_badge_gen_cache.retain(|&(h, gen), _| {
        tray.iter().any(|e| e.hicon == h && e.icon_gen == gen)
    });
    let inline: Vec<_> = tray.iter().take(5).map(|e| e.icon_cache_key()).collect();
    state.tray_icon_cache.retain(|k, _| inline.contains(k));

    // Channel A: Poll Windows 10/11 WPN Notification & Badge DB (0.002ms stat check when idle!)
    let wpn_snap = poll_wpn_notifications();
    state.wpn_badges = wpn_snap.badges;
    for (fam, cnt) in wpn_snap.new_toasts {
        let is_fg = state
            .groups
            .iter()
            .any(|g| !g.is_self && g.active && canonical_app_family(&g.exe_name_low) == fam);
        if !is_fg && cnt > 0 {
            let entry = state.toast_unread_by_family.entry(fam).or_insert(0);
            *entry = entry.saturating_add(cnt).min(999);
        }
    }

    for g in &mut state.groups {
        if g.is_self || g.pid == 0 {
            continue;
        }
        g.has_window_icon_badge = false;
        g.has_tray_alert = false;
        let g_family = canonical_app_family(&g.exe_name_low).to_string();

        // Focusing/activating an app clears transient toast-arrival counters
        if g.active && !g_family.is_empty() {
            state.toast_unread_by_family.remove(&g_family);
        }

        // Sfera publishes an absolute count, including zero. Tray updates can
        // arrive before the full window refresh, so sample its caption now.
        if g.exe_name_low == "sfera.exe" {
            let count = g.windows.iter().find_map(|&(window, _)| {
                let mut buf = [0u16; 96];
                let len = unsafe { GetWindowTextW(window, &mut buf) };
                (len > 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
                    .and_then(|s| sfera_count(&s))
            }).or_else(|| state.tray_icons.iter().filter(|t| t.pid == g.pid)
                .find_map(|t| sfera_count(&t.raw_tooltip)));
            if let Some(n) = count {
                g.unread_count = n;
                state.toast_unread_by_family.remove(&g_family);
                continue;
            }
        }

        // Channel B: ITaskbarList3::SetOverlayIcon description atom (`WM_USER + 85`)
        let ov_desc = g
            .windows
            .iter()
            .find_map(|&(wh, _)| get_overlay_description(wh))
            .or_else(|| get_overlay_description_by_pid(g.pid))
            .or_else(|| get_overlay_description_by_exe(&g.exe_name_low));
        if let Some(desc) = ov_desc {
            let (cnt, alert) = parse_overlay_description_badge(&desc);
            if cnt > 0 {
                g.unread_count = g.unread_count.max(cnt);
            }
            if alert {
                g.has_tray_alert = true;
            }
        }

        // Channel C: Windows WPN `<badge value="..."/>` & background Toast counter
        if !g_family.is_empty() {
            if let Some(wb) = state.wpn_badges.get(&g_family) {
                if wb.count > 0 {
                    g.unread_count = g.unread_count.max(wb.count);
                }
                if wb.has_alert {
                    g.has_tray_alert = true;
                }
            }
            if let Some(&tc) = state.toast_unread_by_family.get(&g_family) {
                if tc > 0 {
                    g.unread_count = g.unread_count.max(tc);
                }
            }
        }

        let is_messenger = is_messenger_exe_name(&g.exe_name_low);

        // Channel D: Live Window `WM_GETICON` (`ICON_BIG` & `ICON_SMALL`) pixel-fingerprint & badge diff
        // Works on Chromium/CEF/Electron windows (like Bitrix24 `Chrome_WidgetWin_1`) where `GCLP_HICON == 0`
        // AND detects in-place reused Win32 `HICON` handles!
        if is_messenger && !g_family.is_empty() {
            let bases_slice =
                ensure_exe_base_icons(&mut state.exe_base_icons_cache, &g_family, g.pid, None);
            let base_refs: Vec<&IconBgra32> = bases_slice.iter().map(|b| b.as_ref()).collect();

            for candidate_hi in [g.hicon, g.hicon_small] {
                if candidate_hi == 0 {
                    continue;
                }
                if let Some(px) = unsafe { render_hicon_bgra32(candidate_hi) } {
                    let h = hash_bgra32(&px);
                    if detect_bgra32_badge_vs_bases(&px, &base_refs) {
                        g.has_window_icon_badge = true;
                        g.hicon_is_dynamic = true;
                        g.dynamic_icon_hicon = candidate_hi;
                        g.dynamic_icon_hash = h;
                        break;
                    }
                }
            }
        }

        // Channel E: System Tray Icons (`Bitrix24.exe` <-> `BDisk.exe` canonical family match!)
        for te in &state.tray_icons {
            let same_pid = te.pid == g.pid;
            let same_family = !same_pid
                && !g_family.is_empty()
                && te
                    .exe_path
                    .as_ref()
                    .and_then(|p| p.file_name().map(|s| s.to_string_lossy().to_lowercase()))
                    .map(|n| canonical_app_family(&n) == g_family)
                    .unwrap_or(false);
            if !same_pid && !same_family {
                continue;
            }
            if !te.raw_tooltip.is_empty() {
                let u = parse_unread_badge(&te.raw_tooltip);
                if u > 0 {
                    g.unread_count = g.unread_count.max(u);
                }
            }
            if is_messenger && te.hicon != 0 && !g_family.is_empty() {
                let has_tray_badge = if te.icon_gen != 0 {
                    if let Some(&cached) = state.tray_badge_gen_cache.get(&(te.hicon, te.icon_gen))
                    {
                        cached
                    } else {
                        let bases_slice = ensure_exe_base_icons(
                            &mut state.exe_base_icons_cache,
                            &g_family,
                            g.pid,
                            te.exe_path.as_ref(),
                        );
                        let base_refs: Vec<&IconBgra32> =
                            bases_slice.iter().map(|b| b.as_ref()).collect();
                        let det = unsafe { render_hicon_bgra32(te.hicon) }
                            .map(|px| detect_bgra32_badge_vs_bases(&px, &base_refs))
                            .unwrap_or(false);
                        state
                            .tray_badge_gen_cache
                            .insert((te.hicon, te.icon_gen), det);
                        det
                    }
                } else {
                    // ExplorerToolbar icon with no generation counter: sample live 32x32 pixels (~0.02ms)
                    let bases_slice = ensure_exe_base_icons(
                        &mut state.exe_base_icons_cache,
                        &g_family,
                        g.pid,
                        te.exe_path.as_ref(),
                    );
                    let base_refs: Vec<&IconBgra32> =
                        bases_slice.iter().map(|b| b.as_ref()).collect();
                    unsafe { render_hicon_bgra32(te.hicon) }
                        .map(|px| detect_bgra32_badge_vs_bases(&px, &base_refs))
                        .unwrap_or(false)
                };
                if has_tray_badge {
                    g.has_tray_alert = true;
                }
            }
        }
    }
    state.dynamic_icon_bitmap_cache.retain(|hash, _| {
        state.groups.iter().any(|g| g.dynamic_icon_hash == *hash)
    });
}

impl TaskbarState {
    fn release_surface(&mut self) {
        self.target = None;
        self.buffer.clear();
        self.loaded_theme = None;
        self.icon_cache.clear();
        self.dynamic_icon_bitmap_cache.clear();
        self.pid_bitmap_cache.clear();
        self.pinned_icon_cache.clear();
        self.tray_icon_cache.clear();
        self.overlay_icon_cache.clear();
        self.b_dock = None;
        self.b_pill = None;
        self.b_border = None;
        self.b_divider = None;
        self.b_text = None;
        self.b_muted = None;
        self.b_soft = None;
        self.b_hover = None;
        self.b_accent = None;
        self.b_ffront = None;
        self.b_fback = None;
        self.b_danger = None;
        self.b_badge_white = None;
        self.b_badge_on_accent = None;
        self.b_badge_ring = None;
        self.b_media_prog = None;
        self.b_media_rail = None;
    }

    fn ensure_target(&mut self) -> Result<()> {
        if self.target.is_none() {
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: self.dpi,
                dpiY: self.dpi,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U { width: self.width.max(1), height: self.height.max(1) },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            self.target = Some(self.buffer.create(&self.factory, &rt_props, &hwnd_props)?);
            self.loaded_theme = None;
            self.icon_cache.clear();
            self.dynamic_icon_bitmap_cache.clear();
            self.pid_bitmap_cache.clear();
            self.pinned_icon_cache.clear();
            self.tray_icon_cache.clear();
            self.overlay_icon_cache.clear();
        }

        if self.loaded_theme != Some(self.settings.theme) {
            let rt: ID2D1RenderTarget = self.target.as_ref().unwrap().cast()?;
            let p = self.settings.theme.palette();
            let mk = |col: D2D1_COLOR_F| -> Result<ID2D1SolidColorBrush> {
                unsafe { rt.CreateSolidColorBrush(&col, None) }
            };
            let mut dock_col = p.dock;
            dock_col.a = self.settings.taskbar_opacity.clamp(0.0, 1.0);
            self.b_dock = Some(mk(dock_col)?);
            self.b_pill = Some(mk(p.pill)?);
            self.b_border = Some(mk(p.border)?);
            let mut div_col = p.text;
            div_col.a = if self.settings.theme.is_light() { 0.24 } else { 0.30 };
            self.b_divider = Some(mk(div_col)?);
            self.b_text = Some(mk(p.text)?);
            self.b_muted = Some(mk(p.muted)?);
            self.b_soft = Some(mk(p.accent_soft)?);
            self.b_hover = Some(mk(p.hover)?);
            self.b_accent = Some(mk(p.accent)?);
            self.b_ffront = Some(mk(p.folder_front)?);
            self.b_fback = Some(mk(p.folder_back)?);
            let mut danger_solid = p.danger;
            danger_solid.a = 1.0;
            self.b_danger = Some(mk(danger_solid)?);
            let white_solid = D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
            let dark_solid = D2D1_COLOR_F { r: 0.04, g: 0.06, b: 0.11, a: 1.0 };
            let accent_lum = 0.299 * p.accent.r + 0.587 * p.accent.g + 0.114 * p.accent.b;
            self.b_badge_white = Some(mk(white_solid)?);
            self.b_badge_on_accent = Some(mk(if accent_lum > 0.56 { dark_solid } else { white_solid })?);
            let ring_col = if self.settings.theme.is_light() {
                D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.92 }
            } else {
                D2D1_COLOR_F { r: 0.05, g: 0.07, b: 0.12, a: 0.88 }
            };
            self.b_badge_ring = Some(mk(ring_col)?);
            let mut mprog = p.accent;
            mprog.a = if self.settings.theme.is_light() { 0.24 } else { 0.34 };
            self.b_media_prog = Some(mk(mprog)?);
            let mut mrail = p.border;
            mrail.a = if self.settings.theme.is_light() { 0.24 } else { 0.30 };
            self.b_media_rail = Some(mk(mrail)?);
            self.loaded_theme = Some(self.settings.theme);
        }
        Ok(())
    }

    fn draw_str(&mut self, target: &ID2D1RenderTarget, text: &str, fmt: &IDWriteTextFormat, rect: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
        self.utf16_buf.clear();
        self.utf16_buf.extend(text.encode_utf16());
        unsafe {
            target.DrawText(&self.utf16_buf, fmt, &rect, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_running_group_slot(
        &mut self,
        target: &ID2D1RenderTarget,
        g: &TaskGroup,
        draw_x: f32,
        item_w: f32,
        h: f32,
        icon_px: f32,
        hit_i: usize,
        b_pill: &ID2D1SolidColorBrush,
        b_border: &ID2D1SolidColorBrush,
        b_hover: &ID2D1SolidColorBrush,
        b_fback: &ID2D1SolidColorBrush,
        b_ffront: &ID2D1SolidColorBrush,
        b_accent: &ID2D1SolidColorBrush,
        b_muted: &ID2D1SolidColorBrush,
        b_danger: &ID2D1SolidColorBrush,
        b_badge_ring: &ID2D1SolidColorBrush,
        b_badge_white: &ID2D1SolidColorBrush,
        b_badge_on_accent: &ID2D1SolidColorBrush,
        b_text: &ID2D1SolidColorBrush,
        tiny_fmt: &IDWriteTextFormat,
        text_fmt: &IDWriteTextFormat,
    ) {
        let r = D2D_RECT_F { left: draw_x, top: 5.0, right: draw_x + item_w, bottom: h - 5.0 };
        unsafe {
            if g.active {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 9.0, radiusY: 9.0 }, b_pill);
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 9.0, radiusY: 9.0 }, b_border, 1.0, None);
            } else if self.hover_hit == Some(hit_i) && !self.dragging {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 9.0, radiusY: 9.0 }, b_hover);
            }

            let ix = (if self.settings.taskbar_compact { draw_x + (item_w - icon_px) * 0.5 } else { draw_x + 10.0 }).round();
            let iy = ((h - icon_px) * 0.5 - 1.0).round();

            let is_dynamic_icon = g.dynamic_icon_hash != 0
                || (g.hicon != 0
                    && (g.hicon_is_dynamic
                        || self
                            .pid_initial_hicon
                            .get(&g.pid)
                            .map(|&init| init != g.hicon)
                            .unwrap_or(false)));
            let chosen_bmp = if g.dynamic_icon_hash != 0 {
                self.dynamic_icon_bitmap_cache
                    .get(&g.dynamic_icon_hash)
                    .or_else(|| self.pid_bitmap_cache.get(&g.pid))
                    .or_else(|| self.icon_cache.get(&g.hicon))
            } else if is_dynamic_icon {
                self.icon_cache.get(&g.hicon).or_else(|| self.pid_bitmap_cache.get(&g.pid))
            } else {
                self.pid_bitmap_cache.get(&g.pid).or_else(|| self.icon_cache.get(&g.hicon))
            };

            if g.is_self {
                draw_folder_icon(target, ix, iy + 2.0, icon_px / 20.0, b_fback, b_ffront);
            } else if let Some(bmp) = chosen_bmp {
                target.DrawBitmap(
                    bmp,
                    Some(&D2D_RECT_F { left: ix, top: iy, right: ix + icon_px, bottom: iy + icon_px }),
                    1.0,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            } else {
                draw_gear_icon(target, ix + icon_px * 0.5, iy + icon_px * 0.5, b_accent);
            }

            let (ov_hicon, ov_gen) = if g.is_self || g.exe_name_low == "sfera.exe" {
                (0, 0)
            } else {
                g.windows
                    .iter()
                    .map(|&(wh, _)| get_overlay_icon(wh))
                    .find(|&(ic, _)| ic != 0)
                    .or_else(|| {
                        let by_pid = get_overlay_icon_by_pid(g.pid);
                        if by_pid.0 != 0 { Some(by_pid) } else { None }
                    })
                    .unwrap_or_else(|| get_overlay_icon_by_exe(&g.exe_name_low))
            };
            if ov_hicon != 0 && ov_gen != 0 && g.unread_count == 0 {
                if let Some(ov_bmp) = self.overlay_icon_cache.get(&ov_gen) {
                    let ov_sz = (18.0 * self.settings.icon_scale.clamp(0.95, 1.35)).round();
                    let ox = (ix + icon_px - ov_sz + 4.5).round();
                    let oy = (iy + icon_px - ov_sz + 4.0).round();
                    target.DrawBitmap(
                        ov_bmp,
                        Some(&D2D_RECT_F { left: ox, top: oy, right: ox + ov_sz, bottom: oy + ov_sz }),
                        1.0,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                }
            }

            let is_flashing = !g.is_self && self.flashing_pids.contains(&g.pid);

            if !g.is_self || g.count > 0 {
                let ind_w = if g.active { 16.0 } else if is_flashing { 12.0 } else { 6.0 };
                let ind_l = draw_x + (item_w - ind_w) * 0.5;
                target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: ind_l, top: h - 7.5, right: ind_l + ind_w, bottom: h - 4.5 },
                        radiusX: 1.5,
                        radiusY: 1.5,
                    },
                    if g.unread_count > 0
                        || ov_hicon != 0
                        || g.has_window_icon_badge
                        || g.has_tray_alert
                        || is_flashing
                    {
                        b_danger
                    } else if g.active {
                        b_accent
                    } else {
                        b_muted
                    },
                );
            }

            if g.unread_count > 0 {
                let bw = if g.unread_count > 9 { 20.0 } else { 15.0 };
                let bx0 = draw_x + item_w - bw - 1.5;
                let badge_r = D2D_RECT_F { left: bx0, top: 2.5, right: bx0 + bw, bottom: 17.5 };
                let rr = D2D1_ROUNDED_RECT { rect: badge_r, radiusX: 7.5, radiusY: 7.5 };
                target.FillRoundedRectangle(&rr, b_danger);
                target.DrawRoundedRectangle(&rr, b_badge_ring, 1.2, None);
            } else if (g.has_tray_alert || is_flashing)
                && ov_hicon == 0
                && !g.has_window_icon_badge
            {
                let bx0 = draw_x + item_w - 13.5;
                let badge_r = D2D_RECT_F { left: bx0, top: 3.0, right: bx0 + 11.0, bottom: 14.0 };
                let rr = D2D1_ROUNDED_RECT { rect: badge_r, radiusX: 5.5, radiusY: 5.5 };
                target.FillRoundedRectangle(&rr, b_danger);
                target.DrawRoundedRectangle(&rr, b_badge_ring, 1.3, None);
            } else if g.count > 1 {
                let bw = if g.count > 9 { 19.0 } else { 15.0 };
                let bx0 = draw_x + item_w - bw - 1.5;
                let badge_r = D2D_RECT_F { left: bx0, top: 2.5, right: bx0 + bw, bottom: 17.5 };
                let rr = D2D1_ROUNDED_RECT { rect: badge_r, radiusX: 7.5, radiusY: 7.5 };
                target.FillRoundedRectangle(&rr, b_accent);
                target.DrawRoundedRectangle(&rr, b_badge_ring, 1.2, None);
            }
        }

        if g.unread_count > 0 {
            let bw = if g.unread_count > 9 { 20.0 } else { 15.0 };
            let bx0 = draw_x + item_w - bw - 1.5;
            let badge_txt = if g.unread_count > 99 { "99".to_string() } else { format!("{}", g.unread_count) };
            self.draw_str(target, &badge_txt, tiny_fmt, D2D_RECT_F { left: bx0, top: 2.0, right: bx0 + bw, bottom: 17.5 }, b_badge_white);
        } else if g.count > 1 {
            let bw = if g.count > 9 { 19.0 } else { 15.0 };
            let bx0 = draw_x + item_w - bw - 1.5;
            let badge_txt = if g.count > 99 { "99".to_string() } else { format!("{}", g.count) };
            self.draw_str(target, &badge_txt, tiny_fmt, D2D_RECT_F { left: bx0, top: 2.0, right: bx0 + bw, bottom: 17.5 }, b_badge_on_accent);
        }

        if !self.settings.taskbar_compact {
            self.draw_str(target, &g.title, text_fmt, D2D_RECT_F { left: draw_x + icon_px + 16.0, top: 5.0, right: draw_x + item_w - 8.0, bottom: h - 7.0 }, b_text);
        }
    }

    fn render(&mut self) -> Result<()> {
        self.hits.clear();
        self.ensure_target()?;
        let target = self.target.as_ref().unwrap().clone();
        let scale = (self.dpi / 96.0).max(1.0);
        let w = self.width as f32 / scale;
        let h = self.height as f32 / scale;

        let b_dock = self.b_dock.as_ref().unwrap().clone();
        let b_pill = self.b_pill.as_ref().unwrap().clone();
        let b_border = self.b_border.as_ref().unwrap().clone();
        let b_divider = self.b_divider.as_ref().unwrap().clone();
        let b_text = self.b_text.as_ref().unwrap().clone();
        let b_muted = self.b_muted.as_ref().unwrap().clone();
        let b_soft = self.b_soft.as_ref().unwrap().clone();
        let b_hover = self.b_hover.as_ref().unwrap().clone();
        let b_media_prog = self.b_media_prog.as_ref().unwrap().clone();
        let b_media_rail = self.b_media_rail.as_ref().unwrap().clone();
        let b_accent = self.b_accent.as_ref().unwrap().clone();
        let b_ffront = self.b_ffront.as_ref().unwrap().clone();
        let b_fback = self.b_fback.as_ref().unwrap().clone();
        let b_danger = self.b_danger.as_ref().unwrap().clone();
        let b_badge_white = self.b_badge_white.as_ref().unwrap().clone();
        let b_badge_on_accent = self.b_badge_on_accent.as_ref().unwrap().clone();
        let b_badge_ring = self.b_badge_ring.as_ref().unwrap().clone();

        let text_fmt = self.text_fmt.clone();
        let small_fmt = self.small_fmt.clone();
        let tiny_fmt = self.tiny_center_fmt.clone();
        let time_fmt = self.right_time_fmt.clone();
        let date_fmt = self.right_date_fmt.clone();
        let media_title_fmt = self.media_title_fmt.clone();
        let media_artist_fmt = self.media_artist_fmt.clone();

        if self.icon_cache.len() > 64 {
            self.icon_cache.clear();
        }
        if self.dynamic_icon_bitmap_cache.len() > 64 {
            self.dynamic_icon_bitmap_cache.clear();
        }
        if self.pid_bitmap_cache.len() > 64 {
            self.pid_bitmap_cache.clear();
        }
        if self.pinned_icon_cache.len() > 32 {
            self.pinned_icon_cache.clear();
        }
        if self.tray_icon_cache.len() > 64 {
            self.tray_icon_cache.clear();
        }
        let tray_icons = self.tray_icons.clone();
        let inline_tray_max = 5usize;
        for e in tray_icons.iter().take(inline_tray_max) {
            let key = e.icon_cache_key();
            if key != 0 && !self.tray_icon_cache.contains_key(&key) {
                let mut loaded = false;
                if e.hicon != 0 {
                    if let Some(bmp) = unsafe { hicon_to_d2d_bitmap_sized(&target, e.hicon, 48) } {
                        self.tray_icon_cache.insert(key, bmp);
                        loaded = true;
                    }
                }
                if !loaded {
                    let exe_opt = e.exe_path.clone().or_else(|| {
                        if e.pid != 0 { get_process_exe_path(e.pid) } else { None }
                    });
                    if let Some(exe) = exe_opt {
                        let hi = extract_hires_exe_hicon(&exe, 48);
                        if hi != 0 {
                            if let Some(bmp) = unsafe { hicon_to_d2d_bitmap_sized(&target, hi, 48) } {
                                self.tray_icon_cache.insert(key, bmp);
                            }
                            unsafe {
                                let _ = DestroyIcon(HICON(hi as *mut c_void));
                            }
                        }
                    }
                }
            }
        }
        let groups = self.groups.clone();
        for g in &groups {
            if !g.is_self && g.pid != 0 {
                // Track dynamic WM_GETICON updates by BOTH pixel hash (for reused HICON handles!)
                // and handle changes so badged window icons always update immediately!
                if g.dynamic_icon_hash != 0
                    && g.dynamic_icon_hicon != 0
                    && !self.dynamic_icon_bitmap_cache.contains_key(&g.dynamic_icon_hash)
                {
                    if let Some(bmp) = unsafe { hicon_to_d2d_bitmap_sized(&target, g.dynamic_icon_hicon, 64) } {
                        self.dynamic_icon_bitmap_cache.insert(g.dynamic_icon_hash, bmp);
                    }
                }
                if g.hicon != 0 {
                    let init_hi = *self.pid_initial_hicon.entry(g.pid).or_insert(g.hicon);
                    if (g.hicon_is_dynamic || g.hicon != init_hi) && !self.icon_cache.contains_key(&g.hicon) {
                        if let Some(bmp) = unsafe { hicon_to_d2d_bitmap_sized(&target, g.hicon, 64) } {
                            self.icon_cache.insert(g.hicon, bmp);
                        }
                    }
                }
                if !self.pid_bitmap_cache.contains_key(&g.pid) {
                    // Prefer native 64x64 exe icon for razor-sharp Hi-DPI rendering!
                    let mut inserted = false;
                    if let Some(exe_path) = get_process_exe_path(g.pid) {
                        let hi = extract_hires_exe_hicon(&exe_path, 64);
                        if hi != 0 {
                            if let Some(bmp) = unsafe { hicon_to_d2d_bitmap_sized(&target, hi, 64) } {
                                self.pid_bitmap_cache.insert(g.pid, bmp);
                                inserted = true;
                            }
                            unsafe {
                                let _ = DestroyIcon(HICON(hi as *mut c_void));
                            }
                        }
                    }
                    if !inserted && g.hicon != 0 && !self.icon_cache.contains_key(&g.hicon) {
                        if let Some(bmp) = unsafe { hicon_to_d2d_bitmap_sized(&target, g.hicon, 64) } {
                            self.icon_cache.insert(g.hicon, bmp);
                        }
                    }
                }
            }
        }

        if self.overlay_icon_cache.len() > 64 {
            self.overlay_icon_cache.clear();
        }
        for g in &groups {
            if g.is_self {
                continue;
            }
            for &(wh, _) in &g.windows {
                let (ov, gen_id) = get_overlay_icon(wh);
                if ov != 0 && gen_id != 0 && !self.overlay_icon_cache.contains_key(&gen_id) {
                    if let Some(bmp) = unsafe { hicon_overlay_to_d2d_bitmap(&target, ov) } {
                        self.overlay_icon_cache.insert(gen_id, bmp);
                    }
                }
            }
            let (pid_ov, pid_gen) = get_overlay_icon_by_pid(g.pid);
            if pid_ov != 0 && pid_gen != 0 && !self.overlay_icon_cache.contains_key(&pid_gen) {
                if let Some(bmp) = unsafe { hicon_overlay_to_d2d_bitmap(&target, pid_ov) } {
                    self.overlay_icon_cache.insert(pid_gen, bmp);
                }
            }
            let (exe_ov, exe_gen) = get_overlay_icon_by_exe(&g.exe_name_low);
            if exe_ov != 0 && exe_gen != 0 && !self.overlay_icon_cache.contains_key(&exe_gen) {
                if let Some(bmp) = unsafe { hicon_overlay_to_d2d_bitmap(&target, exe_ov) } {
                    self.overlay_icon_cache.insert(exe_gen, bmp);
                }
            }
        }

        // Preload icons for pinned slots that are not currently bound to a running window
        let unrunning_pinned: Vec<String> = self
            .live_slots
            .iter()
            .filter_map(|s| match s {
                LiveSlot::Pinned { path, path_low }
                    if !self.pinned_bound_pid.contains_key(path_low) =>
                {
                    Some(path.clone())
                }
                _ => None,
            })
            .collect();

        for p in &unrunning_pinned {
            if !self.pinned_icon_cache.contains_key(p) {
                let path = std::path::Path::new(p);
                let is_unc = p.starts_with(r"\\");
                let on_sleeping = crate::listing::extract_drive_letter(path)
                    .is_some_and(crate::listing::is_drive_known_sleeping);
                if is_unc || on_sleeping {
                    // Do not cache permanently if sleeping, but do not touch disk during WM_PAINT!
                    if is_unc {
                        self.pinned_icon_cache.insert(p.clone(), None);
                    }
                    continue;
                }
                let mut hicon = extract_hires_exe_hicon(path, 64);
                let is_lnk = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
                if hicon == 0 && is_lnk {
                    hicon = resolve_shortcut_hicon(path);
                }
                let bmp_opt = if hicon != 0 {
                    let b = unsafe { hicon_to_d2d_bitmap_sized(&target, hicon, 64) };
                    unsafe {
                        let _ = DestroyIcon(HICON(hicon as *mut c_void));
                    }
                    b
                } else {
                    None
                };
                self.pinned_icon_cache.insert(p.clone(), bmp_opt);
            }
        }

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, &b_dock);
            if self.settings.taskbar_opacity > 0.05 {
                target.DrawLine(D2D_POINT_2F { x: 0.0, y: 0.5 }, D2D_POINT_2F { x: w, y: 0.5 }, &b_border, 1.0, None);
            }
        }

        let icon_px = (22.0 * self.settings.icon_scale).clamp(18.0, 34.0).round();
        let start_w = if self.settings.taskbar_compact { (icon_px + 18.0).max(42.0) } else { 86.0 };
        let item_w = if self.settings.taskbar_compact { (icon_px + 18.0).max(42.0) } else { 148.0 };
        let inline_tray_cnt = tray_icons.len().min(inline_tray_max);
        let inline_tray_reserve = (inline_tray_cnt as f32) * 30.0;
        let has_media_meta = !self.now_playing.title.is_empty() || !self.now_playing.artist.is_empty();
        let periph_reserve = if self.settings.widget_periph_battery {
            let n = get_periph_snapshot().devices.len();
            if n > 0 { 26.0 + (n as f32) * 58.0 } else { 0.0 }
        } else {
            0.0
        };
        let widgets_reserve = (if self.settings.widget_cpu_ram { 138.0 } else { 0.0 })
            + (if self.settings.widget_media { if has_media_meta { 206.0 } else { 90.0 } } else { 0.0 })
            + (if self.settings.widget_weather { 74.0 } else { 0.0 })
            + (if self.settings.taskbar_guard { 50.0 } else { 0.0 })
            + (if self.settings.taskbar_network { forecast::NETWORK_WIDTH+6.0 } else { 0.0 })
            + (if self.settings.widget_thermal { 118.0 } else { 0.0 })
            + periph_reserve;
        let right_cluster_reserve = 295.0 + inline_tray_reserve + widgets_reserve;
        let max_apps_space = (w - right_cluster_reserve - start_w).max(80.0);

        let mut vis_live_indices: Vec<usize> = Vec::with_capacity(self.live_slots.len());
        let mut used_apps_w: f32 = 0.0;
        for (li, slot) in self.live_slots.iter().enumerate() {
            if !slot.is_visible() {
                continue;
            }
            let valid = match slot {
                LiveSlot::SelfExplorer => groups.iter().any(|g| g.is_self),
                LiveSlot::Running { pid, .. } => groups.iter().any(|g| !g.is_self && g.pid == *pid),
                LiveSlot::Divider(_) | LiveSlot::Pinned { .. } => true,
                LiveSlot::GhostRun { .. } => false,
            };
            if !valid {
                continue;
            }
            let sw_slot = slot.slot_width(item_w);
            if !vis_live_indices.is_empty() && used_apps_w + sw_slot + SLOT_GAP > max_apps_space {
                break;
            }
            used_apps_w += sw_slot + SLOT_GAP;
            vis_live_indices.push(li);
        }
        let total_strip_w = start_w + 10.0 + used_apps_w;

        let mut x = if self.settings.taskbar_style == TaskbarStyle::FullWidth {
            let max_strip_left = (w - right_cluster_reserve - total_strip_w - 12.0).max(14.0);
            ((w - total_strip_w) * 0.5).clamp(14.0, max_strip_left)
        } else {
            12.0
        };

        // 1. Start Button
        let start_r = D2D_RECT_F { left: x, top: 5.0, right: x + start_w, bottom: h - 5.0 };
        let start_vis = unsafe { IsWindowVisible(self.start_hwnd).as_bool() };
        let start_idx = self.hits.len();
        unsafe {
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: start_r, radiusX: 9.0, radiusY: 9.0 },
                if start_vis || self.hover_hit == Some(start_idx) { &b_soft } else { &b_pill },
            );
            let sq = (icon_px * 0.34).clamp(6.5, 10.5);
            let gap = 2.0;
            let grid_s = sq * 2.0 + gap;
            let gx = if self.settings.taskbar_compact { x + (start_w - grid_s) * 0.5 } else { x + 11.0 };
            let gy = (h - grid_s) * 0.5;
            for (dx, dy) in [(0.0, 0.0), (sq + gap, 0.0), (0.0, sq + gap), (sq + gap, sq + gap)] {
                target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: gx + dx, top: gy + dy, right: gx + dx + sq, bottom: gy + dy + sq },
                        radiusX: 1.8,
                        radiusY: 1.8,
                    },
                    &b_accent,
                );
            }
        }
        if !self.settings.taskbar_compact {
            self.draw_str(&target, crate::lang::t("Пуск","Start"), &small_fmt, D2D_RECT_F { left: x + 32.0, top: 5.0, right: x + start_w - 6.0, bottom: h - 5.0 }, &b_text);
        }
        self.hits.push(TaskHit { left: start_r.left, right: start_r.right, action: TaskAction::ToggleStart });
        x += start_w + 10.0;

        unsafe {
            target.DrawLine(D2D_POINT_2F { x: x - 5.0, y: 12.0 }, D2D_POINT_2F { x: x - 5.0, y: h - 12.0 }, &b_border, 1.0, None);
        }

        // 2. Unified Icon & Block Divider Strip (Pinned in-place + Running + Dividers, 60 FPS animated!)
        enum DeferredDrag {
            Divider(u32),
            PinnedUnrunning { path: String, anim_key: AnimKey },
            Group { group: TaskGroup, anim_key: AnimKey },
        }

        self.drag_item_w = item_w;
        self.drag_strip_x = x;
        self.drag_vis_count = vis_live_indices.len();
        self.last_vis_slot_bounds.clear();
        let mut needs_anim = false;
        let mut deferred_drag: Option<DeferredDrag> = None;
        let live_slots_snap = self.live_slots.clone();

        for &li in &vis_live_indices {
            let slot = &live_slots_snap[li];
            let slot_w = slot.slot_width(item_w);
            let slot_x = x;
            self.last_vis_slot_bounds.push((li, slot_x, slot_x + slot_w));
            let hit_i = self.hits.len();
            let is_dragged = self.dragging
                && self
                    .drag_target
                    .as_ref()
                    .map(|dt| dt.matches_slot(slot))
                    .unwrap_or(false);

            match slot {
                LiveSlot::Divider(div_id) => {
                    self.hits.push(TaskHit {
                        left: slot_x,
                        right: slot_x + slot_w,
                        action: TaskAction::Divider {
                            id: *div_id,
                            live_idx: li,
                        },
                    });
                    if is_dragged {
                        deferred_drag = Some(DeferredDrag::Divider(*div_id));
                        x += slot_w + SLOT_GAP;
                        continue;
                    }
                    let akey = AnimKey::Divider(*div_id);
                    let cur = *self.slot_anim_x.entry(akey.clone()).or_insert(slot_x);
                    let draw_x = if (cur - slot_x).abs() > 0.35 {
                        let next = cur + (slot_x - cur) * 0.30;
                        self.slot_anim_x.insert(akey, next);
                        needs_anim = true;
                        next
                    } else {
                        self.slot_anim_x.insert(akey, slot_x);
                        slot_x
                    };
                    let is_hov = self.hover_hit == Some(hit_i) && !self.dragging;
                    unsafe {
                        if is_hov {
                            let hr = D2D_RECT_F {
                                left: draw_x + 1.0,
                                top: 6.0,
                                right: draw_x + slot_w - 1.0,
                                bottom: h - 6.0,
                            };
                            target.FillRoundedRectangle(
                                &D2D1_ROUNDED_RECT { rect: hr, radiusX: 6.0, radiusY: 6.0 },
                                &b_hover,
                            );
                        }
                        let bar_cx = (draw_x + slot_w * 0.5).round();
                        let bar_r = D2D_RECT_F {
                            left: bar_cx - 1.2,
                            top: 11.0,
                            right: bar_cx + 1.2,
                            bottom: h - 11.0,
                        };
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: bar_r, radiusX: 1.2, radiusY: 1.2 },
                            if is_hov { &b_accent } else { &b_divider },
                        );
                    }
                    x += slot_w + SLOT_GAP;
                }
                LiveSlot::Pinned { path, path_low } => {
                    let bound_grp = self
                        .pinned_bound_pid
                        .get(path_low)
                        .and_then(|&bpid| groups.iter().find(|g| !g.is_self && g.pid == bpid));
                    let akey = AnimKey::Pinned(path_low.clone());

                    if let Some(g) = bound_grp {
                        self.hits.push(TaskHit {
                            left: slot_x,
                            right: slot_x + item_w,
                            action: TaskAction::ActivateWindow {
                                hwnd: g.primary_hwnd,
                                pid: g.pid,
                                is_self: false,
                                pinned_path_low: Some(path_low.clone()),
                                live_idx: li,
                            },
                        });
                        if is_dragged {
                            deferred_drag = Some(DeferredDrag::Group {
                                group: g.clone(),
                                anim_key: akey,
                            });
                            x += slot_w + SLOT_GAP;
                            continue;
                        }
                        let cur = *self.slot_anim_x.entry(akey.clone()).or_insert(slot_x);
                        let draw_x = if (cur - slot_x).abs() > 0.35 {
                            let next = cur + (slot_x - cur) * 0.30;
                            self.slot_anim_x.insert(akey, next);
                            needs_anim = true;
                            next
                        } else {
                            self.slot_anim_x.insert(akey, slot_x);
                            slot_x
                        };
                        self.draw_running_group_slot(
                            &target,
                            g,
                            draw_x,
                            item_w,
                            h,
                            icon_px,
                            hit_i,
                            &b_pill,
                            &b_border,
                            &b_hover,
                            &b_fback,
                            &b_ffront,
                            &b_accent,
                            &b_muted,
                            &b_danger,
                            &b_badge_ring,
                            &b_badge_white,
                            &b_badge_on_accent,
                            &b_text,
                            &tiny_fmt,
                            &text_fmt,
                        );
                    } else {
                        self.hits.push(TaskHit {
                            left: slot_x,
                            right: slot_x + item_w,
                            action: TaskAction::LaunchPinned {
                                path: PathBuf::from(path),
                                live_idx: li,
                            },
                        });
                        if is_dragged {
                            deferred_drag = Some(DeferredDrag::PinnedUnrunning {
                                path: path.clone(),
                                anim_key: akey,
                            });
                            x += slot_w + SLOT_GAP;
                            continue;
                        }
                        let cur = *self.slot_anim_x.entry(akey.clone()).or_insert(slot_x);
                        let draw_x = if (cur - slot_x).abs() > 0.35 {
                            let next = cur + (slot_x - cur) * 0.30;
                            self.slot_anim_x.insert(akey, next);
                            needs_anim = true;
                            next
                        } else {
                            self.slot_anim_x.insert(akey, slot_x);
                            slot_x
                        };
                        let r = D2D_RECT_F { left: draw_x, top: 5.0, right: draw_x + item_w, bottom: h - 5.0 };
                        unsafe {
                            if self.hover_hit == Some(hit_i) && !self.dragging {
                                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 9.0, radiusY: 9.0 }, &b_hover);
                            }
                            let ix = (if self.settings.taskbar_compact { draw_x + (item_w - icon_px) * 0.5 } else { draw_x + 10.0 }).round();
                            let iy = ((h - icon_px) * 0.5).round();
                            if let Some(Some(bmp)) = self.pinned_icon_cache.get(path) {
                                target.DrawBitmap(
                                    bmp,
                                    Some(&D2D_RECT_F { left: ix, top: iy, right: ix + icon_px, bottom: iy + icon_px }),
                                    0.94,
                                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                                    None,
                                );
                            } else {
                                draw_folder_icon(&target, ix, iy + 2.0, icon_px / 20.0, &b_muted, &b_accent);
                            }
                        }
                        if !self.settings.taskbar_compact {
                            let stem = std::path::Path::new(path)
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .unwrap_or("App");
                            self.draw_str(&target, stem, &text_fmt, D2D_RECT_F { left: draw_x + icon_px + 16.0, top: 5.0, right: draw_x + item_w - 8.0, bottom: h - 7.0 }, &b_muted);
                        }
                    }
                    x += slot_w + SLOT_GAP;
                }
                LiveSlot::SelfExplorer => {
                    if let Some(g) = groups.iter().find(|g| g.is_self) {
                        let akey = AnimKey::SelfExplorer;
                        self.hits.push(TaskHit {
                            left: slot_x,
                            right: slot_x + item_w,
                            action: TaskAction::ActivateWindow {
                                hwnd: g.primary_hwnd,
                                pid: 0,
                                is_self: true,
                                pinned_path_low: None,
                                live_idx: li,
                            },
                        });
                        if is_dragged {
                            deferred_drag = Some(DeferredDrag::Group {
                                group: g.clone(),
                                anim_key: akey,
                            });
                            x += slot_w + SLOT_GAP;
                            continue;
                        }
                        let cur = *self.slot_anim_x.entry(akey.clone()).or_insert(slot_x);
                        let draw_x = if (cur - slot_x).abs() > 0.35 {
                            let next = cur + (slot_x - cur) * 0.30;
                            self.slot_anim_x.insert(akey, next);
                            needs_anim = true;
                            next
                        } else {
                            self.slot_anim_x.insert(akey, slot_x);
                            slot_x
                        };
                        self.draw_running_group_slot(
                            &target,
                            g,
                            draw_x,
                            item_w,
                            h,
                            icon_px,
                            hit_i,
                            &b_pill,
                            &b_border,
                            &b_hover,
                            &b_fback,
                            &b_ffront,
                            &b_accent,
                            &b_muted,
                            &b_danger,
                            &b_badge_ring,
                            &b_badge_white,
                            &b_badge_on_accent,
                            &b_text,
                            &tiny_fmt,
                            &text_fmt,
                        );
                        x += slot_w + SLOT_GAP;
                    }
                }
                LiveSlot::Running { pid, .. } => {
                    if let Some(g) = groups.iter().find(|g| !g.is_self && g.pid == *pid) {
                        let akey = AnimKey::Pid(g.pid);
                        self.hits.push(TaskHit {
                            left: slot_x,
                            right: slot_x + item_w,
                            action: TaskAction::ActivateWindow {
                                hwnd: g.primary_hwnd,
                                pid: g.pid,
                                is_self: false,
                                pinned_path_low: None,
                                live_idx: li,
                            },
                        });
                        if is_dragged {
                            deferred_drag = Some(DeferredDrag::Group {
                                group: g.clone(),
                                anim_key: akey,
                            });
                            x += slot_w + SLOT_GAP;
                            continue;
                        }
                        let cur = *self.slot_anim_x.entry(akey.clone()).or_insert(slot_x);
                        let draw_x = if (cur - slot_x).abs() > 0.35 {
                            let next = cur + (slot_x - cur) * 0.30;
                            self.slot_anim_x.insert(akey, next);
                            needs_anim = true;
                            next
                        } else {
                            self.slot_anim_x.insert(akey, slot_x);
                            slot_x
                        };
                        self.draw_running_group_slot(
                            &target,
                            g,
                            draw_x,
                            item_w,
                            h,
                            icon_px,
                            hit_i,
                            &b_pill,
                            &b_border,
                            &b_hover,
                            &b_fback,
                            &b_ffront,
                            &b_accent,
                            &b_muted,
                            &b_danger,
                            &b_badge_ring,
                            &b_badge_white,
                            &b_badge_on_accent,
                            &b_text,
                            &tiny_fmt,
                            &text_fmt,
                        );
                        x += slot_w + SLOT_GAP;
                    }
                }
                LiveSlot::GhostRun { .. } => {}
            }
        }

        let strip_right_x = (x - SLOT_GAP).max(self.drag_strip_x);

        // Draw lifted dragged icon or divider on top of all neighbors, smoothly following cursor 1:1
        if let Some(drag_item) = deferred_drag {
            match drag_item {
                DeferredDrag::Divider(div_id) => {
                    let min_x = self.drag_strip_x;
                    let max_x = (strip_right_x - DIVIDER_SLOT_W).max(min_x);
                    let drag_x = (self.drag_cur_x - self.drag_grab_offset_x).clamp(min_x, max_x);
                    self.slot_anim_x.insert(AnimKey::Divider(div_id), drag_x);
                    let cap_r = D2D_RECT_F {
                        left: drag_x + 1.0,
                        top: 4.0,
                        right: drag_x + DIVIDER_SLOT_W - 1.0,
                        bottom: h - 6.0,
                    };
                    let bar_cx = (drag_x + DIVIDER_SLOT_W * 0.5).round();
                    let bar_r = D2D_RECT_F {
                        left: bar_cx - 1.4,
                        top: 9.0,
                        right: bar_cx + 1.4,
                        bottom: h - 11.0,
                    };
                    unsafe {
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: cap_r, radiusX: 6.0, radiusY: 6.0 },
                            &b_soft,
                        );
                        target.DrawRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: cap_r, radiusX: 6.0, radiusY: 6.0 },
                            &b_accent,
                            1.2,
                            None,
                        );
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: bar_r, radiusX: 1.4, radiusY: 1.4 },
                            &b_accent,
                        );
                    }
                }
                DeferredDrag::PinnedUnrunning { path, anim_key } => {
                    let min_x = self.drag_strip_x;
                    let max_x = (strip_right_x - item_w).max(min_x);
                    let drag_x = (self.drag_cur_x - self.drag_grab_offset_x).clamp(min_x, max_x);
                    self.slot_anim_x.insert(anim_key, drag_x);
                    let r = D2D_RECT_F { left: drag_x, top: 3.0, right: drag_x + item_w, bottom: h - 7.0 };
                    unsafe {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 9.0, radiusY: 9.0 }, &b_soft);
                        target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 9.0, radiusY: 9.0 }, &b_accent, 1.5, None);
                        let ix = (if self.settings.taskbar_compact { drag_x + (item_w - icon_px) * 0.5 } else { drag_x + 10.0 }).round();
                        let iy = ((h - icon_px) * 0.5 - 3.0).round();
                        if let Some(Some(bmp)) = self.pinned_icon_cache.get(&path) {
                            target.DrawBitmap(
                                bmp,
                                Some(&D2D_RECT_F { left: ix, top: iy, right: ix + icon_px, bottom: iy + icon_px }),
                                1.0,
                                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                                None,
                            );
                        } else {
                            draw_folder_icon(&target, ix, iy + 2.0, icon_px / 20.0, &b_muted, &b_accent);
                        }
                    }
                    if !self.settings.taskbar_compact {
                        let stem = std::path::Path::new(&path)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("App");
                        self.draw_str(&target, stem, &text_fmt, D2D_RECT_F { left: drag_x + icon_px + 16.0, top: 3.0, right: drag_x + item_w - 8.0, bottom: h - 9.0 }, &b_text);
                    }
                }
                DeferredDrag::Group { group: g, anim_key } => {
                    let min_x = self.drag_strip_x;
                    let max_x = (strip_right_x - item_w).max(min_x);
                    let drag_x = (self.drag_cur_x - self.drag_grab_offset_x).clamp(min_x, max_x);
                    self.slot_anim_x.insert(anim_key, drag_x);
                    let r = D2D_RECT_F { left: drag_x, top: 3.0, right: drag_x + item_w, bottom: h - 7.0 };
                    unsafe {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 9.0, radiusY: 9.0 }, &b_soft);
                        target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 9.0, radiusY: 9.0 }, &b_accent, 1.5, None);

                        let ix = (if self.settings.taskbar_compact { drag_x + (item_w - icon_px) * 0.5 } else { drag_x + 10.0 }).round();
                        let iy = ((h - icon_px) * 0.5 - 3.0).round();
                        if g.is_self {
                            draw_folder_icon(&target, ix, iy + 2.0, icon_px / 20.0, &b_fback, &b_ffront);
                        } else {
                            let is_dynamic_icon = g.dynamic_icon_hash != 0
                                || (g.hicon != 0
                                    && (g.hicon_is_dynamic
                                        || self
                                            .pid_initial_hicon
                                            .get(&g.pid)
                                            .map(|&init| init != g.hicon)
                                            .unwrap_or(false)));
                            let chosen_bmp = if g.dynamic_icon_hash != 0 {
                                self.dynamic_icon_bitmap_cache
                                    .get(&g.dynamic_icon_hash)
                                    .or_else(|| self.pid_bitmap_cache.get(&g.pid))
                                    .or_else(|| self.icon_cache.get(&g.hicon))
                            } else if is_dynamic_icon {
                                self.icon_cache.get(&g.hicon).or_else(|| self.pid_bitmap_cache.get(&g.pid))
                            } else {
                                self.pid_bitmap_cache.get(&g.pid).or_else(|| self.icon_cache.get(&g.hicon))
                            };
                            if let Some(bmp) = chosen_bmp {
                                target.DrawBitmap(
                                    bmp,
                                    Some(&D2D_RECT_F { left: ix, top: iy, right: ix + icon_px, bottom: iy + icon_px }),
                                    1.0,
                                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                                    None,
                                );
                            } else {
                                draw_gear_icon(&target, ix + icon_px * 0.5, iy + icon_px * 0.5, &b_accent);
                            }
                        }
                    }
                    if !self.settings.taskbar_compact {
                        self.draw_str(&target, &g.title, &text_fmt, D2D_RECT_F { left: drag_x + icon_px + 16.0, top: 3.0, right: drag_x + item_w - 8.0, bottom: h - 9.0 }, &b_text);
                    }
                }
            }
        }

        if needs_anim && !self.anim_active {
            self.anim_active = true;
            unsafe {
                let _ = SetTimer(self.hwnd, 6, 16, None);
            }
        } else if !needs_anim && !self.dragging && self.anim_active {
            self.anim_active = false;
            unsafe {
                let _ = KillTimer(self.hwnd, 6);
            }
        }

        // 3. RIGHT SYSTEM AREA: RAM Pill + Language Switcher + Control Center Capsule (Wi-Fi + Audio%) + Clock/Calendar
        let cal_vis = unsafe { IsWindowVisible(self.cal_hwnd).as_bool() };
        let cc_vis = unsafe { IsWindowVisible(self.cc_hwnd).as_bool() };

        // Show Desktop strip on the far right edge (just like Windows 10/11)
        let desk_r = D2D_RECT_F { left: w - 14.0, top: 4.0, right: w, bottom: h - 4.0 };
        let desk_idx = self.hits.len();
        unsafe {
            target.DrawLine(
                D2D_POINT_2F { x: desk_r.left, y: 10.0 },
                D2D_POINT_2F { x: desk_r.left, y: h - 10.0 },
                if self.hover_hit == Some(desk_idx) { &b_accent } else { &b_border },
                1.2,
                None,
            );
            if self.hover_hit == Some(desk_idx) {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: desk_r.left + 2.0, top: 6.0, right: w - 2.0, bottom: h - 6.0 }, radiusX: 4.0, radiusY: 4.0 }, &b_soft);
            }
        }
        self.hits.push(TaskHit { left: desk_r.left, right: w, action: TaskAction::ShowDesktop });

        // Clock & Date Button (opens Calendar)
        let clk_r = D2D_RECT_F { left: w - 98.0, top: 5.0, right: w - 18.0, bottom: h - 5.0 };
        let clk_idx = self.hits.len();
        if cal_vis || self.hover_hit == Some(clk_idx) {
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: clk_r, radiusX: 8.0, radiusY: 8.0 }, if cal_vis { &b_soft } else { &b_hover });
            }
        }
        let st = unsafe { GetLocalTime() };
        let time_str = format!("{:02}:{:02}", st.wHour, st.wMinute);
        let date_str = format!("{:02}.{:02}.{:04}", st.wDay, st.wMonth, st.wYear);
        self.draw_str(&target, &time_str, &time_fmt, D2D_RECT_F { left: clk_r.left, top: 6.0, right: clk_r.right - 6.0, bottom: 25.0 }, &b_text);
        self.draw_str(&target, &date_str, &date_fmt, D2D_RECT_F { left: clk_r.left, top: 24.0, right: clk_r.right - 6.0, bottom: h - 6.0 }, &b_muted);
        self.hits.push(TaskHit { left: clk_r.left, right: clk_r.right, action: TaskAction::ToggleCalendar });

        // Control Center Capsule (Wi-Fi + Volume % — opens Control Center; mouse wheel adjusts volume!)
        let tray_r = D2D_RECT_F { left: clk_r.left - 96.0, top: 7.0, right: clk_r.left - 6.0, bottom: h - 7.0 };
        self.tray_rect_x = (tray_r.left, tray_r.right);
        let cc_idx = self.hits.len();
        let cy = h * 0.5;
        unsafe {
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: tray_r, radiusX: 8.5, radiusY: 8.5 },
                if cc_vis || self.hover_hit == Some(cc_idx) { &b_soft } else { &b_pill },
            );
        }
        draw_wifi_icon(&target, tray_r.left + 16.0, cy, &b_text);
        draw_speaker_icon(&target, tray_r.left + 38.0, cy, if self.vol_muted { &b_danger } else { &b_text });
        let vol_lbl = if self.vol_muted { "Mute".to_string() } else { format!("{}%", self.vol_pct) };
        self.draw_str(
            &target,
            &vol_lbl,
            &small_fmt,
            D2D_RECT_F { left: tray_r.left + 48.0, top: tray_r.top, right: tray_r.right - 4.0, bottom: tray_r.bottom },
            if self.vol_muted { &b_danger } else { &b_muted },
        );
        self.hits.push(TaskHit { left: tray_r.left, right: tray_r.right, action: TaskAction::ToggleControlCenter });

        // Inline System Tray App Icons (up to 5 right next to Control Center) + Overflow Button ("^")
        let mut tray_right_x = tray_r.left - 6.0;
        let tray_slot_w = 28.0;
        let tray_ico_px = 18.0;
        for e in tray_icons.iter().take(inline_tray_max).rev() {
            let slot_r = D2D_RECT_F {
                left: tray_right_x - tray_slot_w,
                top: 7.0,
                right: tray_right_x,
                bottom: h - 7.0,
            };
            if slot_r.left <= x + 46.0 {
                break;
            }
            let hit_i = self.hits.len();
            unsafe {
                if self.hover_hit == Some(hit_i) {
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: slot_r, radiusX: 7.0, radiusY: 7.0 },
                        &b_hover,
                    );
                }
                let ix = (slot_r.left + (tray_slot_w - tray_ico_px) * 0.5).round();
                let iy = ((h - tray_ico_px) * 0.5).round();
                let key = e.icon_cache_key();
                if let Some(bmp) = self.tray_icon_cache.get(&key) {
                    target.DrawBitmap(
                        bmp,
                        Some(&D2D_RECT_F { left: ix, top: iy, right: ix + tray_ico_px, bottom: iy + tray_ico_px }),
                        1.0,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                } else {
                    draw_gear_icon(&target, ix + tray_ico_px * 0.5, iy + tray_ico_px * 0.5, &b_accent);
                }
            }
            self.hits.push(TaskHit {
                left: slot_r.left,
                right: slot_r.right,
                action: TaskAction::TrayIconClick(e.clone()),
            });
            tray_right_x = slot_r.left - 2.0;
        }

        // System Tray Overflow Button ("^" — shows all background apps like Telegram, Steam, VPN, Shot)
        let tray_cnt = tray_icons.len();
        let tp_vis = unsafe { IsWindowVisible(self.tp_hwnd).as_bool() };
        let tp_w = if tray_cnt > inline_tray_max { 40.0 } else { 28.0 };
        let tp_r = D2D_RECT_F { left: tray_right_x - tp_w - 2.0, top: 7.0, right: tray_right_x - 2.0, bottom: h - 7.0 };
        let tp_idx = self.hits.len();
        unsafe {
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: tp_r, radiusX: 8.0, radiusY: 8.0 },
                if tp_vis || self.hover_hit == Some(tp_idx) { &b_soft } else { &b_pill },
            );
        }
        let tp_lbl = if tray_cnt > inline_tray_max {
            format!("^ {}", tray_cnt)
        } else {
            "^".to_string()
        };
        self.draw_str(&target, &tp_lbl, &small_fmt, tp_r, &b_text);
        self.hits.push(TaskHit { left: tp_r.left, right: tp_r.right, action: TaskAction::ToggleTrayPopup });

        // Language Switcher Button (RU / EN)
        let lang_r = D2D_RECT_F { left: tp_r.left - 40.0, top: 7.0, right: tp_r.left - 6.0, bottom: h - 7.0 };
        let lang_idx = self.hits.len();
        unsafe {
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: lang_r, radiusX: 8.0, radiusY: 8.0 },
                if self.hover_hit == Some(lang_idx) { &b_soft } else { &b_pill },
            );
        }
        let lang = self.lang_code;
        self.draw_str(&target, lang, &small_fmt, lang_r, &b_text);
        self.hits.push(TaskHit { left: lang_r.left, right: lang_r.right, action: TaskAction::SwitchLanguage });

        // Widgets Area (left of RU/EN): Peripheral Batteries, Thermal/Fan Control, CPU% + Free RAM, Media Controls, Weather
        let mut rx = lang_r.left - 6.0;

        if self.settings.widget_periph_battery {
            let pb_snap = get_periph_snapshot();
            if !pb_snap.devices.is_empty() {
                let mut item_widths: Vec<(f32, String)> = Vec::with_capacity(pb_snap.devices.len());
                let pad_x = 10.0f32;
                let gap_x = 10.0f32;
                let icon_w = 18.0f32;
                let mut total_w = pad_x * 2.0;
                for (idx, dev) in pb_snap.devices.iter().enumerate() {
                    let lbl = match dev.percent {
                        Some(p) if dev.charging => format!("{}%⚡", p),
                        Some(p) => format!("{}%", p),
                        None => "—".to_string(),
                    };
                    let txt_w: f32 = lbl
                        .chars()
                        .map(|ch| match ch {
                            '⚡' => 13.5,
                            '%' => 10.0,
                            '—' => 11.0,
                            _ => 7.8,
                        })
                        .sum::<f32>()
                        + 6.0;
                    let iw = icon_w + txt_w.max(18.0);
                    item_widths.push((iw, lbl));
                    total_w += iw;
                    if idx + 1 < pb_snap.devices.len() {
                        total_w += gap_x;
                    }
                }
                let pb_r = D2D_RECT_F {
                    left: rx - total_w,
                    top: 7.0,
                    right: rx,
                    bottom: h - 7.0,
                };
                if pb_r.left > x + 6.0 {
                    let hit_i = self.hits.len();
                    unsafe {
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: pb_r, radiusX: 8.0, radiusY: 8.0 },
                            if self.hover_hit == Some(hit_i) { &b_soft } else { &b_pill },
                        );
                    }
                    let mut ix = pb_r.left + pad_x;
                    for (idx, (dev, (iw, lbl))) in pb_snap.devices.iter().zip(item_widths.iter()).enumerate() {
                        let low = dev.percent.map(|p| p <= 15 && !dev.charging).unwrap_or(false);
                        let brush = if low {
                            &b_danger
                        } else if dev.charging {
                            &b_accent
                        } else if dev.sleeping || dev.percent.is_none() {
                            &b_muted
                        } else {
                            &b_text
                        };
                        let icx = ix + 7.5;
                        match dev.kind {
                            PeriphKind::Mouse => draw_mouse_icon(&target, icx, cy, brush),
                            PeriphKind::Keyboard => draw_keyboard_icon(&target, icx, cy, brush),
                            PeriphKind::Gamepad => draw_gamepad_icon(&target, icx, cy, brush),
                            PeriphKind::Headset => draw_headset_icon(&target, icx, cy, brush),
                        }
                        self.draw_str(
                            &target,
                            lbl,
                            &small_fmt,
                            D2D_RECT_F {
                                left: ix + icon_w,
                                top: pb_r.top,
                                right: ix + *iw,
                                bottom: pb_r.bottom,
                            },
                            brush,
                        );
                        ix += *iw;
                        if idx + 1 < pb_snap.devices.len() {
                            ix += gap_x;
                        }
                    }
                    self.hits.push(TaskHit {
                        left: pb_r.left,
                        right: pb_r.right,
                        action: TaskAction::RefreshPeriphBattery,
                    });
                    rx = pb_r.left - 6.0;
                }
            }
        }

        if self.settings.widget_thermal {
            let snap = get_snapshot();
            let therm_txt = snap.taskbar_badge();
            let therm_w = (therm_txt.chars().count() as f32 * 6.8 + 22.0).clamp(84.0, 128.0);
            let therm_r = D2D_RECT_F { left: rx - therm_w, top: 7.0, right: rx, bottom: h - 7.0 };
            if therm_r.left > x + 6.0 {
                let fp_vis = unsafe { IsWindowVisible(self.fp_hwnd).as_bool() };
                let hit_i = self.hits.len();
                unsafe {
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: therm_r, radiusX: 8.0, radiusY: 8.0 },
                        if fp_vis || self.hover_hit == Some(hit_i) { &b_soft } else { &b_pill },
                    );
                }
                let hot = snap.primary_temp_c().map(|t| t >= 82.0).unwrap_or(false);
                self.draw_str(&target, &therm_txt, &small_fmt, therm_r, if hot { &b_danger } else { &b_text });
                self.hits.push(TaskHit { left: therm_r.left, right: therm_r.right, action: TaskAction::ToggleFanPopover });
                rx = therm_r.left - 6.0;
            }
        }

        if self.settings.taskbar_guard {
            let r=D2D_RECT_F{left:rx-44.,right:rx,top:4.,bottom:h-4.};
            if r.left>x+6. {
                let active=self.hover_hit==Some(self.hits.len());
                let n=crate::guard::badge();
                let center=r.left+if n>0 {14.} else {22.};
                let pt=|(dx,dy):(f32,f32)| D2D_POINT_2F{x:center+dx,y:h*0.5+dy};
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT{rect:r,radiusX:8.,radiusY:8.},if active{&b_soft}else{&b_pill});
                    for path in [&[(0.,-10.),(8.,-7.),(8.,0.),(6.,5.),(0.,10.),(-6.,5.),(-8.,0.),(-8.,-7.),(0.,-10.)][..], &[(-4.,-1.),(-1.,2.),(4.,-4.)]] {
                        for pair in path.windows(2) { target.DrawLine(pt(pair[0]),pt(pair[1]),&b_accent,1.8,None); }
                    }
                }
                if n>0 { self.draw_str(&target,&n.min(99).to_string(),&small_fmt,D2D_RECT_F{left:r.left+23.,..r},&b_danger); }
                self.hits.push(TaskHit{left:r.left,right:r.right,action:TaskAction::Guard});
                rx=r.left-6.;
            }
        }
        if self.settings.taskbar_network {
            let r=D2D_RECT_F{left:rx-forecast::NETWORK_WIDTH,right:rx,top:4.,bottom:h-4.};
            if r.left>x+6. {
                let active=self.hover_hit==Some(self.hits.len());
                unsafe{target.FillRoundedRectangle(&D2D1_ROUNDED_RECT{rect:r,radiusX:8.,radiusY:8.},if active{&b_soft}else{&b_pill});}
                let mid=h*0.5;
                let [down,up]=self.network.labels.clone();
                self.draw_str(&target,&down,&small_fmt,D2D_RECT_F{bottom:mid,..r},&b_text);
                self.draw_str(&target,&up,&small_fmt,D2D_RECT_F{top:mid,..r},&b_accent);
                self.hits.push(TaskHit{left:r.left,right:r.right,action:TaskAction::NetworkSpeed});
                rx=r.left-6.;
            }
        }

        if self.settings.widget_cpu_ram {
            let cpu_w = 132.0;
            let cpu_r = D2D_RECT_F { left: rx - cpu_w, top: 7.0, right: rx, bottom: h - 7.0 };
            if cpu_r.left > x + 6.0 {
                let hit_i = self.hits.len();
                unsafe {
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: cpu_r, radiusX: 8.0, radiusY: 8.0 },
                        if self.hover_hit == Some(hit_i) { &b_soft } else { &b_pill },
                    );
                }
                let cpu_txt = format!("CPU {}% · {:.1} ГБ", self.cpu_pct, self.free_ram_gb);
                self.draw_str(&target, &cpu_txt, &small_fmt, cpu_r, if self.cpu_pct >= 85 { &b_danger } else { &b_text });
                self.hits.push(TaskHit { left: cpu_r.left, right: cpu_r.right, action: TaskAction::OpenTaskMgr });
                rx = cpu_r.left - 6.0;
            }
        }

        if self.settings.widget_media {
            let has_meta = !self.now_playing.title.is_empty() || !self.now_playing.artist.is_empty();
            let compact_w = 84.0;
            let avail_w = (rx - x - 6.0).max(0.0);
            let use_expanded = has_meta && avail_w >= 146.0;
            let med_w = if use_expanded { avail_w.min(238.0) } else { compact_w };
            let med_r = D2D_RECT_F { left: rx - med_w, top: 7.0, right: rx, bottom: h - 7.0 };
            if med_r.left > x + 6.0 {
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: med_r, radiusX: 8.0, radiusY: 8.0 }, &b_pill);
                    if use_expanded && self.audio_playing {
                        target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: med_r, radiusX: 8.0, radiusY: 8.0 }, &b_border, 1.0, None);
                    }
                }
                let ctrl_left = if use_expanded {
                    let info_r = D2D_RECT_F { left: med_r.left, top: med_r.top, right: med_r.right - compact_w, bottom: med_r.bottom };
                    let info_hit_i = self.hits.len();
                    // Translucent progress-bar fill + bottom track rail behind vinyl, song title & artist
                    let prog = self.now_playing.live_progress();
                    let show_rail = self.audio_playing
                        || (self.now_playing.duration_ms > 0 && self.now_playing.position_ms > 800);
                    if show_rail {
                        let rail_l = info_r.left + 4.0;
                        let rail_r = (info_r.right - 4.0).max(rail_l + 4.0);
                        unsafe {
                            target.FillRoundedRectangle(
                                &D2D1_ROUNDED_RECT {
                                    rect: D2D_RECT_F {
                                        left: rail_l,
                                        top: info_r.bottom - 3.2,
                                        right: rail_r,
                                        bottom: info_r.bottom - 0.6,
                                    },
                                    radiusX: 1.3,
                                    radiusY: 1.3,
                                },
                                &b_media_rail,
                            );
                        }
                        if prog > 0.002 {
                            let iw = (info_r.right - info_r.left).max(1.0);
                            let pw = (iw * prog).max(if self.audio_playing { 3.0 } else { 1.5 });
                            let pr_right = (info_r.left + pw).min(info_r.right);
                            unsafe {
                                target.PushAxisAlignedClip(&info_r, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                                target.FillRoundedRectangle(
                                    &D2D1_ROUNDED_RECT {
                                        rect: D2D_RECT_F {
                                            left: info_r.left - 6.0,
                                            top: info_r.top,
                                            right: pr_right,
                                            bottom: info_r.bottom,
                                        },
                                        radiusX: 7.0,
                                        radiusY: 7.0,
                                    },
                                    if self.audio_playing { &b_media_prog } else { &b_soft },
                                );
                                if self.audio_playing {
                                    target.DrawLine(
                                        D2D_POINT_2F { x: pr_right, y: info_r.top + 2.5 },
                                        D2D_POINT_2F { x: pr_right, y: info_r.bottom - 2.5 },
                                        &b_accent,
                                        1.5,
                                        None,
                                    );
                                }
                                target.PopAxisAlignedClip();

                                let bar_r = (rail_l + (rail_r - rail_l) * prog)
                                    .clamp(rail_l + 2.5, rail_r.max(rail_l + 2.5));
                                target.FillRoundedRectangle(
                                    &D2D1_ROUNDED_RECT {
                                        rect: D2D_RECT_F {
                                            left: rail_l,
                                            top: info_r.bottom - 3.2,
                                            right: bar_r,
                                            bottom: info_r.bottom - 0.6,
                                        },
                                        radiusX: 1.3,
                                        radiusY: 1.3,
                                    },
                                    if self.audio_playing { &b_accent } else { &b_muted },
                                );
                            }
                        }
                    }
                    if self.hover_hit == Some(info_hit_i) {
                        unsafe {
                            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: info_r, radiusX: 7.0, radiusY: 7.0 }, &b_hover);
                        }
                    }
                    // Variant 3: Spinning Patefon Vinyl Disc + Beat-Reactive Pulse Ring!
                    let vcx = info_r.left + 16.0;
                    let vcy = (info_r.top + info_r.bottom) * 0.5;
                    let beat = if self.audio_playing { self.viz_level.clamp(0.0, 1.0) } else { 0.0 };
                    unsafe {
                        // Outer beat-reactive pulse ring
                        if self.audio_playing {
                            let r_pulse = 8.6 + beat * 3.0;
                            target.DrawEllipse(
                                &D2D1_ELLIPSE { point: D2D_POINT_2F { x: vcx, y: vcy }, radiusX: r_pulse, radiusY: r_pulse },
                                &b_soft,
                                1.8,
                                None,
                            );
                        }
                        // Dark vinyl record disc + accent rim
                        target.FillEllipse(
                            &D2D1_ELLIPSE { point: D2D_POINT_2F { x: vcx, y: vcy }, radiusX: 8.0, radiusY: 8.0 },
                            &b_badge_ring,
                        );
                        target.DrawEllipse(
                            &D2D1_ELLIPSE { point: D2D_POINT_2F { x: vcx, y: vcy }, radiusX: 8.0, radiusY: 8.0 },
                            if self.audio_playing { &b_accent } else { &b_muted },
                            1.1,
                            None,
                        );
                        // Rotating specular groove highlights (2 opposite arcs)
                        let a = self.vinyl_angle;
                        for off in [0.0f32, std::f32::consts::PI] {
                            let a1 = a + off;
                            let a2 = a + off + 0.75;
                            let r_g = 5.3;
                            target.DrawLine(
                                D2D_POINT_2F { x: vcx + a1.cos() * r_g, y: vcy + a1.sin() * r_g },
                                D2D_POINT_2F { x: vcx + a2.cos() * r_g, y: vcy + a2.sin() * r_g },
                                &b_badge_white,
                                1.15,
                                None,
                            );
                        }
                        // Center label & spindle dot
                        target.FillEllipse(
                            &D2D1_ELLIPSE { point: D2D_POINT_2F { x: vcx, y: vcy }, radiusX: 2.7, radiusY: 2.7 },
                            if self.audio_playing { &b_accent } else { &b_muted },
                        );
                        target.FillEllipse(
                            &D2D1_ELLIPSE { point: D2D_POINT_2F { x: vcx, y: vcy }, radiusX: 0.9, radiusY: 0.9 },
                            &b_badge_ring,
                        );
                    }
                    let txt_l = med_r.left + 31.0;
                    let txt_r = info_r.right - 3.0;
                    let mid_y = (med_r.top + med_r.bottom) * 0.5;
                    let title_s = if self.now_playing.title.is_empty() {
                        self.now_playing.player.clone()
                    } else {
                        self.now_playing.title.clone()
                    };
                    let artist_s = if self.now_playing.artist.is_empty() {
                        self.now_playing.player.clone()
                    } else {
                        self.now_playing.artist.clone()
                    };
                    self.draw_str(
                        &target,
                        &title_s,
                        &media_title_fmt,
                        D2D_RECT_F { left: txt_l, top: med_r.top + 1.0, right: txt_r, bottom: mid_y + 1.0 },
                        &b_text,
                    );
                    self.draw_str(
                        &target,
                        &artist_s,
                        &media_artist_fmt,
                        D2D_RECT_F { left: txt_l, top: mid_y - 1.0, right: txt_r, bottom: med_r.bottom - 1.0 },
                        &b_accent,
                    );
                    self.hits.push(TaskHit { left: info_r.left, right: info_r.right, action: TaskAction::ToggleMediaCard });
                    info_r.right
                } else {
                    med_r.left
                };

                let bw = compact_w / 3.0;
                let play_sym = if self.audio_playing { "❚❚" } else { "▶" };
                for (k, sym) in [(0u8, "«"), (1u8, play_sym), (2u8, "»")] {
                    let br = D2D_RECT_F {
                        left: ctrl_left + (k as f32) * bw,
                        top: med_r.top,
                        right: ctrl_left + ((k + 1) as f32) * bw,
                        bottom: med_r.bottom,
                    };
                    let hit_i = self.hits.len();
                    if self.hover_hit == Some(hit_i) || (k == 1 && self.audio_playing) {
                        unsafe {
                            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: br, radiusX: 6.0, radiusY: 6.0 }, &b_soft);
                        }
                    }
                    self.draw_str(
                        &target,
                        sym,
                        &small_fmt,
                        br,
                        if k == 1 && self.audio_playing { &b_accent } else { &b_text },
                    );
                    self.hits.push(TaskHit { left: br.left, right: br.right, action: TaskAction::MediaKey(k) });
                }
                rx = med_r.left - 6.0;
                // Manage 30 FPS vinyl + beat pulse timer cleanly (0% CPU when paused!)
                let want_viz = use_expanded && self.audio_playing;
                if want_viz && !self.viz_timer_active {
                    self.viz_timer_active = true;
                    unsafe {
                        let _ = SetTimer(self.hwnd, 7, 33, None);
                    }
                } else if !want_viz && self.viz_timer_active {
                    self.viz_timer_active = false;
                    unsafe {
                        let _ = KillTimer(self.hwnd, 7);
                    }
                }
            }
        }

        if self.settings.widget_weather {
            let wt_w = 68.0;
            let wt_r = D2D_RECT_F { left: rx - wt_w, top: 7.0, right: rx, bottom: h - 7.0 };
            if wt_r.left > x + 6.0 {
                let hit_i = self.hits.len();
                unsafe {
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: wt_r, radiusX: 8.0, radiusY: 8.0 },
                        if self.hover_hit == Some(hit_i) { &b_soft } else { &b_pill },
                    );
                }
                let wt_txt = self.weather.label().to_owned();
                self.draw_str(&target, &wt_txt, &small_fmt, wt_r, &b_text);
                self.hits.push(TaskHit { left: wt_r.left, right: wt_r.right, action: TaskAction::RefreshWeather });
                rx = wt_r.left - 6.0;
            }
        }

        // Shell RAM Pill (opens Settings)
        let ram_r = D2D_RECT_F { left: rx - 66.0, top: 7.0, right: rx, bottom: h - 7.0 };
        if ram_r.left > x + 6.0 {
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: ram_r, radiusX: 8.0, radiusY: 8.0 }, &b_soft);
            }
            let ram_txt = format!("{:.0} MB", current_private_or_ws_mb());
            self.draw_str(&target, &ram_txt, &small_fmt, ram_r, &b_accent);
            self.hits.push(TaskHit { left: ram_r.left, right: ram_r.right, action: TaskAction::OpenSettings });
        }

        let result = unsafe { target.EndDraw(None, None) }
            .and_then(|_| self.buffer.present(self.hwnd));
        if result.is_err() {
            self.release_surface();
        }
        result
    }
}

// ---------------- CONTROL CENTER RENDER ----------------

impl ControlCenterState {
    fn ensure_target(&mut self) -> Result<()> {
        if self.target.is_none() {
            let scale = (self.dpi / 96.0).max(1.0);
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: self.dpi,
                dpiY: self.dpi,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U {
                    width: ((CC_W as f32) * scale).round() as u32,
                    height: ((CC_H as f32) * scale).round() as u32,
                },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            self.target = Some(crate::graphics::hwnd_target(&self.factory, &rt_props, &hwnd_props)?);
            self.loaded_theme = None;
        }
        if self.loaded_theme != Some(self.settings.theme) {
            let rt: ID2D1RenderTarget = self.target.as_ref().unwrap().cast()?;
            let p = self.settings.theme.palette();
            let mk = |col: D2D1_COLOR_F| -> Result<ID2D1SolidColorBrush> {
                unsafe { rt.CreateSolidColorBrush(&col, None) }
            };
            self.b_card = Some(mk(p.dock)?);
            self.b_pill = Some(mk(p.pill)?);
            self.b_soft = Some(mk(p.accent_soft)?);
            self.b_border = Some(mk(p.border)?);
            self.b_text = Some(mk(p.text)?);
            self.b_muted = Some(mk(p.muted)?);
            self.b_accent = Some(mk(p.accent)?);
            self.b_danger = Some(mk(p.danger)?);
            self.loaded_theme = Some(self.settings.theme);
        }
        Ok(())
    }

    fn draw_str(&mut self, target: &ID2D1HwndRenderTarget, text: &str, fmt: &IDWriteTextFormat, rect: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
        self.utf16_buf.clear();
        self.utf16_buf.extend(text.encode_utf16());
        unsafe {
            target.DrawText(&self.utf16_buf, fmt, &rect, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    fn slider_bounds() -> (f32, f32) {
        (56.0, CC_W as f32 - 58.0)
    }

    fn set_vol_from_x(&mut self, x: f32) {
        let (x0, x1) = Self::slider_bounds();
        let ratio = ((x - x0) / (x1 - x0)).clamp(0.0, 1.0);
        self.volume = ratio;
        self.muted = false;
        set_master_volume(ratio);
    }

    fn render(&mut self) -> Result<()> {
        self.hits.clear();
        self.ensure_target()?;
        let target = self.target.as_ref().unwrap().clone();
        let w = CC_W as f32;
        let h = CC_H as f32;

        let b_card = self.b_card.as_ref().unwrap().clone();
        let b_pill = self.b_pill.as_ref().unwrap().clone();
        let b_soft = self.b_soft.as_ref().unwrap().clone();
        let b_border = self.b_border.as_ref().unwrap().clone();
        let b_text = self.b_text.as_ref().unwrap().clone();
        let b_muted = self.b_muted.as_ref().unwrap().clone();
        let b_accent = self.b_accent.as_ref().unwrap().clone();
        let b_danger = self.b_danger.as_ref().unwrap().clone();

        let bold_fmt = self.bold_fmt.clone();
        let small_fmt = self.small_fmt.clone();
        let center_fmt = self.center_fmt.clone();
        let right_fmt = self.right_fmt.clone();

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, &b_card);
        }

        self.draw_str(&target, crate::lang::t("Быстрые настройки","Quick settings"), &bold_fmt, D2D_RECT_F { left: 16.0, top: 12.0, right: w - 16.0, bottom: 36.0 }, &b_text);

        // Quick Action Tiles (2x4 Grid)
        let tiles: [(&str, CcAction, bool); 8] = [
            (crate::lang::t("Wi-Fi сети","Wi-Fi networks"), CcAction::OpenUri("ms-availablenetworks:"), true),
            ("Bluetooth", CcAction::OpenUri("ms-settings:bluetooth"), true),
            (crate::lang::t("Скриншот (Shot)","Screenshot"), CcAction::LaunchShot, true),
            (crate::lang::t("Запись GIF/MP4","Record GIF/MP4"), CcAction::LaunchRecord, false),
            (crate::lang::t("Микшер звука","Volume mixer"), CcAction::OpenUri("ms-settings:sound"), false),
            (crate::lang::t("Статус сети","Network status"), CcAction::OpenUri("ms-settings:network-status"), false),
            (crate::lang::t("Диспетчер задач","Task Manager"), CcAction::OpenUri("taskmgr.exe"), false),
            (crate::lang::t("Сменить тему","Change theme"), CcAction::CycleTheme, true),
        ];

        let tw = (w - 40.0) * 0.5;
        let th = 40.0;
        for (i, (label, act, highlighted)) in tiles.into_iter().enumerate() {
            let row = i / 2;
            let col = i % 2;
            let tx = 16.0 + (col as f32) * (tw + 8.0);
            let ty = 46.0 + (row as f32) * (th + 8.0);
            let r = D2D_RECT_F { left: tx, top: ty, right: tx + tw, bottom: ty + th };
            let hit_i = self.hits.len();
            unsafe {
                target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: r, radiusX: 10.0, radiusY: 10.0 },
                    if self.hover_hit == Some(hit_i) || highlighted { &b_soft } else { &b_pill },
                );
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 10.0, radiusY: 10.0 }, &b_border, 1.0, None);
            }
            self.draw_str(&target, label, &center_fmt, r, &b_text);
            self.hits.push(CcHit { left: r.left, top: r.top, right: r.right, bottom: r.bottom, action: act });
        }

        // Real Master Audio Volume Card
        let vol_y = 246.0;
        let vol_card = D2D_RECT_F { left: 16.0, top: vol_y, right: w - 16.0, bottom: vol_y + 52.0 };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: vol_card, radiusX: 11.0, radiusY: 11.0 }, &b_pill);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: vol_card, radiusX: 11.0, radiusY: 11.0 }, &b_border, 1.0, None);
        }

        // Mute toggle icon button
        let mute_r = D2D_RECT_F { left: 22.0, top: vol_y + 10.0, right: 50.0, bottom: vol_y + 42.0 };
        draw_speaker_icon(&target, 36.0, vol_y + 26.0, if self.muted { &b_danger } else { &b_accent });
        self.hits.push(CcHit { left: mute_r.left, top: mute_r.top, right: mute_r.right, bottom: mute_r.bottom, action: CcAction::ToggleMute });

        // Slider Track & Thumb
        let (sx0, sx1) = Self::slider_bounds();
        let sy = vol_y + 26.0;
        let cur_x = sx0 + (sx1 - sx0) * self.volume.clamp(0.0, 1.0);
        unsafe {
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: sx0, top: sy - 3.0, right: sx1, bottom: sy + 3.0 }, radiusX: 3.0, radiusY: 3.0 },
                &b_border,
            );
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: sx0, top: sy - 3.0, right: cur_x, bottom: sy + 3.0 }, radiusX: 3.0, radiusY: 3.0 },
                if self.muted { &b_danger } else { &b_accent },
            );
            target.FillEllipse(
                &D2D1_ELLIPSE { point: D2D_POINT_2F { x: cur_x, y: sy }, radiusX: 7.0, radiusY: 7.0 },
                &b_text,
            );
        }
        self.hits.push(CcHit { left: sx0 - 6.0, top: vol_y + 6.0, right: sx1 + 6.0, bottom: vol_y + 46.0, action: CcAction::SetVolumeSlider });

        let pct_txt = if self.muted { "Mute".to_string() } else { format!("{:.0}%", self.volume * 100.0) };
        self.draw_str(&target, &pct_txt, &right_fmt, D2D_RECT_F { left: sx1 + 4.0, top: vol_y, right: w - 24.0, bottom: vol_y + 52.0 }, &b_text);

        // System Memory Telemetry Footer
        let (used_gb, total_gb, pct) = get_system_ram_info();
        let mem_y = 308.0;
        let mem_card = D2D_RECT_F { left: 16.0, top: mem_y, right: w - 16.0, bottom: h - 12.0 };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: mem_card, radiusX: 10.0, radiusY: 10.0 }, &b_pill);
        }
        let mem_str = format!("ОЗУ ПК: {:.1} / {:.1} ГБ ({}%)", used_gb, total_gb, pct);
        self.draw_str(&target, &mem_str, &small_fmt, D2D_RECT_F { left: 26.0, top: mem_y + 4.0, right: w - 26.0, bottom: mem_y + 24.0 }, &b_muted);

        let bar_l = 26.0;
        let bar_r = w - 26.0;
        let fill_r = bar_l + (bar_r - bar_l) * (pct as f32 / 100.0).clamp(0.02, 1.0);
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: bar_l, top: mem_y + 30.0, right: bar_r, bottom: mem_y + 36.0 }, radiusX: 3.0, radiusY: 3.0 }, &b_border);
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: bar_l, top: mem_y + 30.0, right: fill_r, bottom: mem_y + 36.0 }, radiusX: 3.0, radiusY: 3.0 }, &b_accent);
        }

        if unsafe { target.EndDraw(None, None) }.is_err() {
            self.target = None;
            self.loaded_theme = None;
        }
        Ok(())
    }
}

// ---------------- CALENDAR FLYOUT RENDER ----------------

impl CalendarState {
    fn ensure_target(&mut self) -> Result<()> {
        if self.target.is_none() {
            let scale = (self.dpi / 96.0).max(1.0);
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: self.dpi,
                dpiY: self.dpi,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U {
                    width: ((CAL_W as f32) * scale).round() as u32,
                    height: ((CAL_H as f32) * scale).round() as u32,
                },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            self.target = Some(crate::graphics::hwnd_target(&self.factory, &rt_props, &hwnd_props)?);
            self.loaded_theme = None;
        }
        if self.loaded_theme != Some(self.settings.theme) {
            let rt: ID2D1RenderTarget = self.target.as_ref().unwrap().cast()?;
            let p = self.settings.theme.palette();
            let mk = |col: D2D1_COLOR_F| -> Result<ID2D1SolidColorBrush> {
                unsafe { rt.CreateSolidColorBrush(&col, None) }
            };
            self.b_card = Some(mk(p.dock)?);
            self.b_pill = Some(mk(p.pill)?);
            self.b_soft = Some(mk(p.accent_soft)?);
            self.b_border = Some(mk(p.border)?);
            self.b_text = Some(mk(p.text)?);
            self.b_muted = Some(mk(p.muted)?);
            self.b_accent = Some(mk(p.accent)?);
            self.loaded_theme = Some(self.settings.theme);
        }
        Ok(())
    }

    fn draw_str(&mut self, target: &ID2D1HwndRenderTarget, text: &str, fmt: &IDWriteTextFormat, rect: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
        self.utf16_buf.clear();
        self.utf16_buf.extend(text.encode_utf16());
        unsafe {
            target.DrawText(&self.utf16_buf, fmt, &rect, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    fn render(&mut self) -> Result<()> {
        self.ensure_target()?;
        let target = self.target.as_ref().unwrap().clone();
        let w = CAL_W as f32;
        let h = CAL_H as f32;

        let b_card = self.b_card.as_ref().unwrap().clone();
        let b_pill = self.b_pill.as_ref().unwrap().clone();
        let b_soft = self.b_soft.as_ref().unwrap().clone();
        let b_border = self.b_border.as_ref().unwrap().clone();
        let b_text = self.b_text.as_ref().unwrap().clone();
        let b_muted = self.b_muted.as_ref().unwrap().clone();
        let b_accent = self.b_accent.as_ref().unwrap().clone();

        let big_fmt = self.big_clock_fmt.clone();
        let bold_fmt = self.bold_fmt.clone();
        let small_fmt = self.small_fmt.clone();
        let center_fmt = self.center_fmt.clone();

        let now = unsafe { GetLocalTime() };

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, &b_card);
        }

        let clock_txt = format!("{:02}:{:02}:{:02}", now.wHour, now.wMinute, now.wSecond);
        self.draw_str(&target, &clock_txt, &big_fmt, D2D_RECT_F { left: 18.0, top: 10.0, right: w - 18.0, bottom: 44.0 }, &b_text);

        let up_txt = get_uptime_string();
        self.draw_str(&target, &up_txt, &small_fmt, D2D_RECT_F { left: 18.0, top: 44.0, right: w - 18.0, bottom: 64.0 }, &b_muted);

        unsafe {
            target.DrawLine(D2D_POINT_2F { x: 16.0, y: 70.0 }, D2D_POINT_2F { x: w - 16.0, y: 70.0 }, &b_border, 1.0, None);
        }

        // Month Bar (< Month Year >)
        let m_title = format!("{} {}", month_name_ru(self.view_month), self.view_year);
        self.draw_str(&target, &m_title, &bold_fmt, D2D_RECT_F { left: 18.0, top: 76.0, right: w - 80.0, bottom: 104.0 }, &b_text);

        let prev_r = D2D_RECT_F { left: w - 72.0, top: 78.0, right: w - 46.0, bottom: 102.0 };
        let next_r = D2D_RECT_F { left: w - 42.0, top: 78.0, right: w - 16.0, bottom: 102.0 };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: prev_r, radiusX: 6.0, radiusY: 6.0 }, &b_pill);
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: next_r, radiusX: 6.0, radiusY: 6.0 }, &b_pill);
        }
        self.draw_str(&target, "‹", &center_fmt, prev_r, &b_text);
        self.draw_str(&target, "›", &center_fmt, next_r, &b_text);

        // Weekday headers
        let cell_w = (w - 28.0) / 7.0;
        for (i, wd) in [crate::lang::t("Пн","Mo"), crate::lang::t("Вт","Tu"), crate::lang::t("Ср","We"), crate::lang::t("Чт","Th"), crate::lang::t("Пт","Fr"), crate::lang::t("Сб","Sa"), crate::lang::t("Вс","Su")].iter().enumerate() {
            let cx = 14.0 + (i as f32) * cell_w;
            self.draw_str(&target, wd, &center_fmt, D2D_RECT_F { left: cx, top: 108.0, right: cx + cell_w, bottom: 128.0 }, &b_muted);
        }

        let (first_wd, days_count) = calendar_month_layout(self.view_year, self.view_month);
        let is_current_month = self.view_year == now.wYear as i32 && self.view_month == now.wMonth as u32;

        for day in 1..=days_count {
            let slot = first_wd + (day as usize - 1);
            let row = slot / 7;
            let col = slot % 7;
            let cx = 14.0 + (col as f32) * cell_w;
            let cy = 132.0 + (row as f32) * 29.0;
            let r = D2D_RECT_F { left: cx + 2.0, top: cy + 1.0, right: cx + cell_w - 2.0, bottom: cy + 27.0 };

            let is_today = is_current_month && day == now.wDay as u32;
            if is_today {
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 8.0, radiusY: 8.0 }, &b_soft);
                    target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 8.0, radiusY: 8.0 }, &b_accent, 1.2, None);
                }
            }
            let d_str = format!("{}", day);
            self.draw_str(&target, &d_str, &center_fmt, r, if is_today { &b_accent } else { &b_text });
        }

        if unsafe { target.EndDraw(None, None) }.is_err() {
            self.target = None;
            self.loaded_theme = None;
        }
        Ok(())
    }
}

// ---------------- START MENU V2 RENDER ----------------

impl StartMenuState {
    fn apply_query(&mut self) {
        self.filtered.clear();
        if self.query.is_empty() {
            self.filtered.extend(0..self.apps.len());
        } else {
            let q = self.query.to_lowercase();
            for (i, a) in self.apps.iter().enumerate() {
                if a.lower_name.contains(&q) {
                    self.filtered.push(i);
                }
            }
        }
        self.scroll_y = 0.0;
        self.selected_idx = 0;
    }

    fn ensure_target(&mut self) -> Result<()> {
        if self.target.is_none() {
            let scale = (self.dpi / 96.0).max(1.0);
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: self.dpi,
                dpiY: self.dpi,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U {
                    width: ((START_W as f32) * scale).round() as u32,
                    height: ((START_H as f32) * scale).round() as u32,
                },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            self.target = Some(crate::graphics::hwnd_target(&self.factory, &rt_props, &hwnd_props)?);
            self.loaded_theme = None;
            self.icon_cache.clear();
        }
        let target_fs = self.settings.font_scale.clamp(0.85, 1.50);
        if (self.loaded_font_scale - target_fs).abs() > 0.01 {
            let mk_fmt = |size: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT| -> Result<IDWriteTextFormat> {
                let fmt = unsafe {
                    self.dwrite.CreateTextFormat(
                        w!("Segoe UI Variable Text"),
                        None,
                        weight,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        size,
                        w!("ru-ru"),
                    )?
                };
                unsafe {
                    fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                    fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    fmt.SetTextAlignment(align)?;
                }
                Ok(fmt)
            };
            self.bold_fmt = mk_fmt(13.0 * target_fs, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?;
            self.small_fmt = mk_fmt(12.0 * target_fs, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?;
            self.center_fmt = mk_fmt(11.5 * target_fs, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER)?;
            self.tiny_fmt = mk_fmt(10.5 * target_fs, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?;
            self.loaded_font_scale = target_fs;
        }
        if self.loaded_theme != Some(self.settings.theme) {
            let rt: ID2D1RenderTarget = self.target.as_ref().unwrap().cast()?;
            let p = self.settings.theme.palette();
            let mk = |col: D2D1_COLOR_F| -> Result<ID2D1SolidColorBrush> {
                unsafe { rt.CreateSolidColorBrush(&col, None) }
            };
            self.b_card = Some(mk(p.dock)?);
            self.b_pill = Some(mk(p.pill)?);
            self.b_soft = Some(mk(p.accent_soft)?);
            self.b_border = Some(mk(p.border)?);
            self.b_text = Some(mk(p.text)?);
            self.b_muted = Some(mk(p.muted)?);
            self.b_accent = Some(mk(p.accent)?);
            self.b_ffront = Some(mk(p.folder_front)?);
            self.b_fback = Some(mk(p.folder_back)?);
            self.b_danger = Some(mk(p.danger)?);
            self.loaded_theme = Some(self.settings.theme);
        }
        Ok(())
    }

    fn draw_str(&mut self, target: &ID2D1HwndRenderTarget, text: &str, fmt: &IDWriteTextFormat, rect: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
        self.utf16_buf.clear();
        self.utf16_buf.extend(text.encode_utf16());
        unsafe {
            target.DrawText(&self.utf16_buf, fmt, &rect, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    fn render(&mut self) -> Result<()> {
        self.hits.clear();
        self.ensure_target()?;
        let target = self.target.as_ref().unwrap().clone();
        let w = START_W as f32;
        let h = START_H as f32;

        let b_card = self.b_card.as_ref().unwrap().clone();
        let b_pill = self.b_pill.as_ref().unwrap().clone();
        let b_soft = self.b_soft.as_ref().unwrap().clone();
        let b_border = self.b_border.as_ref().unwrap().clone();
        let b_text = self.b_text.as_ref().unwrap().clone();
        let b_muted = self.b_muted.as_ref().unwrap().clone();
        let b_accent = self.b_accent.as_ref().unwrap().clone();
        let b_ffront = self.b_ffront.as_ref().unwrap().clone();
        let b_fback = self.b_fback.as_ref().unwrap().clone();
        let b_danger = self.b_danger.as_ref().unwrap().clone();

        let bold_fmt = self.bold_fmt.clone();
        let small_fmt = self.small_fmt.clone();
        let center_fmt = self.center_fmt.clone();
        let tiny_fmt = self.tiny_fmt.clone();

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, &b_card);
        }

        // Top Search Input Bar
        let sr = D2D_RECT_F { left: 16.0, top: 14.0, right: w - 16.0, bottom: 48.0 };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: sr, radiusX: 10.0, radiusY: 10.0 }, &b_pill);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: sr, radiusX: 10.0, radiusY: 10.0 }, &b_accent, 1.1, None);
        }
        draw_search_icon(&target, 30.0, 31.0, &b_accent);
        if self.query.is_empty() {
            self.draw_str(&target, crate::lang::t("Поиск установленных программ (начните печатать)...","Type to find installed apps…"), &small_fmt, D2D_RECT_F { left: 46.0, top: 14.0, right: w - 24.0, bottom: 48.0 }, &b_muted);
        } else {
            let q_caret = format!("{}|", self.query);
            self.draw_str(&target, &q_caret, &bold_fmt, D2D_RECT_F { left: 46.0, top: 14.0, right: w - 24.0, bottom: 48.0 }, &b_text);
        }

        // Two-Column Body: Left = Installed Programs, Right = Places & System
        let body_top = 58.0;
        let body_bot = h - 54.0;
        let split_x = 272.0;

        self.draw_str(&target, crate::lang::t("ПРОГРАММЫ","PROGRAMS"), &tiny_fmt, D2D_RECT_F { left: 18.0, top: body_top, right: split_x - 10.0, bottom: body_top + 18.0 }, &b_muted);
        self.draw_str(&target, crate::lang::t("МЕСТА И СИСТЕМА","PLACES AND SYSTEM"), &tiny_fmt, D2D_RECT_F { left: split_x + 12.0, top: body_top, right: w - 16.0, bottom: body_top + 18.0 }, &b_muted);

        let list_top = body_top + 22.0;
        let row_h = 34.0;

        // Left scrollable installed apps
        unsafe {
            target.PushAxisAlignedClip(&D2D_RECT_F { left: 12.0, top: list_top, right: split_x - 6.0, bottom: body_bot }, D2D1_ANTIALIAS_MODE_ALIASED);
        }

        let total = self.filtered.len();
        let first = ((self.scroll_y / row_h).floor() as isize).max(0) as usize;
        let vis_n = (((body_bot - list_top) / row_h).ceil() as usize) + 2;
        let end = (first + vis_n).min(total);

        if self.icon_cache.len() > 48 {
            self.icon_cache.clear();
        }

        for fi in first..end {
            let app_idx = self.filtered[fi];
            let key = app_idx as isize;
            if !self.icon_cache.contains_key(&key) {
                let hicon = resolve_shortcut_hicon(&self.apps[app_idx].path);
                if hicon != 0 {
                    if let Some(bmp) = unsafe { hicon_to_d2d_bitmap(&target, hicon) } {
                        self.icon_cache.insert(key, bmp);
                    }
                    unsafe {
                        let _ = DestroyIcon(HICON(hicon as *mut c_void));
                    }
                }
            }

            let y = list_top + (fi as f32) * row_h - self.scroll_y;
            let r = D2D_RECT_F { left: 14.0, top: y + 1.0, right: split_x - 10.0, bottom: y + row_h - 1.0 };
            let hit_i = self.hits.len();
            let is_sel = fi == self.selected_idx || self.hover_hit == Some(hit_i);

            if is_sel {
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 8.0, radiusY: 8.0 }, &b_soft);
                }
            }

            if let Some(bmp) = self.icon_cache.get(&key) {
                unsafe {
                    target.DrawBitmap(
                        bmp,
                        Some(&D2D_RECT_F { left: 22.0, top: y + 7.0, right: 42.0, bottom: y + 27.0 }),
                        1.0,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                }
            } else {
                draw_file_icon(&target, 24.0, y + 8.0, 0.9, &b_accent, &b_soft, &b_muted);
            }

            let app_name = self.apps[app_idx].name.clone();
            let app_path = self.apps[app_idx].path.clone();
            self.draw_str(&target, &app_name, &small_fmt, D2D_RECT_F { left: 50.0, top: y, right: r.right - 6.0, bottom: y + row_h }, &b_text);

            if y + row_h > list_top && y < body_bot {
                self.hits.push(StartHit {
                    left: r.left,
                    top: r.top.max(list_top),
                    right: r.right,
                    bottom: r.bottom.min(body_bot),
                    action: StartAction::LaunchApp(app_path),
                });
            }
        }

        unsafe {
            target.PopAxisAlignedClip();
            target.DrawLine(D2D_POINT_2F { x: split_x, y: body_top + 4.0 }, D2D_POINT_2F { x: split_x, y: body_bot - 4.0 }, &b_border, 1.0, None);
        }

        // Right Column: Quick Places & System Tools
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\"));
        let places: [(&str, StartAction, bool); 8] = [
            (crate::lang::t("Домашняя папка","Home"), StartAction::OpenDir(home.clone()), true),
            (crate::lang::t("Рабочий стол","Desktop"), StartAction::OpenDesktop, true),
            (crate::lang::t("Загрузки","Downloads"), StartAction::OpenDownloads, true),
            (crate::lang::t("Скриншоты (RustShot)","Screenshots (RustShot)"), StartAction::OpenShots, true),
            (crate::lang::t("PowerShell Терминал","PowerShell terminal"), StartAction::LaunchPowerShell, false),
            (crate::lang::t("Параметры Windows","Windows Settings"), StartAction::OpenUri("ms-settings:"), false),
            (crate::lang::t("Панель управления","Control Panel"), StartAction::OpenUri("control.exe"), false),
            (crate::lang::t("Настройки Rust Shell","Rust Shell Settings"), StartAction::OpenSettings, false),
        ];

        let mut py = list_top;
        for (lbl, act, is_folder) in places {
            let r = D2D_RECT_F { left: split_x + 10.0, top: py, right: w - 14.0, bottom: py + 32.0 };
            let hit_i = self.hits.len();
            unsafe {
                target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: r, radiusX: 8.0, radiusY: 8.0 },
                    if self.hover_hit == Some(hit_i) { &b_soft } else { &b_pill },
                );
            }
            if is_folder {
                draw_folder_icon(&target, r.left + 8.0, py + 9.0, 0.78, &b_fback, &b_ffront);
            } else {
                draw_gear_icon(&target, r.left + 15.0, py + 16.0, &b_accent);
            }
            self.draw_str(&target, lbl, &small_fmt, D2D_RECT_F { left: r.left + 30.0, top: py, right: r.right - 6.0, bottom: py + 32.0 }, &b_text);
            self.hits.push(StartHit { left: r.left, top: r.top, right: r.right, bottom: r.bottom, action: act });
            py += 36.0;
        }

        // Bottom Footer: User Profile + Power Controls + Rollback
        unsafe {
            target.DrawLine(D2D_POINT_2F { x: 14.0, y: body_bot + 4.0 }, D2D_POINT_2F { x: w - 14.0, y: body_bot + 4.0 }, &b_border, 1.0, None);
        }
        let fy0 = body_bot + 12.0;
        let fy1 = h - 10.0;
        let uname = self.username.clone();
        self.draw_str(&target, &uname, &bold_fmt, D2D_RECT_F { left: 18.0, top: fy0, right: 155.0, bottom: fy1 }, &b_text);

        let p_btns: [(&str, StartAction, bool, f32); 6] = [
            (crate::lang::t("Откат","Restore"), StartAction::Rollback, false, 54.0),
            (crate::lang::t("Блок","Lock"), StartAction::PowerLock, false, 48.0),
            (crate::lang::t("Сон","Sleep"), StartAction::PowerSleep, false, 44.0),
            (crate::lang::t("Гибернация","Hibernate"), StartAction::PowerHibernate, false, 80.0),
            (if self.pending_power == Some(1) { crate::lang::t("Точно?","Sure?") } else { crate::lang::t("Рестарт","Restart") }, StartAction::PowerRestart, self.pending_power == Some(1), 64.0),
            (if self.pending_power == Some(2) { crate::lang::t("Точно?","Sure?") } else { crate::lang::t("Выкл","Off") }, StartAction::PowerShutdown, true, 54.0),
        ];

        let mut bx = w - 14.0;
        for (lbl, act, is_danger, bw) in p_btns.into_iter().rev() {
            let r = D2D_RECT_F { left: bx - bw, top: fy0, right: bx, bottom: fy1 };
            let hit_i = self.hits.len();
            unsafe {
                target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: r, radiusX: 8.0, radiusY: 8.0 },
                    if is_danger {
                        &b_danger
                    } else if self.hover_hit == Some(hit_i) {
                        &b_soft
                    } else {
                        &b_pill
                    },
                );
            }
            self.draw_str(&target, lbl, &center_fmt, r, &b_text);
            self.hits.push(StartHit { left: r.left, top: r.top, right: r.right, bottom: r.bottom, action: act });
            bx -= bw + 5.0;
        }

        let hr = unsafe { target.EndDraw(None, None) };
        if hr.is_err() {
            self.target = None;
            self.loaded_theme = None;
            self.icon_cache.clear();
        }
        Ok(())
    }
}

// ---------------- WINDOW PROCS ----------------

pub fn toggle_show_desktop(taskbar_hwnd: HWND) {
    if taskbar_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(taskbar_hwnd, GWLP_USERDATA) as *mut TaskbarState;
        if ptr.is_null() {
            return;
        }
        toggle_show_desktop_state(&mut *ptr);
        let _ = InvalidateRect(taskbar_hwnd, None, false);
    }
}

unsafe fn toggle_show_desktop_state(state: &mut TaskbarState) {
    hide_all_flyouts(state);

    struct MinCtx<'a> {
        state_ptr: *const TaskbarState,
        to_minimize: &'a mut Vec<isize>,
    }

    unsafe extern "system" fn collect_open_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut MinCtx);
        let st = &*ctx.state_ptr;
        if is_real_taskbar_window(hwnd, st) && !IsIconic(hwnd).as_bool() {
            ctx.to_minimize.push(hwnd.0 as isize);
        }
        TRUE
    }

    let mut open_list = Vec::with_capacity(16);
    let mut ctx = MinCtx {
        state_ptr: state as *const TaskbarState,
        to_minimize: &mut open_list,
    };
    let _ = EnumWindows(Some(collect_open_cb), LPARAM(&mut ctx as *mut _ as isize));

    if !open_list.is_empty() {
        for &raw in &open_list {
            let h = HWND(raw as *mut c_void);
            if h == state.main_hwnd && state.settings.hide_windows_taskbar {
                let _ = ShowWindow(h, SW_HIDE);
            } else {
                let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(h, SW_MINIMIZE);
            }
        }
        state.show_desktop_saved = open_list;
    } else if !state.show_desktop_saved.is_empty() {
        for &raw in state.show_desktop_saved.iter().rev() {
            let h = HWND(raw as *mut c_void);
            if IsWindow(h).as_bool() {
                if h == state.main_hwnd && !IsWindowVisible(h).as_bool() {
                    let _ = ShowWindow(h, SW_SHOW);
                } else {
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(h, SW_RESTORE);
                }
            }
        }
        state.show_desktop_saved.clear();
    }
    refresh_windows(state);
}

unsafe fn reposition_taskbar_to_display(hwnd: HWND, state: &mut TaskbarState) {
    let sw = GetSystemMetrics(SM_CXSCREEN).max(800);
    let sh = GetSystemMetrics(SM_CYSCREEN).max(600);
    let d = GetDpiForWindow(hwnd);
    if d > 0 {
        state.dpi = d as f32;
    }
    state.last_screen = (sw, sh);

    let (x, y, w, h) = compute_taskbar_rect(
        state.settings.taskbar_style,
        state.settings.hide_windows_taskbar,
        state.dpi,
        state.settings.icon_scale,
    );
    state.width = w.max(1) as u32;
    state.height = h.max(1) as u32;

    // Reset Direct2D render target & caches so RDP / display-adapter resets never leave a blank or ghost bar!
    state.release_surface();

    let should_show = state.settings.taskbar_enabled && !state.hidden_for_fullscreen;
    let flags = if should_show {
        SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED
    } else {
        SWP_NOACTIVATE | SWP_FRAMECHANGED
    };
    let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, flags);
    apply_taskbar_backdrop(hwnd, &state.settings, state.settings.taskbar_style == TaskbarStyle::FloatingDock);

    if state.settings.taskbar_enabled && state.settings.hide_windows_taskbar {
        ensure_work_area(sw, y);
    }
    if should_show {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    let _ = InvalidateRect(hwnd, None, false);
}

fn is_desktop_or_shell_fullscreen_excluded(cls: &str) -> bool {
    matches!(
        cls,
        "Progman"
            | "WorkerW"
            | "SHELLDLL_DefView"
            | "SysListView32"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TaskListThumbnailWnd"
            | "XamlExplorerHostIslandWindow"
            | "Xaml_WindowedPopupClass"
            | "DummyDWMListenerWindow"
            | "ForegroundStaging"
            | "EdgeUiInputTopWndClass"
            | "EdgeUiInputWndClass"
    )
}

fn is_shell_system_host_exe(exe_low: &str) -> bool {
    matches!(
        exe_low,
        "explorer.exe"
            | "textinputhost.exe"
            | "searchhost.exe"
            | "startmenuexperiencehost.exe"
            | "shellexperiencehost.exe"
            | "sihost.exe"
            | "LockApp.exe"
            | "lockapp.exe"
            | "logonui.exe"
            | "dwm.exe"
    )
}

/// Pure geometry check deciding whether `win_rc` is a fullscreen / borderless-fullscreen window
/// covering `mon_rc` (such as Halo Campaign borderless, DX12/Vulkan games, or fullscreen video),
/// while rejecting normal maximized desktop windows that respect `work_rc` or carry a titlebar.
fn is_rect_fullscreen_on_monitor(
    win_rc: RECT,
    mon_rc: RECT,
    work_rc: RECT,
    has_caption: bool,
    is_zoomed: bool,
) -> bool {
    let mon_w = mon_rc.right - mon_rc.left;
    let mon_h = mon_rc.bottom - mon_rc.top;
    if mon_w < 640 || mon_h < 400 {
        return false;
    }
    let covers_full = win_rc.left <= mon_rc.left + 2
        && win_rc.top <= mon_rc.top + 2
        && win_rc.right >= mon_rc.right - 2
        && win_rc.bottom >= mon_rc.bottom - 2;
    if !covers_full {
        return false;
    }
    // If WorkArea wasn't reduced at the bottom, never misclassify a normal maximized captioned window.
    if work_rc.bottom >= mon_rc.bottom - 4 && has_caption && is_zoomed {
        return false;
    }
    true
}

/// Returns `(on_taskbar_monitor, on_any_monitor)` so multi-monitor setups both hide the taskbar
/// when covered AND pause background heavy pollers whenever a fullscreen game runs on ANY monitor!
unsafe fn detect_fullscreen_app_status(tb_hwnd: HWND, state: &TaskbarState) -> (bool, bool) {
    // Never treat foreground as fullscreen while any Rust Shell flyout/menu is open
    for h in [
        state.start_hwnd,
        state.cc_hwnd,
        state.cal_hwnd,
        state.tm_hwnd,
        state.tp_hwnd,
        state.fp_hwnd,
    ] {
        if !h.0.is_null() && IsWindowVisible(h).as_bool() {
            return (false, false);
        }
    }

    let fg = GetForegroundWindow();
    if fg.0.is_null()
        || fg == tb_hwnd
        || fg == GetDesktopWindow()
        || fg == GetShellWindow()
        || !IsWindowVisible(fg).as_bool()
        || IsIconic(fg).as_bool()
    {
        return (false, false);
    }

    let mut fg_pid = 0u32;
    GetWindowThreadProcessId(fg, Some(&mut fg_pid));
    if fg_pid == 0 || fg_pid == std::process::id() {
        return (false, false);
    }

    let mut cbuf = [0u16; 128];
    let clen = GetClassNameW(fg, &mut cbuf) as usize;
    let cls = String::from_utf16_lossy(&cbuf[..clen]);
    if is_desktop_or_shell_fullscreen_excluded(&cls) {
        return (false, false);
    }

    // Ignore click-through OSD overlays (NVIDIA Share, Discord/Steam overlay) & non-app toolwindows
    let ex_style = GetWindowLongW(fg, GWL_EXSTYLE) as u32;
    if (ex_style & WS_EX_TRANSPARENT.0) != 0 {
        return (false, false);
    }
    if (ex_style & WS_EX_TOOLWINDOW.0) != 0 && (ex_style & WS_EX_APPWINDOW.0) == 0 {
        return (false, false);
    }

    // Ignore Windows shell/input experience hosts (e.g. explorer.exe, TextInputHost.exe at boot)
    if let Some(exe_low) = get_process_exe_path(fg_pid)
        .and_then(|p| p.file_name().map(|s| s.to_string_lossy().to_lowercase()))
    {
        if is_shell_system_host_exe(&exe_low) {
            return (false, false);
        }
    }

    let fg_mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
    if fg_mon.is_invalid() {
        return (false, false);
    }

    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !GetMonitorInfoW(fg_mon, &mut mi).as_bool() {
        return (false, false);
    }

    let mut win_rc = RECT::default();
    let got_dwm = DwmGetWindowAttribute(
        fg,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        &mut win_rc as *mut _ as *mut c_void,
        std::mem::size_of::<RECT>() as u32,
    )
    .is_ok();
    if !got_dwm && GetWindowRect(fg, &mut win_rc).is_err() {
        return (false, false);
    }

    let style = GetWindowLongW(fg, GWL_STYLE) as u32;
    let has_caption = (style & WS_CAPTION.0) == WS_CAPTION.0;
    let zoomed = IsZoomed(fg).as_bool();

    let mut is_fs = is_rect_fullscreen_on_monitor(win_rc, mi.rcMonitor, mi.rcWork, has_caption, zoomed);

    // Fallback: some borderless games have slightly wider GetWindowRect than DWM extended bounds.
    if !is_fs && got_dwm && !has_caption {
        let mut raw_rc = RECT::default();
        if GetWindowRect(fg, &mut raw_rc).is_ok()
            && is_rect_fullscreen_on_monitor(raw_rc, mi.rcMonitor, mi.rcWork, false, zoomed)
        {
            is_fs = true;
        }
    }

    if !is_fs {
        return (false, false);
    }

    let tb_mon = MonitorFromWindow(tb_hwnd, MONITOR_DEFAULTTOPRIMARY);
    let on_tb_mon = state.settings.taskbar_enabled && !tb_mon.is_invalid() && fg_mon == tb_mon;
    (on_tb_mon, true)
}

unsafe fn sync_fullscreen_visibility(hwnd: HWND, state: &mut TaskbarState) {
    let (fs_tb, fs_any) = detect_fullscreen_app_status(hwnd, state);
    crate::sys_controls::set_fullscreen_game_active(fs_any);

    if !state.settings.taskbar_enabled {
        state.hidden_for_fullscreen = false;
        return;
    }
    if fs_tb {
        if !state.hidden_for_fullscreen || IsWindowVisible(hwnd).as_bool() {
            state.hidden_for_fullscreen = true;
            state.network.enable(hwnd,false);
            if state.viz_timer_active {
                state.viz_timer_active = false;
                let _ = KillTimer(hwnd, 7);
            }
            if state.anim_active {
                state.anim_active = false;
                let _ = KillTimer(hwnd, 6);
            }
            hide_all_flyouts(state);
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    } else if state.hidden_for_fullscreen {
        state.hidden_for_fullscreen = false;
        state.network.enable(hwnd,state.settings.taskbar_network && state.settings.taskbar_enabled);
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        refresh_windows(state);
        let _ = InvalidateRect(hwnd, None, false);
    }
}

unsafe fn hide_all_flyouts(state: &TaskbarState) {
    crate::guard::dismiss();
    hide_other_flyouts(state);
}
unsafe fn hide_other_flyouts(state: &TaskbarState) {
    hide_media_card();
    for h in [state.start_hwnd, state.cc_hwnd, state.cal_hwnd, state.tm_hwnd, state.tp_hwnd, state.fp_hwnd] {
        if !h.0.is_null() {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

unsafe extern "system" fn taskbar_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        taskbar_proc_inner(hwnd, msg, wparam, lparam)
    })) {
        Ok(res) => res,
        Err(_) => {
            if msg == WM_PAINT {
                let _ = ValidateRect(hwnd, None);
            }
            crate::log_fault("RECOVERED_TASKBAR_WNDPROC", &format!("msg=0x{msg:04X}"));
            LRESULT(0)
        }
    }
}

unsafe fn taskbar_proc_inner(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let ptr = cs.lpCreateParams as *mut TaskbarState;
        (*ptr).hwnd = hwnd;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TaskbarState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;
    let scale = (state.dpi / 96.0).max(1.0);

    if matches!(msg,WM_LBUTTONDOWN|WM_RBUTTONDOWN|WM_DESTROY|WM_DISPLAYCHANGE|WM_DPICHANGED)||msg==WM_SHOWWINDOW&&wparam.0==0{state.weather.close(hwnd);}
    if msg != 0 && msg == state.shellhook_msg {
        const HSHELL_FLASH_EVENT: u32 = 0x8006; // HSHELL_REDRAW | HSHELL_HIGHBIT
        const HSHELL_RUDEAPP_ACT: u32 = 0x8004; // HSHELL_WINDOWACTIVATED | HSHELL_HIGHBIT
        let ev = wparam.0 as u32;
        let target = HWND(lparam.0 as *mut c_void);
        if !target.0.is_null() {
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(target, Some(&mut pid));
            if pid != 0 && pid != std::process::id() {
                if ev == HSHELL_FLASH_EVENT {
                    if target != GetForegroundWindow() {
                        state.flashing_pids.insert(pid);
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                } else if ev == HSHELL_REDRAW {
                    if let Some(g) = state.groups.iter().find(|g| g.pid == pid) {
                        if g.hicon != 0 {
                            state.icon_cache.remove(&g.hicon);
                        }
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                } else if ev == HSHELL_WINDOWACTIVATED || ev == HSHELL_RUDEAPP_ACT {
                    if state.flashing_pids.remove(&pid) {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                    sync_fullscreen_visibility(hwnd, state);
                }
            } else if ev == HSHELL_WINDOWACTIVATED || ev == HSHELL_RUDEAPP_ACT {
                sync_fullscreen_visibility(hwnd, state);
            }
        } else if ev == HSHELL_WINDOWACTIVATED || ev == HSHELL_RUDEAPP_ACT {
            sync_fullscreen_visibility(hwnd, state);
        }
        return LRESULT(0);
    }

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_APP_TRAY_TOAST => {
            while let Some(toast) = take_pending_toast() {
                if toast.pid != 0 && toast.pid != std::process::id() {
                    let fam = get_process_exe_path(toast.pid)
                        .and_then(|p| p.file_name().map(|s| s.to_string_lossy().to_lowercase()))
                        .map(|n| canonical_app_family(&n).to_string())
                        .filter(|f| !f.is_empty())
                        .unwrap_or_else(|| map_primary_id_to_family(&toast.app_name));
                    if !fam.is_empty() {
                        let is_fg = state.groups.iter().any(|g| {
                            !g.is_self
                                && g.active
                                && (g.pid == toast.pid
                                    || canonical_app_family(&g.exe_name_low) == fam)
                        });
                        if !is_fg {
                            let c = state.toast_unread_by_family.entry(fam).or_insert(0);
                            *c = c.saturating_add(1).min(999);
                            sync_group_tray_alerts(state);
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                }
                show_tray_toast(toast, hwnd, &state.settings);
            }
            LRESULT(0)
        }
        WM_APP_MEDIA_INFO => {
            let np = get_now_playing();
            state.media_opt_until_ms = 0;
            if state.settings.media_only_patefon || !np.title.is_empty() || !np.artist.is_empty() {
                state.audio_playing = np.playing;
                state.audio_hold_ticks = 0;
            } else if np.playing {
                state.audio_playing = true;
                state.audio_hold_ticks = 2;
            } else {
                state.audio_playing = false;
            }
            update_media_card_info(np.clone());
            state.now_playing = np;
            if !state.hidden_for_fullscreen {
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            reposition_taskbar_to_display(hwnd, state);
            bars::setup(state);
            if msg == WM_DISPLAYCHANGE && state.settings.auto_restore_desktop_icons {
                crate::window::schedule_auto_restore_desktop_icons(state.main_hwnd, 1800);
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            // Ignore our own SPI_SETWORKAREA broadcast to prevent feedback loops
            if wparam.0 as u32 != SPI_SETWORKAREA.0 {
                reposition_taskbar_to_display(hwnd, state);
            }
            LRESULT(0)
        }
        bars::OPTIONS=>{let _=PostMessageW(state.main_hwnd,crate::window::controls::OPEN,WPARAM(0),LPARAM(0));LRESULT(0)}
        WM_TIMER => {
            if wparam.0==forecast::NETWORK_TIMER{
                if state.settings.taskbar_network && state.settings.taskbar_enabled && !state.hidden_for_fullscreen {
                    state.network.sample();
                    state.weather.update_network(&state.network.meter.points);
                    let _=InvalidateRect(hwnd,None,false);
                }
                return LRESULT(0);
            }
            if wparam.0==forecast::TIMER{forecast::tick(state);return LRESULT(0);}
            if wparam.0==bars::POLL{bars::tick(state);return LRESULT(0);}
            if wparam.0 == 6 {
                if !state.hidden_for_fullscreen {
                    let _ = InvalidateRect(hwnd, None, false);
                }
                return LRESULT(0);
            }
            if wparam.0 == 7 {
                if state.audio_playing && !state.hidden_for_fullscreen {
                    state.vinyl_angle = (state.vinyl_angle + 0.11) % std::f32::consts::TAU;
                    let peak = get_cached_audio_peak();
                    let target_lvl = (peak * 1.45).clamp(0.0, 1.0);
                    state.viz_level = state.viz_level * 0.62 + target_lvl * 0.38;
                    let _ = InvalidateRect(hwnd, None, false);
                } else if state.viz_timer_active {
                    state.viz_timer_active = false;
                    let _ = KillTimer(hwnd, 7);
                }
                return LRESULT(0);
            }
            if wparam.0 == 3 {
                let _ = KillTimer(hwnd, 3);
            } else if wparam.0 == 4 {
                if state.settings.widget_weather && !crate::sys_controls::is_fullscreen_game_active() {
                    state.weather.fetch(hwnd,&state.settings.weather_city);
                }
                return LRESULT(0);
            }

            sync_fullscreen_visibility(hwnd, state);
            // Zero-CPU gaming mode: while hidden behind a fullscreen app, do NOT check DPI/display
            // rect mismatches (prevents tearing down Direct2D targets / spawning GPU driver threads
            // when a game switches display resolution!), do NOT enumerate windows, and do NOT repaint!
            if state.hidden_for_fullscreen {
                return LRESULT(0);
            }

            // Bulletproof RDP / monitor / DPI verification: compare actual HWND rect against expected rect!
            let cur_sw = GetSystemMetrics(SM_CXSCREEN).max(800);
            let cur_sh = GetSystemMetrics(SM_CYSCREEN).max(600);
            let cur_dpi = GetDpiForWindow(hwnd);
            let eff_dpi = if cur_dpi > 0 { cur_dpi as f32 } else { state.dpi };
            let (exp_x, exp_y, exp_w, exp_h) = compute_taskbar_rect(
                state.settings.taskbar_style,
                state.settings.hide_windows_taskbar,
                eff_dpi,
                state.settings.icon_scale,
            );
            let mut cur_rc = RECT::default();
            let rect_mismatch = GetWindowRect(hwnd, &mut cur_rc).is_ok()
                && ((cur_rc.left - exp_x).abs() > 2
                    || (cur_rc.top - exp_y).abs() > 2
                    || ((cur_rc.right - cur_rc.left) - exp_w).abs() > 2
                    || ((cur_rc.bottom - cur_rc.top) - exp_h).abs() > 2);
            let hidden_unexpectedly = state.settings.taskbar_enabled && !state.extra.hidden
                && !IsWindowVisible(hwnd).as_bool();
            let dpi_changed = (eff_dpi - state.dpi).abs() > 1.0;

            if (cur_sw, cur_sh) != state.last_screen || dpi_changed || rect_mismatch || hidden_unexpectedly {
                reposition_taskbar_to_display(hwnd, state);
            }
            if state.settings.taskbar_enabled && state.settings.hide_windows_taskbar {
                hide_foreign_windows_taskbar();
            }
            refresh_windows(state);
            bars::refresh(state);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_APP_WEATHER => {
            {
                state.weather.receive();
                if !state.hidden_for_fullscreen {
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_APP_TRAY_REFRESH => {
            if state.hidden_for_fullscreen {
                return LRESULT(0);
            }
            let visible_pids: Vec<u32> = state
                .groups
                .iter()
                .filter(|g| !g.is_self && g.pid != 0)
                .map(|g| g.pid)
                .collect();
            state.tray_icons = get_tray_icons(&visible_pids);
            sync_group_tray_alerts(state);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            for hit in &state.hits {
                if x >= hit.left && x <= hit.right {
                    if let TaskAction::TrayIconClick(ref entry) = hit.action {
                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        send_tray_icon_click(entry, false, true, pt.x, pt.y);
                    }
                    break;
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            if let Some(drag_tgt) = state.drag_target.clone() {
                state.drag_cur_x = x;
                if !state.dragging && (x - state.drag_start_x).abs() > 3.5 {
                    state.dragging = true;
                }
                if state.dragging {
                    let drag_left = state.drag_cur_x - state.drag_grab_offset_x;
                    let item_w = state.drag_item_w.max(40.0);
                    if reorder_visible_live_slots(
                        &mut state.live_slots,
                        state.drag_strip_x,
                        state.drag_vis_count.max(1),
                        item_w,
                        &drag_tgt,
                        drag_left,
                    ) {
                        state.layout_order_dirty = true;
                        if !state.anim_active {
                            state.anim_active = true;
                            let _ = SetTimer(hwnd, 6, 16, None);
                        }
                    }
                    let _ = InvalidateRect(hwnd, None, false);
                    return LRESULT(0);
                }
            }
            let mut h_idx = None;
            for (i, hit) in state.hits.iter().enumerate() {
                if x >= hit.left && x <= hit.right {
                    h_idx = Some(i);
                    break;
                }
            }
            let on_weather=h_idx.is_some_and(|i|matches!(state.hits[i].action,TaskAction::RefreshWeather));
            let on_speed=h_idx.is_some_and(|i|matches!(state.hits[i].action,TaskAction::NetworkSpeed));
            state.weather.hover(hwnd,on_weather,on_speed);
            if h_idx != state.hover_hit {
                state.hover_hit = h_idx;
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            state.drag_target = None;
            state.dragging = false;
            state.layout_order_dirty = false;
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Some(drag_tgt) = state.drag_target.take() {
                // CRITICAL: Snapshot `state.dragging` & `state.layout_order_dirty` BEFORE `ReleaseCapture()`!
                // Win32 `ReleaseCapture()` synchronously dispatches `WM_CAPTURECHANGED`, which clears `state.dragging`.
                let was_dragging = state.dragging;
                let order_dirty = std::mem::replace(&mut state.layout_order_dirty, false);

                match drag_tgt {
                    DragTarget::Divider { .. } => {
                        state.dragging = false;
                        let _ = ReleaseCapture();
                        if was_dragging {
                            if order_dirty {
                                persist_taskbar_layout(state);
                            }
                            if !state.anim_active {
                                state.anim_active = true;
                                let _ = SetTimer(hwnd, 6, 16, None);
                            }
                        } else {
                            hide_all_flyouts(state);
                        }
                    }
                    DragTarget::PinnedUnrunning { path, .. } => {
                        state.dragging = false;
                        let _ = ReleaseCapture();
                        if was_dragging {
                            if order_dirty {
                                persist_taskbar_layout(state);
                            }
                            if !state.anim_active {
                                state.anim_active = true;
                                let _ = SetTimer(hwnd, 6, 16, None);
                            }
                        } else {
                            hide_all_flyouts(state);
                            open_shell_target(&path.to_string_lossy());
                        }
                    }
                    DragTarget::SelfExplorer { hwnd: mut target_h } => {
                        let click_target =
                            finish_taskbar_button_gesture(&mut state.dragging, &mut target_h);
                        let _ = ReleaseCapture();
                        if was_dragging {
                            if order_dirty {
                                persist_taskbar_layout(state);
                            }
                            if !state.anim_active {
                                state.anim_active = true;
                                let _ = SetTimer(hwnd, 6, 16, None);
                            }
                        } else if let Some(target) = click_target {
                            hide_all_flyouts(state);
                            let fg = GetForegroundWindow();
                            if !IsWindowVisible(target).as_bool() {
                                let _ =
                                    windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(target, SW_SHOW);
                                crate::taskbar::focus_responsive_window(target);
                            } else if target == fg && !IsIconic(target).as_bool() {
                                if target == state.main_hwnd && state.settings.hide_windows_taskbar {
                                    let _ = ShowWindow(target, SW_HIDE);
                                } else {
                                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(
                                        target,
                                        SW_MINIMIZE,
                                    );
                                }
                            } else {
                                if IsIconic(target).as_bool() {
                                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(
                                        target, SW_RESTORE,
                                    );
                                }
                                crate::taskbar::focus_responsive_window(target);
                            }
                            refresh_windows(state);
                        }
                    }
                    DragTarget::Running {
                        pid: dpid,
                        hwnd: mut target_h,
                    }
                    | DragTarget::PinnedRunning {
                        pid: dpid,
                        hwnd: mut target_h,
                        ..
                    } => {
                        let click_target = finish_taskbar_button_gesture(&mut state.dragging, &mut target_h);
                        let _ = ReleaseCapture();
                        if was_dragging {
                            if order_dirty {
                                persist_taskbar_layout(state);
                            }
                            if !state.anim_active {
                                state.anim_active = true;
                                let _ = SetTimer(hwnd, 6, 16, None);
                            }
                        } else if let Some(target) = click_target {
                            // If this app has 2+ open windows, show a glass window-switcher list on click!
                            let multi_wins: Option<Vec<(HWND, String)>> = state
                                .groups
                                .iter()
                                .find(|g| g.pid == dpid && g.windows.len() > 1)
                                .map(|g| g.windows.clone());

                            if let Some(wins) = multi_wins {
                                let was_vis = IsWindowVisible(state.tm_hwnd).as_bool();
                                hide_all_flyouts(state);
                                if !was_vis {
                                    let fg = GetForegroundWindow();
                                    let mut items: Vec<TmItem> = Vec::with_capacity(wins.len() + 1);
                                    for (wh, wt) in wins.iter().take(14) {
                                        let short: String = wt.chars().take(28).collect();
                                        let prefix = if *wh == fg { "● " } else { "○ " };
                                        items.push(TmItem {
                                            label: format!(
                                                "{}{}",
                                                prefix,
                                                if short.is_empty() { crate::lang::t("Окно","Window") } else { &short }
                                            ),
                                            danger: false,
                                            action: crate::task_menu::close::Target::capture(*wh, dpid)
                                                .map(TmAction::WindowRow)
                                                .unwrap_or(TmAction::Restore(*wh)),
                                        });
                                    }
                                    crate::task_menu::close::group(&mut items, &wins, dpid);
                                    let mut tb_rect = RECT::default();
                                    let _ = GetWindowRect(hwnd, &mut tb_rect);
                                    let click_x = (lparam.0 & 0xFFFF) as i16 as i32;
                                    show_task_menu(state.tm_hwnd, tb_rect.left + click_x, tb_rect.top, items);
                                }
                            } else {
                                hide_all_flyouts(state);
                                let fg = GetForegroundWindow();
                                if !IsWindowVisible(target).as_bool() {
                                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(
                                        target, SW_SHOW,
                                    );
                                    crate::taskbar::focus_responsive_window(target);
                                } else if target == fg && !IsIconic(target).as_bool() {
                                    if target == state.main_hwnd && state.settings.hide_windows_taskbar {
                                        let _ = ShowWindow(target, SW_HIDE);
                                    } else {
                                        let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(
                                            target,
                                            SW_MINIMIZE,
                                        );
                                    }
                                } else {
                                    if IsIconic(target).as_bool() {
                                        let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(
                                            target, SW_RESTORE,
                                        );
                                    }
                                    crate::taskbar::focus_responsive_window(target);
                                }
                                refresh_windows(state);
                            }
                        }
                    }
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            // Scroll wheel over tray capsule adjusts real Windows master volume by ±5%!
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let mut tb_rect = RECT::default();
            let _ = GetWindowRect(hwnd, &mut tb_rect);
            let rel_x = (pt.x - tb_rect.left) as f32 / scale;
            if rel_x >= state.tray_rect_x.0 - 10.0 && rel_x <= state.tray_rect_x.1 + 10.0 {
                let delta = ((wparam.0 >> 16) as i16) as f32;
                let step = if delta > 0.0 { 0.05 } else { -0.05 };
                let (v, m) = adjust_master_volume(step);
                state.vol_pct = (v * 100.0).round() as u32;
                state.vol_muted = m;
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MBUTTONDOWN => {
            // Middle-click on an app icon closes that window; middle-click on a divider removes it!
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let mut hit_act = None;
            for hit in &state.hits {
                if x >= hit.left && x <= hit.right {
                    hit_act = Some(hit.action.clone());
                    break;
                }
            }
            if let Some(act) = hit_act {
                match act {
                    TaskAction::ActivateWindow { hwnd: target, pid, is_self, .. } => {
                        if !is_self && target != state.main_hwnd {
                            if let Some(t) = crate::task_menu::close::Target::capture(target, pid) {
                                crate::task_menu::close::request(hwnd, &[t]);
                            }
                        }
                    }
                    TaskAction::Divider { id, .. } => {
                        remove_divider_from_menu(hwnd, id);
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            let phys_x = (lparam.0 & 0xFFFF) as i16 as f32;
            let x = phys_x / scale;
            let mut chosen = None;
            for hit in &state.hits {
                if x >= hit.left && x <= hit.right {
                    chosen = Some(hit.action.clone());
                    break;
                }
            }
            hide_all_flyouts(state);
            let mut tb_rect = RECT::default();
            let _ = GetWindowRect(hwnd, &mut tb_rect);
            let screen_x = tb_rect.left + phys_x as i32;

            if wparam.0&4!=0{
                if let Some(TaskAction::ActivateWindow{hwnd:target,..})=&chosen{
                    if let Some(group)=state.groups.iter().find(|g|g.primary_hwnd==*target){
                        if let Ok(exe)=std::env::current_exe(){
                            let _=std::process::Command::new(exe).arg("--launcher").arg((target.0 as isize).to_string()).args(group.windows.iter().map(|(h,_)|(h.0 as isize).to_string())).spawn();
                        }
                        return LRESULT(0);
                    }
                }
            }
            if wparam.0&4!=0{let _=PostMessageW(state.main_hwnd,crate::window::controls::OPEN,WPARAM(0),LPARAM(0));return LRESULT(0)}
            if matches!(chosen,Some(TaskAction::Guard)) {
                crate::window::open_settings_tab_from_taskbar(state.main_hwnd,1);
                return LRESULT(0);
            }
            let items: Vec<TmItem> = match chosen {
                Some(TaskAction::ActivateWindow {
                    hwnd: target,
                    pid,
                    is_self,
                    live_idx,
                    ..
                }) => {
                    let mut v = Vec::new();
                    let grp_opt = state.groups.iter().find(|g| g.primary_hwnd == target);
                    let grp_title = grp_opt
                        .map(|g| {
                            let proc_name = g
                                .exe_path
                                .as_ref()
                                .and_then(|p| p.file_name().map(|s| s.to_string_lossy().to_string()))
                                .unwrap_or_default();
                            if proc_name.is_empty() {
                                g.title.chars().take(28).collect::<String>()
                            } else {
                                format!(
                                    "{} — {}",
                                    proc_name,
                                    g.title.chars().take(20).collect::<String>()
                                )
                            }
                        })
                        .unwrap_or_else(|| crate::lang::t("Окно приложения","App window").to_string());
                    v.push(TmItem {
                        label: format!("• {}", grp_title),
                        danger: false,
                        action: TmAction::Restore(target),
                    });
                    v.push(TmItem {
                        label: crate::lang::t("Развернуть / Показать","Restore / Show").to_string(),
                        danger: false,
                        action: TmAction::Restore(target),
                    });
                    v.push(TmItem {
                        label: crate::lang::t("Свернуть окно","Minimize").to_string(),
                        danger: false,
                        action: TmAction::Minimize(target),
                    });
                    let ex = GetWindowLongW(target, GWL_EXSTYLE) as u32;
                    let is_top = (ex & WS_EX_TOPMOST.0) != 0;
                    v.push(TmItem {
                        label: if is_top {
                            crate::lang::t("✓ Поверх всех окон","✓ Always on top").to_string()
                        } else {
                            crate::lang::t("Поверх всех окон","Always on top").to_string()
                        },
                        danger: false,
                        action: TmAction::ToggleTopMost(target),
                    });
                    if !is_self && pid != 0 {
                        let exe_opt = grp_opt
                            .and_then(|g| g.exe_path.clone())
                            .or_else(|| get_process_exe_path(pid));
                        if let Some(exe_path) = exe_opt {
                            let exe_str = exe_path.to_string_lossy().to_string();
                            let is_pinned = state
                                .settings
                                .pinned_apps
                                .iter()
                                .any(|p| p.eq_ignore_ascii_case(&exe_str));
                            v.push(TmItem {
                                label: if is_pinned {
                                    crate::lang::t("Открепить от панели","Unpin from taskbar").to_string()
                                } else {
                                    crate::lang::t("Закрепить на панели","Pin to taskbar").to_string()
                                },
                                danger: false,
                                action: TmAction::TogglePin(exe_str),
                            });
                            v.push(TmItem {
                                label: crate::lang::t("Открыть папку программы","Open app folder").to_string(),
                                danger: false,
                                action: TmAction::OpenExeFolder(exe_path),
                            });
                        }
                    }
                    v.push(TmItem {
                        label: crate::lang::t("➕ Разделитель справа","➕ Separator on right").to_string(),
                        danger: false,
                        action: TmAction::InsertDividerAfterSlot(live_idx),
                    });
                    if !is_self {
                        let Some(t) = crate::task_menu::close::Target::capture(target, pid) else {
                            return LRESULT(0);
                        };
                        let explorer = t.folder() || grp_opt.and_then(|g| g.exe_path.as_ref())
                            .and_then(|p| p.file_name()).is_some_and(|s| s.eq_ignore_ascii_case("explorer.exe"));
                        v.push(TmItem {
                            label: crate::lang::t("Закрыть окно","Close window").to_string(),
                            danger: false,
                            action: TmAction::Close(vec![t]),
                        });
                        if let Some(g) = grp_opt {
                            crate::task_menu::close::group(&mut v, &g.windows, pid);
                        }
                        if !explorer {
                            v.push(TmItem {
                                label: crate::lang::t("Завершить процесс (Kill)","End process").to_string(),
                                danger: true,
                                action: TmAction::KillProcess(pid),
                            });
                        }
                    }
                    v
                }
                Some(TaskAction::LaunchPinned { path, live_idx }) => {
                    let exe_str = path.to_string_lossy().to_string();
                    vec![
                        TmItem {
                            label: crate::lang::t("Запустить программу","Run app").to_string(),
                            danger: false,
                            action: TmAction::LaunchExe(path.clone()),
                        },
                        TmItem {
                            label: crate::lang::t("Открыть папку программы","Open app folder").to_string(),
                            danger: false,
                            action: TmAction::OpenExeFolder(path),
                        },
                        TmItem {
                            label: crate::lang::t("➕ Разделитель справа","➕ Separator on right").to_string(),
                            danger: false,
                            action: TmAction::InsertDividerAfterSlot(live_idx),
                        },
                        TmItem {
                            label: crate::lang::t("Открепить от панели","Unpin from taskbar").to_string(),
                            danger: true,
                            action: TmAction::TogglePin(exe_str),
                        },
                    ]
                }
                Some(TaskAction::Divider { id, live_idx }) => {
                    let div_cnt = state
                        .live_slots
                        .iter()
                        .filter(|s| matches!(s, LiveSlot::Divider(_)))
                        .count();
                    let mut v = vec![
                        TmItem {
                            label: crate::lang::t("➕ Добавить разделитель рядом","➕ Add adjacent separator").to_string(),
                            danger: false,
                            action: TmAction::InsertDividerAfterSlot(live_idx),
                        },
                        TmItem {
                            label: crate::lang::t("🗑 Удалить разделитель","🗑 Remove separator").to_string(),
                            danger: true,
                            action: TmAction::RemoveDivider(id),
                        },
                    ];
                    if div_cnt > 1 {
                        v.push(TmItem {
                            label: format!("🗑 Удалить все разделители ({})", div_cnt),
                            danger: true,
                            action: TmAction::ClearAllDividers,
                        });
                    }
                    v
                }
                Some(TaskAction::TrayIconClick(entry)) => {
                    if entry.source == TrayIconSource::BackgroundApp || entry.callback_msg == 0 {
                        build_background_tray_menu(&entry)
                    } else {
                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        send_tray_icon_click(&entry, true, false, pt.x, pt.y);
                        return LRESULT(0);
                    }
                }
                Some(TaskAction::RefreshWeather) => {
                    let cur = state.settings.weather_city.trim();
                    let presets = [
                        ("Москва", "Moscow"),
                        ("Санкт-Петербург", "Saint+Petersburg"),
                        ("Казань", "Kazan"),
                        ("Екатеринбург", "Yekaterinburg"),
                        ("Новосибирск", "Novosibirsk"),
                        (crate::lang::t("Авто (по IP)","Auto (by IP)"), ""),
                    ];
                    presets
                        .iter()
                        .map(|(lbl, val)| {
                            let active = cur.eq_ignore_ascii_case(val);
                            TmItem {
                                label: if active {
                                    format!("✓ Погода: {}", lbl)
                                } else {
                                    format!("Погода: {}", lbl)
                                },
                                danger: false,
                                action: TmAction::SetWeatherCity((*val).to_string()),
                            }
                        })
                        .collect()
                }
                Some(TaskAction::SwitchLanguage) => {
                    vec![
                        TmItem {
                            label: crate::lang::t("Сменить раскладку (RU ↔ EN)","Switch keyboard (RU ↔ EN)").to_string(),
                            danger: false,
                            action: TmAction::SwitchLanguage(state.last_external_fg),
                        },
                        TmItem {
                            label: crate::lang::t("Перевести текст (Pause / Ctrl+Alt+L)","Convert text (Pause / Ctrl+Alt+L)").to_string(),
                            danger: false,
                            action: TmAction::PuntoConvert(state.last_external_fg),
                        },
                        TmItem {
                            label: if state.settings.punto_auto {
                                crate::lang::t("✓ Punto авто-переключатель: Вкл","✓ Punto auto-switch on").to_string()
                            } else {
                                crate::lang::t("Punto авто-переключатель: Выкл","Punto auto-switch off").to_string()
                            },
                            danger: false,
                            action: TmAction::TogglePuntoAuto,
                        },
                    ]
                }
                _ => {
                    vec![
                        TmItem {
                            label: crate::lang::t("➕ Добавить разделитель значков","➕ Add icon separator").to_string(),
                            danger: false,
                            action: TmAction::AddDividerAtX(x),
                        },
                        TmItem {
                            label: crate::lang::t("✂ Скриншот области (Rust Shot)","✂ Capture area (Rust Shot)").to_string(),
                            danger: false,
                            action: TmAction::LaunchShot,
                        },
                        TmItem {
                            label: crate::lang::t("Диспетчер задач","Task Manager").to_string(),
                            danger: false,
                            action: TmAction::OpenTaskManager,
                        },
                        TmItem {
                            label: crate::lang::t("Свернуть все окна (Win+D)","Minimize all windows (Win+D)").to_string(),
                            danger: false,
                            action: TmAction::ShowDesktop,
                        },
                        TmItem {
                            label: crate::lang::t("💾 Сохранить значки рабочего стола","💾 Save desktop icons").to_string(),
                            danger: false,
                            action: TmAction::SaveDesktopIcons,
                        },
                        TmItem {
                            label: crate::lang::t("↺ Восстановить значки рабочего стола","↺ Restore desktop icons").to_string(),
                            danger: false,
                            action: TmAction::RestoreDesktopIcons,
                        },
                        TmItem {
                            label: if state.settings.taskbar_style == TaskbarStyle::FullWidth {
                                crate::lang::t("Стиль: Плавающий док","Floating dock").to_string()
                            } else {
                                crate::lang::t("Стиль: Во всю ширину","Full width").to_string()
                            },
                            danger: false,
                            action: TmAction::ToggleDockStyle,
                        },
                        TmItem {
                            label: if state.settings.taskbar_compact {
                                crate::lang::t("Показать подписи окон","Show window labels").to_string()
                            } else {
                                crate::lang::t("Компактные иконки (Win 11)","Compact icons (Win 11)").to_string()
                            },
                            danger: false,
                            action: TmAction::ToggleCompact,
                        },
                        TmItem {
                            label: crate::lang::t("Настройки Rust Shell","Rust Shell Settings").to_string(),
                            danger: false,
                            action: TmAction::OpenSettings,
                        },
                        TmItem {
                            label: if is_process_elevated() {
                                crate::lang::t("✓ Запущено от Администратора","✓ Running as administrator").to_string()
                            } else {
                                crate::lang::t("Перезапустить от Админа (UAC)","Restart as admin (UAC)").to_string()
                            },
                            danger: false,
                            action: TmAction::RelaunchAsAdmin,
                        },
                        TmItem {
                            label: crate::lang::t("Откатить Shell (explorer.exe)","Restore Windows shell").to_string(),
                            danger: true,
                            action: TmAction::Rollback,
                        },
                    ]
                }
            };
            show_task_menu(state.tm_hwnd, screen_x, tb_rect.top, items);
            LRESULT(0)
        }
        WM_SHOWWINDOW if wparam.0 == 0 => {
            state.release_surface();
            LRESULT(0)
        }
        WM_PAINT => {
            if IsWindowVisible(hwnd).as_bool() && state.render().is_err() {
                let _ = state.render();
            }
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let mut chosen = None;
            for hit in &state.hits {
                if x >= hit.left && x <= hit.right {
                    chosen = Some((hit.left, hit.right, hit.action.clone()));
                    break;
                }
            }
            if let Some((btn_left, btn_right, act)) = chosen {
                let mut tb_rect = RECT::default();
                let _ = GetWindowRect(hwnd, &mut tb_rect);
                let sw = GetSystemMetrics(SM_CXSCREEN).max(800);

                match act {
                    TaskAction::ToggleStart => {
                        let was_vis = IsWindowVisible(state.start_hwnd).as_bool();
                        hide_all_flyouts(state);
                        if !was_vis && !state.start_hwnd.0.is_null() {
                            let sptr = GetWindowLongPtrW(state.start_hwnd, GWLP_USERDATA) as *mut StartMenuState;
                            if !sptr.is_null() {
                                (*sptr).query.clear();
                                (*sptr).apply_query();
                                (*sptr).pending_power = None;
                                (*sptr).dpi = state.dpi;
                            }
                            let sw_px = ((START_W as f32) * scale).round() as i32;
                            let sh_px = ((START_H as f32) * scale).round() as i32;
                            let sx = (tb_rect.left + (btn_left * scale) as i32).clamp(10, (sw - sw_px - 10).max(10));
                            let sy = (tb_rect.top - sh_px - 10).max(10);
                            let _ = SetWindowPos(state.start_hwnd, HWND_TOPMOST, sx, sy, sw_px, sh_px, SWP_SHOWWINDOW);
                            let _ = SetForegroundWindow(state.start_hwnd);
                            let _ = InvalidateRect(state.start_hwnd, None, false);
                        }
                    }
                    TaskAction::ToggleControlCenter => {
                        let was_vis = IsWindowVisible(state.cc_hwnd).as_bool();
                        hide_all_flyouts(state);
                        if !was_vis && !state.cc_hwnd.0.is_null() {
                            let cptr = GetWindowLongPtrW(state.cc_hwnd, GWLP_USERDATA) as *mut ControlCenterState;
                            if !cptr.is_null() {
                                let (v, m) = get_master_audio();
                                (*cptr).volume = v;
                                (*cptr).muted = m;
                                (*cptr).dpi = state.dpi;
                            }
                            let cw_px = ((CC_W as f32) * scale).round() as i32;
                            let ch_px = ((CC_H as f32) * scale).round() as i32;
                            let cx = (tb_rect.left + (btn_right * scale) as i32 - cw_px).clamp(10, (sw - cw_px - 10).max(10));
                            let cy = (tb_rect.top - ch_px - 10).max(10);
                            let _ = SetWindowPos(state.cc_hwnd, HWND_TOPMOST, cx, cy, cw_px, ch_px, SWP_SHOWWINDOW);
                            let _ = SetForegroundWindow(state.cc_hwnd);
                            let _ = SetTimer(state.cc_hwnd, 5, 200, None);
                            let _ = InvalidateRect(state.cc_hwnd, None, false);
                        }
                    }
                    TaskAction::ToggleCalendar => {
                        let was_vis = IsWindowVisible(state.cal_hwnd).as_bool();
                        hide_all_flyouts(state);
                        if !was_vis && !state.cal_hwnd.0.is_null() {
                            let kptr = GetWindowLongPtrW(state.cal_hwnd, GWLP_USERDATA) as *mut CalendarState;
                            if !kptr.is_null() {
                                (*kptr).dpi = state.dpi;
                            }
                            let kw_px = ((CAL_W as f32) * scale).round() as i32;
                            let kh_px = ((CAL_H as f32) * scale).round() as i32;
                            let cx = (tb_rect.right - kw_px - 8).clamp(10, (sw - kw_px - 10).max(10));
                            let cy = (tb_rect.top - kh_px - 10).max(10);
                            let _ = SetWindowPos(state.cal_hwnd, HWND_TOPMOST, cx, cy, kw_px, kh_px, SWP_SHOWWINDOW);
                            let _ = SetForegroundWindow(state.cal_hwnd);
                            let _ = SetTimer(state.cal_hwnd, 2, 1000, None);
                            let _ = InvalidateRect(state.cal_hwnd, None, false);
                        }
                    }
                    TaskAction::SwitchLanguage => {
                        hide_all_flyouts(state);
                        cycle_keyboard_layout(state.last_external_fg);
                        let _ = SetTimer(hwnd, 3, 140, None);
                    }
                    TaskAction::ShowDesktop => {
                        toggle_show_desktop_state(state);
                    }
                    TaskAction::LaunchPinned { path, .. } => {
                        let path_low = path.to_string_lossy().to_lowercase();
                        state.drag_target = Some(DragTarget::PinnedUnrunning { path, path_low });
                        state.drag_start_x = x;
                        state.drag_cur_x = x;
                        state.drag_grab_offset_x = (x - btn_left).clamp(0.0, (btn_right - btn_left).max(0.0));
                        state.dragging = false;
                        state.layout_order_dirty = false;
                        SetCapture(hwnd);
                    }
                    TaskAction::Divider { id, .. } => {
                        state.drag_target = Some(DragTarget::Divider { id });
                        state.drag_start_x = x;
                        state.drag_cur_x = x;
                        state.drag_grab_offset_x = (x - btn_left).clamp(0.0, (btn_right - btn_left).max(0.0));
                        state.dragging = false;
                        state.layout_order_dirty = false;
                        SetCapture(hwnd);
                    }
                    TaskAction::ActivateWindow {
                        hwnd: target,
                        pid,
                        is_self,
                        pinned_path_low,
                        ..
                    } => {
                        state.drag_target = Some(if is_self {
                            DragTarget::SelfExplorer { hwnd: target }
                        } else if let Some(path_low) = pinned_path_low {
                            DragTarget::PinnedRunning {
                                path_low,
                                pid,
                                hwnd: target,
                            }
                        } else {
                            DragTarget::Running { pid, hwnd: target }
                        });
                        state.drag_start_x = x;
                        state.drag_cur_x = x;
                        state.drag_grab_offset_x = (x - btn_left).clamp(0.0, (btn_right - btn_left).max(0.0));
                        state.dragging = false;
                        state.layout_order_dirty = false;
                        SetCapture(hwnd);
                    }
                    TaskAction::OpenSettings => {
                        hide_all_flyouts(state);
                        toggle_settings_from_taskbar(state.main_hwnd);
                    }
                    TaskAction::OpenTaskMgr => {
                        hide_all_flyouts(state);
                        open_shell_target("taskmgr.exe");
                    }
                    TaskAction::MediaKey(k) => {
                        send_media_key(k);
                        if k == 1 {
                            let now_ms = GetTickCount64();
                            let cur_pos = ((state.now_playing.duration_ms as f32)
                                * state.now_playing.live_progress())
                                .round() as u64;
                            state.audio_playing = !state.audio_playing;
                            state.audio_hold_ticks = if state.audio_playing { 2 } else { 0 };
                            state.media_opt_until_ms = now_ms.saturating_add(1100);
                            state.now_playing.playing = state.audio_playing;
                            state.now_playing.position_ms = cur_pos;
                            state.now_playing.updated_at_ms =
                                if state.audio_playing { now_ms } else { 0 };
                            update_media_card_info(state.now_playing.clone());
                        }
                    }
                    TaskAction::ToggleMediaCard => {
                        let cx = tb_rect.left + (((btn_left + btn_right) * 0.5) * scale) as i32;
                        let mut info = state.now_playing.clone();
                        info.playing = state.audio_playing;
                        for h in [state.start_hwnd, state.cc_hwnd, state.cal_hwnd, state.tm_hwnd, state.tp_hwnd] {
                            if !h.0.is_null() {
                                let _ = ShowWindow(h, SW_HIDE);
                            }
                        }
                        toggle_media_card(
                            info,
                            cx,
                            tb_rect.top,
                            hwnd,
                            state.main_hwnd,
                            &state.settings,
                        );
                    }
                    TaskAction::RefreshWeather => {
                        state.weather.close(hwnd);
                        state.weather.fetch(hwnd,&state.settings.weather_city);
                    }
                    TaskAction::Guard=>{
                        hide_other_flyouts(state);
                        crate::guard::toggle(tb_rect.left+((btn_left+btn_right)*0.5*scale) as i32,tb_rect.top,tb_rect.bottom,state.dpi as i32);
                    },
                    TaskAction::NetworkSpeed=>crate::window::open_settings_tab_from_taskbar(state.main_hwnd,1),
                    TaskAction::RefreshPeriphBattery => {
                        trigger_periph_refresh();
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                    TaskAction::ToggleFanPopover => {
                        if state.fp_hwnd.0.is_null() {
                            state.fp_hwnd = create_fan_popover(state.main_hwnd, hwnd, &state.settings)
                                .unwrap_or_default();
                        }
                        let was_vis = IsWindowVisible(state.fp_hwnd).as_bool();
                        hide_all_flyouts(state);
                        if !was_vis {
                            let cx = tb_rect.left + (((btn_left + btn_right) * 0.5) * scale) as i32;
                            toggle_fan_popover(state.fp_hwnd, cx, tb_rect.top);
                        }
                    }
                    TaskAction::TrayIconClick(entry) => {
                        hide_all_flyouts(state);
                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        send_tray_icon_click(&entry, false, false, pt.x, pt.y);
                    }
                    TaskAction::ToggleTrayPopup => {
                        let was_vis = IsWindowVisible(state.tp_hwnd).as_bool();
                        hide_all_flyouts(state);
                        if !was_vis {
                            let cx = tb_rect.left + (((btn_left + btn_right) * 0.5) * scale) as i32;
                            let visible_pids: Vec<u32> = state
                                .groups
                                .iter()
                                .filter(|g| !g.is_self && g.pid != 0)
                                .map(|g| g.pid)
                                .collect();
                            state.tray_icons = get_tray_icons(&visible_pids);
                            toggle_tray_popup(
                                state.tp_hwnd,
                                cx,
                                tb_rect.top,
                                state.tray_icons.clone(),
                                visible_pids,
                            );
                        }
                    }
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            crate::guard::enable(hwnd,false);
            bars::clear(state);
            let _ = DeregisterShellHookWindow(hwnd);
            destroy_tray_host();
            destroy_aux_popups();
            for h in [state.start_hwnd, state.cc_hwnd, state.cal_hwnd, state.tm_hwnd, state.tp_hwnd, state.fp_hwnd] {
                if !h.0.is_null() {
                    let _ = DestroyWindow(h);
                }
            }
            let _ = Box::from_raw(ptr);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn cc_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let ptr = cs.lpCreateParams as *mut ControlCenterState;
        (*ptr).hwnd = hwnd;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ControlCenterState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;
    let scale = (state.dpi / 96.0).max(1.0);

    let sync_tb_vol = |tb_hwnd: HWND, vol: f32, muted: bool| {
        if !tb_hwnd.0.is_null() {
            let tptr = GetWindowLongPtrW(tb_hwnd, GWLP_USERDATA) as *mut TaskbarState;
            if !tptr.is_null() {
                (*tptr).vol_pct = (vol * 100.0).round() as u32;
                (*tptr).vol_muted = muted;
                let _ = InvalidateRect(tb_hwnd, None, false);
            }
        }
    };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == 0 {
                if state.dragging_vol {
                    state.dragging_vol = false;
                    let _ = ReleaseCapture();
                }
                let _ = KillTimer(hwnd, 5);
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if !state.dragging_vol {
                let (v, m) = get_master_audio();
                if (v - state.volume).abs() > 0.005 || m != state.muted {
                    state.volume = v;
                    state.muted = m;
                    sync_tb_vol(state.tb_hwnd, v, m);
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as f32;
            let (v, m) = adjust_master_volume(if delta > 0.0 { 0.05 } else { -0.05 });
            state.volume = v;
            state.muted = m;
            sync_tb_vol(state.tb_hwnd, v, m);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
            if state.dragging_vol {
                state.set_vol_from_x(x);
                sync_tb_vol(state.tb_hwnd, state.volume, state.muted);
                let _ = InvalidateRect(hwnd, None, false);
                return LRESULT(0);
            }
            let mut h_idx = None;
            for (i, hit) in state.hits.iter().enumerate() {
                if x >= hit.left && x <= hit.right && y >= hit.top && y <= hit.bottom {
                    h_idx = Some(i);
                    break;
                }
            }
            if h_idx != state.hover_hit {
                state.hover_hit = h_idx;
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            state.dragging_vol = false;
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if state.dragging_vol {
                state.dragging_vol = false;
                let _ = ReleaseCapture();
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
            let mut act = None;
            for hit in &state.hits {
                if x >= hit.left && x <= hit.right && y >= hit.top && y <= hit.bottom {
                    act = Some(hit.action.clone());
                    break;
                }
            }
            if let Some(a) = act {
                match a {
                    CcAction::ToggleMute => {
                        state.muted = toggle_master_mute();
                        sync_tb_vol(state.tb_hwnd, state.volume, state.muted);
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                    CcAction::SetVolumeSlider => {
                        state.dragging_vol = true;
                        SetCapture(hwnd);
                        state.set_vol_from_x(x);
                        sync_tb_vol(state.tb_hwnd, state.volume, state.muted);
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                    CcAction::OpenUri(uri) => {
                        open_shell_target(uri);
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    CcAction::LaunchShot => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        let _ = DwmFlush();
                        crate::shot::start_region_shot(state.main_hwnd);
                    }
                    CcAction::LaunchRecord => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        let _ = DwmFlush();
                        crate::shot::start_record_overlay(state.main_hwnd);
                    }
                    CcAction::CycleTheme => {
                        cycle_theme_from_taskbar(state.main_hwnd);
                    }
                }
            }
            LRESULT(0)
        }
        WM_SHOWWINDOW if wparam.0 == 0 => {
            state.target = None;
            state.loaded_theme = None;
            state.b_card = None;
            state.b_pill = None;
            state.b_soft = None;
            state.b_border = None;
            state.b_text = None;
            state.b_muted = None;
            state.b_accent = None;
            state.b_danger = None;
            LRESULT(0)
        }
        WM_PAINT => {
            if IsWindowVisible(hwnd).as_bool() {
                let _ = state.render();
            }
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = Box::from_raw(ptr);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn cal_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let ptr = cs.lpCreateParams as *mut CalendarState;
        (*ptr).hwnd = hwnd;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CalendarState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;
    let scale = (state.dpi / 96.0).max(1.0);

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == 0 {
                let _ = KillTimer(hwnd, 2);
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
            let w = CAL_W as f32;
            if (76.0..=104.0).contains(&y) {
                if x >= w - 72.0 && x <= w - 46.0 {
                    if state.view_month == 1 {
                        state.view_month = 12;
                        state.view_year -= 1;
                    } else {
                        state.view_month -= 1;
                    }
                } else if x >= w - 42.0 && x <= w - 16.0 {
                    if state.view_month == 12 {
                        state.view_month = 1;
                        state.view_year += 1;
                    } else {
                        state.view_month += 1;
                    }
                } else {
                    let now = GetLocalTime();
                    state.view_year = now.wYear as i32;
                    state.view_month = now.wMonth as u32;
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_SHOWWINDOW if wparam.0 == 0 => {
            state.target = None;
            state.loaded_theme = None;
            state.b_card = None;
            state.b_pill = None;
            state.b_soft = None;
            state.b_border = None;
            state.b_text = None;
            state.b_muted = None;
            state.b_accent = None;
            LRESULT(0)
        }
        WM_PAINT => {
            if IsWindowVisible(hwnd).as_bool() {
                let _ = state.render();
            }
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = Box::from_raw(ptr);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn start_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let ptr = cs.lpCreateParams as *mut StartMenuState;
        (*ptr).hwnd = hwnd;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut StartMenuState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *ptr;
    let scale = (state.dpi / 96.0).max(1.0);

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == 0 {
                state.pending_power = None;
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as f32;
            let list_h = (START_H as f32) - 134.0;
            let max_s = ((state.filtered.len() as f32) * 34.0 - list_h).max(0.0);
            state.scroll_y = (state.scroll_y - (delta / 120.0) * 68.0).clamp(0.0, max_s);
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_CHAR => {
            let ch_code = wparam.0 as u32;
            if ch_code == 8 {
                state.query.pop();
                state.apply_query();
                let _ = InvalidateRect(hwnd, None, false);
            } else if ch_code >= 32 {
                if let Some(ch) = char::from_u32(ch_code) {
                    if !ch.is_control() {
                        state.query.push(ch);
                        state.apply_query();
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                let _ = ShowWindow(hwnd, SW_HIDE);
            } else if vk == VK_DOWN.0 && !state.filtered.is_empty() {
                state.selected_idx = (state.selected_idx + 1).min(state.filtered.len() - 1);
                let item_bot = (state.selected_idx as f32 + 1.0) * 34.0;
                let list_h = (START_H as f32) - 134.0;
                if item_bot > state.scroll_y + list_h {
                    state.scroll_y = item_bot - list_h;
                }
                let _ = InvalidateRect(hwnd, None, false);
            } else if vk == VK_UP.0 && !state.filtered.is_empty() {
                state.selected_idx = state.selected_idx.saturating_sub(1);
                let item_top = (state.selected_idx as f32) * 34.0;
                if item_top < state.scroll_y {
                    state.scroll_y = item_top;
                }
                let _ = InvalidateRect(hwnd, None, false);
            } else if vk == VK_RETURN.0 && !state.filtered.is_empty() {
                let app_idx = state.filtered[state.selected_idx];
                let path = state.apps[app_idx].path.clone();
                let _ = ShowWindow(hwnd, SW_HIDE);
                open_shell_target(&path.to_string_lossy());
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
            let mut h = None;
            for (i, hit) in state.hits.iter().enumerate() {
                if x >= hit.left && x <= hit.right && y >= hit.top && y <= hit.bottom {
                    h = Some(i);
                    break;
                }
            }
            if h != state.hover_hit {
                state.hover_hit = h;
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
            let mut act = None;
            for hit in &state.hits {
                if x >= hit.left && x <= hit.right && y >= hit.top && y <= hit.bottom {
                    act = Some(hit.action.clone());
                    break;
                }
            }
            if let Some(a) = act {
                match a {
                    StartAction::PowerRestart => {
                        if state.pending_power == Some(1) {
                            let _ = ShowWindow(hwnd, SW_HIDE);
                            restart_pc();
                        } else {
                            state.pending_power = Some(1);
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                        return LRESULT(0);
                    }
                    StartAction::PowerShutdown => {
                        if state.pending_power == Some(2) {
                            let _ = ShowWindow(hwnd, SW_HIDE);
                            shutdown_pc();
                        } else {
                            state.pending_power = Some(2);
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                        return LRESULT(0);
                    }
                    _ => {}
                }

                state.pending_power = None;
                match a {
                    StartAction::LaunchApp(p) => {
                        open_shell_target(&p.to_string_lossy());
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    StartAction::OpenShots => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        navigate_from_taskbar(state.main_hwnd, crate::shot::capture::shot_library_root());
                    }
                    StartAction::OpenDesktop => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        if let Some(path) = crate::known_folder::desktop() {
                            navigate_from_taskbar(state.main_hwnd, path);
                        } else {
                            open_shell_target("shell:Desktop");
                        }
                    }
                    StartAction::OpenDownloads => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        if let Some(path) = crate::listing::downloads_folder() {
                            navigate_from_taskbar(state.main_hwnd, path);
                        } else {
                            open_shell_target("shell:Downloads");
                        }
                    }
                    StartAction::OpenDir(p) => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        navigate_from_taskbar(state.main_hwnd, p);
                    }
                    StartAction::OpenUri(u) => {
                        open_shell_target(u);
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    StartAction::LaunchPowerShell => {
                        let _ = AllowSetForegroundWindow(ASFW_ANY);
                        let _ = std::process::Command::new("powershell.exe").spawn();
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    StartAction::OpenSettings => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        toggle_settings_from_taskbar(state.main_hwnd);
                    }
                    StartAction::PowerLock => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        lock_pc();
                    }
                    StartAction::PowerSleep => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        sleep_pc();
                    }
                    StartAction::PowerHibernate => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        hibernate_pc();
                    }
                    StartAction::Rollback => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        trigger_rollback_from_taskbar(state.main_hwnd);
                    }
                    _ => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                }
            }
            LRESULT(0)
        }
        WM_SHOWWINDOW if wparam.0 == 0 => {
            state.target = None;
            state.loaded_theme = None;
            state.icon_cache.clear();
            state.b_card = None;
            state.b_pill = None;
            state.b_soft = None;
            state.b_border = None;
            state.b_text = None;
            state.b_muted = None;
            state.b_accent = None;
            state.b_ffront = None;
            state.b_fback = None;
            state.b_danger = None;
            LRESULT(0)
        }
        WM_PAINT => {
            if IsWindowVisible(hwnd).as_bool() {
                let _ = state.render();
            }
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = Box::from_raw(ptr);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Snapshots & clears `(dragging, drag_hwnd)` BEFORE calling Win32 `ReleaseCapture()` (which
/// synchronously dispatches `WM_CAPTURECHANGED` and zeroes `dragging = false`).
/// Returns `Some(hwnd)` strictly on a stationary click (`!was_dragging`), and `None` after any drag!
fn finish_taskbar_button_gesture(dragging: &mut bool, drag_hwnd: &mut HWND) -> Option<HWND> {
    let was_dragging = std::mem::replace(dragging, false);
    let target = std::mem::take(drag_hwnd);
    if !was_dragging && !target.0.is_null() {
        Some(target)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sfera_reports_absolute_totals_and_clear() {
        assert!(is_messenger_exe_name("sfera.exe"));
        assert_eq!(sfera_count("(12) Сфера"), Some(12));
        assert_eq!(sfera_count("(1) Сфера"), Some(1));
        assert_eq!(sfera_count("Сфера"), Some(0));
        assert_eq!(sfera_count("Сфера — рабочее пространство"), Some(0));
        assert_eq!(sfera_count("Сфера — Непрочитанных сообщений: 17"), Some(17));
        assert_eq!(sfera_count("Сфера 1.1.5"), None);
    }

    #[test]
    fn parses_unread_badges_across_titles_and_multiline_bitrix_tooltips() {
        assert_eq!(parse_unread_badge("Битрикс24"), 0);
        assert_eq!(parse_unread_badge("Битрикс24 — В сети"), 0);
        assert_eq!(parse_unread_badge("(3) Битрикс24"), 3);
        assert_eq!(parse_unread_badge("Битрикс24 (12)"), 12);
        assert_eq!(parse_unread_badge("Битрикс24 (7) — Онлайн"), 7);
        assert_eq!(parse_unread_badge("Битрикс24 - Сообщений: 7"), 7);
        assert_eq!(
            parse_unread_badge("Битрикс24\nСообщений: 2\nУведомлений: 1"),
            3
        );
        assert_eq!(parse_unread_badge("Битрикс24: 4"), 4);
        assert_eq!(parse_unread_badge("Битрикс24\nНовых сообщений: 5"), 5);
        assert_eq!(parse_unread_badge("Telegram Desktop\n2 непрочитанных сообщения"), 2);
        assert_eq!(parse_unread_badge("Битрикс24 — Непрочитанных: 24"), 24);
        assert_eq!(parse_unread_badge("Slack\n4 new messages"), 4);
    }

    #[test]
    fn parses_overlay_description_atoms_for_bitrix_and_messengers() {
        assert_eq!(parse_overlay_description_badge(""), (0, false));
        assert_eq!(parse_overlay_description_badge("0"), (0, false));
        assert_eq!(parse_overlay_description_badge("none"), (0, false));
        assert_eq!(parse_overlay_description_badge("1"), (1, true));
        assert_eq!(parse_overlay_description_badge("24"), (24, true));
        assert_eq!(parse_overlay_description_badge("99+"), (99, true));
        assert_eq!(
            parse_overlay_description_badge("Новых сообщений: 3"),
            (3, true)
        );
        assert_eq!(parse_overlay_description_badge("Unread messages"), (0, true));
        assert!(is_messenger_exe_name("bdisk.exe"));
        assert!(is_messenger_exe_name("bitrix24.exe"));
    }

    #[test]
    fn borderless_fullscreen_detection_handles_games_and_ignores_maximized_windows() {
        let mon = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let work = RECT { left: 0, top: 0, right: 2560, bottom: 1384 };

        // Borderless fullscreen game (e.g. Halo Campaign / DX12 / YouTube F11)
        assert!(is_rect_fullscreen_on_monitor(mon, mon, work, false, false));
        // Borderless game even if engine sets WS_CAPTION or 1px inset
        assert!(is_rect_fullscreen_on_monitor(
            RECT { left: 1, top: 0, right: 2559, bottom: 1440 },
            mon,
            work,
            true,
            false
        ));

        // Normal maximized window respects work area -> must NOT hide taskbar
        assert!(!is_rect_fullscreen_on_monitor(work, mon, work, true, true));

        // Maximized captioned window when work area wasn't reduced -> must NOT hide taskbar
        assert!(!is_rect_fullscreen_on_monitor(mon, mon, mon, true, true));

        // Desktop classes excluded, while UWP/Xbox ApplicationFrameWindow is NOT excluded
        assert!(is_desktop_or_shell_fullscreen_excluded("Progman"));
        assert!(is_desktop_or_shell_fullscreen_excluded("WorkerW"));
        assert!(!is_desktop_or_shell_fullscreen_excluded("ApplicationFrameWindow"));
    }

    #[test]
    fn dragging_taskbar_icon_never_activates_window_even_across_capturechanged() {
        let dummy_hwnd = HWND(0x1234_5678usize as *mut c_void);

        // Case 1: Dragged icon -> finish_taskbar_button_gesture runs BEFORE ReleaseCapture/WM_CAPTURECHANGED
        let mut dragging = true;
        let mut drag_hwnd = dummy_hwnd;
        let click_target = finish_taskbar_button_gesture(&mut dragging, &mut drag_hwnd);
        // Simulate synchronous WM_CAPTURECHANGED clearing state inside ReleaseCapture()
        dragging = false;
        drag_hwnd = HWND::default();
        assert_eq!(click_target, None);
        assert!(!dragging);
        assert!(drag_hwnd.0.is_null());

        // Case 2: Stationary click (not dragged) -> activates target window cleanly
        let mut dragging_click = false;
        let mut click_hwnd = dummy_hwnd;
        let target = finish_taskbar_button_gesture(&mut dragging_click, &mut click_hwnd);
        assert_eq!(target, Some(dummy_hwnd));
    }

    fn dummy_group(pid: u32, exe: &str, is_self: bool) -> TaskGroup {
        let exe_path = if exe.is_empty() {
            None
        } else {
            Some(PathBuf::from(exe))
        };
        let exe_path_low = exe.to_lowercase();
        let exe_name_low = exe_path
            .as_ref()
            .and_then(|p| p.file_name().map(|s| s.to_string_lossy().to_lowercase()))
            .unwrap_or_default();
        TaskGroup {
            primary_hwnd: HWND(pid as usize as *mut c_void),
            pid,
            exe_path,
            exe_path_low,
            exe_name_low,
            count: 1,
            title: exe.to_string(),
            windows: Vec::new(),
            active: false,
            hicon: 0,
            hicon_small: 0,
            hicon_is_dynamic: false,
            dynamic_icon_hicon: 0,
            dynamic_icon_hash: 0,
            unread_count: 0,
            has_window_icon_badge: false,
            has_tray_alert: false,
            is_self,
        }
    }

    #[test]
    fn pinned_and_running_apps_stay_inside_their_divider_blocks_across_launch_and_exit() {
        let mut slots = vec![
            LiveSlot::SelfExplorer,
            LiveSlot::Divider(1),
            LiveSlot::Pinned {
                path: "C:\\Apps\\Firefox.exe".to_string(),
                path_low: "c:\\apps\\firefox.exe".to_string(),
            },
            LiveSlot::Divider(2),
            LiveSlot::GhostRun {
                exe_low: "c:\\games\\steam\\steam.exe".to_string(),
            },
            LiveSlot::Pinned {
                path: "C:\\Apps\\Telegram.exe".to_string(),
                path_low: "c:\\apps\\telegram.exe".to_string(),
            },
        ];
        let mut bound = HashMap::new();

        // Launch Firefox (pinned in Block 1), Steam (unpinned but remembered in Block 2), and Notepad (brand new)
        let groups = vec![
            dummy_group(0, "", true),
            dummy_group(101, "C:\\Apps\\Firefox.exe", false),
            dummy_group(202, "C:\\Games\\Steam\\steam.exe", false),
            dummy_group(303, "C:\\Windows\\notepad.exe", false),
        ];
        reconcile_slots_core(&mut slots, &mut bound, &groups);

        // Firefox stays in-place between Divider(1) and Divider(2) without creating a duplicate Running slot!
        assert_eq!(bound.get("c:\\apps\\firefox.exe"), Some(&101));
        assert_eq!(
            slots,
            vec![
                LiveSlot::SelfExplorer,
                LiveSlot::Divider(1),
                LiveSlot::Pinned {
                    path: "C:\\Apps\\Firefox.exe".to_string(),
                    path_low: "c:\\apps\\firefox.exe".to_string(),
                },
                LiveSlot::Divider(2),
                LiveSlot::Running {
                    pid: 202,
                    exe_low: "c:\\games\\steam\\steam.exe".to_string(),
                },
                LiveSlot::Pinned {
                    path: "C:\\Apps\\Telegram.exe".to_string(),
                    path_low: "c:\\apps\\telegram.exe".to_string(),
                },
                LiveSlot::Running {
                    pid: 303,
                    exe_low: "c:\\windows\\notepad.exe".to_string(),
                },
            ]
        );

        // Close Steam -> converts back to invisible GhostRun in Block 2 so next launch returns to Block 2!
        let groups_after_exit = vec![
            dummy_group(0, "", true),
            dummy_group(101, "C:\\Apps\\Firefox.exe", false),
            dummy_group(303, "C:\\Windows\\notepad.exe", false),
        ];
        reconcile_slots_core(&mut slots, &mut bound, &groups_after_exit);
        assert!(matches!(&slots[4], LiveSlot::GhostRun { exe_low } if exe_low == "c:\\games\\steam\\steam.exe"));
        assert!(!slots[4].is_visible());
    }

    #[test]
    fn heterogeneous_drag_reorder_moves_icons_and_dividers_without_oscillation() {
        // Test wide 148px title-mode items crossing a thin 16px divider and vice-versa!
        let item_w = 148.0;
        let mut slots = vec![
            LiveSlot::SelfExplorer,
            LiveSlot::Divider(1),
            LiveSlot::Running {
                pid: 500,
                exe_low: "c:\\apps\\code.exe".to_string(),
            },
        ];

        // 1. Drag SelfExplorer (148px) right across Divider(1) (16px):
        // Threshold = 0.0 + (16.0 + 6.0) * 0.5 + 1.5 = 12.5
        let drag_self = DragTarget::SelfExplorer {
            hwnd: HWND::default(),
        };
        assert!(reorder_visible_live_slots(
            &mut slots,
            0.0,
            10,
            item_w,
            &drag_self,
            14.0,
        ));
        assert_eq!(slots[0], LiveSlot::Divider(1));
        assert_eq!(slots[1], LiveSlot::SelfExplorer);

        // Holding cursor stationary at drag_left = 14.0 must NOT oscillate back!
        assert!(!reorder_visible_live_slots(
            &mut slots,
            0.0,
            10,
            item_w,
            &drag_self,
            14.0,
        ));
        assert_eq!(slots[0], LiveSlot::Divider(1));
        assert_eq!(slots[1], LiveSlot::SelfExplorer);

        // 2. Drag Divider(1) (16px) right across BOTH SelfExplorer (148px) and Running(500) (148px) in one sweep!
        let drag_div = DragTarget::Divider { id: 1 };
        assert!(reorder_visible_live_slots(
            &mut slots,
            0.0,
            10,
            item_w,
            &drag_div,
            280.0,
        ));
        assert_eq!(
            slots,
            vec![
                LiveSlot::SelfExplorer,
                LiveSlot::Running {
                    pid: 500,
                    exe_low: "c:\\apps\\code.exe".to_string(),
                },
                LiveSlot::Divider(1),
            ]
        );

        let (pins, layout) = serialize_live_slots(&slots);
        assert!(pins.is_empty());
        assert_eq!(layout, vec!["__SELF__", "run:c:\\apps\\code.exe", "|:1"]);
    }
}

/// Never synchronously switch input queues to an unresponsive application.
pub(crate) unsafe fn focus_responsive_window(hwnd: HWND) {
    if !IsHungAppWindow(hwnd).as_bool()
        && SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            40,
            None,
        )
        .0 != 0
    {
        let _ = SetForegroundWindow(hwnd);
    }
}

#[cfg(test)]
#[test]
fn stalled_window_does_not_block_taskbar() {
    let (ready, window) = std::sync::mpsc::channel();
    let (release, stalled) = std::sync::mpsc::channel();
    let owner = std::thread::spawn(move || unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            windows::core::w!("STATIC"),
            windows::core::w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        ready.send(hwnd.0 as usize).unwrap();
        let _ = stalled.recv_timeout(std::time::Duration::from_secs(3));
        let _ = DestroyWindow(hwnd);
    });
    let target = HWND(window.recv().unwrap() as *mut _);
    let start = std::time::Instant::now();
    unsafe {
        let _ = ShowWindowAsync(target, SW_HIDE);
        focus_responsive_window(target);
    }
    let elapsed = start.elapsed();
    let _ = release.send(());
    owner.join().unwrap();
    assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
}
