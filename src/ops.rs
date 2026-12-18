use std::io::{Read, Write};
use std::os::windows::fs::MetadataExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT,
};
use windows::Win32::System::Ole::{CF_HDROP, CF_UNICODETEXT};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Shell::{
    DragQueryFileW, SHFileOperationW, ShellExecuteExW, ShellExecuteW, DROPFILES, FO_DELETE,
    FOF_ALLOWUNDO, FOF_NOCONFIRMATION, HDROP, SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW,
    SHFILEOPSTRUCTW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const FILE_ATTR_DIRECTORY: u32 = 0x0010;
const FILE_ATTR_REPARSE_POINT: u32 = 0x0400;
const MAX_COPY_DEPTH: usize = 96;
const STREAM_CHUNK_BYTES: usize = 1024 * 1024; // 1 MiB streaming buffer

/// Lock-free live progress & cancellation state shared between background file-operation workers and Direct2D UI.
pub struct FileOpProgress {
    pub title: &'static str,
    pub current_item: Mutex<String>,
    pub bytes_done: AtomicU64,
    pub bytes_total: AtomicU64,
    pub files_done: AtomicU32,
    pub files_total: AtomicU32,
    pub indeterminate: AtomicBool,
    pub cancel: AtomicBool,
    pub started_tick_ms: u64,
}

impl FileOpProgress {
    pub fn new(title: &'static str, indeterminate: bool) -> Self {
        Self {
            title,
            current_item: Mutex::new(String::new()),
            bytes_done: AtomicU64::new(0),
            bytes_total: AtomicU64::new(0),
            files_done: AtomicU32::new(0),
            files_total: AtomicU32::new(0),
            indeterminate: AtomicBool::new(indeterminate),
            cancel: AtomicBool::new(false),
            started_tick_ms: unsafe { GetTickCount64() },
        }
    }

    pub fn set_current(&self, name: &str) {
        if let Ok(mut g) = self.current_item.lock() {
            g.clear();
            g.push_str(name);
        }
    }

    #[inline]
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Formats `(headline, detail_line, progress_0_to_1, is_indeterminate)` for the Windows 11 progress card.
    pub fn snapshot_display(&self) -> (String, String, f32, bool) {
        let cur = self
            .current_item
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let f_done = self.files_done.load(Ordering::Relaxed);
        let f_tot = self.files_total.load(Ordering::Relaxed);
        let b_done = self.bytes_done.load(Ordering::Relaxed);
        let b_tot = self.bytes_total.load(Ordering::Relaxed);
        let indet = self.indeterminate.load(Ordering::Relaxed) || (b_tot == 0 && f_tot <= 1);

        let headline = if cur.is_empty() {
            self.title.to_string()
        } else if f_tot > 1 {
            format!("{}: {} ({}/{})", self.title, cur, (f_done + 1).min(f_tot), f_tot)
        } else {
            format!("{}: {}", self.title, cur)
        };

        if indet {
            let detail = if f_tot > 0 {
                format!("Обработано объектов: {} из {}", f_done, f_tot)
            } else {
                "Выполняется в фоновом потоке…".to_string()
            };
            return (headline, detail, 0.0, true);
        }

        let ratio = if b_tot > 0 {
            (b_done as f64 / b_tot as f64).clamp(0.0, 1.0) as f32
        } else if f_tot > 0 {
            (f_done as f32 / f_tot as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };

        let elapsed_ms = unsafe { GetTickCount64() }.saturating_sub(self.started_tick_ms);
        let speed_part = if elapsed_ms >= 250 && b_done > 0 {
            let mb_per_sec = (b_done as f64 / (1024.0 * 1024.0)) / (elapsed_ms as f64 / 1000.0);
            if mb_per_sec >= 1024.0 {
                format!("  •  {:.2} ГБ/с", mb_per_sec / 1024.0)
            } else if mb_per_sec >= 10.0 {
                format!("  •  {:.0} МБ/с", mb_per_sec)
            } else {
                format!("  •  {:.1} МБ/с", mb_per_sec)
            }
        } else {
            String::new()
        };

        let detail = if b_tot > 0 {
            format!(
                "{} из {}{}  •  {:.0}%",
                human_bytes_ru(b_done),
                human_bytes_ru(b_tot),
                speed_part,
                (ratio * 100.0).round()
            )
        } else {
            format!("Файлов: {} из {}  •  {:.0}%", f_done, f_tot, (ratio * 100.0).round())
        };
        (headline, detail, ratio, false)
    }
}

fn human_bytes_ru(b: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let bf = b as f64;
    if bf >= GB {
        format!("{:.2} ГБ", bf / GB)
    } else if bf >= MB {
        format!("{:.1} МБ", bf / MB)
    } else if bf >= KB {
        format!("{:.0} КБ", bf / KB)
    } else {
        format!("{} Б", b)
    }
}

/// Copies UTF-8 string into Windows Clipboard as CF_UNICODETEXT.
pub fn clipboard_set_text(hwnd: HWND, text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * 2;
    unsafe {
        if OpenClipboard(hwnd).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, byte_len) else {
            let _ = CloseClipboard();
            return false;
        };
        let ptr = GlobalLock(hmem);
        let ok = if !ptr.is_null() {
            std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr as *mut u8, byte_len);
            let _ = GlobalUnlock(hmem);
            if SetClipboardData(CF_UNICODETEXT.0 as u32, HANDLE(hmem.0)).is_ok() {
                true
            } else {
                let _ = GlobalFree(hmem);
                false
            }
        } else {
            let _ = GlobalFree(hmem);
            false
        };
        let _ = CloseClipboard();
        ok
    }
}

/// Copies or cuts one or more file/folder paths into Windows Clipboard using CF_HDROP + Preferred DropEffect.
pub fn clipboard_copy_files(hwnd: HWND, paths: &[PathBuf], is_cut: bool) -> bool {
    if paths.is_empty() {
        return false;
    }
    // Double-null terminated UTF-16 list of all paths
    let mut wide: Vec<u16> = Vec::with_capacity(paths.len() * 64);
    for p in paths {
        wide.extend(p.to_string_lossy().encode_utf16());
        wide.push(0);
    }
    wide.push(0);

    let dropfiles_size = std::mem::size_of::<DROPFILES>();
    let total_bytes = dropfiles_size + wide.len() * 2;

    unsafe {
        if OpenClipboard(hwnd).is_err() {
            return false;
        }
        let _ = EmptyClipboard();

        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total_bytes) else {
            let _ = CloseClipboard();
            return false;
        };
        let ptr = GlobalLock(hmem) as *mut u8;
        let hdrop_ok = if !ptr.is_null() {
            let df = ptr as *mut DROPFILES;
            (*df).pFiles = dropfiles_size as u32;
            (*df).fWide = TRUE;
            std::ptr::copy_nonoverlapping(
                wide.as_ptr() as *const u8,
                ptr.add(dropfiles_size),
                wide.len() * 2,
            );
            let _ = GlobalUnlock(hmem);
            if SetClipboardData(CF_HDROP.0 as u32, HANDLE(hmem.0)).is_ok() {
                true
            } else {
                let _ = GlobalFree(hmem);
                false
            }
        } else {
            let _ = GlobalFree(hmem);
            false
        };

        // Preferred DropEffect: 1 = DROPEFFECT_COPY, 2 = DROPEFFECT_MOVE
        if hdrop_ok {
            let fmt = RegisterClipboardFormatW(w!("Preferred DropEffect"));
            if fmt != 0 {
                if let Ok(heff) = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, 4) {
                    let eptr = GlobalLock(heff) as *mut u32;
                    if !eptr.is_null() {
                        *eptr = if is_cut { 2 } else { 1 };
                        let _ = GlobalUnlock(heff);
                        if SetClipboardData(fmt, HANDLE(heff.0)).is_err() {
                            let _ = GlobalFree(heff);
                        }
                    } else {
                        let _ = GlobalFree(heff);
                    }
                }
            }
        }

        let _ = CloseClipboard();
        hdrop_ok
    }
}

pub fn clipboard_has_files() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() }
}

/// Quickly reads `CF_HDROP` file paths + `is_move` (`Preferred DropEffect == DROPEFFECT_MOVE`)
/// from the Windows Clipboard in `<0.1 ms` so the actual gigabyte file copy runs on a background thread!
pub fn clipboard_read_drop_files(hwnd: HWND) -> (Vec<PathBuf>, bool) {
    let mut paths = Vec::new();
    let mut is_move = false;

    unsafe {
        if OpenClipboard(hwnd).is_err() {
            return (paths, false);
        }

        let fmt = RegisterClipboardFormatW(w!("Preferred DropEffect"));
        if fmt != 0 {
            if let Ok(h) = GetClipboardData(fmt) {
                let p = GlobalLock(HGLOBAL(h.0)) as *const u32;
                if !p.is_null() {
                    let effect = *p;
                    is_move = (effect & 2) != 0 && (effect & 1) == 0;
                    let _ = GlobalUnlock(HGLOBAL(h.0));
                }
            }
        }

        if let Ok(hdrop_handle) = GetClipboardData(CF_HDROP.0 as u32) {
            let hdrop = HDROP(hdrop_handle.0);
            let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len > 0 {
                    let mut buf = vec![0u16; (len + 1) as usize];
                    DragQueryFileW(hdrop, i, Some(&mut buf));
                    if let Some(pos) = buf.iter().position(|&c| c == 0) {
                        buf.truncate(pos);
                    }
                    paths.push(PathBuf::from(String::from_utf16_lossy(&buf)));
                }
            }
        }

        let _ = CloseClipboard();
    }

    (paths, is_move)
}

pub fn clipboard_clear_if_hdrop(hwnd: HWND) {
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() && OpenClipboard(hwnd).is_ok() {
            let _ = EmptyClipboard();
            let _ = CloseClipboard();
        }
    }
}

pub fn duplicate_entry_with_progress(
    src: &Path,
    prog: Option<&FileOpProgress>,
) -> std::io::Result<PathBuf> {
    let parent = src.parent().unwrap_or_else(|| Path::new("."));
    let dst = unique_dest_path(parent, src);
    if let Some(p) = prog {
        let mut bytes = 0u64;
        let mut files = 0u32;
        prescan_tree_totals(src, 0, p, &mut bytes, &mut files);
        p.bytes_total.store(bytes, Ordering::Relaxed);
        p.files_total.store(files.max(1), Ordering::Relaxed);
        p.indeterminate.store(false, Ordering::Relaxed);
    }
    let mut chunk_buf = vec![0u8; STREAM_CHUNK_BYTES];
    copy_tree_streaming(src, &dst, 0, prog, &mut chunk_buf)?;
    Ok(dst)
}

fn unique_dest_path(dest_dir: &Path, src: &Path) -> PathBuf {
    let stem = src
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "item".to_string());
    let ext = src
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    for i in 1..1000 {
        let candidate = if i == 1 {
            dest_dir.join(format!("{} - копия{}", stem, ext))
        } else {
            dest_dir.join(format!("{} - копия ({}){}", stem, i, ext))
        };
        if !candidate.exists() {
            return candidate;
        }
    }
    dest_dir.join(format!("{}_copy{}", stem, ext))
}

/// Returns `true` if `target` is the same directory as `src_dir` or lies inside `src_dir`,
/// preventing infinite recursive directory copy/move into itself or a child subfolder.
pub fn is_same_or_descendant_dir(src_dir: &Path, target: &Path) -> bool {
    let norm = |p: &Path| -> PathBuf {
        std::fs::canonicalize(p)
            .or_else(|_| std::path::absolute(p))
            .unwrap_or_else(|_| p.to_path_buf())
    };
    let s = norm(src_dir);
    let mut t = norm(target);
    // Walk up if `target` does not exist yet so canonicalize resolves existing ancestor
    if !target.exists() {
        if let Some(parent) = target.parent() {
            if let Ok(cp) = std::fs::canonicalize(parent) {
                if let Some(name) = target.file_name() {
                    t = cp.join(name);
                } else {
                    t = cp;
                }
            }
        }
    }
    let s_low = s
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .trim_end_matches(['\\', '/'])
        .to_lowercase();
    let t_low = t
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .trim_end_matches(['\\', '/'])
        .to_lowercase();
    if s_low.is_empty() || t_low.is_empty() {
        return false;
    }
    if t_low == s_low {
        return true;
    }
    t_low
        .strip_prefix(&s_low)
        .is_some_and(|rem| rem.starts_with('\\') || rem.starts_with('/'))
}

fn prescan_tree_totals(
    src: &Path,
    depth: usize,
    prog: &FileOpProgress,
    total_bytes: &mut u64,
    total_files: &mut u32,
) {
    if depth > MAX_COPY_DEPTH || prog.is_cancelled() {
        return;
    }
    let Ok(sym_meta) = std::fs::symlink_metadata(src) else {
        return;
    };
    let raw_is_dir = (sym_meta.file_attributes() & FILE_ATTR_DIRECTORY) != 0;
    let is_reparse = (sym_meta.file_attributes() & FILE_ATTR_REPARSE_POINT) != 0;
    if is_reparse {
        // Never recurse into NTFS directory junctions (`IO_REPARSE_TAG_MOUNT_POINT`) or directory symlinks!
        if !raw_is_dir {
            *total_files = total_files.saturating_add(1);
            *total_bytes = total_bytes.saturating_add(sym_meta.len());
        }
        return;
    }
    if raw_is_dir {
        if let Ok(rd) = std::fs::read_dir(src) {
            for entry in rd.flatten() {
                if prog.is_cancelled() {
                    break;
                }
                prescan_tree_totals(
                    &entry.path(),
                    depth + 1,
                    prog,
                    total_bytes,
                    total_files,
                );
            }
        }
    } else {
        *total_files = total_files.saturating_add(1);
        *total_bytes = total_bytes.saturating_add(sym_meta.len());
    }
}

fn copy_single_file_streaming(
    src: &Path,
    dst: &Path,
    prog: Option<&FileOpProgress>,
    buf: &mut [u8],
) -> std::io::Result<()> {
    if let Some(p) = prog {
        if p.is_cancelled() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "Cancelled"));
        }
        if let Some(fname) = src.file_name().and_then(|n| n.to_str()) {
            p.set_current(fname);
        }
    }

    let mut reader = std::fs::File::open(src)?;
    let src_modified = reader.metadata().ok().and_then(|m| m.modified().ok());
    let mut writer = std::fs::File::create(dst)?;

    let copy_res: std::io::Result<()> = (|| {
        loop {
            if let Some(p) = prog {
                if p.is_cancelled() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "Cancelled",
                    ));
                }
            }
            let n = reader.read(buf)?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n])?;
            if let Some(p) = prog {
                p.bytes_done.fetch_add(n as u64, Ordering::Relaxed);
            }
        }
        writer.flush()?;
        Ok(())
    })();

    if let Err(err) = copy_res {
        drop(writer);
        // Remove partial/incomplete destination file on cancellation or I/O failure!
        let _ = std::fs::remove_file(dst);
        return Err(err);
    }

    if let Some(mtime) = src_modified {
        let _ = writer.set_modified(mtime);
    }
    drop(writer);

    if let Some(p) = prog {
        p.files_done.fetch_add(1, Ordering::Relaxed);
    }
    Ok(())
}

fn copy_tree_streaming(
    src: &Path,
    dst: &Path,
    depth: usize,
    prog: Option<&FileOpProgress>,
    buf: &mut [u8],
) -> std::io::Result<()> {
    if depth > MAX_COPY_DEPTH {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Max directory recursion depth exceeded",
        ));
    }
    if let Some(p) = prog {
        if p.is_cancelled() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "Cancelled"));
        }
    }

    let sym_meta = std::fs::symlink_metadata(src)?;
    let raw_is_dir = (sym_meta.file_attributes() & FILE_ATTR_DIRECTORY) != 0;
    let is_reparse = (sym_meta.file_attributes() & FILE_ATTR_REPARSE_POINT) != 0;
    if is_reparse {
        if raw_is_dir {
            // Skip NTFS directory junctions / mount points / dir symlinks (prevents infinite `Application Data` loops!)
            return if depth == 0 {
                Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Directory junction/symlink skipped",
                ))
            } else {
                Ok(())
            };
        }
        return copy_single_file_streaming(src, dst, prog, buf);
    }

    if raw_is_dir {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let Ok(entry) = entry else {
                continue;
            };
            let child_dst = dst.join(entry.file_name());
            if let Err(err) = copy_tree_streaming(&entry.path(), &child_dst, depth + 1, prog, buf) {
                if err.kind() == std::io::ErrorKind::Interrupted {
                    return Err(err);
                }
            }
        }
        Ok(())
    } else {
        copy_single_file_streaming(src, dst, prog, buf)
    }
}

/// Sends a batch of files/folders to Windows Recycle Bin (or permanently deletes if `permanent == true`)
/// in a single non-blocking `SHFileOperationW` call (`FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI`).
pub fn trash_or_delete_batch(paths: &[PathBuf], permanent: bool) -> usize {
    if paths.is_empty() {
        return 0;
    }
    let mut wide: Vec<u16> = Vec::with_capacity(paths.len() * 64 + 2);
    let mut valid_cnt = 0usize;
    for path in paths {
        let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let raw_str = abs.to_string_lossy();
        let clean_str = raw_str.strip_prefix(r"\\?\").unwrap_or(&raw_str);
        if clean_str.is_empty() {
            continue;
        }
        wide.extend(clean_str.encode_utf16());
        wide.push(0);
        valid_cnt += 1;
    }
    if valid_cnt == 0 {
        return 0;
    }
    wide.push(0); // double-null required by SHFileOperationW

    const FOF_SILENT_U16: u16 = 0x0004;
    const FOF_NOERRORUI_U16: u16 = 0x0400;
    let base_flags = FOF_NOCONFIRMATION.0 as u16 | FOF_SILENT_U16 | FOF_NOERRORUI_U16;
    let flags = if permanent {
        base_flags
    } else {
        base_flags | (FOF_ALLOWUNDO.0 as u16)
    };

    let mut op = SHFILEOPSTRUCTW {
        hwnd: HWND::default(),
        wFunc: FO_DELETE,
        pFrom: PCWSTR(wide.as_ptr()),
        pTo: PCWSTR::null(),
        fFlags: flags,
        fAnyOperationsAborted: FALSE,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: PCWSTR::null(),
    };

    let res = unsafe { SHFileOperationW(&mut op) };
    if res == 0 && !op.fAnyOperationsAborted.as_bool() {
        valid_cnt
    } else {
        0
    }
}

/// Opens native Windows Properties dialog for a file or folder asynchronously so sleeping HDDs never freeze the UI.
pub fn show_windows_properties(hwnd: HWND, path: &Path) {
    let hwnd_raw = hwnd.0 as isize;
    let p = path.to_path_buf();
    std::thread::spawn(move || {
        let wide: Vec<u16> = p.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        let mut sei = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_INVOKEIDLIST,
            hwnd: HWND(hwnd_raw as *mut std::ffi::c_void),
            lpVerb: w!("properties"),
            lpFile: PCWSTR(wide.as_ptr()),
            nShow: SW_SHOWNORMAL.0 as i32,
            ..Default::default()
        };
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            );
            let _ = ShellExecuteExW(&mut sei);
        }
    });
}

/// Opens Windows Terminal or PowerShell in the specified directory asynchronously off the UI thread.
pub fn open_terminal_at(dir: &Path) {
    let p = dir.to_path_buf();
    std::thread::spawn(move || {
        let target_dir = if p.is_dir() {
            p.as_path()
        } else {
            p.parent().unwrap_or(p.as_path())
        };
        if std::process::Command::new("wt.exe")
            .arg("-d")
            .arg(target_dir)
            .spawn()
            .is_err()
        {
            let _ = std::process::Command::new("powershell.exe")
                .current_dir(target_dir)
                .spawn();
        }
    });
}

/// Opens file in Notepad asynchronously.
pub fn open_in_notepad(path: &Path) {
    let p = path.to_path_buf();
    std::thread::spawn(move || {
        let _ = std::process::Command::new("notepad.exe").arg(&p).spawn();
    });
}

/// Opens standard Windows Explorer highlighting the target path asynchronously.
pub fn reveal_in_win_explorer(path: &Path) {
    let arg = format!("/select,\"{}\"", path.to_string_lossy());
    std::thread::spawn(move || {
        let wide_arg: Vec<u16> = arg.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                w!("explorer.exe"),
                PCWSTR(wide_arg.as_ptr()),
                None,
                SW_SHOWNORMAL,
            );
        }
    });
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256_process_block(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for i in 0..16 {
        w[i] = u32::from_be_bytes([
            block[i * 4],
            block[i * 4 + 1],
            block[i * 4 + 2],
            block[i * 4 + 3],
        ]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let temp1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(SHA256_K[i]).wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(maj);
        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }
    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

fn sha256_finalize_raw(mut state: [u32; 8], mut rem: Vec<u8>, total_len: u64) -> [u8; 32] {
    rem.push(0x80);
    while (rem.len() % 64) != 56 {
        rem.push(0);
    }
    rem.extend_from_slice(&(total_len * 8).to_be_bytes());
    for chunk in rem.chunks_exact(64) {
        let mut blk = [0u8; 64];
        blk.copy_from_slice(chunk);
        sha256_process_block(&mut state, &blk);
    }
    let mut out = [0u8; 32];
    for (i, word) in state.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn sha256_finalize(state: [u32; 8], rem: Vec<u8>, total_len: u64) -> String {
    let raw = sha256_finalize_raw(state, rem, total_len);
    use std::fmt::Write;
    let mut out = String::with_capacity(64);
    for b in raw {
        let _ = write!(out, "{:02x}", b);
    }
    out
}

fn sha256_bytes_raw(data: &[u8]) -> [u8; 32] {
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let mut offset = 0;
    while offset + 64 <= data.len() {
        let mut blk = [0u8; 64];
        blk.copy_from_slice(&data[offset..offset + 64]);
        sha256_process_block(&mut state, &blk);
        offset += 64;
    }
    sha256_finalize_raw(state, data[offset..].to_vec(), data.len() as u64)
}

/// Computes lowercase hex SHA-256 digest of an in-memory byte slice (dependency-free).
pub fn sha256_bytes_hex(data: &[u8]) -> String {
    let raw = sha256_bytes_raw(data);
    use std::fmt::Write;
    let mut out = String::with_capacity(64);
    for b in raw {
        let _ = write!(out, "{:02x}", b);
    }
    out
}

/// Computes lowercase hex HMAC-SHA256 (RFC 2104 / RFC 4231, dependency-free).
pub fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let kh = sha256_bytes_raw(key);
        k_block[..32].copy_from_slice(&kh);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + msg.len());
    let mut outer = Vec::with_capacity(64 + 32);
    for b in k_block {
        inner.push(b ^ 0x36);
        outer.push(b ^ 0x5c);
    }
    inner.extend_from_slice(msg);
    let inner_hash = sha256_bytes_raw(&inner);
    outer.extend_from_slice(&inner_hash);
    sha256_bytes_hex(&outer)
}

/// Compact dependency-free SHA-256 implementation for background file hashing with live progress & cancel.
pub fn compute_sha256_hex_with_progress(
    path: &Path,
    prog: Option<&FileOpProgress>,
) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    if let Some(p) = prog {
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        p.bytes_total.store(len, Ordering::Relaxed);
        p.files_total.store(1, Ordering::Relaxed);
        p.indeterminate.store(len == 0, Ordering::Relaxed);
        if let Some(fname) = path.file_name().and_then(|n| n.to_str()) {
            p.set_current(fname);
        }
    }
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let mut total_len: u64 = 0;
    let mut rem = Vec::with_capacity(128);
    let mut buf = vec![0u8; 256 * 1024];

    loop {
        if let Some(p) = prog {
            if p.is_cancelled() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "Cancelled",
                ));
            }
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total_len += n as u64;
        if let Some(p) = prog {
            p.bytes_done.fetch_add(n as u64, Ordering::Relaxed);
        }
        rem.extend_from_slice(&buf[..n]);
        let mut offset = 0;
        while offset + 64 <= rem.len() {
            let mut blk = [0u8; 64];
            blk.copy_from_slice(&rem[offset..offset + 64]);
            sha256_process_block(&mut state, &blk);
            offset += 64;
        }
        if offset > 0 {
            rem.drain(..offset);
        }
    }

    Ok(sha256_finalize(state, rem, total_len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_standard_vectors() {
        assert_eq!(
            sha256_bytes_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_bytes_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // RFC 4231 Test Case 2: key = "Jefe", data = "what do ya want for nothing?"
        assert_eq!(
            hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn prevents_self_descendant_copy_and_silent_overwrite() {
        let root = std::env::temp_dir().join(format!("rust_exp_ops_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("alpha");
        let sub_dir = src_dir.join("child");
        let peer_dir = root.join("beta");
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::create_dir_all(&peer_dir).unwrap();

        assert!(is_same_or_descendant_dir(&src_dir, &src_dir));
        assert!(is_same_or_descendant_dir(&src_dir, &sub_dir));
        assert!(is_same_or_descendant_dir(&src_dir, &sub_dir.join("new_grandchild")));
        assert!(!is_same_or_descendant_dir(&src_dir, &peer_dir));

        // Reject copying a directory into its own child directory
        assert_eq!(copy_or_move_paths(std::slice::from_ref(&src_dir), &sub_dir, false), 0);

        // Copying a file twice into `peer_dir` must create `- копия` instead of silently overwriting
        let f1 = src_dir.join("note.txt");
        std::fs::write(&f1, b"first").unwrap();
        assert_eq!(copy_or_move_paths(std::slice::from_ref(&f1), &peer_dir, false), 1);
        std::fs::write(&f1, b"second").unwrap();
        assert_eq!(copy_or_move_paths(std::slice::from_ref(&f1), &peer_dir, false), 1);
        assert_eq!(std::fs::read(peer_dir.join("note.txt")).unwrap(), b"first");
        assert_eq!(std::fs::read(peer_dir.join("note - копия.txt")).unwrap(), b"second");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn streaming_copy_tracks_progress_cancels_cleanly_and_skips_ntfs_junction_cycles() {
        let root =
            std::env::temp_dir().join(format!("rust_exp_stream_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src_tree");
        let dst_dir = root.join("dst_tree");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();

        let payload = vec![0x5Au8; 1500 * 1024]; // 1.5 MiB (> 1 chunk)
        let f_big = src_dir.join("firmware.bin");
        std::fs::write(&f_big, &payload).unwrap();

        // Create a cyclic NTFS directory junction (`src_tree\cycle_junc -> src_tree`) — requires zero admin!
        let junc = src_dir.join("cycle_junc");
        let _ = std::process::Command::new("cmd.exe")
            .args([
                "/C",
                "mklink",
                "/J",
                &junc.to_string_lossy(),
                &src_dir.to_string_lossy(),
            ])
            .output();

        // 1. Copying `src_tree` must skip `cycle_junc` without infinite recursion and track exact bytes!
        let prog = FileOpProgress::new("Копирование", false);
        let (done, cancelled) =
            copy_or_move_paths_with_progress(std::slice::from_ref(&src_dir), &dst_dir, false, Some(&prog));
        assert!(!cancelled);
        assert_eq!(done, 1);
        assert_eq!(prog.bytes_done.load(Ordering::Relaxed), payload.len() as u64);
        assert_eq!(
            std::fs::read(dst_dir.join("src_tree").join("firmware.bin")).unwrap().len(),
            payload.len()
        );
        assert!(!dst_dir.join("src_tree").join("cycle_junc").exists());

        // 2. Pre-cancelled progress must abort immediately and leave zero partial files
        let prog_cancel = FileOpProgress::new("Копирование", false);
        prog_cancel.cancel.store(true, Ordering::Relaxed);
        let cancel_dst = root.join("cancel_dst");
        std::fs::create_dir_all(&cancel_dst).unwrap();
        let (done2, cancelled2) =
            copy_or_move_paths_with_progress(std::slice::from_ref(&f_big), &cancel_dst, false, Some(&prog_cancel));
        assert!(cancelled2);
        assert_eq!(done2, 0);
        assert!(!cancel_dst.join("firmware.bin").exists());

        let _ = std::fs::remove_dir_all(&root);
    }
}

/// Compresses one or more files/folders into a `.zip` archive in `dest_dir` using native Windows `tar.exe` (libarchive).
pub fn zip_archive_paths(paths: &[PathBuf], dest_dir: &Path) -> Option<PathBuf> {
    if paths.is_empty() {
        return None;
    }
    let base_name = if paths.len() == 1 {
        paths[0]
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("archive")
            .to_string()
    } else {
        "archive".to_string()
    };
    let mut out = dest_dir.join(format!("{}.zip", base_name));
    let mut n = 2usize;
    while out.exists() {
        out = dest_dir.join(format!("{}_{}.zip", base_name, n));
        n += 1;
    }

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new("tar.exe");
    cmd.arg("-a")
        .arg("-c")
        .arg("-f")
        .arg(&out)
        .current_dir(dest_dir)
        .creation_flags(CREATE_NO_WINDOW);
    for p in paths {
        if let Some(name) = p.file_name() {
            cmd.arg(name);
        }
    }
    if cmd.status().map(|s| s.success()).unwrap_or(false) && out.exists() {
        Some(out)
    } else {
        None
    }
}

/// Extracts a `.zip` / `.tar` / `.7z` archive into a subfolder named after the archive using native Windows `tar.exe`.
pub fn zip_extract_archive(archive: &Path, dest_dir: &Path) -> Option<PathBuf> {
    let stem = archive
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("extracted");
    let out_dir = dest_dir.join(stem);
    let _ = std::fs::create_dir_all(&out_dir);
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let ok = std::process::Command::new("tar.exe")
        .arg("-x")
        .arg("-f")
        .arg(archive)
        .arg("-C")
        .arg(&out_dir)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok {
        Some(out_dir)
    } else {
        None
    }
}

/// Copies or moves `paths` to `dest_dir` with 1 MiB streaming progress, instant cancellation,
/// and single top-level `is_same_or_descendant_dir` check (zero per-subfolder `canonicalize` overhead!).
/// Returns `(completed_root_items, was_cancelled)`.
pub fn copy_or_move_paths_with_progress(
    paths: &[PathBuf],
    dest_dir: &Path,
    is_move: bool,
    prog: Option<&FileOpProgress>,
) -> (usize, bool) {
    // 1. Pre-validate roots & compute destination paths once up-front
    let mut plan: Vec<(PathBuf, PathBuf, bool)> = Vec::with_capacity(paths.len());
    for src in paths {
        let Some(name) = src.file_name() else {
            continue;
        };
        let Ok(sym_meta) = std::fs::symlink_metadata(src) else {
            continue;
        };
        let is_dir = (sym_meta.file_attributes() & FILE_ATTR_DIRECTORY) != 0;
        let is_reparse = (sym_meta.file_attributes() & FILE_ATTR_REPARSE_POINT) != 0;
        if is_dir && is_reparse {
            // Never copy/move root directory junctions as deep trees
            continue;
        }
        if is_dir && is_same_or_descendant_dir(src, dest_dir) {
            continue;
        }
        let mut dst = dest_dir.join(name);
        if dst == *src {
            if is_move {
                continue;
            }
            dst = unique_dest_path(dest_dir, src);
        } else if dst.exists() {
            dst = unique_dest_path(dest_dir, src);
        }
        plan.push((src.clone(), dst, is_dir));
    }

    if plan.is_empty() {
        return (0, false);
    }

    // 2. Fast same-volume `rename` pass for moves (`Ctrl+X` / `F6` on the same SSD takes <0.5ms!)
    let mut count = 0usize;
    let mut need_stream: Vec<(PathBuf, PathBuf, bool)> = Vec::new();
    for (src, dst, is_dir) in plan {
        if let Some(p) = prog {
            if p.is_cancelled() {
                return (count, true);
            }
        }
        if is_move && std::fs::rename(&src, &dst).is_ok() {
            count += 1;
        } else {
            need_stream.push((src, dst, is_dir));
        }
    }

    if need_stream.is_empty() {
        return (count, false);
    }

    // 3. Pre-scan byte & file totals for cross-volume moves (`Flash <-> SSD`) and copies
    if let Some(p) = prog {
        let mut total_bytes = 0u64;
        let mut total_files = 0u32;
        for (src, _, _) in &need_stream {
            if p.is_cancelled() {
                return (count, true);
            }
            prescan_tree_totals(src, 0, p, &mut total_bytes, &mut total_files);
        }
        p.bytes_total.store(total_bytes, Ordering::Relaxed);
        p.files_total.store(total_files.max(1), Ordering::Relaxed);
        p.indeterminate.store(false, Ordering::Relaxed);
    }

    // 4. Stream in 1 MiB chunks with instant cancellation support
    let mut chunk_buf = vec![0u8; STREAM_CHUNK_BYTES];
    for (src, dst, is_dir) in need_stream {
        if let Some(p) = prog {
            if p.is_cancelled() {
                return (count, true);
            }
        }
        match copy_tree_streaming(&src, &dst, 0, prog, &mut chunk_buf) {
            Ok(()) => {
                if is_move {
                    if is_dir {
                        let _ = std::fs::remove_dir_all(&src);
                    } else {
                        let _ = std::fs::remove_file(&src);
                    }
                }
                count += 1;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                return (count, true);
            }
            Err(_) => {}
        }
    }

    let cancelled = prog.is_some_and(|p| p.is_cancelled());
    (count, cancelled)
}

/// Synchronous convenience wrapper used by unit tests.
#[cfg(test)]
pub fn copy_or_move_paths(paths: &[PathBuf], dest_dir: &Path, is_move: bool) -> usize {
    copy_or_move_paths_with_progress(paths, dest_dir, is_move, None).0
}
