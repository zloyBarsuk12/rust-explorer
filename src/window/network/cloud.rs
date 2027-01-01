//! One encrypted rclone configuration and independent write cache per cloud.
//! Mounts survive Explorer restarts. No polling thread or rclone when unused.
use super::{ftp, t, Reply};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Mutex,
    thread::sleep,
    time::{Duration, Instant},
};
use windows::{
    core::HSTRING,
    Win32::{
        Foundation::*, Security::Cryptography::*, System::Threading::CREATE_NO_WINDOW,
        UI::WindowsAndMessaging::*,
    },
};
mod ui;
pub(super) use ui::dialog;
#[cfg(test)]
mod tests;
type Result<T> = std::result::Result<T, String>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
const SERVICES: &[(&str, &str)] = &[
    ("Google Drive", "drive"),
    ("Яндекс Диск", "yandex"),
    ("OneDrive", "onedrive"),
    ("Dropbox", "dropbox"),
    ("Box", "box"),
    ("pCloud", "pcloud"),
    ("Mail.ru", "mailru"),
    ("iCloud Drive", "iclouddrive"),
    ("MEGA", "mega"),
    ("Proton Drive", "protondrive"),
    ("WebDAV / Nextcloud", "webdav"),
    ("SFTP", "sftp"),
    ("S3", "s3"),
];
fn base() -> Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|s| PathBuf::from(s).join(r"RustExplorer\Cloud"))
        .ok_or_else(|| "LOCALAPPDATA".into())
}
fn secret() -> Result<String> {
    let mut b = [0u8; 32];
    unsafe {
        BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG)
            .ok()
            .map_err(err)?;
    }
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}
pub(super) fn protect(input: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    let b = CRYPT_INTEGER_BLOB {
        cbData: input.len() as u32,
        pbData: input.as_ptr().cast_mut(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if encrypt {
            CryptProtectData(
                &b,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &b,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        }
        .map_err(err)?;
        let data = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(HLOCAL(out.pbData.cast()));
        Ok(data)
    }
}
#[derive(Clone, Serialize, Deserialize)]
struct Profile {
    letter: char,
    name: String,
    kind: String,
    remote: String,
    readonly: bool,
    auto: bool,
    cache: u32,
    up: u32,
    down: u32,
}
impl Profile {
    fn validate(&self) -> Result<()> {
        if !('D'..='Z').contains(&self.letter)
            || self.name.trim().is_empty()
            || self.name.chars().count() > 32
            || self
                .name
                .chars()
                .any(|c| c.is_control() || r#"\/:"*?<>|"#.contains(c))
            || !SERVICES.iter().any(|s| s.1 == self.kind) && !(cfg!(test) && self.kind == "memory")
            || self.remote.is_empty()
            || self.remote.starts_with('-')
            || !self
                .remote
                .chars()
                .all(|c| c.is_alphanumeric() || " _-.".contains(c))
            || !(64..=65536).contains(&self.cache)
            || self.up > 10000
            || self.down > 10000
        {
            return Err(t(
                "Проверьте имя, букву, кеш (64–65536 МиБ) и скорость (0–10000).",
                "Check name, letter, cache (64–65536 MiB) and speeds (0–10000).",
            )
            .into());
        }
        Ok(())
    }
    fn save(&self, dir: &Path) -> Result<()> {
        self.validate()?;
        crate::settings::save_atomic(
            &dir.join("drive.json"),
            &serde_json::to_string(self).map_err(err)?,
        )
        .map_err(err)
    }
    fn source(&self) -> String {
        format!("{}:", self.remote)
    }
}
fn profiles(base: &Path) -> Vec<(PathBuf, Profile)> {
    let mut files = Vec::new();
    for entry in fs::read_dir(base).into_iter().flatten().flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let dir = entry.path();
        if let Some(p) = fs::read(dir.join("drive.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<Profile>(&b).ok())
            .filter(|p| p.validate().is_ok())
        {
            files.push((dir, p))
        }
    }
    files.sort_by_key(|(_, p)| p.letter);
    files
}
fn tool() -> Result<Command> {
    let mut c = Command::new(ftp::tool()?);
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("RCLONE_")
        {
            c.env_remove(name);
        }
    }
    c.creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(c)
}
fn run(c: &mut Command, seconds: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut child = c.stdout(Stdio::piped()).spawn().map_err(err)?;
    let mut pipe = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = (&mut pipe).take(1024 * 1024).read_to_end(&mut bytes);
        let _ = std::io::copy(&mut pipe, &mut std::io::sink());
        bytes
    });
    wait(&mut child, seconds)?;
    reader.join().map_err(|_| "rclone".into())
}
fn wait(child: &mut Child, seconds: u64) -> Result<()> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(err)? {
            return if status.success() {
                Ok(())
            } else {
                Err(t(
                    "rclone не выполнил команду. Проверьте подключение и авторизацию.",
                    "rclone failed. Check connectivity and authorization.",
                )
                .into())
            };
        }
        if start.elapsed() > Duration::from_secs(seconds) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(t("Истекло время ожидания rclone", "rclone timed out").into());
        }
        sleep(Duration::from_millis(70))
    }
}
fn init(dir: &Path) -> Result<()> {
    fs::create_dir(dir).map_err(err)?;
    let key = secret()?;
    fs::write(dir.join("key.bin"), protect(key.as_bytes(), true)?).map_err(err)?;
    let mut child = tool()?
        .arg("--config")
        .arg(dir.join("cloud.conf"))
        .args(["config", "encryption", "set"])
        .stdin(Stdio::piped())
        .spawn()
        .map_err(err)?;
    let input = child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{key}\n{key}\n").as_bytes());
    wait(&mut child, 15)?;
    input.map_err(err)?;
    check_encrypted(dir)
}
fn check_encrypted(dir: &Path) -> Result<()> {
    if !fs::read(dir.join("cloud.conf"))
        .map_err(err)?
        .starts_with(b"# Encrypted rclone configuration File")
    {
        return Err(t(
            "Требуется зашифрованная конфигурация",
            "Encrypted configuration required",
        )
        .into());
    }
    Ok(())
}
fn client(dir: &Path) -> Result<Command> {
    check_encrypted(dir)?;
    let key = String::from_utf8(protect(
        &fs::read(dir.join("key.bin")).map_err(err)?,
        false,
    )?)
    .map_err(err)?;
    let mut c = tool()?;
    c.env("RCLONE_CONFIG_PASS", key)
        .arg("--config")
        .arg(dir.join("cloud.conf"))
        .arg("--ask-password=false");
    Ok(c)
}
// A GUI process has no console handles. Ask Windows to allocate all three
// for the interactive rclone wizard. Never put secrets in command-line args.
fn interactive(c: &Command, dir: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::System::Threading::*;
    let mut vars = std::collections::BTreeMap::new();
    for (name, value) in std::env::vars_os() {
        let key = name.to_string_lossy().to_ascii_uppercase();
        if !key.starts_with("RCLONE_") {
            vars.insert(key, value);
        }
    }
    for (key, value) in c.get_envs() {
        if let Some(value) = value {
            vars.insert(key.to_string_lossy().to_ascii_uppercase(), value.to_owned());
        }
    }
    let mut env = Vec::new();
    for (key, value) in vars {
        env.extend(
            key.encode_utf16()
                .chain([61])
                .chain(value.encode_wide())
                .chain([0]),
        );
    }
    env.push(0);
    let mut line:Vec<u16>=r#"rclone.exe --config ""#.encode_utf16()
        .chain(dir.join("cloud.conf").as_os_str().encode_wide())
        .chain("\" config".encode_utf16()).chain([0]).collect();
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessW(
            &HSTRING::from(c.get_program()),
            windows::core::PWSTR(line.as_mut_ptr()),
            None,
            None,
            false,
            CREATE_NEW_CONSOLE | CREATE_UNICODE_ENVIRONMENT,
            Some(env.as_ptr().cast()),
            None,
            &si,
            &mut info,
        )
        .map_err(err)?;
        let _ = CloseHandle(info.hThread);
        let mut status = 1;
        let _ = WaitForSingleObject(info.hProcess, INFINITE);
        let _ = GetExitCodeProcess(info.hProcess, &mut status);
        let _ = CloseHandle(info.hProcess);
        if status != 0 {
            return Err("rclone config".into());
        }
    }
    Ok(())
}
fn authorize(dir: &Path, p: &mut Profile, advanced: bool) -> Result<()> {
    let mut c = client(dir)?;
    if advanced {
        interactive(&c, dir)?;
    } else {
        run(
            c.args(["config", "create", "cloud", &p.kind, "config_is_local=true"]),
            300,
        )?;
    }
    let raw = run(client(dir)?.args(["listremotes", "--json"]), 20)?;
    let entries: Vec<serde_json::Value> = serde_json::from_slice(&raw).map_err(err)?;
    if entries.len() != 1 || entries[0]["type"] != p.kind {
        return Err(t(
            "Создайте одно подключение выбранного типа в окне rclone.",
            "Create one remote of the selected type in rclone.",
        )
        .into());
    }
    p.remote = entries[0]["name"].as_str().unwrap_or("").into();
    p.validate()
}
#[derive(Clone, Serialize, Deserialize)]
struct Session {
    pid: u32,
    port: u16,
    pass: String,
}
impl Session {
    fn address(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }
    fn rc(&self, method: &str) -> Result<serde_json::Value> {
        let mut c = tool()?;
        c.env("RCLONE_RC_USER", "rx")
            .env("RCLONE_RC_PASS", &self.pass)
            .env("NO_PROXY", "*")
            .args(["--config=", "rc", "--rc-addr", &self.address(), method]);
        serde_json::from_slice(&run(&mut c, 6)?).map_err(err)
    }
    fn check(&self) -> Result<()> {
        if self.rc("core/pid")?["pid"] != self.pid {
            return Err("Rust Cloud · PID".into());
        }
        Ok(())
    }
}
#[derive(Clone)]
struct Mounted {
    dir: PathBuf,
    p: Profile,
    s: Session,
}
static LIVE: Mutex<Vec<Mounted>> = Mutex::new(Vec::new());
static BUSY: Mutex<()> = Mutex::new(());
fn running(pid: u32) -> bool {
    use windows::Win32::System::Threading::*;
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0;
        let alive = GetExitCodeProcess(h, &mut code).is_ok() && code == 259;
        let _ = CloseHandle(h);
        alive
    }
}
fn current(l: char) -> Option<Mounted> {
    LIVE.lock()
        .ok()?
        .iter()
        .find(|m| m.p.letter == l && running(m.s.pid) && !ftp::free(l))
        .cloned()
}
pub(crate) fn label(l: char) -> Option<String> {
    current(l).map(|m| m.p.name)
}
pub(crate) fn badge(l: char) -> &'static str {
    let Ok(list) = LIVE.try_lock() else {
        return "☁";
    };
    match list
        .iter()
        .find(|m| m.p.letter == l)
        .map(|m| m.p.kind.as_str())
    {
        Some("drive") => "G",
        Some("yandex") => "Я",
        Some("mailru") => "@",
        Some("onedrive") => "1",
        Some("dropbox") => "D",
        Some("box") => "B",
        Some("pcloud") => "p",
        Some("mega") => "M",
        Some("webdav") => "W",
        Some("sftp") => "S",
        Some("s3") => "S3",
        Some("protondrive") => "P",
        _ => "☁",
    }
}
fn register(m: Mounted) {
    let mut list = LIVE.lock().unwrap();
    list.retain(|x| x.dir != m.dir && x.p.letter != m.p.letter);
    list.push(m);
    drop(list);
    crate::listing::clear_drive_cache();
}
fn root(l: char) -> PathBuf {
    PathBuf::from(format!("{l}:\\"))
}
fn rate(n: u32) -> String {
    if n == 0 {
        "off".into()
    } else {
        format!("{n}M")
    }
}
fn driver() -> Result<()> {
    if !["ProgramFiles(x86)", "ProgramFiles"]
        .into_iter()
        .filter_map(std::env::var_os)
        .any(|base| {
            PathBuf::from(base)
                .join(r"WinFsp\bin\winfsp-x64.dll")
                .is_file()
        })
    {
        return Err(t(
            "Установите WinFsp через winget install WinFsp.WinFsp",
            "Install WinFsp with winget install WinFsp.WinFsp",
        )
        .into());
    }
    Ok(())
}
fn mount(dir: &Path, p: &Profile) -> Result<PathBuf> {
    p.validate()?;
    driver()?;
    if !ftp::free(p.letter)
        || LIVE
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.dir == dir && running(m.s.pid))
    {
        return Err(t(
            "Диск уже подключён или буква занята",
            "Drive already mounted or letter in use",
        )
        .into());
    }
    let source = p.source();
    run(
        client(dir)?.args([
            "lsf",
            &source,
            "--max-depth=1",
            "--dirs-only",
            "--retries=1",
            "--contimeout=8s",
            "--timeout=15s",
        ]),
        45,
    )?;
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(err)?
        .local_addr()
        .map_err(err)?
        .port();
    let mut s = Session {
        pid: 0,
        port,
        pass: secret()?,
    };
    let mut c = client(dir)?;
    c.env("RCLONE_RC_USER", "rx")
        .env("RCLONE_RC_PASS", &s.pass)
        .env("GOMEMLIMIT", "48MiB")
        .args([
            "mount",
            &source,
            &format!("{}:", p.letter),
            "--network-mode",
            "--volname",
            &p.name,
            "--rc",
            "--rc-addr",
            &s.address(),
            "--vfs-cache-mode=writes",
            "--vfs-write-back=2s",
            "--vfs-cache-max-age=15m",
            "--vfs-cache-max-size",
            &format!("{}M", p.cache),
            "--buffer-size=1M",
            "--transfers=1",
            "--checkers=2",
            "--dir-cache-time=1m",
            "--bwlimit",
            &format!("{}:{}", rate(p.up), rate(p.down)),
            "--cache-dir",
        ])
        .arg(dir.join("cache"));
    if p.readonly {
        c.arg("--read-only");
    }
    if !ftp::free(p.letter) {
        return Err("Drive busy".into());
    }
    let mut child = c.spawn().map_err(err)?;
    s.pid = child.id();
    let result = (|| -> Result<()> {
        fs::write(
            dir.join("session.bin"),
            protect(&serde_json::to_vec(&s).map_err(err)?, true)?,
        )
        .map_err(err)?;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(30) {
            if child.try_wait().map_err(err)?.is_some() {
                break;
            }
            if !ftp::free(p.letter) && s.check().is_ok() {
                return Ok(());
            }
            sleep(Duration::from_millis(200));
        }
        Err(t(
            "Диск не появился. Проверьте WinFsp и букву диска.",
            "Mount failed. Check WinFsp and drive letter.",
        )
        .into())
    })();
    if let Err(e) = result {
        if matches!(child.try_wait(), Ok(None)) {
            if s.check().is_ok() {
                let _ = s.rc("core/quit");
            } else if ftp::free(p.letter) {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        return Err(e);
    }
    register(Mounted {
        dir: dir.into(),
        p: p.clone(),
        s,
    });
    Ok(root(p.letter))
}
fn restore(dir: &Path, p: &Profile) -> Result<()> {
    if !ftp::free(p.letter) {
        let s: Session = serde_json::from_slice(&protect(
            &fs::read(dir.join("session.bin")).map_err(err)?,
            false,
        )?)
        .map_err(err)?;
        if !running(s.pid) {
            return Err("Session expired".into());
        }
        s.check()?;
        register(Mounted {
            dir: dir.into(),
            p: p.clone(),
            s,
        });
    } else if p.auto {
        mount(dir, p)?;
    }
    Ok(())
}
pub(crate) fn startup(hwnd: HWND) {
    let Ok(base) = base() else { return };
    if !base.is_dir() {
        return;
    }
    let raw = hwnd.0 as isize;
    std::thread::spawn(move || {
        let mut pending = Vec::new();
        for attempt in 0..2 {
            if attempt == 1 {
                if pending.is_empty() {
                    break;
                }
                // Network may be unavailable immediately after Windows logon.
                sleep(Duration::from_secs(30));
            }
            let _lock = BUSY.lock().unwrap();
            for (dir, p) in profiles(&base) {
                if attempt == 1 && (!pending.contains(&dir) || !p.auto || !ftp::free(p.letter)) {
                    continue;
                }
                if restore(&dir, &p).is_err() {
                    if p.auto && ftp::free(p.letter) {
                        pending.push(dir)
                    }
                } else if current(p.letter).is_some() {
                    unsafe {
                        let _ = PostMessageW(
                            HWND(raw as _),
                            WM_DEVICECHANGE,
                            WPARAM(0x8000),
                            LPARAM(0),
                        );
                    }
                }
            }
        }
    });
}
pub(crate) fn destination(
    path: &Path,
) -> Option<impl Fn(Option<&crate::ops::FileOpProgress>) -> Result<()>> {
    let m = current(crate::listing::extract_drive_letter(path)?)?;
    Some(move |prog: Option<&crate::ops::FileOpProgress>| {
        let start = Instant::now();
        m.s.check()?;
        loop {
            if prog.is_some_and(|p| p.is_cancelled()) {
                return Err(t("Отменено", "Cancelled").into());
            }
            let v = m.s.rc("vfs/stats")?;
            if idle(&v) && clean_cache(&m.dir) {
                return Ok(());
            }
            if v["diskCache"]["erroredFiles"] != 0 || start.elapsed() > Duration::from_secs(3600) {
                return Err(t(
                    "Облако не подтвердило запись. Исходник сохранён.",
                    "Cloud write unconfirmed. Source retained.",
                )
                .into());
            }
            sleep(Duration::from_secs(2));
        }
    })
}
pub(crate) fn shareable(path: &Path) -> bool {
    crate::listing::extract_drive_letter(path)
        .and_then(current)
        .is_some_and(|m| {
            !m.p.readonly
                && path.parent().is_some()
                && matches!(
                    m.p.kind.as_str(),
                    "drive"
                        | "onedrive"
                        | "dropbox"
                        | "box"
                        | "yandex"
                        | "pcloud"
                        | "mailru"
                        | "mega"
                )
        })
}
pub(super) fn link(h: HWND, path: &Path) -> Reply {
    let result = (|| -> Result<Reply> {
        if !shareable(path) {
            return Err("Rust Cloud".into());
        }
        let m = crate::listing::extract_drive_letter(path)
            .and_then(current)
            .ok_or("Rust Cloud")?;
        let rel = path.strip_prefix(root(m.p.letter)).map_err(err)?;
        if !rel
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            return Err("Invalid path".into());
        }
        if unsafe {
            MessageBoxW(h,&HSTRING::from(format!("{}\n\n{}",path.display(),t("Создать публичную ссылку? Любой, у кого она есть, сможет открыть этот объект.","Create a public link? Anyone with it may access this item."))),windows::core::w!("Rust Cloud"),MB_YESNO|MB_DEFBUTTON2|MB_ICONWARNING)
        } != IDYES
        {
            return Ok(Reply::Cancel);
        }
        m.s.check()?;
        if !idle(&m.s.rc("vfs/stats")?) || !clean_cache(&m.dir) {
            return Err(t("Дождитесь окончания записи", "Wait for uploads").into());
        }
        let remote = format!(
            "{}{}",
            m.p.source(),
            rel.to_string_lossy().replace('\\', "/")
        );
        let data = run(client(&m.dir)?.args(["link", &remote]), 60)?;
        let url = String::from_utf8(data).map_err(err)?;
        if !url.trim().starts_with("https://") {
            return Err(t("Ссылка недоступна", "No link available").into());
        }
        Ok(Reply::CloudLink(url.trim().into()))
    })();
    result.unwrap_or_else(Reply::Error)
}
fn clean_cache(dir: &Path) -> bool {
    let mut stack = vec![dir.join("cache").join("vfsMeta")];
    while let Some(folder) = stack.pop() {
        let files = match fs::read_dir(folder) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            _ => return false,
        };
        for file in files {
            let Ok(file) = file else { return false };
            let Ok(ty) = file.file_type() else {
                return false;
            };
            if ty.is_dir() {
                stack.push(file.path());
                continue;
            }
            if !ty.is_file() {
                return false;
            }
            let Some(data) = fs::read(file.path())
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            else {
                return false;
            };
            if data["Dirty"] != false {
                return false;
            }
        }
    }
    true
}
fn idle(v: &serde_json::Value) -> bool {
    let disk = &v["diskCache"];
    ["uploadsInProgress", "uploadsQueued", "erroredFiles"]
        .iter()
        .all(|k| disk[*k] == 0)
        && v["inUse"].as_u64().is_some_and(|n| n <= 1)
}
pub(super) fn disconnect(l: char) -> Result<()> {
    let _lock = BUSY.lock().unwrap();
    let m = current(l).ok_or("Rust Cloud")?;
    m.s.check()?;
    if !idle(&m.s.rc("vfs/stats")?)
        || !clean_cache(&m.dir)
        || m.s.rc("core/stats")?["transferring"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    {
        return Err(t("Есть открытые файлы, ошибки или незавершённые загрузки. Закройте файлы и проверьте очередь.","Open files, errors or pending uploads. Close files and check the queue.").into());
    }
    m.s.rc("core/quit")?;
    for _ in 0..60 {
        sleep(Duration::from_millis(100));
        if ftp::free(l) {
            LIVE.lock().unwrap().retain(|x| x.s.pid != m.s.pid);
            let _ = fs::remove_file(m.dir.join("session.bin"));
            return Ok(());
        }
    }
    Err(t("Диск ещё занят", "Drive is still busy").into())
}
