use super::*;
use std::path::Path;
pub(super) fn expand(base: &Path, raw: &str) -> PathBuf {
    let raw = raw.trim().trim_matches('"');
    let mut parts = raw.split('%');
    let mut s = parts.next().unwrap_or_default().to_owned();
    while let Some(k) = parts.next() {
        let Some(tail) = parts.next() else {
            s.push('%');
            s.push_str(k);
            break;
        };
        s.push_str(&std::env::var(k).unwrap_or_else(|_| format!("%{k}%")));
        s.push_str(tail);
    }
    let s = s.replace('/', "\\");
    let path = PathBuf::from(&s);
    if path.is_absolute() {
        path
    } else if is_this_pc_path(base) {
        path
    } else {
        base.join(path)
    }
}
fn suggest(base: &Path, raw: &str) -> Option<String> {
    let path = expand(base, raw);
    let (folder, prefix) = if raw.ends_with(['\\', '/']) || raw.is_empty() {
        (path.as_path(), String::new())
    } else {
        (
            path.parent()?,
            path.file_name()?.to_string_lossy().to_lowercase(),
        )
    };
    let mut candidates = std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .to_lowercase()
                .starts_with(&prefix)
                && e.file_type().is_ok_and(|f| f.is_dir())
        })
        .map(|e| e.path())
        .take(256)
        .collect::<Vec<_>>();
    candidates.sort();
    candidates.first().map(|p| format!("{}\\", p.display()))
}
pub(super) const READY: u32 = WM_APP + 132;
pub(super) type Reply = (String, Option<String>);
pub(super) static REPLY: std::sync::Mutex<Option<Reply>> = std::sync::Mutex::new(None);
pub(super) fn complete(hwnd: HWND, base: PathBuf, raw: String) {
    let h = hwnd.0 as isize;
    crate::memory::PREVIEW.submit(3, move || {
        let result = suggest(&base, &raw);
        *REPLY.lock().unwrap() = Some((raw, result));
        unsafe {
            let _ = PostMessageW(HWND(h as *mut _), READY, WPARAM(0), LPARAM(0));
        }
    });
}
pub(super) fn terminal(path: &Path) -> bool {
    use std::os::windows::process::CommandExt;
    let Some(win) = std::env::var_os("SystemRoot") else {
        return false;
    };
    std::process::Command::new(
        PathBuf::from(win).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
    )
    .arg("-NoProfile")
    .creation_flags(0x10)
    .current_dir(path)
    .spawn()
    .is_ok()
}
#[test]
fn absolute_relative_and_unc() {
    let base = Path::new(r"C:\work");
    assert_eq!(expand(base, "notes"), base.join("notes"));
    assert_eq!(
        expand(base, r"\\host\share"),
        PathBuf::from(r"\\host\share")
    );
    assert_eq!(
        expand(base, "%SystemRoot%"),
        PathBuf::from(std::env::var_os("SystemRoot").unwrap())
    );
    let p = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert_eq!(
        suggest(p, "sr"),
        Some(format!("{}\\", p.join("src").display()))
    );
}
