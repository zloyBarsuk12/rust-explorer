//! FTP drives. Only signal consoles we created ourselves.
mod profile;
pub(crate) use profile::startup;
const SAVE: i32 = 120;
const AUTO: i32 = 121;
const PROFILES: i32 = 122;
const FORGET: i32 = 123;
use super::{t, Reply};
use std::{
    io::Write,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::Mutex,
    thread::sleep,
    time::{Duration, Instant},
};
use windows::{
    core::HSTRING,
    Win32::{
        Foundation::*,
        Storage::FileSystem::GetLogicalDrives,
        System::{Console::*, Threading::CREATE_NO_WINDOW},
        UI::WindowsAndMessaging::*,
    },
};
type Result<T> = std::result::Result<T, String>;
static MOUNTS: Mutex<Vec<(char, Child, String)>> = Mutex::new(Vec::new());
static CLOSING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn drives() -> u32 {
    unsafe { GetLogicalDrives() }
}
pub(super) fn free(letter: char) -> bool {
    let mask = drives();
    mask != 0 && ('D'..='Z').contains(&letter) && mask & (1 << (letter as u32 - 'A' as u32)) == 0
}
pub(super) fn tool() -> Result<PathBuf> {
    let roots = [
        ("ProgramFiles", r"rclone\rclone.exe"),
        ("ProgramFiles", r"WinGet\Links\rclone.exe"),
        ("LOCALAPPDATA", r"Microsoft\WinGet\Links\rclone.exe"),
    ];
    roots
        .into_iter()
        .filter_map(|(key, suffix)| Some(PathBuf::from(std::env::var_os(key)?).join(suffix)))
        .find(|p| p.is_file())
        .ok_or_else(|| {
            t(
                "Установите rclone через winget install Rclone.Rclone",
                "Install rclone using winget install Rclone.Rclone",
            )
            .into()
        })
}
fn command() -> Result<Command> {
    let mut c = Command::new(tool()?);
    c.creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(if cfg!(test) {
            Stdio::inherit()
        } else {
            Stdio::null()
        });
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("RCLONE_")
        {
            c.env_remove(name);
        }
    }
    c.args(["--config=", "--ask-password=false"]);
    Ok(c)
}
fn obscure(password: &str) -> Result<String> {
    if password.is_empty() {
        return Ok(String::new());
    }
    let mut c = command()?
        .args(["obscure", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(err)?;
    let sent = c.stdin.take().unwrap().write_all(password.as_bytes());
    let out = c.wait_with_output().map_err(err)?;
    sent.map_err(err)?;
    if !out.status.success() || out.stdout.is_empty() {
        return Err(t("Ошибка обработки пароля", "Password processing failed").into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}
fn err(e: std::io::Error) -> String {
    e.to_string()
}
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Settings {
    host: String,
    port: u16,
    user: String,
    password: String,
    letter: char,
    mode: usize,
    readonly: bool,
    pasv: bool,
    ca: String,
}
fn saved_cert(host: &str, port: u16) -> Option<PathBuf> {
    // Scoped to the exact endpoint. Never add anything to Windows' trusted roots.
    let ip = host.parse::<std::net::Ipv4Addr>().ok()?;
    let p = PathBuf::from(crate::lang::base()?)
        .join("rust-explorer")
        .join("ftp-certs")
        .join(format!("{ip}-{port}.pem"));
    p.is_file().then_some(p)
}
impl Settings {
    fn alias_key(&self) -> String {
        crate::ops::sha256_bytes_hex(
            format!(
                "ftp\0{}\0{}\0{}\0{}",
                self.mode,
                self.host.to_lowercase(),
                self.port,
                self.user
            )
            .as_bytes(),
        )
    }
    fn validate(&self) -> Result<()> {
        if self.host.is_empty()
            || self.host.len() > 253
            || !(self.host.parse::<std::net::IpAddr>().is_ok()
                || self
                    .host
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_')))
            || self.port == 0
            || self.user.is_empty()
            || self.user.contains(['\r', '\n'])
            || self.password.contains(['\r', '\n'])
            || self.mode > 2
        {
            return Err(t(
                "Проверьте имя сервера без протокола и пути, порт и пользователя",
                "Check server name without scheme or path, port and user",
            )
            .into());
        }
        if !free(self.letter) {
            return Err(t("Буква диска занята", "Drive letter in use").into());
        }
        Ok(())
    }
    fn client(&self, pass: &str) -> Result<Command> {
        let mut c = command()?;
        let cert = if self.ca.is_empty() {
            saved_cert(&self.host, self.port)
        } else {
            Some(PathBuf::from(&self.ca))
        };
        if let Some(path) = cert.filter(|_| self.mode != 2) {
            if !path.is_absolute() || !path.is_file() {
                return Err(t(
                    "Укажите полный путь к сертификату PEM",
                    "Specify the absolute PEM file path",
                )
                .into());
            }
            c.arg("--ca-cert").arg(path);
        }
        c.env(
            "RCLONE_CONFIG_RX_DISABLE_EPSV",
            if self.pasv { "true" } else { "false" },
        )
        .env("RCLONE_CONFIG_RX_TYPE", "ftp")
        .env("RCLONE_CONFIG_RX_HOST", &self.host)
        .env("RCLONE_CONFIG_RX_USER", &self.user)
        .env("RCLONE_CONFIG_RX_PORT", self.port.to_string())
        .env("RCLONE_CONFIG_RX_PASS", pass)
        .env(
            "RCLONE_CONFIG_RX_EXPLICIT_TLS",
            if self.mode == 0 { "true" } else { "false" },
        )
        .env(
            "RCLONE_CONFIG_RX_TLS",
            if self.mode == 1 { "true" } else { "false" },
        )
        .args(["--contimeout=8s", "--retries=1", "--low-level-retries=1"]);
        Ok(c)
    }
}
static ACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
unsafe extern "system" fn ignore_stop(event: u32) -> BOOL {
    if event == CTRL_C_EVENT {
        ACK.store(true, std::sync::atomic::Ordering::Release);
        return BOOL(1);
    }
    BOOL(0)
}
fn stop(child: &mut Child) -> Result<()> {
    if child.try_wait().map_err(err)?.is_some() {
        return Ok(());
    }
    unsafe {
        AttachConsole(child.id()).map_err(|e| e.to_string())?;
        ACK.store(false, std::sync::atomic::Ordering::Release);
        let r = SetConsoleCtrlHandler(Some(ignore_stop), true)
            .and_then(|_| GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0));
        // Ctrl+C goes to both processes asynchronously. Do not detach until
        // our own handler has consumed it, or Windows restores the default handler.
        if r.is_ok() {
            let start = Instant::now();
            while !ACK.load(std::sync::atomic::Ordering::Acquire)
                && start.elapsed() < Duration::from_secs(2)
            {
                sleep(Duration::from_millis(5));
            }
        }
        let _ = FreeConsole();
        r.map_err(|e| e.to_string())?;
    }
    Ok(())
}
pub(crate) fn shutdown() {
    CLOSING.store(true, std::sync::atomic::Ordering::Release);
    if let Ok(mut list) = MOUNTS.lock() {
        for (_, child, _) in list.iter_mut() {
            let _ = stop(child);
        }
    }
}
fn connect(s: Settings) -> Result<PathBuf> {
    s.validate()?;
    let pass = obscure(&s.password)?;
    let mut probe = s
        .client(&pass)?
        .args(["lsf", "rx:", "--max-depth=1", "--timeout=12s"])
        .stderr(Stdio::piped())
        .spawn()
        .map_err(err)?;
    let mut pipe = probe.stderr.take().unwrap();
    // Drain in parallel. Never show or persist remote error strings or credentials.
    let diagnostic = std::thread::spawn(move || {
        use std::io::Read;
        let mut b = [0; 8192];
        let mut n = 0;
        while n < b.len() {
            match pipe.read(&mut b[n..]) {
                Ok(0) | Err(_) => break,
                Ok(count) => n += count,
            }
        }
        let _ = std::io::copy(&mut pipe, &mut std::io::sink());
        let msg = String::from_utf8_lossy(&b[..n]).to_ascii_lowercase();

        if msg.contains("x509:") || msg.contains("certificate") {
            Some(t(
                "Сертификат FTPS не прошёл проверку. Сверьте адрес и доверенный сертификат PEM.",
                "FTPS certificate rejected. Check host and trusted PEM file.",
            ))
        } else if msg.contains("530 ") {
            Some(t(
                "FTP отклонил логин или пароль",
                "FTP rejected credentials",
            ))
        } else {
            None
        }
    });
    let start = Instant::now();
    loop {
        if let Some(status) = probe.try_wait().map_err(err)? {
            if !status.success() {
                if let Ok(Some(message)) = diagnostic.join() {
                    return Err(message.into());
                }
                return Err(t(
                    "Сервер не открыл каталог. Проверьте адрес, порт, TLS и данные входа",
                    "Cannot list folder. Check server, port, TLS and credentials",
                )
                .into());
            }
            break;
        }
        if start.elapsed() > Duration::from_secs(30)
            || CLOSING.load(std::sync::atomic::Ordering::Acquire)
        {
            let _ = probe.kill();
            let _ = probe.wait();
            return Err(t("Сервер не ответил вовремя", "Server timed out").into());
        }
        sleep(Duration::from_millis(100));
    }
    s.validate()?;
    let mut cmd = s.client(&pass)?;
    let drive = format!("{}:", s.letter);
    cmd.args([
        "mount",
        "rx:",
        &drive,
        "--network-mode",
        "--dir-cache-time=15s",
        "--vfs-cache-mode=off",
        "--volname",
        &format!("Rust FTP {}", s.letter),
        "--timeout=1m",
    ]);
    if s.readonly {
        cmd.arg("--read-only");
    }
    let mut child = cmd.spawn().map_err(err)?;
    drop(cmd);
    let root = PathBuf::from(format!("{drive}\\"));
    let start = Instant::now();
    loop {
        if child.try_wait().map_err(err)?.is_some() {
            return Err(t(
                "Не удалось создать диск. Проверьте WinFsp и букву диска",
                "Cannot mount. Check WinFsp and drive letter",
            )
            .into());
        }
        if !free(s.letter) && root.is_dir() {
            sleep(Duration::from_millis(250));
            if child.try_wait().map_err(err)?.is_some() {
                return Err(t("Диск недоступен", "Drive unavailable").into());
            }
            let mut list = MOUNTS.lock().unwrap();
            if CLOSING.load(std::sync::atomic::Ordering::Acquire) {
                let _ = stop(&mut child);
                return Err("Closing".into());
            }
            list.push((s.letter, child, s.alias_key()));
            return Ok(root);
        }
        if start.elapsed() > Duration::from_secs(15) {
            let _ = stop(&mut child);
            return Err(t(
                "Диск не появился. Проверьте WinFsp",
                "Mount timed out. Check WinFsp",
            )
            .into());
        }
        sleep(Duration::from_millis(100));
    }
}
pub(crate) fn managed(path: &std::path::Path) -> bool {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let (Prefix::Disk(disk) | Prefix::VerbatimDisk(disk)) = prefix.kind() else {
        return false;
    };
    let mut list = MOUNTS.lock().unwrap();
    list.retain_mut(|(_, child, _)| matches!(child.try_wait(), Ok(None)));
    list.iter()
        .any(|(l, _, _)| *l == disk.to_ascii_uppercase() as char)
}
pub(super) fn alias_key(letter: char) -> Option<String> {
    let mut list = MOUNTS.lock().ok()?;
    list.iter_mut().find_map(|(l, child, key)| {
        (*l == letter && matches!(child.try_wait(), Ok(None))).then(|| key.clone())
    })
}
pub(super) fn disconnect(letter: char) -> Result<()> {
    let mut list = MOUNTS.lock().unwrap();
    let i = list
        .iter()
        .position(|(l, _, _)| *l == letter)
        .ok_or_else(|| t("Нет FTP-диска", "No FTP drive").to_owned())?;
    let child = &mut list[i].1;
    stop(child)?;
    let start = Instant::now();
    while child.try_wait().map_err(err)?.is_none() {
        if start.elapsed() > Duration::from_secs(6) {
            return Err(t(
                "Завершите операции с диском и повторите",
                "Close files on this drive and retry",
            )
            .into());
        }
        sleep(Duration::from_millis(100));
    }
    let (_, _, key) = list.swap_remove(i);
    drop(list);
    profile::disable(letter, &key)
}

const HOST: i32 = 100;
const PORT: i32 = 101;
const MODE: i32 = 102;
const USER: i32 = 103;
const PASSWORD: i32 = 104;
const DRIVE: i32 = 105;
const READONLY: i32 = 106;
const PASSIVE: i32 = 107;
const CERT: i32 = 108;
const PICK: i32 = 109;
unsafe fn choose_ca(h: HWND) -> windows::core::Result<()> {
    use windows::Win32::{System::Com::*, UI::Shell::*};
    let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
    d.SetOptions(
        d.GetOptions()?
            | FOS_DONTADDTORECENT
            | FOS_FORCEFILESYSTEM
            | FOS_NOCHANGEDIR
            | FOS_FILEMUSTEXIST,
    )?;
    d.SetTitle(&HSTRING::from(t(
        "Доверенный сертификат FTPS (PEM)",
        "Trusted FTPS certificate (PEM)",
    )))?;
    d.Show(h)?;
    let p = d.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
    let result = SetDlgItemTextW(h, CERT, p);
    CoTaskMemFree(Some(p.0.cast()));
    result
}
struct Form {
    remove: bool,
    letters: Vec<char>,
    value: Option<Settings>,
    saved: Vec<char>,
    save: bool,
    auto: bool,
}
fn template(remove: bool) -> Vec<u32> {
    // Standard DLGTEMPLATE in dialog units, so Windows scales the Segoe UI font and fields together.
    let mut words = vec![
        0x08c0,
        0x80c8,
        0,
        0,
        0,
        0,
        0,
        290,
        if remove { 119 } else { 327 },
        0,
        0,
    ];
    let mut string = |s: &str| words.extend(s.encode_utf16().chain([0]));
    string(if remove {
        t("Отключить FTP-диск", "Disconnect FTP drive")
    } else {
        t("Подключить FTP-диск", "Connect FTP drive")
    });
    words.push(10);
    words.extend("Segoe UI".encode_utf16().chain([0]));
    let mut item = |cls: u16, id: i32, text: &str, style: u32, x: u16, y: u16, w: u16, h: u16| {
        if words.len() % 2 == 1 {
            words.push(0)
        }
        words[4] += 1;
        let s = 0x50000000 | style;
        words.extend([
            s as u16,
            (s >> 16) as u16,
            0,
            0,
            x,
            y,
            w,
            h,
            id as u16,
            0xffff,
            cls,
        ]);
        words.extend(text.encode_utf16().chain([0, 0]));
    };
    let label = 0x82;
    let edit = 0x81;
    let combo = 0x85;
    let button = 0x80;
    let input = 0x00810080;
    let dropdown = 0x00210003;
    if !remove {
        item(label, -1, t("Сервер", "Server"), 0, 12, 10, 190, 12);
        item(label, -1, t("Порт", "Port"), 0, 216, 10, 60, 12);
        item(edit, HOST, "", input, 12, 24, 196, 17);
        item(edit, PORT, "21", input | 0x2000, 216, 24, 62, 17);
        item(label, -1, t("Протокол", "Protocol"), 0, 12, 48, 190, 12);
        item(combo, MODE, "", dropdown, 12, 62, 196, 88);
        item(label, -1, t("Логин", "Username"), 0, 12, 87, 120, 12);
        item(label, -1, t("Пароль", "Password"), 0, 148, 87, 130, 12);
        item(edit, USER, "", input, 12, 101, 128, 17);
        item(edit, PASSWORD, "", input | 0x20, 148, 101, 130, 17);
        item(
            button,
            READONLY,
            t("Только чтение", "Read only"),
            0x10003,
            184,
            126,
            96,
            15,
        );
        item(combo, PASSIVE, "", dropdown, 12, 126, 164, 64);
        item(
            label,
            -1,
            t(
                "Доверенный сертификат PEM · необязательно",
                "Trusted certificate (PEM) · optional",
            ),
            0,
            12,
            152,
            266,
            12,
        );
        item(edit, CERT, "", input, 12, 166, 224, 17);
        item(button, PICK, "…", 0x10000, 240, 165, 38, 19);
        item(combo, PROFILES, "", dropdown, 12, 190, 185, 108);
        item(
            button,
            FORGET,
            t("Забыть", "Forget"),
            0x10000,
            201,
            189,
            77,
            19,
        );
        item(
            button,
            SAVE,
            t(
                "Сохранить профиль и пароль в Windows (DPAPI)",
                "Save profile and password with Windows DPAPI",
            ),
            0x10003,
            12,
            212,
            266,
            16,
        );
        item(
            button,
            AUTO,
            t(
                "Подключать при запуске Rust Explorer",
                "Reconnect when Rust Explorer starts",
            ),
            0x10003,
            12,
            230,
            266,
            16,
        );
        item(label,-1,t("Для сохранённого профиля оставьте пароль пустым. При смене сервера, логина, TLS или сертификата введите пароль заново.","Leave password empty to reuse it. Re-enter it if changing server, user, TLS or certificate."),0,12,252,266,40);
    } else {
        item(
            label,
            -1,
            t(
                "Закройте файлы и дождитесь завершения копирования перед отключением.",
                "Close files and let transfers finish before disconnecting.",
            ),
            0,
            12,
            43,
            265,
            36,
        );
    }
    let y = if remove { 14 } else { 62 };
    let x = if remove { 98 } else { 216 };
    item(
        label,
        -1,
        t("Диск", "Drive"),
        0,
        if remove { 12 } else { x },
        if remove { 16 } else { 48 },
        62,
        12,
    );
    item(
        combo,
        DRIVE,
        "",
        dropdown,
        x,
        y,
        if remove { 180 } else { 62 },
        130,
    );
    let bottom = if remove { 86 } else { 294 };
    item(
        button,
        1,
        if remove {
            t("Отключить", "Disconnect")
        } else {
            t("Подключить", "Connect")
        },
        0x10001,
        98,
        bottom,
        92,
        21,
    );
    item(
        button,
        2,
        t("Отмена", "Cancel"),
        0x10000,
        198,
        bottom,
        80,
        21,
    );
    if words.len() % 2 == 1 {
        words.push(0)
    }
    words
        .chunks_exact(2)
        .map(|p| p[0] as u32 | ((p[1] as u32) << 16))
        .collect()
}
pub(super) unsafe fn text(h: HWND, id: i32) -> String {
    let mut buf = [0u16; 1025];
    let len = GetDlgItemTextW(h, id, &mut buf) as usize;
    String::from_utf16_lossy(&buf[..len])
}
pub(super) unsafe fn add(h: HWND, id: i32, s: &str) {
    let label = HSTRING::from(s);
    SendDlgItemMessageW(
        h,
        id,
        CB_ADDSTRING,
        WPARAM(0),
        LPARAM(label.as_ptr() as isize),
    );
}
unsafe fn warn(h: HWND, s: &str) {
    MessageBoxW(
        h,
        &HSTRING::from(s),
        windows::core::w!("Rust Explorer  ·  FTP"),
        MB_OK | MB_ICONWARNING,
    );
}
unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        SetWindowLongPtrW(h, GWLP_USERDATA, lp.0);
        let form = &mut *(lp.0 as *mut Form);
        for letter in &form.letters {
            add(h, DRIVE, &format!("{letter}:"));
        }
        SendDlgItemMessageW(h, DRIVE, CB_SETCURSEL, WPARAM(0), LPARAM(0));
        if !form.remove {
            for id in [SAVE, AUTO] {
                SendDlgItemMessageW(h, id, BM_SETCHECK, WPARAM(1), LPARAM(0));
            }
            add(h, PROFILES, t("Новое подключение", "New connection"));
            for l in ('D'..='Z').filter(|&l| profile::exists(l)) {
                form.saved.push(l);
                let label = profile::load(l)
                    .map(|p| format!("{l}:  {}:{}", p.settings.host, p.settings.port))
                    .unwrap_or_else(|_| format!("FTP / FTPS ({l}:)"));
                add(h, PROFILES, &label);
            }
            SendDlgItemMessageW(h, PROFILES, CB_SETCURSEL, WPARAM(0), LPARAM(0));
            for s in [
                t("FTPS · явный TLS", "FTPS · explicit TLS"),
                t("FTPS · неявный TLS", "FTPS · implicit TLS"),
                t("FTP · без шифрования", "FTP · unencrypted"),
            ] {
                add(h, MODE, s);
            }
            add(
                h,
                PASSIVE,
                t("Пассивный · авто (EPSV/PASV)", "Passive · auto (EPSV/PASV)"),
            );
            add(
                h,
                PASSIVE,
                t("Пассивный · только PASV", "Passive · PASV only"),
            );
            SendDlgItemMessageW(h, PASSIVE, CB_SETCURSEL, WPARAM(0), LPARAM(0));
            SendDlgItemMessageW(h, MODE, CB_SETCURSEL, WPARAM(0), LPARAM(0));
            for (id, n) in [(PORT, 5), (HOST, 253), (USER, 255), (PASSWORD, 1024)] {
                SendDlgItemMessageW(h, id, 0xc5, WPARAM(n), LPARAM(0));
            }
        }
        return 1;
    }
    if msg != WM_COMMAND {
        return 0;
    }
    let id = wp.0 as u16 as i32;
    if id == PICK {
        let _ = choose_ca(h);
        return 1;
    }
    if id == 2 {
        let _ = EndDialog(h, 0);
        return 1;
    }
    let selected = |id| SendDlgItemMessageW(h, id, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
    let check = |id, on: bool| {
        SendDlgItemMessageW(h, id, BM_SETCHECK, WPARAM(on as usize), LPARAM(0));
    };
    let checked = |id| SendDlgItemMessageW(h, id, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == 1;
    if id == AUTO && checked(AUTO) {
        check(SAVE, true);
    }
    if id == SAVE && !checked(SAVE) {
        check(AUTO, false);
    }
    if id == FORGET || (id == PROFILES && wp.0 >> 16 == 1) {
        let ptr = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut Form;
        if ptr.is_null() {
            return 0;
        }
        let idx = selected(PROFILES);
        let letter = idx
            .checked_sub(1)
            .and_then(|i| (*ptr).saved.as_slice().get(i).copied());
        if id == FORGET {
            let Some(l) = letter else { return 1 };
            if MessageBoxW(
                h,
                &HSTRING::from(format!(
                    "{} {l}:?",
                    t(
                        "Удалить сохранённый профиль и пароль диска",
                        "Forget profile and password for drive"
                    )
                )),
                windows::core::w!("FTP"),
                MB_YESNO | MB_DEFBUTTON2,
            ) != IDYES
            {
                return 1;
            }
            if let Err(e) = profile::forget(l) {
                warn(h, &e);
                return 1;
            }
            (*ptr).saved.remove(idx - 1);
            SendDlgItemMessageW(h, PROFILES, CB_DELETESTRING, WPARAM(idx), LPARAM(0));
            SendDlgItemMessageW(h, PROFILES, CB_SETCURSEL, WPARAM(0), LPARAM(0));
        }
        let p = letter
            .filter(|_| id != FORGET)
            .and_then(|l| profile::load(l).ok());
        if id != FORGET && letter.is_some() && p.is_none() {
            warn(
                h,
                t("Не удалось расшифровать профиль", "Cannot decrypt profile"),
            );
        }
        let s = p.as_ref().map(|p| &p.settings);
        for (field, val) in [
            (HOST, s.map(|s| s.host.as_str()).unwrap_or("")),
            (USER, s.map(|s| s.user.as_str()).unwrap_or("")),
            (PASSWORD, ""),
            (CERT, s.map(|s| s.ca.as_str()).unwrap_or("")),
        ] {
            let _ = SetDlgItemTextW(h, field, &HSTRING::from(val));
        }
        let _ = SetDlgItemTextW(
            h,
            PORT,
            &HSTRING::from(s.map_or(21, |s| s.port).to_string()),
        );
        let drive = s
            .and_then(|s| (*ptr).letters.iter().position(|l| *l == s.letter))
            .unwrap_or(0);
        for (field, val) in [
            (MODE, s.map_or(0, |s| s.mode)),
            (PASSIVE, s.map_or(0, |s| s.pasv as usize)),
            (DRIVE, drive),
        ] {
            SendDlgItemMessageW(h, field, CB_SETCURSEL, WPARAM(val), LPARAM(0));
        }
        if s.is_some_and(|s| !(*ptr).letters.contains(&s.letter)) {
            SendDlgItemMessageW(h, DRIVE, CB_SETCURSEL, WPARAM(usize::MAX), LPARAM(0));
            warn(
                h,
                t(
                    "Сохранённая буква занята. Выберите другую вручную.",
                    "Saved drive letter is busy. Select another one manually.",
                ),
            );
        }
        check(READONLY, s.is_some_and(|s| s.readonly));
        check(
            SAVE,
            idx == 0
                || id == FORGET
                || s.is_some_and(|s| (*ptr).letters.as_slice().get(drive) == Some(&s.letter)),
        );
        check(AUTO, checked(SAVE) && p.is_none_or(|p| p.auto));
        return 1;
    }
    if id == MODE && wp.0 >> 16 == 1 {
        // Plain FTP sends credentials in clear text. Reconnection requires opt-in.
        if selected(MODE) == 2 {
            check(AUTO, false);
        }
        if matches!(text(h, PORT).as_str(), "21" | "990" | "") {
            let _ = SetDlgItemTextW(
                h,
                PORT,
                &HSTRING::from(if selected(MODE) == 1 { "990" } else { "21" }),
            );
        }
        return 1;
    }
    if id != 1 {
        return 0;
    }
    let ptr = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut Form;
    if ptr.is_null() {
        return 0;
    }
    let Some(&letter) = (*ptr).letters.as_slice().get(selected(DRIVE)) else {
        return 1;
    };
    if !(*ptr).remove {
        let mut s = Settings {
            host: text(h, HOST).trim().to_owned(),
            port: text(h, PORT).parse().unwrap_or(0),
            user: text(h, USER),
            password: text(h, PASSWORD),
            letter,
            mode: selected(MODE),
            pasv: selected(PASSIVE) == 1,
            ca: text(h, CERT).trim().trim_matches('"').to_owned(),
            readonly: SendDlgItemMessageW(h, READONLY, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == 1,
        };
        if let Err(e) = s.validate() {
            warn(h, &e);
            return 1;
        }
        let source = selected(PROFILES)
            .checked_sub(1)
            .and_then(|i| (*ptr).saved.as_slice().get(i).copied());
        if let Some(l) = source.filter(|_| s.password.is_empty()) {
            match profile::load(l) {
                Ok(p) if profile::same_target(&p.settings, &s) => s.password = p.settings.password,
                _ => {
                    warn(
                        h,
                        t(
                            "Введите пароль для изменённого подключения",
                            "Enter password for the modified connection",
                        ),
                    );
                    return 1;
                }
            }
        }
        (*ptr).save = checked(SAVE);
        (*ptr).auto = checked(AUTO) && checked(SAVE);
        if checked(SAVE)
            && profile::exists(letter)
            && source != Some(letter)
            && MessageBoxW(
                h,
                &HSTRING::from(format!(
                    "{} {letter}:?",
                    t(
                        "Заменить сохранённый профиль диска",
                        "Replace saved profile for drive"
                    )
                )),
                windows::core::w!("FTP"),
                MB_YESNO | MB_DEFBUTTON2,
            ) != IDYES
        {
            return 1;
        }
        if s.mode == 2
            && MessageBoxW(
                h,
                &HSTRING::from(t(
                    "FTP передаёт логин, пароль и файлы без шифрования. Продолжить?",
                    "FTP sends credentials and files without encryption. Continue?",
                )),
                windows::core::w!("FTP"),
                MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
            ) != IDYES
        {
            return 1;
        }
        (*ptr).value = Some(s);
    }
    let _ = EndDialog(h, letter as isize);
    1
}
pub(super) fn dialog(h: HWND, remove: bool) -> Reply {
    let letters = if remove {
        let mut list = MOUNTS.lock().unwrap();
        list.retain_mut(|(_, child, _)| matches!(child.try_wait(), Ok(None)));
        list.iter().map(|(l, _, _)| *l).collect::<Vec<_>>()
    } else {
        let driver = ["ProgramFiles(x86)", "ProgramFiles"]
            .into_iter()
            .filter_map(std::env::var_os)
            .any(|base| {
                PathBuf::from(base)
                    .join(r"WinFsp\bin\winfsp-x64.dll")
                    .is_file()
            });
        if !driver {
            unsafe {
                warn(h,t("Для FTP-диска нужен WinFsp. Установите его командой winget install WinFsp.WinFsp","Install WinFsp with winget install WinFsp.WinFsp"))
            }
            return Reply::Cancel;
        }
        if let Err(e) = tool() {
            unsafe { warn(h, &e) }
            return Reply::Cancel;
        }
        ('D'..='Z').rev().filter(|l| free(*l)).collect()
    };
    if letters.is_empty() {
        return Reply::Error(
            if remove {
                t("Нет подключённых FTP-дисков", "No FTP drives connected")
            } else {
                t("Нет свободных букв", "No drive letters available")
            }
            .into(),
        );
    }
    let mut form = Form {
        remove,
        letters,
        value: None,
        saved: Vec::new(),
        save: false,
        auto: false,
    };
    let tpl = template(remove);
    let result = unsafe {
        DialogBoxIndirectParamW(
            None,
            tpl.as_ptr().cast(),
            h,
            Some(proc),
            LPARAM(std::ptr::addr_of_mut!(form) as isize),
        )
    };
    match result {
        -1 => Reply::Error(std::io::Error::last_os_error().to_string()),
        0 => Reply::Cancel,
        _ if remove => match disconnect(result as u8 as char) {
            Ok(()) => Reply::Detached((result as u8 as char).to_string()),
            Err(e) => Reply::Error(e),
        },
        _ => match form.value.map(|s| {
            let root = connect(s.clone())?;
            if form.save
                && profile::save(&profile::Profile {
                    settings: s,
                    auto: form.auto,
                })
                .is_err()
            {
                unsafe {
                    warn(
                        h,
                        t(
                            "Диск подключён, но профиль не сохранён",
                            "Connected, but saving the profile failed",
                        ),
                    )
                }
            }
            Ok::<_, String>(root)
        }) {
            Some(Ok(p)) => Reply::Mounted(p),
            Some(Err(e)) => {
                unsafe { warn(h, &e) }
                Reply::Cancel
            }
            None => Reply::Cancel,
        },
    }
}

#[test]
#[ignore = "requires local WinFsp and rclone"]
fn loopback_mount() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let dir = std::env::temp_dir().join(format!("rx-test-ftp-{port}"));
    std::fs::create_dir(&dir).unwrap();
    let data: Vec<u8> = (0..2_500_001).map(|i| (i % 251) as u8).collect();
    std::fs::write(dir.join("read.txt"), &data).unwrap();
    let mut server = command()
        .unwrap()
        .stderr(Stdio::inherit())
        .args(["serve", "ftp"])
        .arg(&dir)
        .args([
            "--addr",
            &format!("127.0.0.1:{port}"),
            "--user",
            "demo",
            "--pass",
            "testpass",
        ])
        .spawn()
        .unwrap();
    struct TestServer(Child);
    impl Drop for TestServer {
        fn drop(&mut self) {
            shutdown();
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    sleep(Duration::from_secs(1));
    let up = server.try_wait().unwrap().is_none();
    let _guard = TestServer(server);
    assert!(up);
    let letter = ('M'..='W').rev().find(|&l| free(l)).unwrap();
    let settings = Settings {
        host: "127.0.0.1".into(),
        port,
        user: "demo".into(),
        password: "testpass".into(),
        letter,
        mode: 2,
        readonly: false,
        pasv: true,
        ca: String::new(),
    };
    profile::save(&profile::Profile {
        settings,
        auto: true,
    })
    .unwrap();
    startup(HWND::default());
    for _ in 0..200 {
        if alias_key(letter).is_some() {
            break;
        }
        sleep(Duration::from_millis(100));
    }
    assert!(alias_key(letter).is_some());
    profile::disable(letter, "unrelated").unwrap();
    assert!(profile::load(letter).unwrap().auto);
    let path = PathBuf::from(format!("{letter}:\\"));
    println!("Mounted {:?}", path);
    let list = crate::listing::scan_drives_fast();
    assert_eq!(
        list.iter().find(|d| d.path == path).and_then(|d| d.detach),
        Some(crate::listing::Detach::Ftp)
    );
    assert_eq!(std::fs::read(path.join("read.txt")).unwrap(), data);
    let src = dir.join("Фильм 01.mkv");
    std::fs::write(&src, &data).unwrap();
    let sub = path.join("dest");
    std::fs::create_dir(&sub).unwrap();
    let denied =
        crate::ops::copy_or_move_paths_with_progress(std::slice::from_ref(&src), &sub, true, None);
    assert_eq!(denied.completed, 0);
    assert!(src.exists() && denied.first_error.unwrap().contains("FTP"));
    if std::env::var_os("RX_LARGE").is_some() {
        use std::io::Read;
        let large_dir = dir.join("Папка 1");
        std::fs::create_dir(&large_dir).unwrap();
        let big = large_dir.join("Тест 01.mkv");
        let block: Vec<u8> = (0..1_048_576).map(|i| (i % 251) as u8).collect();
        let mut file = std::fs::File::create_new(&big).unwrap();
        for _ in 0..3144 {
            file.write_all(&block).unwrap()
        }
        file.write_all(&block[..16385]).unwrap();
        drop(file);
        let start = Instant::now();
        let progress = crate::ops::FileOpProgress::new("test", false);
        let rep = crate::ops::copy_or_move_paths_with_progress(
            std::slice::from_ref(&large_dir),
            &sub,
            false,
            Some(&progress),
        );
        println!(
            "Large result {} errors {} {:?}, {:?}, bytes {}",
            rep.completed,
            rep.partial_errors,
            rep.first_error,
            start.elapsed(),
            progress
                .bytes_done
                .load(std::sync::atomic::Ordering::Relaxed)
        );
        let out = dir.join("dest/Папка 1/Тест 01.mkv");
        let size = std::fs::metadata(&big).unwrap().len();
        let mut matched = false;
        if rep.completed == 1 {
            for _ in 0..50 {
                if out.metadata().is_ok_and(|m| m.len() == size) {
                    break;
                }
                sleep(Duration::from_millis(100));
            }
            if let Ok(mut f) = std::fs::File::open(&out) {
                let mut buf = vec![0u8; block.len()];
                matched = f.metadata().unwrap().len() == size
                    && (0..3144).all(|_| f.read_exact(&mut buf).is_ok() && buf == block)
                    && f.read_exact(&mut buf[..16385]).is_ok()
                    && buf[..16385] == block[..16385];
            }
        }
        println!("Large bytes verified {matched}");
        disconnect(letter).unwrap();
        drop(_guard);
        std::fs::remove_dir_all(dir).unwrap();
        assert!(matched);
        return;
    }
    let mut verify = crate::ops::FileOpProgress::new("test", false);
    verify.verify = true;
    let result = crate::ops::copy_or_move_paths_with_progress(
        std::slice::from_ref(&src),
        &sub,
        false,
        Some(&verify),
    );
    assert_eq!(result.completed, 1, "{:?}", result.first_error);
    for _ in 0..50 {
        if std::fs::read(dir.join("dest/Фильм 01.mkv")).is_ok_and(|v| v == data) {
            break;
        }
        sleep(Duration::from_millis(100));
    }
    assert_eq!(std::fs::read(dir.join("dest/Фильм 01.mkv")).unwrap(), data);
    println!("Read and copy verified");
    let empty = dir.join("empty");
    std::fs::write(&empty, []).unwrap();
    let result = crate::ops::copy_or_move_paths_with_progress(&[empty], &sub, false, None);
    assert_eq!(result.completed, 1, "{:?}", result.first_error);
    assert_eq!(std::fs::metadata(dir.join("dest/empty")).unwrap().len(), 0);
    std::fs::write(&src, b"another file").unwrap();
    let result = crate::ops::copy_or_move_paths_with_progress(&[src], &sub, false, None);
    assert_eq!(result.completed, 1, "{:?}", result.first_error);
    assert_eq!(std::fs::read(dir.join("dest/Фильм 01.mkv")).unwrap(), data);
    assert_eq!(
        std::fs::read(dir.join("dest/Фильм 01 - копия.mkv")).unwrap(),
        b"another file"
    );
    assert!(std::fs::read_dir(dir.join("dest")).unwrap().all(|e| !e
        .unwrap()
        .file_name()
        .to_string_lossy()
        .ends_with(".part")));
    disconnect(letter).unwrap();
    assert!(free(letter));
    assert!(!profile::load(letter).unwrap().auto);
    profile::forget(letter).unwrap();
    assert!(!profile::exists(letter));
    let settings = Settings {
        host: "127.0.0.1".into(),
        port,
        user: "demo".into(),
        password: "testpass".into(),
        letter,
        mode: 2,
        readonly: true,
        pasv: false,
        ca: String::new(),
    };
    let path = connect(settings).unwrap();
    assert!(std::fs::write(path.join("forbidden"), "no").is_err());
    assert_eq!(std::fs::read(path.join("dest/Фильм 01.mkv")).unwrap(), data);
    disconnect(letter).unwrap();
    assert!(free(letter));
    drop(_guard);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn connection_validation() {
    let Some(letter) = ('D'..='Z').find(|l| free(*l)) else {
        return;
    };
    let mut s = Settings {
        host: "example.org".into(),
        port: 21,
        user: "user".into(),
        password: "".into(),
        letter,
        mode: 0,
        readonly: true,
        pasv: false,
        ca: String::new(),
    };
    assert!(s.validate().is_ok());
    let key = s.alias_key();
    s.letter = 'M';
    s.password = "new".into();
    assert_eq!(key, s.alias_key());
    s.letter = letter;
    s.user.push('2');
    assert_ne!(key, s.alias_key());
    for name in ["", "ftp://u:p@server", "host:21", "host/folder", "foo\nbar"] {
        s.host = name.into();
        assert!(s.validate().is_err());
    }
    s.host = "::1".into();
    assert!(s.validate().is_ok());
    s.port = 0;
    assert!(s.validate().is_err());
}
#[test]
#[ignore = "Win32 dialog controls without displaying or contacting a server"]
fn form_controls() {
    unsafe {
        for remove in [false, true] {
            let mut form = Form {
                remove,
                letters: vec!['X', 'W'],
                value: None,
                saved: Vec::new(),
                save: false,
                auto: false,
            };
            let tpl = template(remove);
            let h = CreateDialogIndirectParamW(
                None,
                tpl.as_ptr().cast(),
                None,
                Some(proc),
                LPARAM(std::ptr::addr_of_mut!(form) as isize),
            )
            .unwrap();
            assert_eq!(
                SendDlgItemMessageW(h, DRIVE, CB_GETCOUNT, WPARAM(0), LPARAM(0)).0,
                2
            );
            if !remove {
                for id in [SAVE, AUTO] {
                    assert_eq!(
                        SendDlgItemMessageW(h, id, BM_GETCHECK, WPARAM(0), LPARAM(0)).0,
                        1
                    );
                }
                SendDlgItemMessageW(h, SAVE, BM_CLICK, WPARAM(0), LPARAM(0));
                assert_eq!(
                    SendDlgItemMessageW(h, AUTO, BM_GETCHECK, WPARAM(0), LPARAM(0)).0,
                    0
                );
                assert_eq!(text(h, PORT), "21");
                assert_eq!(
                    SendDlgItemMessageW(h, PASSIVE, CB_GETCOUNT, WPARAM(0), LPARAM(0)).0,
                    2
                );
                assert_eq!(
                    SendDlgItemMessageW(h, PASSIVE, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0,
                    0
                );
                assert!(GetDlgItem(h, CERT).is_ok());
                assert_eq!(
                    SendDlgItemMessageW(h, MODE, CB_GETCOUNT, WPARAM(0), LPARAM(0)).0,
                    3
                );
                assert_ne!(
                    GetWindowLongW(GetDlgItem(h, PASSWORD).unwrap(), GWL_STYLE) & 0x20,
                    0
                );
                SendDlgItemMessageW(h, MODE, CB_SETCURSEL, WPARAM(1), LPARAM(0));
                SendMessageW(h, WM_COMMAND, WPARAM(MODE as usize | 65536), LPARAM(0));
                assert_eq!(text(h, PORT), "990");
            }
            DestroyWindow(h).unwrap();
        }
    }
}
