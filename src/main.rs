#![windows_subsystem = "windows"]

mod fan_control;
mod icons;
mod listing;
mod ops;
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

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, WAIT_TIMEOUT};
use windows::Win32::System::Registry::{RegDeleteTreeW, HKEY_CURRENT_USER};
use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
};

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
            _ => {}
        }
    }

    let explicit_silent = start_hidden || shell_mode;
    if !shell_mode && taskbar::is_rust_shell_registered() {
        shell_mode = true;
    }

    // Single-instance guard so Winlogon/shortcuts never spawn duplicate taskbars or conflict over tray/explorer.
    // Wait up to 1.2s for an exiting previous process during atomic self-update.
    // Note: if CreateMutexW returns Err (e.g. ERROR_ACCESS_DENIED when an elevated instance already owns
    // the mutex and a medium-IL instance tries to open it), another live instance is definitely running!
    let single_mutex = match unsafe { CreateMutexW(None, true, w!("Local\\RustExplorerSingleInstanceV1")) } {
        Ok(hm) => {
            let already = unsafe { GetLastError() == ERROR_ALREADY_EXISTS };
            if already {
                let wait_res = unsafe { WaitForSingleObject(hm, 1200) };
                if wait_res == WAIT_TIMEOUT {
                    if !explicit_silent {
                        unsafe {
                            if let Ok(existing) = FindWindowW(w!("RustExplorerV2WindowClass"), None) {
                                if !existing.0.is_null() {
                                    let _ = ShowWindow(existing, SW_SHOW);
                                    let _ = ShowWindow(existing, SW_RESTORE);
                                    let _ = SetForegroundWindow(existing);
                                }
                            }
                        }
                    }
                    unsafe {
                        let _ = CloseHandle(hm);
                    }
                    return;
                }
            }
            Some(hm)
        }
        Err(_) => {
            if !explicit_silent {
                unsafe {
                    if let Ok(existing) = FindWindowW(w!("RustExplorerV2WindowClass"), None) {
                        if !existing.0.is_null() {
                            let _ = ShowWindow(existing, SW_SHOW);
                            let _ = ShowWindow(existing, SW_RESTORE);
                            let _ = SetForegroundWindow(existing);
                        }
                    }
                }
            }
            return;
        }
    };

    if let Err(err) = window::run(shell_mode, start_hidden) {
        eprintln!("Fatal error: {err}");
    }

    if let Some(hm) = single_mutex {
        unsafe {
            let _ = CloseHandle(hm);
        }
    }
}
