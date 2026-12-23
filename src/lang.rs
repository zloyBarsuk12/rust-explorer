use std::{
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};
static EN: AtomicBool = AtomicBool::new(false);
pub fn english() -> bool {
    EN.load(Ordering::Relaxed)
}
pub fn t(ru: &'static str, en: &'static str) -> &'static str {
    if english() {
        en
    } else {
        ru
    }
}
pub fn portable_base() -> Option<PathBuf> {
    static BASE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    BASE.get_or_init(|| {
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?;
        dir.join("portable.flag")
            .is_file()
            .then(|| dir.join("data"))
    })
    .clone()
}
pub fn base() -> Option<std::ffi::OsString> {
    portable_base()
        .map(PathBuf::into_os_string)
        .or_else(|| std::env::var_os("APPDATA"))
}
fn file() -> Option<PathBuf> {
    Some(
        PathBuf::from(base()?)
            .join("rust-explorer")
            .join("language.txt"),
    )
}
pub fn init() {
    EN.store(
        file()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .is_some_and(|s| s.trim() == "en"),
        Ordering::Relaxed,
    )
}
pub fn toggle() -> bool {
    let Some(p) = file() else { return false };
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    if crate::settings::save_atomic(&p, if english() { "ru" } else { "en" }).is_err() {
        return false;
    }
    init();
    true
}
pub fn wide(ru: windows::core::PCWSTR, en: windows::core::PCWSTR) -> windows::core::PCWSTR {
    if english() {
        en
    } else {
        ru
    }
}
