#![windows_subsystem = "windows"]

mod desktop_icons;
mod fan_control;
mod icons;
mod listing;
mod ops;
mod periph_battery;
mod punto;
mod renderer;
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
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Duration;
use windows::core::w;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows::Win32::System::Registry::{RegDeleteTreeW, HKEY_CURRENT_USER};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
};

static SINGLE_INSTANCE_MUTEX: AtomicIsize = AtomicIsize::new(0);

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

unsafe fn activate_existing_explorer_window() {
    if let Ok(existing) = FindWindowW(w!("RustExplorerV2WindowClass"), None) {
        if !existing.0.is_null() {
            let _ = ShowWindow(existing, SW_SHOW);
            if IsIconic(existing).as_bool() {
                let _ = ShowWindow(existing, SW_RESTORE);
            }
            let _ = SetForegroundWindow(existing);
        }
    }
}

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn perform_uninstall() {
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
    if let Some(up) = std::env::var_os("USERPROFILE") {
        let dt = PathBuf::from(up).join("Desktop");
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

fn main() {
    updater::cleanup_old_binary();

    let mut shell_mode = false;
    let mut start_hidden = false;
    let mut explicit_open_window = false;
    let mut open_dir: Option<PathBuf> = None;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--rollback-shell" | "--rollback" => {
                taskbar::rollback_shell();
                return;
            }
            "--uninstall" => {
                perform_uninstall();
                return;
            }
            "--enable-shell" => {
                taskbar::enable_shell_replacement();
                shell_mode = true;
            }
            "--shell-mode" => {
                shell_mode = true;
            }
            "--background" | "--silent" => {
                start_hidden = true;
            }
            "--open" | "--window" | "--explorer" => {
                explicit_open_window = true;
            }
            other if !other.starts_with("--") => {
                let p = PathBuf::from(other);
                if p.exists() {
                    explicit_open_window = true;
                    open_dir = Some(if p.is_dir() {
                        p
                    } else {
                        p.parent().map(|pp| pp.to_path_buf()).unwrap_or(p)
                    });
                }
            }
            _ => {}
        }
    }

    let migrated_legacy = taskbar::migrate_legacy_winlogon_shell();
    if migrated_legacy {
        shell_mode = true;
    }
    let explicit_silent = start_hidden || shell_mode;
    if !shell_mode && taskbar::is_rust_shell_registered() {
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
                let wait_res = unsafe { WaitForSingleObject(hm, 3500) };
                if wait_res == WAIT_OBJECT_0 || wait_res == WAIT_ABANDONED {
                    acquired_handle = Some(hm);
                    break;
                }
                unsafe {
                    let _ = CloseHandle(hm);
                }
                if !explicit_silent {
                    unsafe {
                        activate_existing_explorer_window();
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
                        activate_existing_explorer_window();
                    }
                }
                return;
            }
        }
    }

    if let Some(hm) = acquired_handle {
        SINGLE_INSTANCE_MUTEX.store(hm.0 as isize, Ordering::SeqCst);
    }

    if let Err(err) = window::run(shell_mode, start_hidden, explicit_open_window, open_dir) {
        eprintln!("Fatal error: {err}");
    }

    release_single_instance_mutex();
}
