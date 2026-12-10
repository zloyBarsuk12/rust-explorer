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
use windows::Win32::System::Registry::{RegDeleteTreeW, HKEY_CURRENT_USER};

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

    if let Err(err) = window::run(shell_mode, start_hidden) {
        eprintln!("Fatal error: {err}");
    }
}
