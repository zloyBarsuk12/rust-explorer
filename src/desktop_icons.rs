use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, IDispatch, IServiceProvider,
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};
use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
use windows::Win32::UI::Shell::{
    IFolderView, IFolderView2, IShellBrowser, IShellFolder, IShellView, IShellWindows,
    SID_STopLevelBrowser, ShellWindows, StrRetToBufW, FWF_AUTOARRANGE, SHGDNF, SHGDN_FORPARSING,
    SHGDN_INFOLDER, SHGDN_NORMAL, SVGIO_ALLVIEW, SVSI_DESELECTOTHERS, SVSI_POSITIONITEM,
    SWC_DESKTOP, SWFO_NEEDDISPATCH,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const LVM_FIRST: u32 = 0x1000;
const LVM_GETITEMCOUNT: u32 = LVM_FIRST + 4;
const LVM_GETITEMPOSITION: u32 = LVM_FIRST + 16;
const LVM_SETITEMPOSITION32: u32 = LVM_FIRST + 49;
const LVM_GETITEMTEXTW: u32 = LVM_FIRST + 115;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopIconPos {
    pub parse_name: String,
    pub display_name: String,
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopLayoutProfile {
    pub profile_key: String,
    pub width: i32,
    pub height: i32,
    pub saved_at: String,
    pub items: Vec<DesktopIconPos>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopLayoutStore {
    pub latest_key: String,
    pub profiles: Vec<DesktopLayoutProfile>,
}

static SUMMARY_CACHE: OnceLock<Mutex<Option<String>>> = OnceLock::new();

fn summary_mutex() -> &'static Mutex<Option<String>> {
    SUMMARY_CACHE.get_or_init(|| Mutex::new(None))
}

fn invalidate_summary_cache() {
    if let Ok(mut g) = summary_mutex().lock() {
        *g = None;
    }
}

fn layout_file_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .map(|p| PathBuf::from(p).join("rust-explorer").join("desktop_icons_layout.tsv"))
}

fn current_screen_resolution() -> (i32, i32, String) {
    let sw = unsafe { GetSystemMetrics(SM_CXSCREEN).max(800) };
    let sh = unsafe { GetSystemMetrics(SM_CYSCREEN).max(600) };
    (sw, sh, format!("{}x{}", sw, sh))
}

fn format_local_timestamp() -> String {
    let st = unsafe { GetLocalTime() };
    format!(
        "{:02}.{:02}.{:04} {:02}:{:02}",
        st.wDay, st.wMonth, st.wYear, st.wHour, st.wMinute
    )
}

/// Locates the live Windows Desktop `(SHELLDLL_DefView, SysListView32)` pair under either
/// `Progman` or a top-level `WorkerW` (when Windows Slideshow / Spotlight / DWM reparents it).
pub fn find_desktop_defview_and_listview() -> Option<(HWND, HWND)> {
    unsafe {
        if let Ok(progman) = FindWindowW(w!("Progman"), PCWSTR::null()) {
            if !progman.0.is_null() {
                if let Ok(defview) =
                    FindWindowExW(progman, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null())
                {
                    if !defview.0.is_null() {
                        if let Ok(lv) = FindWindowExW(
                            defview,
                            HWND::default(),
                            w!("SysListView32"),
                            PCWSTR::null(),
                        ) {
                            if !lv.0.is_null() {
                                return Some((defview, lv));
                            }
                        }
                    }
                }
            }
        }

        let mut prev = HWND::default();
        for _ in 0..64 {
            let Ok(worker) = FindWindowExW(HWND::default(), prev, w!("WorkerW"), PCWSTR::null())
            else {
                break;
            };
            if worker.0.is_null() {
                break;
            }
            prev = worker;
            if let Ok(defview) =
                FindWindowExW(worker, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null())
            {
                if !defview.0.is_null() {
                    if let Ok(lv) = FindWindowExW(
                        defview,
                        HWND::default(),
                        w!("SysListView32"),
                        PCWSTR::null(),
                    ) {
                        if !lv.0.is_null() {
                            return Some((defview, lv));
                        }
                    }
                }
            }
        }
    }
    None
}

/// Returns `true` when Windows `explorer.exe` has initialized the Desktop (`SHELLDLL_DefView` + `SysListView32`).
pub fn is_windows_desktop_alive() -> bool {
    find_desktop_defview_and_listview().is_some()
}

/// Returns the PID owning the live Windows Desktop (`SHELLDLL_DefView` or `Progman`), if any.
pub fn desktop_owner_pid() -> Option<u32> {
    unsafe {
        if let Some((defview, _)) = find_desktop_defview_and_listview() {
            let mut pid = 0u32;
            GetWindowThreadProcessId(defview, Some(&mut pid));
            if pid != 0 {
                return Some(pid);
            }
        }
        if let Ok(progman) = FindWindowW(w!("Progman"), PCWSTR::null()) {
            if !progman.0.is_null() {
                let mut pid = 0u32;
                GetWindowThreadProcessId(progman, Some(&mut pid));
                if pid != 0 {
                    return Some(pid);
                }
            }
        }
    }
    None
}

/// Non-blocking query for the current number of icons in the desktop `SysListView32`.
pub fn desktop_listview_icon_count() -> usize {
    let Some((_, lv)) = find_desktop_defview_and_listview() else {
        return 0;
    };
    let mut res: usize = 0;
    let ok = unsafe {
        SendMessageTimeoutW(
            lv,
            LVM_GETITEMCOUNT,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            250,
            Some(&mut res),
        )
        .0 != 0
    };
    if ok && res <= 4096 {
        res
    } else {
        0
    }
}

fn sanitize_tsv_field(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\t' | '\r' | '\n' => ' ',
            _ => c,
        })
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn serialize_layout_store(store: &DesktopLayoutStore) -> String {
    let mut out = String::with_capacity(2048);
    out.push_str("RUST_DESKTOP_LAYOUT_V1\n");
    if !store.latest_key.is_empty() {
        out.push_str("LATEST\t");
        out.push_str(&sanitize_tsv_field(&store.latest_key));
        out.push('\n');
    }
    for prof in &store.profiles {
        let key = sanitize_tsv_field(&prof.profile_key);
        if key.is_empty() {
            continue;
        }
        out.push_str(&format!(
            "PROFILE\t{}\t{}\t{}\t{}\n",
            key,
            prof.width,
            prof.height,
            sanitize_tsv_field(&prof.saved_at)
        ));
        for it in &prof.items {
            let pn = sanitize_tsv_field(&it.parse_name);
            let dn = sanitize_tsv_field(&it.display_name);
            if pn.is_empty() && dn.is_empty() {
                continue;
            }
            out.push_str(&format!("ICON\t{}\t{}\t{}\t{}\t{}\n", key, pn, dn, it.x, it.y));
        }
    }
    out
}

pub fn parse_layout_store(raw: &str) -> DesktopLayoutStore {
    let mut store = DesktopLayoutStore::default();
    let mut map_idx: HashMap<String, usize> = HashMap::new();

    for line in raw.lines() {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.is_empty() || trimmed == "RUST_DESKTOP_LAYOUT_V1" {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('\t').collect();
        match parts.first().copied() {
            Some("LATEST") if parts.len() >= 2 => {
                store.latest_key = parts[1].trim().to_string();
            }
            Some("PROFILE") if parts.len() >= 5 => {
                let key = parts[1].trim().to_string();
                if key.is_empty() {
                    continue;
                }
                let width = parts[2].trim().parse::<i32>().unwrap_or(1920);
                let height = parts[3].trim().parse::<i32>().unwrap_or(1080);
                let saved_at = parts[4].trim().to_string();
                if let Some(&idx) = map_idx.get(&key) {
                    store.profiles[idx].width = width;
                    store.profiles[idx].height = height;
                    store.profiles[idx].saved_at = saved_at;
                } else {
                    let idx = store.profiles.len();
                    store.profiles.push(DesktopLayoutProfile {
                        profile_key: key.clone(),
                        width,
                        height,
                        saved_at,
                        items: Vec::new(),
                    });
                    map_idx.insert(key, idx);
                }
            }
            Some("ICON") if parts.len() >= 6 => {
                let key = parts[1].trim();
                let parse_name = parts[2].trim().to_string();
                let display_name = parts[3].trim().to_string();
                if parse_name.is_empty() && display_name.is_empty() {
                    continue;
                }
                let Ok(x) = parts[4].trim().parse::<i32>() else {
                    continue;
                };
                let Ok(y) = parts[5].trim().parse::<i32>() else {
                    continue;
                };
                let idx = if let Some(&existing) = map_idx.get(key) {
                    existing
                } else {
                    let i = store.profiles.len();
                    store.profiles.push(DesktopLayoutProfile {
                        profile_key: key.to_string(),
                        width: 1920,
                        height: 1080,
                        saved_at: String::new(),
                        items: Vec::new(),
                    });
                    map_idx.insert(key.to_string(), i);
                    i
                };
                store.profiles[idx].items.push(DesktopIconPos {
                    parse_name,
                    display_name,
                    x,
                    y,
                });
            }
            _ => {}
        }
    }

    if store.latest_key.is_empty() {
        if let Some(last) = store.profiles.last() {
            store.latest_key = last.profile_key.clone();
        }
    }
    store
}

pub fn load_layout_store() -> DesktopLayoutStore {
    let Some(path) = layout_file_path() else {
        return DesktopLayoutStore::default();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return DesktopLayoutStore::default();
    };
    parse_layout_store(&raw)
}

fn save_layout_store(store: &DesktopLayoutStore) -> std::result::Result<(), String> {
    let path = layout_file_path().ok_or_else(|| "Не найден каталог %APPDATA%".to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Не удалось создать папку настроек: {e}"))?;
    }
    let data = serialize_layout_store(store);
    let tmp = path.with_extension("tsv.tmp");
    std::fs::write(&tmp, data.as_bytes())
        .map_err(|e| format!("Ошибка записи снимка значков: {e}"))?;
    if std::fs::rename(&tmp, &path).is_err() {
        std::fs::write(&path, data.as_bytes())
            .map_err(|e| format!("Ошибка сохранения снимка значков: {e}"))?;
        let _ = std::fs::remove_file(&tmp);
    }
    invalidate_summary_cache();
    Ok(())
}

/// Cached human-readable status string for Settings UI (zero disk I/O during `WM_PAINT`).
pub fn saved_layout_summary() -> String {
    if let Ok(g) = summary_mutex().lock() {
        if let Some(ref s) = *g {
            return s.clone();
        }
    }
    let (_, _, cur_key) = current_screen_resolution();
    let store = load_layout_store();
    let chosen = store
        .profiles
        .iter()
        .find(|p| p.profile_key == cur_key)
        .or_else(|| {
            store
                .profiles
                .iter()
                .find(|p| p.profile_key == store.latest_key)
        })
        .or_else(|| store.profiles.last());

    let summary = if let Some(p) = chosen {
        let profiles_cnt = store.profiles.len();
        if profiles_cnt > 1 {
            format!(
                "Сохранено: {} значков ({} · {}) · профилей экранов: {}",
                p.items.len(),
                p.profile_key.replace('x', "×"),
                if p.saved_at.is_empty() { "готово" } else { &p.saved_at },
                profiles_cnt
            )
        } else {
            format!(
                "Сохранено: {} значков ({} · {})",
                p.items.len(),
                p.profile_key.replace('x', "×"),
                if p.saved_at.is_empty() { "готово" } else { &p.saved_at }
            )
        }
    } else {
        "Снимок ещё не создан — нажмите «Сохранить значки»".to_string()
    };

    if let Ok(mut g) = summary_mutex().lock() {
        *g = Some(summary.clone());
    }
    summary
}

unsafe fn shell_folder_name(
    folder: &IShellFolder,
    pidl: *const ITEMIDLIST,
    flags: SHGDNF,
) -> Option<String> {
    let mut strret = STRRET::default();
    folder.GetDisplayNameOf(pidl, flags, &mut strret).ok()?;
    let mut buf = [0u16; 520];
    StrRetToBufW(&mut strret, Some(pidl), &mut buf).ok()?;
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

unsafe fn open_desktop_folder_view() -> Result<(IFolderView, Option<IFolderView2>, IShellFolder)> {
    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    let sw: IShellWindows = CoCreateInstance(
        &ShellWindows,
        None,
        CLSCTX_LOCAL_SERVER | CLSCTX_INPROC_SERVER,
    )?;
    let empty = VARIANT::default();
    let mut desktop_hwnd: i32 = 0;
    let disp: IDispatch = sw.FindWindowSW(
        &empty,
        &empty,
        SWC_DESKTOP,
        &mut desktop_hwnd,
        SWFO_NEEDDISPATCH,
    )?;
    let sp: IServiceProvider = disp.cast()?;
    let browser: IShellBrowser = sp.QueryService(&SID_STopLevelBrowser)?;
    let view: IShellView = browser.QueryActiveShellView()?;
    let fv: IFolderView = view.cast()?;
    let fv2: Option<IFolderView2> = view.cast().ok();
    let folder: IShellFolder = fv.GetFolder()?;
    Ok((fv, fv2, folder))
}

fn capture_via_com_folder_view() -> std::result::Result<Vec<DesktopIconPos>, String> {
    unsafe {
        let (fv, _, folder) = open_desktop_folder_view()
            .map_err(|e| format!("COM Desktop FolderView недоступен: {e}"))?;
        let count = fv
            .ItemCount(SVGIO_ALLVIEW)
            .map_err(|e| format!("Не удалось прочитать список значков: {e}"))?;
        if count <= 0 {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(count.min(1024) as usize);
        for idx in 0..count.min(2048) {
            let Ok(pidl) = fv.Item(idx) else {
                continue;
            };
            if pidl.is_null() {
                continue;
            }
            let pt_res = fv.GetItemPosition(pidl);
            let parse_name =
                shell_folder_name(&folder, pidl, SHGDNF(SHGDN_INFOLDER.0 | SHGDN_FORPARSING.0))
                    .unwrap_or_default();
            let display_name =
                shell_folder_name(&folder, pidl, SHGDNF(SHGDN_INFOLDER.0 | SHGDN_NORMAL.0))
                    .unwrap_or_default();
            CoTaskMemFree(Some(pidl as *const c_void));

            if let Ok(pt) = pt_res {
                if !parse_name.is_empty() || !display_name.is_empty() {
                    out.push(DesktopIconPos {
                        parse_name,
                        display_name,
                        x: pt.x,
                        y: pt.y,
                    });
                }
            }
        }
        Ok(out)
    }
}

#[repr(C)]
struct LvItem64 {
    mask: u32,
    i_item: i32,
    i_sub_item: i32,
    state: u32,
    state_mask: u32,
    _pad0: u32,
    psz_text: usize,
    cch_text_max: i32,
    i_image: i32,
    l_param: isize,
    i_indent: i32,
    i_group_id: i32,
    c_columns: u32,
    _pad1: u32,
    pu_columns: usize,
    pi_col_fmt: usize,
    i_group: i32,
    _pad2: i32,
}

fn capture_via_listview() -> std::result::Result<Vec<DesktopIconPos>, String> {
    let (_, lv) = find_desktop_defview_and_listview()
        .ok_or_else(|| "Рабочий стол Windows (SHELLDLL_DefView) ещё не запущен".to_string())?;
    unsafe {
        let mut count_raw: usize = 0;
        if SendMessageTimeoutW(
            lv,
            LVM_GETITEMCOUNT,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            350,
            Some(&mut count_raw),
        )
        .0 == 0
        {
            return Err("SysListView32 рабочего стола не отвечает".to_string());
        }
        let count = count_raw.min(2048);
        if count == 0 {
            return Ok(Vec::new());
        }

        let mut pid = 0u32;
        GetWindowThreadProcessId(lv, Some(&mut pid));
        if pid == 0 {
            return Err("Не удалось определить процесс рабочего стола".to_string());
        }
        let hproc = OpenProcess(
            PROCESS_VM_OPERATION | PROCESS_VM_READ | PROCESS_VM_WRITE,
            false,
            pid,
        )
        .map_err(|e| format!("Нет доступа к процессу рабочего стола: {e}"))?;

        let remote_mem = VirtualAllocEx(
            hproc,
            None,
            4096,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        );
        if remote_mem.is_null() {
            let _ = CloseHandle(hproc);
            return Err("VirtualAllocEx не удался".to_string());
        }

        let remote_pt = remote_mem as usize;
        let remote_lvi = remote_pt + 64;
        let remote_txt = remote_pt + 256;
        let mut out = Vec::with_capacity(count);

        for idx in 0..count {
            let mut msg_res: usize = 0;
            let got_pos = SendMessageTimeoutW(
                lv,
                LVM_GETITEMPOSITION,
                WPARAM(idx),
                LPARAM(remote_pt as isize),
                SMTO_ABORTIFHUNG,
                250,
                Some(&mut msg_res),
            )
            .0 != 0
                && msg_res != 0;
            if !got_pos {
                continue;
            }
            let mut pt = POINT::default();
            if ReadProcessMemory(
                hproc,
                remote_pt as *const c_void,
                &mut pt as *mut _ as *mut c_void,
                std::mem::size_of::<POINT>(),
                None,
            )
            .is_err()
            {
                continue;
            }

            let mut lvi = std::mem::zeroed::<LvItem64>();
            lvi.i_sub_item = 0;
            lvi.psz_text = remote_txt;
            lvi.cch_text_max = 520;
            if WriteProcessMemory(
                hproc,
                remote_lvi as *const c_void,
                &lvi as *const _ as *const c_void,
                std::mem::size_of::<LvItem64>(),
                None,
            )
            .is_err()
            {
                continue;
            }

            let mut char_len: usize = 0;
            let got_txt = SendMessageTimeoutW(
                lv,
                LVM_GETITEMTEXTW,
                WPARAM(idx),
                LPARAM(remote_lvi as isize),
                SMTO_ABORTIFHUNG,
                250,
                Some(&mut char_len),
            )
            .0 != 0;
            if !got_txt {
                continue;
            }
            let mut wbuf = [0u16; 520];
            if ReadProcessMemory(
                hproc,
                remote_txt as *const c_void,
                wbuf.as_mut_ptr() as *mut c_void,
                wbuf.len() * 2,
                None,
            )
            .is_err()
            {
                continue;
            }
            let n = char_len.min(
                wbuf.iter()
                    .position(|&c| c == 0)
                    .unwrap_or(wbuf.len()),
            );
            let name = String::from_utf16_lossy(&wbuf[..n]).trim().to_string();
            if !name.is_empty() {
                out.push(DesktopIconPos {
                    parse_name: String::new(),
                    display_name: name,
                    x: pt.x,
                    y: pt.y,
                });
            }
        }

        let _ = VirtualFreeEx(hproc, remote_mem, 0, MEM_RELEASE);
        let _ = CloseHandle(hproc);
        Ok(out)
    }
}

/// Captures all live desktop icons and their `(x, y)` coordinates.
pub fn capture_live_desktop_icons() -> std::result::Result<Vec<DesktopIconPos>, String> {
    match capture_via_com_folder_view() {
        Ok(items) if !items.is_empty() => Ok(items),
        Ok(_) => capture_via_listview(),
        Err(com_err) => capture_via_listview().map_err(|lv_err| format!("{com_err}; {lv_err}")),
    }
}

/// Matches a live desktop icon `(parse_name, display_name)` against saved entries, avoiding duplicate claims.
pub fn match_saved_icon_pos(
    parse_name: &str,
    display_name: &str,
    saved: &[DesktopIconPos],
    used_indices: &mut HashSet<usize>,
) -> Option<(i32, i32)> {
    let pn_low = parse_name.trim().to_lowercase();
    if !pn_low.is_empty() {
        for (i, s) in saved.iter().enumerate() {
            if !used_indices.contains(&i)
                && !s.parse_name.is_empty()
                && s.parse_name.to_lowercase() == pn_low
            {
                used_indices.insert(i);
                return Some((s.x, s.y));
            }
        }
    }
    let dn_low = display_name.trim().to_lowercase();
    if !dn_low.is_empty() {
        for (i, s) in saved.iter().enumerate() {
            if !used_indices.contains(&i) {
                if !s.display_name.is_empty() && s.display_name.to_lowercase() == dn_low {
                    used_indices.insert(i);
                    return Some((s.x, s.y));
                }
                if !s.parse_name.is_empty() && s.parse_name.to_lowercase() == dn_low {
                    used_indices.insert(i);
                    return Some((s.x, s.y));
                }
            }
        }
    }
    None
}

fn clamp_point(x: i32, y: i32, clamp_bounds: Option<(i32, i32)>) -> POINT {
    if let Some((sw, sh)) = clamp_bounds {
        POINT {
            x: x.clamp(4, (sw - 56).max(64)),
            y: y.clamp(4, (sh - 84).max(64)),
        }
    } else {
        POINT { x, y }
    }
}

fn apply_via_com_folder_view(
    saved: &[DesktopIconPos],
    clamp_bounds: Option<(i32, i32)>,
) -> std::result::Result<usize, String> {
    unsafe {
        let (fv, fv2, folder) = open_desktop_folder_view()
            .map_err(|e| format!("COM Desktop FolderView недоступен: {e}"))?;

        // Disable Windows Auto-Arrange if enabled, otherwise SelectAndPositionItems is ignored by CDefView!
        if let Some(ref view2) = fv2 {
            if let Ok(flags) = view2.GetCurrentFolderFlags() {
                if (flags & (FWF_AUTOARRANGE.0 as u32)) != 0 {
                    let _ = view2.SetCurrentFolderFlags(FWF_AUTOARRANGE.0 as u32, 0);
                }
            }
        }

        let count = fv
            .ItemCount(SVGIO_ALLVIEW)
            .map_err(|e| format!("Не удалось прочитать список значков: {e}"))?;
        if count <= 0 {
            return Ok(0);
        }

        let mut raw_pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(count.min(1024) as usize);
        let mut target_pidls: Vec<*const ITEMIDLIST> = Vec::with_capacity(saved.len());
        let mut target_pts: Vec<POINT> = Vec::with_capacity(saved.len());
        let mut used_saved: HashSet<usize> = HashSet::with_capacity(saved.len());

        for idx in 0..count.min(2048) {
            let Ok(pidl) = fv.Item(idx) else {
                continue;
            };
            if pidl.is_null() {
                continue;
            }
            let parse_name =
                shell_folder_name(&folder, pidl, SHGDNF(SHGDN_INFOLDER.0 | SHGDN_FORPARSING.0))
                    .unwrap_or_default();
            let display_name =
                shell_folder_name(&folder, pidl, SHGDNF(SHGDN_INFOLDER.0 | SHGDN_NORMAL.0))
                    .unwrap_or_default();

            if let Some((sx, sy)) =
                match_saved_icon_pos(&parse_name, &display_name, saved, &mut used_saved)
            {
                raw_pidls.push(pidl);
                target_pidls.push(pidl as *const ITEMIDLIST);
                target_pts.push(clamp_point(sx, sy, clamp_bounds));
            } else {
                CoTaskMemFree(Some(pidl as *const c_void));
            }
        }

        let matched = target_pidls.len();
        let res = if matched > 0 {
            fv.SelectAndPositionItems(
                matched as u32,
                target_pidls.as_ptr(),
                Some(target_pts.as_ptr()),
                (SVSI_DESELECTOTHERS.0 | SVSI_POSITIONITEM.0) as u32,
            )
            .map(|_| matched)
            .map_err(|e| format!("Ошибка позиционирования значков: {e}"))
        } else {
            Ok(0)
        };

        for p in raw_pidls {
            CoTaskMemFree(Some(p as *const c_void));
        }
        res
    }
}

fn apply_via_listview(
    saved: &[DesktopIconPos],
    clamp_bounds: Option<(i32, i32)>,
) -> std::result::Result<usize, String> {
    let (_, lv) = find_desktop_defview_and_listview()
        .ok_or_else(|| "Рабочий стол Windows (SHELLDLL_DefView) ещё не запущен".to_string())?;
    unsafe {
        let mut count_raw: usize = 0;
        if SendMessageTimeoutW(
            lv,
            LVM_GETITEMCOUNT,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            350,
            Some(&mut count_raw),
        )
        .0 == 0
        {
            return Err("SysListView32 рабочего стола не отвечает".to_string());
        }
        let count = count_raw.min(2048);
        if count == 0 {
            return Ok(0);
        }

        let mut pid = 0u32;
        GetWindowThreadProcessId(lv, Some(&mut pid));
        if pid == 0 {
            return Err("Не удалось определить процесс рабочего стола".to_string());
        }
        let hproc = OpenProcess(
            PROCESS_VM_OPERATION | PROCESS_VM_READ | PROCESS_VM_WRITE,
            false,
            pid,
        )
        .map_err(|e| format!("Нет доступа к процессу рабочего стола: {e}"))?;

        let remote_mem = VirtualAllocEx(
            hproc,
            None,
            4096,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        );
        if remote_mem.is_null() {
            let _ = CloseHandle(hproc);
            return Err("VirtualAllocEx не удался".to_string());
        }

        let remote_pt = remote_mem as usize;
        let remote_lvi = remote_pt + 64;
        let remote_txt = remote_pt + 256;
        let mut used_saved: HashSet<usize> = HashSet::with_capacity(saved.len());
        let mut applied = 0usize;

        for idx in 0..count {
            let mut lvi = std::mem::zeroed::<LvItem64>();
            lvi.i_sub_item = 0;
            lvi.psz_text = remote_txt;
            lvi.cch_text_max = 520;
            if WriteProcessMemory(
                hproc,
                remote_lvi as *const c_void,
                &lvi as *const _ as *const c_void,
                std::mem::size_of::<LvItem64>(),
                None,
            )
            .is_err()
            {
                continue;
            }
            let mut char_len: usize = 0;
            if SendMessageTimeoutW(
                lv,
                LVM_GETITEMTEXTW,
                WPARAM(idx),
                LPARAM(remote_lvi as isize),
                SMTO_ABORTIFHUNG,
                250,
                Some(&mut char_len),
            )
            .0 == 0
            {
                continue;
            }
            let mut wbuf = [0u16; 520];
            if ReadProcessMemory(
                hproc,
                remote_txt as *const c_void,
                wbuf.as_mut_ptr() as *mut c_void,
                wbuf.len() * 2,
                None,
            )
            .is_err()
            {
                continue;
            }
            let n = char_len.min(wbuf.iter().position(|&c| c == 0).unwrap_or(wbuf.len()));
            let name = String::from_utf16_lossy(&wbuf[..n]).trim().to_string();
            if let Some((sx, sy)) = match_saved_icon_pos("", &name, saved, &mut used_saved) {
                let pt = clamp_point(sx, sy, clamp_bounds);
                if WriteProcessMemory(
                    hproc,
                    remote_pt as *const c_void,
                    &pt as *const _ as *const c_void,
                    std::mem::size_of::<POINT>(),
                    None,
                )
                .is_ok()
                {
                    let mut dummy: usize = 0;
                    if SendMessageTimeoutW(
                        lv,
                        LVM_SETITEMPOSITION32,
                        WPARAM(idx),
                        LPARAM(remote_pt as isize),
                        SMTO_ABORTIFHUNG,
                        250,
                        Some(&mut dummy),
                    )
                    .0 != 0
                    {
                        applied += 1;
                    }
                }
            }
        }

        let _ = VirtualFreeEx(hproc, remote_mem, 0, MEM_RELEASE);
        let _ = CloseHandle(hproc);
        Ok(applied)
    }
}

pub fn apply_live_desktop_icons(
    items: &[DesktopIconPos],
    clamp_bounds: Option<(i32, i32)>,
) -> std::result::Result<usize, String> {
    if items.is_empty() {
        return Ok(0);
    }
    match apply_via_com_folder_view(items, clamp_bounds) {
        Ok(n) if n > 0 => Ok(n),
        Ok(_) => apply_via_listview(items, clamp_bounds),
        Err(com_err) => apply_via_listview(items, clamp_bounds)
            .map_err(|lv_err| format!("{com_err}; {lv_err}")),
    }
}

/// Saves the current desktop icon layout for the active screen resolution `(WxH)` and marks it as latest.
/// Returns `(saved_icon_count, resolution_label)`.
pub fn save_desktop_icon_layout() -> std::result::Result<(usize, String), String> {
    let items = capture_live_desktop_icons()?;
    if items.is_empty() {
        return Err("На рабочем столе не найдено значков (проверьте, что значки не скрыты)".to_string());
    }
    let (sw, sh, key) = current_screen_resolution();
    let saved_at = format_local_timestamp();
    let count = items.len();

    let mut store = load_layout_store();
    store.latest_key = key.clone();
    if let Some(existing) = store.profiles.iter_mut().find(|p| p.profile_key == key) {
        existing.width = sw;
        existing.height = sh;
        existing.saved_at = saved_at;
        existing.items = items;
    } else {
        store.profiles.push(DesktopLayoutProfile {
            profile_key: key.clone(),
            width: sw,
            height: sh,
            saved_at,
            items,
        });
    }
    save_layout_store(&store)?;
    Ok((count, key.replace('x', "×")))
}

/// Restores saved desktop icon positions manually (prefers exact `WxH` profile, falls back to latest saved profile clamped safely onto screen).
/// Returns `(restored_icon_count, resolution_label)`.
pub fn restore_desktop_icon_layout() -> std::result::Result<(usize, String), String> {
    let (sw, sh, cur_key) = current_screen_resolution();
    let store = load_layout_store();
    if store.profiles.is_empty() {
        return Err("Нет сохранённого расположения значков — сначала нажмите «Сохранить значки»".to_string());
    }

    let (prof, clamp) = if let Some(exact) = store.profiles.iter().find(|p| p.profile_key == cur_key)
    {
        (exact, None)
    } else if let Some(latest) = store
        .profiles
        .iter()
        .find(|p| p.profile_key == store.latest_key)
        .or_else(|| store.profiles.last())
    {
        (latest, Some((sw, sh)))
    } else {
        return Err("Снимок значков пуст".to_string());
    };

    let restored = apply_live_desktop_icons(&prof.items, clamp)?;
    Ok((restored, prof.profile_key.replace('x', "×")))
}

/// Automatic background restore (on boot, after `explorer.exe` recovery, or after RDP/monitor resolution change):
/// strictly applies ONLY when a saved profile exists for the exact current resolution `WxH`!
pub fn auto_restore_for_current_resolution() -> Option<usize> {
    if desktop_listview_icon_count() == 0 {
        return None;
    }
    let (_, _, cur_key) = current_screen_resolution();
    let store = load_layout_store();
    let prof = store.profiles.iter().find(|p| p.profile_key == cur_key)?;
    apply_live_desktop_icons(&prof.items, None).ok().filter(|&n| n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_multi_resolution_layout_store_and_sanitizes_tabs() {
        let store = DesktopLayoutStore {
            latest_key: "2560x1440".to_string(),
            profiles: vec![
                DesktopLayoutProfile {
                    profile_key: "2560x1440".to_string(),
                    width: 2560,
                    height: 1440,
                    saved_at: "14.12.2026 09:00".to_string(),
                    items: vec![
                        DesktopIconPos {
                            parse_name: "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}".to_string(),
                            display_name: "Этот компьютер".to_string(),
                            x: 24,
                            y: 24,
                        },
                        DesktopIconPos {
                            parse_name: "WireGlass\tTab.lnk".to_string(),
                            display_name: "WireGlass".to_string(),
                            x: -1880,
                            y: 120,
                        },
                    ],
                },
                DesktopLayoutProfile {
                    profile_key: "1920x1080".to_string(),
                    width: 1920,
                    height: 1080,
                    saved_at: "14.12.2026 09:10".to_string(),
                    items: vec![DesktopIconPos {
                        parse_name: "report.xlsx".to_string(),
                        display_name: "Отчёт".to_string(),
                        x: 310,
                        y: 420,
                    }],
                },
            ],
        };

        let tsv = serialize_layout_store(&store);
        let parsed = parse_layout_store(&tsv);
        assert_eq!(parsed.latest_key, "2560x1440");
        assert_eq!(parsed.profiles.len(), 2);
        assert_eq!(parsed.profiles[0].items.len(), 2);
        assert_eq!(parsed.profiles[0].items[0].display_name, "Этот компьютер");
        assert_eq!(parsed.profiles[0].items[1].parse_name, "WireGlass Tab.lnk");
        assert_eq!(parsed.profiles[0].items[1].x, -1880);
        assert_eq!(parsed.profiles[1].items[0].display_name, "Отчёт");
    }

    #[test]
    fn matches_by_parse_name_first_and_disambiguates_duplicate_labels() {
        let saved = vec![
            DesktopIconPos {
                parse_name: "ProjectA.lnk".to_string(),
                display_name: "Проект".to_string(),
                x: 40,
                y: 60,
            },
            DesktopIconPos {
                parse_name: "ProjectB.url".to_string(),
                display_name: "Проект".to_string(),
                x: 40,
                y: 160,
            },
        ];
        let mut used = HashSet::new();
        assert_eq!(
            match_saved_icon_pos("projectb.url", "Проект", &saved, &mut used),
            Some((40, 160))
        );
        assert_eq!(
            match_saved_icon_pos("", "Проект", &saved, &mut used),
            Some((40, 60))
        );
        assert_eq!(
            match_saved_icon_pos("", "Проект", &saved, &mut used),
            None
        );
    }

    #[test]
    fn live_desktop_probe_and_capture_execute_safely() {
        let alive = is_windows_desktop_alive();
        if alive {
            let res = capture_live_desktop_icons();
            assert!(res.is_ok(), "live desktop icon capture failed: {:?}", res);
        }
    }
}
