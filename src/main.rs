#![windows_subsystem = "windows"]

macro_rules! local_format {
    ($ru:literal,$en:literal $(,$arg:expr)* $(,)?) => {
        if crate::lang::english(){format!($en $(,$arg)*)}else{format!($ru $(,$arg)*)}
    }
}
mod lang;
mod guard;
mod start_index;
mod desktop_icons;
mod dropfiles;
mod selection;
mod fan_control;
mod gpu_sensor;
mod graphics;
mod history;
mod preview;
mod views;
mod launcher;
mod shell_menu;
mod library;
mod icons;
mod handoff;
mod known_folder;
mod archive;
mod listing;
mod disk_analysis;
mod virtual_paste;
mod marquee;
mod memory;
mod ops;
mod periph_battery;
mod punto;
mod renderer;
mod strip;
mod settings;
mod settings_win;
mod shot;
mod sys_controls;
mod task_menu;
mod taskbar;
mod tray_host;
mod tray_popup;
mod updater;
mod widgets;
mod window;
mod wpn_badges;

use std::ffi::c_void;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::core::w;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows::Win32::System::Diagnostics::Debug::{SetUnhandledExceptionFilter, EXCEPTION_POINTERS};
use windows::Win32::System::Registry::{RegDeleteTreeW, HKEY_CURRENT_USER};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, ShowWindow, SW_SHOW};

static SINGLE_INSTANCE_MUTEX: AtomicIsize = AtomicIsize::new(0);
static SHELL_MODE_ACTIVE: AtomicBool = AtomicBool::new(false);
static IS_CRASH_RESPAWN: AtomicBool = AtomicBool::new(false);
static STARTUP_EPOCH_SECS: AtomicU64 = AtomicU64::new(0);

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn fault_log_path() -> PathBuf {
    if let Some(ad) = lang::base() {
        let dir = PathBuf::from(ad).join("rust-explorer");
        let _ = std::fs::create_dir_all(&dir);
        return dir.join("panic.log");
    }
    std::env::temp_dir().join("rust-explorer-panic.log")
}

pub fn log_fault(tag: &str, detail: &str) {
    let path = fault_log_path();
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > 256 * 1024 {
            let _ = std::fs::rename(&path, path.with_extension("log.prev"));
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(
            f,
            "[ts={} v={} pid={}] {}: {}",
            now_unix_secs(),
            env!("CARGO_PKG_VERSION"),
            std::process::id(),
            tag,
            detail
        );
    }
}

unsafe extern "system" fn unhandled_seh_filter(info: *const EXCEPTION_POINTERS) -> i32 {
    let (code, addr) = if !info.is_null() && !(*info).ExceptionRecord.is_null() {
        let rec = &*(*info).ExceptionRecord;
        (rec.ExceptionCode.0 as u32, rec.ExceptionAddress as usize)
    } else {
        (0, 0)
    };
    log_fault(
        "SEH_UNHANDLED",
        &format!("code=0x{code:08X} addr=0x{addr:X}"),
    );

    release_single_instance_mutex();

    let uptime = now_unix_secs().saturating_sub(STARTUP_EPOCH_SECS.load(Ordering::Relaxed));
    let rapid_loop = IS_CRASH_RESPAWN.load(Ordering::Relaxed) && uptime < 15;
    if SHELL_MODE_ACTIVE.load(Ordering::Relaxed) && !rapid_loop && taskbar::is_rust_shell_registered() {
        if let Ok(exe) = std::env::current_exe() {
            if std::process::Command::new(exe)
                .args(["--shell-mode", "--background", "--crash-respawn"])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .is_ok()
            {
                return 1; // EXCEPTION_EXECUTE_HANDLER
            }
        }
    }

    // Emergency fallback: never leave the user without a taskbar even if respawn was skipped or failed!
    if SHELL_MODE_ACTIVE.load(Ordering::Relaxed) {
        if let Ok(tray) = FindWindowW(w!("Shell_TrayWnd"), None) {
            if !tray.0.is_null() {
                let _ = ShowWindow(tray, SW_SHOW);
            }
        }
    }
    1 // EXCEPTION_EXECUTE_HANDLER
}

fn install_crash_and_panic_guards() {
    STARTUP_EPOCH_SECS.store(now_unix_secs(), Ordering::Relaxed);
    std::panic::set_hook(Box::new(|info| {
        let thread_name = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_string()
        };
        log_fault(
            "RUST_PANIC",
            &format!("thread='{thread_name}' at {loc} -> {payload}"),
        );
    }));
    unsafe {
        let _ = SetUnhandledExceptionFilter(Some(unhandled_seh_filter));
    }
}

/// Releases the single-instance mutex BEFORE spawning a self-update or UAC-elevated replacement
/// so the new process acquires ownership immediately with zero race or High->Medium IL access error.
pub fn release_single_instance_mutex() {
    let raw = SINGLE_INSTANCE_MUTEX.swap(0, Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            let h = HANDLE(raw as *mut c_void);
            let _ = ReleaseMutex(h);
            let _ = CloseHandle(h);
        }
    }
}

/// Re-claims the single-instance mutex if a replacement spawn was cancelled or failed.
pub fn reclaim_single_instance_mutex() {
    if SINGLE_INSTANCE_MUTEX.load(Ordering::SeqCst) != 0 {
        return;
    }
    if let Ok(hm) = unsafe { CreateMutexW(None, true, w!("Local\\RustExplorerSingleInstanceV1")) } {
        SINGLE_INSTANCE_MUTEX.store(hm.0 as isize, Ordering::SeqCst);
    }
}

unsafe fn send_folder_request(
    existing: windows::Win32::Foundation::HWND,
    dir: &std::path::Path,
    select: bool,
) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::DataExchange::COPYDATASTRUCT;
    use windows::Win32::UI::WindowsAndMessaging::*;
    let units: Vec<_> = dir.as_os_str().encode_wide().collect();
    if !dir.is_absolute() || units.len() > 32767 || units.contains(&0) {
        return false;
    }
    let msg = COPYDATASTRUCT {
        dwData: if select { 0x52455345 } else { 0x52454449 },
        cbData: (units.len() * 2) as u32,
        lpData: units.as_ptr().cast_mut().cast(),
    };
    let mut accepted = 0;
    let sent = SendMessageTimeoutW(
        existing,
        WM_COPYDATA,
        WPARAM(0),
        LPARAM(std::ptr::addr_of!(msg) as isize),
        SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
        2000,
        Some(&mut accepted),
    );
    sent.0 != 0 && accepted == 1
}

fn folder_fallback(path: &std::path::Path, select: bool) -> std::process::Command {
    let mut command = std::process::Command::new("explorer.exe");
    if select {
        command.arg("/select,");
    }
    command.arg(path);
    command
}

unsafe fn activate_existing_explorer_window(dir: Option<&std::path::Path>, select: bool) {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let existing = FindWindowW(w!("RustExplorerV2WindowClass"), None).ok();
    if let Some(path) = dir.and_then(|p| std::path::absolute(p).ok()) {
        // The receiving window handles restoration and focus. In particular, do
        // not flash a privileged shell if Windows rejects the caller's request.
        if existing.is_some_and(|h| send_folder_request(h, &path, select)) {
            return;
        }
        if folder_fallback(&path, select).spawn().is_err() {
            let _ = MessageBoxW(None, w!("Не удалось открыть папку"), w!("Rust Explorer"), MB_ICONERROR);
        }
    } else if let Some(h) = existing {
        let _ = ShowWindowAsync(h, if IsIconic(h).as_bool() { SW_RESTORE } else { SW_SHOW });
        let _ = SetForegroundWindow(h);
    }
}

#[cfg(test)]
#[test]
fn folder_handoff_needs_positive_acknowledgement() {
    use windows::Win32::Foundation::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    unsafe extern "system" fn receiver(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if m == WM_COPYDATA {
            let d = &*(l.0 as *const windows::Win32::System::DataExchange::COPYDATASTRUCT);
            return LRESULT((d.dwData == 0x52455345) as isize);
        }
        DefWindowProcW(h, m, w, l)
    }
    unsafe {
        let class = w!("RustExplorerHandoffTest39");
        let instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap();
        let wc = WNDCLASSW { lpfnWndProc: Some(receiver), lpszClassName: class,
            hInstance: instance.into(), ..Default::default() };
        assert_ne!(RegisterClassW(&wc), 0);
        let h = CreateWindowExW(Default::default(), class, None, WS_POPUP, 0, 0, 0, 0,
            None, None, instance, None).unwrap();
        let path = std::path::Path::new(r"K:\Загрузки\1 & 2, тест.txt");
        assert!(send_folder_request(h,path,true));
        assert!(!send_folder_request(h,path,false));
        assert!(!IsWindowVisible(h).as_bool());
        DestroyWindow(h).unwrap();
        assert!(!send_folder_request(h,path,true));
        assert_eq!(folder_fallback(path,true).get_args().collect::<Vec<_>>(),
            [std::ffi::OsStr::new("/select,"), path.as_os_str()]);
        assert_eq!(folder_fallback(path,false).get_args().collect::<Vec<_>>(),[path.as_os_str()]);
    }
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn perform_uninstall() {
    if lang::portable_base().is_some(){return}
    taskbar::rollback_shell();

    // Remove Windows Installed Apps entry
    unsafe {
        let _ = RegDeleteTreeW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\RustExplorer"),
        );
    }

    // Remove Start Menu & Desktop shortcuts
    if let Some(ad) = std::env::var_os("APPDATA") {
        let sm = PathBuf::from(ad).join("Microsoft\\Windows\\Start Menu\\Programs");
        let _ = std::fs::remove_file(sm.join("Rust Explorer.lnk"));
        let _ = std::fs::remove_file(sm.join("Вернуть стандартный Explorer.lnk"));
    }
    if let Some(dt) = known_folder::desktop() {
        let _ = std::fs::remove_file(dt.join("Вернуть стандартный Explorer.lnk"));
    }

    // Schedule directory cleanup after this process exits
    if let Some(lad) = std::env::var_os("LOCALAPPDATA") {
        let install_dir = PathBuf::from(lad).join("Programs\\RustExplorer");
        if install_dir.exists() {
            let cmd = format!(
                "ping 127.0.0.1 -n 3 > nul & rmdir /s /q \"{}\"",
                install_dir.to_string_lossy()
            );
            let _ = std::process::Command::new("cmd.exe")
                .args(["/C", &cmd])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
        }
    }
}

fn main(){
    lang::init();
    if std::env::args_os().nth(1).as_deref()==Some(std::ffi::OsStr::new("--guard-live")){
        guard::extended();return
    }
    if std::env::args_os().nth(1).as_deref()==Some(std::ffi::OsStr::new("--disk-analysis")){
        if let Some(path)=std::env::args_os().nth(2).map(std::path::PathBuf::from).filter(|p|p.is_absolute()){
            unsafe{let _=disk_analysis::run(path,std::env::args_os().nth(3).as_deref()==Some(std::ffi::OsStr::new("--smart")));}
        }
        return
    }
    if std::env::args_os().nth(1).as_deref()==Some(std::ffi::OsStr::new("--launcher")){
        unsafe{let _=launcher::run();}return
    }
    if std::env::args_os().nth(1).as_deref()==Some(std::ffi::OsStr::new("--system-menu")){
        unsafe{shell_menu::run();}return
    }
    if std::env::args_os().nth(1).as_deref()==Some(std::ffi::OsStr::new("--quick-look")){
        let index=std::env::args().nth(2).and_then(|s|s.parse().ok()).unwrap_or_default();
        unsafe{let _=preview::run(index);}
        return;
    }
    install_crash_and_panic_guards();

    let mut shell_mode = false;
    let mut start_hidden = false;
    let mut explicit_open_window = false;
    let mut select = false;
    let mut open_dir: Option<PathBuf> = None;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--crash-respawn" => {
                IS_CRASH_RESPAWN.store(true, Ordering::Relaxed);
            }
            "--rollback-shell" | "--rollback" => {
                taskbar::rollback_shell();
                return;
            }
            "--uninstall" => {
                perform_uninstall();
                return;
            }
            "--enable-shell" => {
                if lang::portable_base().is_none(){taskbar::enable_shell_replacement();}
                shell_mode = true;
            }
            "--shell-mode" => {
                shell_mode = true;
            }
            "--background" | "--silent" => {
                start_hidden = true;
            }
            "--select" => { select = true; }
            "--open" | "--window" | "--explorer" => {
                explicit_open_window = true;
            }
            other if !other.starts_with("--") => {
                let p = PathBuf::from(other);
                if p.exists() {
                    explicit_open_window = true;
                    open_dir = Some(if p.is_dir() || select {
                        p
                    } else {
                        p.parent().map(|pp| pp.to_path_buf()).unwrap_or(p)
                    });
                }
            }
            _ => {}
        }
    }

    select = select && open_dir.as_ref().is_some_and(|p| p.is_file());
    if start_hidden && !explicit_open_window && !IS_CRASH_RESPAWN.load(Ordering::Relaxed) {
        handoff::wait_for_update();
    }

    let migrated_legacy = lang::portable_base().is_none() && taskbar::migrate_legacy_winlogon_shell();
    if migrated_legacy {
        shell_mode = true;
    }
    let explicit_silent = start_hidden || shell_mode;
    if !shell_mode && lang::portable_base().is_none() && taskbar::is_rust_shell_registered() {
        shell_mode = true;
    }

    // Single-instance guard so Winlogon/shortcuts never spawn duplicate taskbars or conflict over tray/explorer.
    // Retries across transient ERROR_ACCESS_DENIED (when a previous UAC-elevated instance is exiting)
    // and waits up to 3.5s for atomic self-update teardown.
    let mut acquired_handle: Option<HANDLE> = None;
    for attempt in 0..18 {
        match unsafe { CreateMutexW(None, true, w!("Local\\RustExplorerSingleInstanceV1")) } {
            Ok(hm) => {
                let already = unsafe { GetLastError() == ERROR_ALREADY_EXISTS };
                if !already {
                    acquired_handle = Some(hm);
                    break;
                }
                let wait_res = unsafe { WaitForSingleObject(hm, if explicit_silent { 3500 } else { 150 }) };
                if wait_res == WAIT_OBJECT_0 || wait_res == WAIT_ABANDONED {
                    acquired_handle = Some(hm);
                    break;
                }
                unsafe {
                    let _ = CloseHandle(hm);
                }
                if !explicit_silent {
                    unsafe {
                        activate_existing_explorer_window(open_dir.as_deref(),select);
                    }
                }
                return;
            }
            Err(_) => {
                // If an elevated instance is currently shutting down after self-update, wait briefly for its handle to close
                if attempt < 17 {
                    std::thread::sleep(Duration::from_millis(150));
                    continue;
                }
                if !explicit_silent {
                    unsafe {
                        activate_existing_explorer_window(open_dir.as_deref(),select);
                    }
                }
                return;
            }
        }
    }

    if let Some(hm) = acquired_handle {
        SINGLE_INSTANCE_MUTEX.store(hm.0 as isize, Ordering::SeqCst);
    }
    SHELL_MODE_ACTIVE.store(shell_mode, Ordering::Relaxed);

    match std::panic::catch_unwind(|| window::run(shell_mode, start_hidden, explicit_open_window, open_dir,select)) {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            log_fault("FATAL_RUN_ERR", &format!("{err}"));
            eprintln!("Fatal error: {err}");
        }
        Err(_) => {
            log_fault("MAIN_LOOP_UNWIND", "top-level window::run unwound");
        }
    }

    SHELL_MODE_ACTIVE.store(false, Ordering::Relaxed);
    graphics::release_shell_factory();
    release_single_instance_mutex();
}
