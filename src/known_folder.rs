use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use windows::core::GUID;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_Desktop, SHGetKnownFolderPath, KF_FLAG_DONT_VERIFY};

/// Use the current location, even when the target drive or share is offline.
/// Looking up a shortcut should not create a directory or wake the drive.
pub fn path(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let raw = SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None).ok()?;
        let path = PathBuf::from(std::ffi::OsString::from_wide(raw.as_wide()));
        CoTaskMemFree(Some(raw.0.cast()));
        path.is_absolute().then_some(path)
    }
}

pub fn desktop() -> Option<PathBuf> {
    path(&FOLDERID_Desktop)
}
