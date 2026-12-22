//! Copy with native stream support, exclusive destinations and guarded cleanup.
use super::{to_long_win_path, FileOpProgress, Ordering, Path, PathBuf};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use windows::core::HSTRING;
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;

pub(super) fn rename_exclusive(src: &Path, dst: &Path) -> bool {
    unsafe {
        MoveFileExW(
            &HSTRING::from(to_long_win_path(src).as_os_str()),
            &HSTRING::from(to_long_win_path(dst).as_os_str()),
            MOVE_FILE_FLAGS(0),
        )
        .is_ok()
    }
}

#[derive(PartialEq)]
struct Stamp(u32, u32, u32, u32, u32, u32, u32, u32, u32);
fn handle(f: &File) -> HANDLE {
    HANDLE(f.as_raw_handle())
}
fn stamp(f: &File) -> io::Result<Stamp> {
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    unsafe {
        GetFileInformationByHandle(handle(f), &mut i)?;
    }
    if i.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(io::Error::other("Ссылка пропущена при переносе"));
    }
    Ok(Stamp(
        i.dwVolumeSerialNumber,
        i.nFileIndexHigh,
        i.nFileIndexLow,
        i.nFileSizeHigh,
        i.nFileSizeLow,
        i.ftLastWriteTime.dwHighDateTime,
        i.ftLastWriteTime.dwLowDateTime,
        i.ftCreationTime.dwHighDateTime,
        i.ftCreationTime.dwLowDateTime,
    ))
}
fn locked(p: &Path, delete: bool) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_READ_DATA.0 | FILE_READ_ATTRIBUTES.0 | if delete { DELETE.0 } else { 0 })
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(to_long_win_path(p))
}

#[derive(Default)]
pub(super) struct Journal {
    pub moving: bool,
    files: Vec<(PathBuf, Stamp, PathBuf, Stamp)>,
    pub dirs: Vec<PathBuf>,
}
impl Journal {
    // Never enumerate the source again. Unknown children prevent remove_dir.
    pub fn finish(self, prog: Option<&FileOpProgress>) -> io::Result<()> {
        for (src, before, dst, after) in self.files {
            if prog.is_some_and(FileOpProgress::is_cancelled) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let dest = locked(&dst, false)?;
            let source = locked(&src, true)?;
            if stamp(&source)? != before || stamp(&dest)? != after {
                return Err(io::Error::other("Файл изменился во время переноса"));
            }
            let info = FILE_DISPOSITION_INFO {
                DeleteFile: BOOLEAN(1),
            };
            unsafe {
                SetFileInformationByHandle(
                    handle(&source),
                    FileDispositionInfo,
                    (&info as *const FILE_DISPOSITION_INFO).cast(),
                    std::mem::size_of_val(&info) as u32,
                )?;
            }
            drop(source);
            drop(dest);
        }
        for dir in self.dirs {
            std::fs::remove_dir(to_long_win_path(&dir))?;
        }
        Ok(())
    }
}

struct Progress<'a> {
    prog: Option<&'a FileOpProgress>,
    transferred: u64,
}
unsafe extern "system" fn progress(
    _: i64,
    done: i64,
    _: i64,
    _: i64,
    _: u32,
    _: LPPROGRESS_ROUTINE_CALLBACK_REASON,
    _: HANDLE,
    _: HANDLE,
    data: *const std::ffi::c_void,
) -> u32 {
    let ctx = &mut *data.cast_mut().cast::<Progress<'_>>();
    if let Some(p) = ctx.prog {
        if p.is_cancelled() {
            return 1;
        }
        let current = done.max(0) as u64;
        p.bytes_done
            .fetch_add(current.saturating_sub(ctx.transferred), Ordering::Relaxed);
        ctx.transferred = current;
    }
    0
}

pub(super) fn copy(
    src: &Path,
    dst: &Path,
    prog: Option<&FileOpProgress>,
    journal: &mut Journal,
) -> io::Result<()> {
    let guard = if journal.moving {
        Some(locked(src, false)?)
    } else {
        None
    };
    let before = guard.as_ref().map(stamp).transpose()?;
    let mut ctx = Progress {
        prog,
        transferred: 0,
    };
    // COPY_FILE_FAIL_IF_EXISTS. PROGRESS_CANCEL removes only this API's partial file.
    let result = unsafe {
        CopyFileExW(
            &HSTRING::from(to_long_win_path(src).as_os_str()),
            &HSTRING::from(to_long_win_path(dst).as_os_str()),
            Some(progress),
            Some(std::ptr::addr_of_mut!(ctx).cast()),
            None,
            1,
        )
    };
    if result.is_err() && prog.is_some_and(FileOpProgress::is_cancelled) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    result?;
    if let Some(before) = before {
        let after = stamp(&locked(dst, false)?)?;
        if (before.3, before.4) != (after.3, after.4) {
            return Err(io::Error::other("Неверная длина копии"));
        }
        journal.files.push((src.into(), before, dst.into(), after));
    }
    Ok(())
}
