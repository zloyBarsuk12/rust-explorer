use super::*;
mod drive;
pub(crate) mod cloud;

pub(crate) fn remote_key(letter:char, ftp:bool)->Option<String>{
    if ftp {return ftp::alias_key(letter)}
    let unc=drive::mapping(letter).ok()?;
    Some(crate::ops::sha256_bytes_hex(format!("smb\0{}",unc.trim_end_matches('\\').to_lowercase()).as_bytes()))
}
pub(super) mod ftp;
static DETACHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub(super) fn detaching() -> bool {
    DETACHING.load(std::sync::atomic::Ordering::Acquire)
}
use crate::lang::t;
use windows::{
    core::{Result as WinResult, HSTRING},
    Win32::{
        Foundation::{ERROR_CANCELLED, ERROR_SUCCESS},
        NetworkManagement::WNet::{WNetConnectionDialog, WNetDisconnectDialog, RESOURCETYPE_DISK},
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        },
        UI::Shell::{
            FOLDERID_NetworkFolder, FileOpenDialog, IFileOpenDialog, IShellItem,
            SHCreateItemFromParsingName, SHGetKnownFolderItem, FOS_DONTADDTORECENT,
            FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS,
            KF_FLAG_DEFAULT, SIGDN_FILESYSPATH,
        },
    },
};

pub(super) const DONE: u32 = WM_APP + 133;
enum Reply {
    CloudDetach(char),
    CloudLink(String),
    Open(PathBuf),
    Mounted(PathBuf),
    Detached(String),
    Refresh(bool),
    Cancel,
    Error(String),
}
static ANSWER: Mutex<Option<Reply>> = Mutex::new(None);
static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// Windows resolves shares, discovery providers and credentials. Only enumerate
// when the user explicitly opens the picker. Never inspect a share to draw the sidebar.
fn picker(server: Option<&str>) -> WinResult<IFileOpenDialog> {
    unsafe {
        let start: IShellItem = match server {
            Some(name) => SHCreateItemFromParsingName(&HSTRING::from(name), None)?,
            None => SHGetKnownFolderItem(&FOLDERID_NetworkFolder, KF_FLAG_DEFAULT, None)?,
        };
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        d.SetOptions(
            d.GetOptions()?
                | FOS_PICKFOLDERS
                | FOS_FORCEFILESYSTEM
                | FOS_PATHMUSTEXIST
                | FOS_NOCHANGEDIR
                | FOS_DONTADDTORECENT,
        )?;
        d.SetTitle(&HSTRING::from(t(
            "Сеть · выберите общую папку",
            "Network · choose a shared folder",
        )))?;
        d.SetOkButtonLabel(&HSTRING::from(t(
            "Открыть в Rust Explorer",
            "Open in Rust Explorer",
        )))?;
        d.SetFolder(&start)?;
        Ok(d)
    }
}

fn browse(hwnd: HWND, server: Option<&str>) -> WinResult<Reply> {
    let d = picker(server)?;
    unsafe {
        d.Show(hwnd)?;
        let p = d.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        use std::os::windows::ffi::OsStringExt;
        let path = std::ffi::OsString::from_wide(p.as_wide());
        CoTaskMemFree(Some(p.0.cast()));
        Ok(Reply::Open(path.into()))
    }
}

fn dialog(hwnd: HWND, action: ContextAction, server: Option<&str>) -> Reply {
    use ContextAction::*;
    unsafe {
        if let Err(e) = CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() {
            return Reply::Error(e.to_string());
        }
        let result = match action {
            DetachDrive(letter, kind) => drive::dialog(hwnd, letter, kind),
            CloudLink => cloud::link(hwnd,Path::new(server.unwrap_or_default())),
            Cloud => cloud::dialog(hwnd),
            FtpMount | FtpDisconnect => ftp::dialog(hwnd, action == FtpDisconnect),
            MapDrive | DisconnectDrive => {
                let map = action == MapDrive;
                let code = if map {
                    WNetConnectionDialog(hwnd, RESOURCETYPE_DISK.0)
                } else {
                    WNetDisconnectDialog(hwnd, RESOURCETYPE_DISK.0)
                };
                match code {
                    ERROR_SUCCESS => Reply::Refresh(map),
                    ERROR_CANCELLED => Reply::Cancel,
                    x if x.0 == u32::MAX => Reply::Cancel,
                    x => Reply::Error(std::io::Error::from_raw_os_error(x.0 as i32).to_string()),
                }
            }
            _ => match browse(hwnd, server) {
                Ok(r) => r,
                Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Reply::Cancel,
                Err(e) => Reply::Error(e.to_string()),
            },
        };
        CoUninitialize();
        result
    }
}

pub(super) fn start(
    state: &mut AppState,
    hwnd: HWND,
    action: ContextAction,
    server: Option<String>,
) {
    use std::sync::atomic::Ordering;
    if BUSY.swap(true, Ordering::AcqRel) {
        state.show_toast(
            hwnd,
            t("Окно сети уже открыто", "Network dialog already open"),
        );
        return;
    }
    let removing = matches!(
        action,
        ContextAction::DetachDrive(..) | ContextAction::FtpDisconnect
    );
    if removing {
        DETACHING.store(true, Ordering::Release);
        state.watch_gen.fetch_add(1, Ordering::SeqCst);
        state.show_toast(hwnd, t("Проверка подключения…", "Checking drive…"));
    }
    let raw = hwnd.0 as isize;
    if std::thread::Builder::new()
        .name("network-dialog".into())
        .spawn(move || {
            // The folder watcher releases its handle within 700 ms.
            if removing {
                std::thread::sleep(std::time::Duration::from_millis(750));
            }
            let owner = HWND(raw as *mut _);
            let reply = dialog(owner, action, server.as_deref());
            *ANSWER.lock().unwrap() = Some(reply);
            if unsafe { PostMessageW(owner, DONE, WPARAM(0), LPARAM(0)) }.is_err() {
                DETACHING.store(false, Ordering::Release);
                ANSWER.lock().unwrap().take();
                BUSY.store(false, Ordering::Release);
            }
        })
        .is_err()
    {
        BUSY.store(false, Ordering::Release);
        if DETACHING.swap(false, Ordering::AcqRel) {
            state.start_dir_watcher(state.pane().saved_path.clone())
        }
        state.show_toast(
            hwnd,
            t("Не удалось открыть окно сети", "Cannot open network dialog"),
        );
    }
}

pub(super) fn finish(state: &mut AppState, hwnd: HWND) {
    let Some(answer) = ANSWER.lock().unwrap().take() else {
        return;
    };
    BUSY.store(false, std::sync::atomic::Ordering::Release);
    let removing = DETACHING.swap(false, std::sync::atomic::Ordering::AcqRel);
    match answer {
        Reply::CloudLink(url)=>{
            if crate::ops::clipboard_set_text(hwnd,&url){state.show_toast(hwnd,t("Публичная ссылка скопирована","Public link copied"))}
            else{unsafe{MessageBoxW(hwnd,&HSTRING::from(url),windows::core::w!("Rust Cloud"),MB_OK);}}
        }
        Reply::CloudDetach(l)=>state.execute_context_action(hwnd,ContextAction::DetachDrive(l,crate::listing::Detach::Cloud)),
        Reply::Detached(letters) => {
            crate::listing::clear_drive_cache();
            NETWORK_DRIVES_CHANGED.store(true, std::sync::atomic::Ordering::Release);
            spawn_async_drives_refresh(hwnd);
            for ti in 0..state.tabs.len() {
                for pi in 0..2 {
                    let path = &state.tabs[ti].panes[pi].saved_path;
                    if crate::listing::extract_drive_letter(path)
                        .is_some_and(|l| letters.contains(l))
                    {
                        state.request_pane_load(
                            ti,
                            pi,
                            PathBuf::from(THIS_PC_SENTINEL),
                            false,
                            false,
                        );
                    }
                }
            }
            state.show_toast(
                hwnd,
                format!(
                    "{} · {}",
                    t("Отключено", "Disconnected"),
                    letters
                        .chars()
                        .map(crate::listing::Detach::letter)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            );
        }
        Reply::Mounted(p) => {
            NETWORK_DRIVES_CHANGED.store(true, std::sync::atomic::Ordering::Release);
            spawn_async_drives_refresh(hwnd);
            state.navigate_active(p, true);
        }
        Reply::Open(p) => state.navigate_active(p, true),
        Reply::Refresh(map) => {
            NETWORK_DRIVES_CHANGED.store(true, std::sync::atomic::Ordering::Release);
            spawn_async_drives_refresh(hwnd);
            state.show_toast(
                hwnd,
                if map {
                    t("Сетевой диск подключён", "Network drive mapped")
                } else {
                    t("Сетевой диск отключён", "Network drive disconnected")
                },
            );
        }
        Reply::Error(e) => state.show_toast(
            hwnd,
            format!(
                "{} · {e}",
                if removing {
                    t("Диски", "Drives")
                } else {
                    t("Сеть", "Network")
                }
            ),
        ),
        Reply::Cancel => {}
    }
    if removing && !state.pane().loading {
        state.start_dir_watcher(state.pane().saved_path.clone());
    }
}

// None means a regular path, including a complete UNC path.
pub(super) fn browse_target(raw: &str) -> Option<Option<String>> {
    let s = raw.trim().trim_matches('"').replace('/', r"\");
    let tail = s.strip_prefix(r"\\")?.trim_end_matches('\\');
    if tail.is_empty() {
        return Some(None);
    }
    if tail.contains('\\') || matches!(tail, "." | "?" | "..") {
        return None;
    }
    Some(Some(format!(r"\\{tail}")))
}

#[test]
fn network_paths() {
    assert_eq!(browse_target(r"\\"), Some(None));
    assert_eq!(browse_target(r"\\NAS\"), Some(Some(r"\\NAS".into())));
    assert_eq!(
        browse_target("//192.168.1.1"),
        Some(Some(r"\\192.168.1.1".into()))
    );
    for p in [
        r"C:\",
        r"\\NAS\Фото",
        r"\\192.168.1.1\share\x",
        r"\\?\UNC\NAS\share",
        r".\test",
    ] {
        assert_eq!(browse_target(p), None)
    }
}

#[test]
#[ignore = "desktop shell smoke test without showing the dialog"]
fn create_network_picker() {
    std::thread::spawn(|| unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        let d = picker(None).unwrap();
        assert!(d.GetOptions().unwrap().contains(FOS_PICKFOLDERS));
        drop(d);
        CoUninitialize();
    })
    .join()
    .unwrap();
}
