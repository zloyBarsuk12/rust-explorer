use std::collections::HashMap;
use std::ffi::{c_void, CStr};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};
use windows::core::{s, w};
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;

use crate::tray_host::canonical_app_family;

const SQLITE_OK: i32 = 0;
const SQLITE_ROW: i32 = 100;
const SQLITE_DONE: i32 = 101;
const SQLITE_OPEN_READONLY: i32 = 0x0000_0001;
const SQLITE_OPEN_NOMUTEX: i32 = 0x0000_8000;

type FnOpenV2 = unsafe extern "system" fn(*const u8, *mut *mut c_void, i32, *const u8) -> i32;
type FnBusyTimeout = unsafe extern "system" fn(*mut c_void, i32) -> i32;
type FnPrepareV2 =
    unsafe extern "system" fn(*mut c_void, *const u8, i32, *mut *mut c_void, *mut *const u8) -> i32;
type FnStep = unsafe extern "system" fn(*mut c_void) -> i32;
type FnColumnText = unsafe extern "system" fn(*mut c_void, i32) -> *const u8;
type FnColumnBlob = unsafe extern "system" fn(*mut c_void, i32) -> *const u8;
type FnColumnBytes = unsafe extern "system" fn(*mut c_void, i32) -> i32;
type FnColumnInt64 = unsafe extern "system" fn(*mut c_void, i32) -> i64;
type FnFinalize = unsafe extern "system" fn(*mut c_void) -> i32;
type FnClose = unsafe extern "system" fn(*mut c_void) -> i32;

struct WinSqliteApi {
    open_v2: FnOpenV2,
    busy_timeout: FnBusyTimeout,
    prepare_v2: FnPrepareV2,
    step: FnStep,
    column_text: FnColumnText,
    column_blob: FnColumnBlob,
    column_bytes: FnColumnBytes,
    column_int64: FnColumnInt64,
    finalize: FnFinalize,
    close: FnClose,
}

static SQLITE_API: OnceLock<Option<WinSqliteApi>> = OnceLock::new();

fn get_sqlite_api() -> Option<&'static WinSqliteApi> {
    SQLITE_API
        .get_or_init(|| unsafe {
            let hmod = LoadLibraryW(w!("winsqlite3.dll")).ok()?;
            if hmod.is_invalid() {
                return None;
            }
            let open_v2: FnOpenV2 =
                std::mem::transmute(GetProcAddress(hmod, s!("sqlite3_open_v2"))?);
            let busy_timeout: FnBusyTimeout =
                std::mem::transmute(GetProcAddress(hmod, s!("sqlite3_busy_timeout"))?);
            let prepare_v2: FnPrepareV2 =
                std::mem::transmute(GetProcAddress(hmod, s!("sqlite3_prepare_v2"))?);
            let step: FnStep = std::mem::transmute(GetProcAddress(hmod, s!("sqlite3_step"))?);
            let column_text: FnColumnText =
                std::mem::transmute(GetProcAddress(hmod, s!("sqlite3_column_text"))?);
            let column_blob: FnColumnBlob =
                std::mem::transmute(GetProcAddress(hmod, s!("sqlite3_column_blob"))?);
            let column_bytes: FnColumnBytes =
                std::mem::transmute(GetProcAddress(hmod, s!("sqlite3_column_bytes"))?);
            let column_int64: FnColumnInt64 =
                std::mem::transmute(GetProcAddress(hmod, s!("sqlite3_column_int64"))?);
            let finalize: FnFinalize =
                std::mem::transmute(GetProcAddress(hmod, s!("sqlite3_finalize"))?);
            let close: FnClose = std::mem::transmute(GetProcAddress(hmod, s!("sqlite3_close"))?);
            Some(WinSqliteApi {
                open_v2,
                busy_timeout,
                prepare_v2,
                step,
                column_text,
                column_blob,
                column_bytes,
                column_int64,
                finalize,
                close,
            })
        })
        .as_ref()
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct WpnBadgeState {
    pub count: u32,
    pub has_alert: bool,
}

#[derive(Default)]
pub struct WpnPollSnapshot {
    pub badges: HashMap<String, WpnBadgeState>,
    pub new_toasts: Vec<(String, u32)>,
}

struct WpnTracker {
    db_path: PathBuf,
    wal_path: PathBuf,
    last_stamp: Option<(Option<SystemTime>, u64, Option<SystemTime>, u64)>,
    high_water_arrival: i64,
    cached_badges: HashMap<String, WpnBadgeState>,
    pending_toasts: HashMap<String, u32>,
}

static WPN_TRACKER: Mutex<Option<WpnTracker>> = Mutex::new(None);
static WPN_WORKER: OnceLock<Arc<(Mutex<(bool, Option<Instant>)>, Condvar)>> = OnceLock::new();

fn wake_wpn_worker_throttled() {
    if crate::sys_controls::is_fullscreen_game_active() {
        return;
    }
    let pair = WPN_WORKER.get_or_init(|| {
        let p = Arc::new((Mutex::new((false, None::<Instant>)), Condvar::new()));
        let bg = Arc::clone(&p);
        let _ = std::thread::Builder::new()
            .name("rust-shell-wpn".to_string())
            .spawn(move || {
                let (lock, cvar) = &*bg;
                loop {
                    {
                        let mut guard = match lock.lock() {
                            Ok(g) => g,
                            Err(e) => e.into_inner(),
                        };
                        while !guard.0 {
                            guard = match cvar.wait(guard) {
                                Ok(g) => g,
                                Err(e) => e.into_inner(),
                            };
                        }
                        guard.0 = false;
                    }
                    if !crate::sys_controls::is_fullscreen_game_active() {
                        run_wpn_sqlite_poll_worker();
                    }
                }
            });
        p
    });
    let (lock, cvar) = &**pair;
    if let Ok(mut st) = lock.lock() {
        let due = st
            .1
            .map(|t| t.elapsed() >= Duration::from_millis(3000))
            .unwrap_or(true);
        if due {
            st.0 = true;
            st.1 = Some(Instant::now());
            cvar.notify_one();
        }
    }
}

fn current_filetime_i64() -> i64 {
    unsafe {
        let ft: FILETIME = GetSystemTimeAsFileTime();
        (((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)) as i64
    }
}

/// Maps a Windows WPN `NotificationHandler.PrimaryId` (AUMID, Squirrel ID, Electron app ID, or EXE path)
/// to the canonical app family key used by `TaskGroup` (e.g. `"bitrix24"`, `"telegram"`, `"discord"`).
pub fn map_primary_id_to_family(primary_id: &str) -> String {
    let low = primary_id.trim().to_lowercase();
    if low.is_empty() {
        return String::new();
    }
    if low.contains("bitrix") || low.contains("bdisk") {
        return "bitrix24".to_string();
    }
    if low.contains("telegram") {
        return "telegram".to_string();
    }
    if low.contains("discord") {
        return "discord".to_string();
    }
    if low.contains("slack") {
        return "slack".to_string();
    }
    if low.contains("msteams") || low.contains(".teams") || low.ends_with("teams") {
        return "teams".to_string();
    }
    if low.contains("whatsapp") {
        return "whatsapp".to_string();
    }
    if low.contains("viber") {
        return "viber".to_string();
    }
    if low.contains("mattermost") {
        return "mattermost".to_string();
    }
    if low.contains("element") || low.contains("im.riot") {
        return "element".to_string();
    }
    if low.contains("skype") {
        return "skype".to_string();
    }
    if low.contains("zulip") {
        return "zulip".to_string();
    }
    if low.contains("rocket") {
        return "rocket".to_string();
    }
    if let Some(rest) = low.strip_prefix("electron.app.") {
        let fam = format!("{}.exe", rest.trim());
        return canonical_app_family(&fam).to_string();
    }
    if let Some((_, fname)) = low.rsplit_once('\\') {
        return canonical_app_family(fname).to_string();
    }
    canonical_app_family(&low).to_string()
}

/// Parses a Windows WPN `<badge value="..."/>` XML payload into `(numeric_count, has_alert)`.
pub fn parse_wpn_badge_xml(xml: &str) -> WpnBadgeState {
    let low = xml.to_lowercase();
    if !low.contains("<badge") {
        return WpnBadgeState::default();
    }
    let val_opt = low
        .find("value=\"")
        .and_then(|i| {
            let rest = &low[i + 7..];
            rest.find('"').map(|e| &rest[..e])
        })
        .or_else(|| {
            low.find("value='").and_then(|i| {
                let rest = &low[i + 7..];
                rest.find('\'').map(|e| &rest[..e])
            })
        });

    let Some(raw_val) = val_opt else {
        return WpnBadgeState::default();
    };
    let v = raw_val.trim().trim_end_matches('+');
    if v.is_empty() || v == "none" || v == "0" {
        return WpnBadgeState::default();
    }
    if let Ok(n) = v.parse::<u32>() {
        if n > 0 {
            return WpnBadgeState {
                count: n.min(999),
                has_alert: true,
            };
        }
    }
    let is_alert_glyph = matches!(
        v,
        "activity" | "alert" | "attention" | "newmessage" | "error"
    );
    WpnBadgeState {
        count: 0,
        has_alert: is_alert_glyph,
    }
}

fn file_stamp(p: &PathBuf) -> (Option<SystemTime>, u64) {
    match std::fs::metadata(p) {
        Ok(m) => (m.modified().ok(), m.len()),
        Err(_) => (None, 0),
    }
}

/// Returns the latest cached WPN badges & new toasts immediately without blocking the UI thread,
/// while dispatching `%LOCALAPPDATA%\Microsoft\Windows\Notifications\wpndatabase.db` metadata &
/// `winsqlite3.dll` queries onto a background worker thread.
pub fn poll_wpn_notifications() -> WpnPollSnapshot {
    if get_sqlite_api().is_none() {
        return WpnPollSnapshot::default();
    }
    let snapshot = {
        let Ok(mut guard) = WPN_TRACKER.lock() else {
            return WpnPollSnapshot::default();
        };
        let tracker = guard.get_or_insert_with(|| {
            let local = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_default();
            let dir = local
                .join("Microsoft")
                .join("Windows")
                .join("Notifications");
            WpnTracker {
                db_path: dir.join("wpndatabase.db"),
                wal_path: dir.join("wpndatabase.db-wal"),
                last_stamp: None,
                high_water_arrival: current_filetime_i64(),
                cached_badges: HashMap::new(),
                pending_toasts: HashMap::new(),
            }
        });
        let new_toasts = std::mem::take(&mut tracker.pending_toasts)
            .into_iter()
            .collect();
        WpnPollSnapshot {
            badges: tracker.cached_badges.clone(),
            new_toasts,
        }
    };

    wake_wpn_worker_throttled();

    snapshot
}

fn run_wpn_sqlite_poll_worker() {
    let Some(api) = get_sqlite_api() else {
        return;
    };
    let (db_path, wal_path, prev_stamp, high_water) = {
        let Ok(guard) = WPN_TRACKER.lock() else {
            return;
        };
        let Some(tracker) = guard.as_ref() else {
            return;
        };
        (
            tracker.db_path.clone(),
            tracker.wal_path.clone(),
            tracker.last_stamp,
            tracker.high_water_arrival,
        )
    };

    if !db_path.exists() {
        return;
    }

    let s_db = file_stamp(&db_path);
    let s_wal = file_stamp(&wal_path);
    let cur_stamp = (s_db.0, s_db.1, s_wal.0, s_wal.1);
    if prev_stamp == Some(cur_stamp) {
        return;
    }

    let mut path_utf8 = db_path.to_string_lossy().as_bytes().to_vec();
    path_utf8.push(0);

    let mut fresh_badges: HashMap<String, WpnBadgeState> = HashMap::new();
    let mut badges_complete = false;
    let mut new_toasts_map: HashMap<String, u32> = HashMap::new();
    let mut toasts_complete = false;
    let mut max_arr = high_water;

    unsafe {
        let mut db: *mut c_void = std::ptr::null_mut();
        if (api.open_v2)(
            path_utf8.as_ptr(),
            &mut db,
            SQLITE_OPEN_READONLY | SQLITE_OPEN_NOMUTEX,
            std::ptr::null(),
        ) != SQLITE_OK
            || db.is_null()
        {
            return;
        }
        let _ = (api.busy_timeout)(db, 40);

        // 1. Active Windows WPN <badge value="..."/> rows
        let q_badges = b"SELECT h.PrimaryId, n.Payload FROM Notification n JOIN NotificationHandler h ON n.HandlerId = h.RecordId WHERE n.Type = 'badge'\0";
        let mut stmt: *mut c_void = std::ptr::null_mut();
        if (api.prepare_v2)(
            db,
            q_badges.as_ptr(),
            -1,
            &mut stmt,
            std::ptr::null_mut(),
        ) == SQLITE_OK
            && !stmt.is_null()
        {
            loop {
                let rc = (api.step)(stmt);
                if rc == SQLITE_ROW {
                    let pid_ptr = (api.column_text)(stmt, 0);
                    let blob_ptr = (api.column_blob)(stmt, 1);
                    let blob_len = (api.column_bytes)(stmt, 1);
                    if !pid_ptr.is_null()
                        && !blob_ptr.is_null()
                        && blob_len > 0
                        && blob_len <= 16384
                    {
                        let primary_id = CStr::from_ptr(pid_ptr as *const i8)
                            .to_string_lossy()
                            .to_string();
                        let payload_bytes =
                            std::slice::from_raw_parts(blob_ptr, blob_len as usize);
                        let xml = String::from_utf8_lossy(payload_bytes);
                        let parsed = parse_wpn_badge_xml(&xml);
                        if parsed.count > 0 || parsed.has_alert {
                            let fam = map_primary_id_to_family(&primary_id);
                            if !fam.is_empty() {
                                let entry = fresh_badges.entry(fam).or_default();
                                entry.count = entry.count.max(parsed.count);
                                entry.has_alert |= parsed.has_alert;
                            }
                        }
                    }
                } else {
                    // Only commit badge state if query completed cleanly (`SQLITE_DONE`),
                    // preventing transient `SQLITE_BUSY` from wiping active badges!
                    badges_complete = rc == SQLITE_DONE;
                    break;
                }
            }
            let _ = (api.finalize)(stmt);
        }

        // 2. Newly arrived Windows Toast notifications since startup / last poll
        let q_toasts = format!(
            "SELECT h.PrimaryId, n.ArrivalTime FROM Notification n JOIN NotificationHandler h ON n.HandlerId = h.RecordId WHERE n.Type IN ('toast','toastCondensed') AND n.ArrivalTime > {} ORDER BY n.ArrivalTime ASC\0",
            high_water
        );
        let mut stmt2: *mut c_void = std::ptr::null_mut();
        if (api.prepare_v2)(
            db,
            q_toasts.as_ptr(),
            -1,
            &mut stmt2,
            std::ptr::null_mut(),
        ) == SQLITE_OK
            && !stmt2.is_null()
        {
            loop {
                let rc = (api.step)(stmt2);
                if rc == SQLITE_ROW {
                    let pid_ptr = (api.column_text)(stmt2, 0);
                    let arr = (api.column_int64)(stmt2, 1);
                    if arr > max_arr {
                        max_arr = arr;
                    }
                    if !pid_ptr.is_null() {
                        let primary_id = CStr::from_ptr(pid_ptr as *const i8)
                            .to_string_lossy()
                            .to_string();
                        let fam = map_primary_id_to_family(&primary_id);
                        if !fam.is_empty() {
                            let c = new_toasts_map.entry(fam).or_insert(0);
                            *c = c.saturating_add(1);
                        }
                    }
                } else {
                    toasts_complete = rc == SQLITE_DONE;
                    break;
                }
            }
            let _ = (api.finalize)(stmt2);
        }

        let _ = (api.close)(db);
    }

    if let Ok(mut guard) = WPN_TRACKER.lock() {
        if let Some(tracker) = guard.as_mut() {
            if badges_complete {
                tracker.cached_badges = fresh_badges;
            }
            if toasts_complete {
                tracker.high_water_arrival = tracker.high_water_arrival.max(max_arr);
                for (fam, cnt) in new_toasts_map {
                    let entry = tracker.pending_toasts.entry(fam).or_insert(0);
                    *entry = entry.saturating_add(cnt);
                }
            }
            if badges_complete && toasts_complete {
                tracker.last_stamp = Some(cur_stamp);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_bitrix_and_messenger_aumids_to_canonical_family() {
        assert_eq!(map_primary_id_to_family("Bitrix24"), "bitrix24");
        assert_eq!(
            map_primary_id_to_family("com.squirrel.Bitrix24.Bitrix24"),
            "bitrix24"
        );
        assert_eq!(
            map_primary_id_to_family("{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}\\Bitrix24\\BDisk.exe"),
            "bitrix24"
        );
        assert_eq!(
            map_primary_id_to_family("electron.app.Bitrix24"),
            "bitrix24"
        );
        assert_eq!(
            map_primary_id_to_family("Telegram.TelegramDesktop"),
            "telegram"
        );
        assert_eq!(
            map_primary_id_to_family("MSTeams_8wekyb3d8bbwe!MSTeams"),
            "teams"
        );
    }

    #[test]
    fn parses_wpn_badge_xml_numbers_and_glyphs() {
        assert_eq!(
            parse_wpn_badge_xml("<badge value=\"1\"/>"),
            WpnBadgeState {
                count: 1,
                has_alert: true
            }
        );
        assert_eq!(
            parse_wpn_badge_xml("<?xml version=\"1.0\"?><badge value=\"14\" version=\"1\"/>"),
            WpnBadgeState {
                count: 14,
                has_alert: true
            }
        );
        assert_eq!(
            parse_wpn_badge_xml("<badge value='newMessage'/>"),
            WpnBadgeState {
                count: 0,
                has_alert: true
            }
        );
        assert_eq!(
            parse_wpn_badge_xml("<badge value=\"none\"/>"),
            WpnBadgeState {
                count: 0,
                has_alert: false
            }
        );
        assert_eq!(
            parse_wpn_badge_xml("<badge value=\"0\"/>"),
            WpnBadgeState {
                count: 0,
                has_alert: false
            }
        );
    }
}
