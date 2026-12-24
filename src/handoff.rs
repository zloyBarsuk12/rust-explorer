//! Old updaters released the singleton before their tray and widgets were gone.
//! Wait only for our own updating parent, never for Explorer or a launcher.
use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};

fn parent_id() -> Option<u32> {
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = None;
        let mut next = Process32FirstW(snapshot, &mut entry);
        while next.is_ok() {
            if entry.th32ProcessID == std::process::id() {
                found = Some(entry.th32ParentProcessID);
                break;
            }
            next = Process32NextW(snapshot, &mut entry);
        }
        let _ = CloseHandle(snapshot);
        found
    }
}

fn predecessor(exe: &Path, parent: &Path) -> bool {
    parent == exe || parent == exe.with_extension("exe.old")
}

pub(super) fn wait_for_update() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    if !exe.with_extension("exe.old").is_file() {
        return;
    }
    let Some(pid) = parent_id() else { return };
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            return;
        };
        if crate::sys_controls::get_process_exe_path(pid)
            .is_some_and(|parent| predecessor(&exe, &parent))
            && WaitForSingleObject(handle, 5000) == WAIT_TIMEOUT
        {
            crate::log_fault(
                "UPDATE_HANDOFF",
                "Previous instance still exiting after 5 s",
            );
        }
        let _ = CloseHandle(handle);
    }
}

#[test]
fn match_only_the_updating_executable() {
    let exe = Path::new(r"C:\App\rust-explorer.exe");
    assert!(predecessor(exe, exe));
    assert!(predecessor(exe, Path::new(r"C:\App\rust-explorer.exe.old")));
    assert!(!predecessor(exe, Path::new(r"D:\App\rust-explorer.exe")));
    assert!(!predecessor(exe, Path::new(r"C:\Windows\explorer.exe")));
    assert_ne!(parent_id(), Some(std::process::id()));
}
