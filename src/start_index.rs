//! Shared local catalogue. Shell enumeration and shortcut resolution stay off the UI thread.
use crate::lang::t;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use windows::{
    core::*,
    Win32::{System::Com::*, UI::Shell::*},
};
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct Item {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub args: String,
    #[serde(skip)]
    pub aliases: String,
    #[serde(default)]
    pub target: String,
    #[serde(skip)]
    pub category: usize,
}
impl Item {
    pub fn new(name: &str, path: &str) -> Self {
        Self {
            name: name.into(),
            path: path.into(),
            args: String::new(),
            aliases: String::new(),
            target: String::new(),
            category: 0,
        }
    }
    pub fn id(&self) -> String {
        format!("{}\n{}", self.path.to_lowercase(), self.args)
    }
    pub fn actual(&self) -> &str {
        if self.target.is_empty() {
            &self.path
        } else {
            &self.target
        }
    }
    pub fn elevated(&self) -> bool {
        let s = self.path.to_lowercase();
        [".exe", ".msc", ".lnk", ".cmd", ".bat"]
            .iter()
            .any(|e| s.ends_with(e))
            && !s.starts_with("shell:")
    }
}
pub fn tools() -> Vec<Item> {
    let root = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or("C:\\Windows".into()));
    let sys = root.join("System32");
    let mut out = vec![];
    let mut add = |category, ru: &'static str, en: &'static str, path: &str, aliases: &str| {
        let p = if path.contains(':') || path.starts_with('#') {
            PathBuf::from(path)
        } else {
            sys.join(path)
        };
        if p.is_absolute() && !p.exists() {
            return;
        }
        let mut item = Item::new(t(ru, en), &p.to_string_lossy());
        item.category = category;
        item.aliases = format!("{ru}|{en}|{aliases}");
        out.push(item)
    };
    add(
        1,
        "Windows PowerShell",
        "Windows PowerShell",
        r"WindowsPowerShell\v1.0\powershell.exe",
        "ps|powershell|повершелл|пауэршелл",
    );
    if let Some(p) = std::env::var_os("ProgramFiles") {
        add(
            1,
            "PowerShell 7",
            "PowerShell 7",
            &PathBuf::from(p)
                .join(r"PowerShell\7\pwsh.exe")
                .to_string_lossy(),
            "pwsh|ps7",
        )
    }
    add(
        1,
        "Командная строка",
        "Command Prompt",
        "cmd.exe",
        "cmd|консоль|командная",
    );
    if let Some(p) = std::env::var_os("LOCALAPPDATA") {
        let path = PathBuf::from(&p).join(r"Microsoft\WindowsApps\pwsh.exe");
        if !std::env::var_os("ProgramFiles")
            .is_some_and(|p| PathBuf::from(p).join(r"PowerShell\7\pwsh.exe").exists())
        {
            add(
                1,
                "PowerShell 7",
                "PowerShell 7",
                &path.to_string_lossy(),
                "pwsh|ps7",
            )
        }
        add(
            1,
            "Терминал Windows",
            "Windows Terminal",
            &PathBuf::from(p)
                .join(r"Microsoft\WindowsApps\wt.exe")
                .to_string_lossy(),
            "wt|терминал|terminal",
        )
    }
    add(1, "WSL · Linux", "WSL · Linux", "wsl.exe", "wsl");
    add(
        2,
        "Диспетчер задач",
        "Task Manager",
        "taskmgr.exe",
        "taskmgr|задачи",
    );
    add(2, "Службы", "Services", "services.msc", "services");
    add(
        2,
        "Редактор реестра",
        "Registry Editor",
        &root.join("regedit.exe").to_string_lossy(),
        "реестр|regedit",
    );
    add(
        2,
        "Просмотр событий",
        "Event Viewer",
        "eventvwr.msc",
        "журнал|eventvwr",
    );
    add(
        2,
        "Диспетчер устройств",
        "Device Manager",
        "devmgmt.msc",
        "devmgmt",
    );
    add(
        2,
        "Управление дисками",
        "Disk Management",
        "diskmgmt.msc",
        "diskmgmt",
    );
    add(
        2,
        "Сведения о системе",
        "System Information",
        "msinfo32.exe",
        "msinfo",
    );
    add(
        2,
        "Панель управления",
        "Control Panel",
        "control.exe",
        "control",
    );
    add(
        2,
        "Параметры Windows",
        "Windows Settings",
        "ms-settings:",
        "настройки|settings",
    );
    add(
        3,
        "Сетевые адаптеры",
        "Network adapters",
        "ncpa.cpl",
        "сеть|ncpa",
    );
    add(3, "Брандмауэр", "Firewall", "wf.msc", "firewall");
    add(
        3,
        "Подключить сетевой диск",
        "Map network drive",
        "#map",
        "сеть|share",
    );
    add(3, "Сеть", "Network", "shell:NetworkPlacesFolder", "lan");
    add(
        3,
        "Состояние сети",
        "Network status",
        "ms-settings:network-status",
        "wifi",
    );
    add(3, "Rust Guard", "Rust Guard", "#guard", "мониторинг");
    add(
        4,
        "Управление ПК",
        "Computer Management",
        "compmgmt.msc",
        "compmgmt",
    );
    add(
        4,
        "Планировщик заданий",
        "Task Scheduler",
        "taskschd.msc",
        "taskschd",
    );
    add(
        4,
        "Групповые политики",
        "Group Policy",
        "gpedit.msc",
        "gpedit",
    );
    add(
        4,
        "Монитор ресурсов",
        "Resource Monitor",
        "resmon.exe",
        "resmon",
    );
    add(
        4,
        "Локальные пользователи",
        "Local Users",
        "lusrmgr.msc",
        "lusrmgr",
    );
    add(
        5,
        "Приложения",
        "Installed apps",
        "ms-settings:appsfeatures",
        "удаление|программы",
    );
    add(
        5,
        "Центр обновления",
        "Windows Update",
        "ms-settings:windowsupdate",
        "обновления",
    );
    add(
        5,
        "Восстановление",
        "Recovery",
        "ms-settings:recovery",
        "restore",
    );
    add(
        5,
        "Автозагрузка",
        "Startup",
        "ms-settings:startupapps",
        "startup",
    );
    add(
        6,
        "Удалённый рабочий стол",
        "Remote Desktop",
        "mstsc.exe",
        "rdp|mstsc",
    );
    add(6, "SSH · OpenSSH", "SSH · OpenSSH", "#ssh", "ssh");
    add(
        7,
        "Rust Explorer",
        "Rust Explorer",
        "#explorer",
        "проводник",
    );
    add(
        7,
        "RustShot · Снимок",
        "RustShot · Screenshot",
        "#shot",
        "скриншот",
    );
    add(
        7,
        "Запись экрана",
        "Screen recording",
        "#record",
        "rustshot",
    );
    add(7, "Анализ диска", "Disk analysis", "#disk", "место");
    add(
        7,
        "Настройки Rust Shell",
        "Rust Shell settings",
        "#settings",
        "настройки",
    );
    add(7, "Rust Launcher", "Rust Launcher", "#launcher", "поиск");
    out
}
pub unsafe fn resolve(link: &Path) -> Option<String> {
    let obj: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
    obj.cast::<IPersistFile>()
        .ok()?
        .Load(&HSTRING::from(link.as_os_str()), STGM_READ)
        .ok()?;
    let mut buf = [0u16; 2048];
    obj.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)
        .ok()?;
    let p = String::from_utf16_lossy(&buf[..buf.iter().position(|&x| x == 0)?]);
    (!p.is_empty() && !p.contains('%')).then_some(p)
}
unsafe fn packaged(out: &mut Vec<Item>) -> Result<()> {
    let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
    let iter: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
    loop {
        let mut batch = [None];
        iter.Next(&mut batch, None)?;
        let Some(app) = batch[0].take() else { break };
        let read = |kind| {
            let p = app.GetDisplayName(kind).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0.cast()));
            s
        };
        if let (Some(name), Some(id)) =
            (read(SIGDN_NORMALDISPLAY), read(SIGDN_PARENTRELATIVEPARSING))
        {
            if id.contains('!') && !id.contains('\\') {
                out.push(Item::new(&name, &format!("shell:AppsFolder\\{id}")))
            }
        }
    }
    Ok(())
}
pub fn catalogue() -> Arc<Vec<Item>> {
    type Cache = Mutex<Option<(Instant, Arc<Vec<Item>>)>>;
    static CACHE: OnceLock<Cache> = OnceLock::new();
    let mut slot = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some((at, data)) = &*slot {
        if at.elapsed() < Duration::from_secs(30) {
            return data.clone();
        }
    }
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
    let mut out = crate::sys_controls::scan_start_menu_apps()
        .into_iter()
        .map(|app| {
            let mut it = Item::new(&app.name, &app.path.to_string_lossy());
            it.target = unsafe { resolve(&app.path) }.unwrap_or_default();
            if it.name.to_lowercase().contains("wireglass") {
                it.category = 6
            }
            it
        })
        .collect::<Vec<_>>();
    unsafe {
        let _ = packaged(&mut out);
        if com {
            CoUninitialize()
        }
    }
    out.sort_by_cached_key(|i| i.name.to_lowercase());
    out.dedup_by(|a, b| a.name.eq_ignore_ascii_case(&b.name));
    let arc = Arc::new(out);
    *slot = Some((Instant::now(), arc.clone()));
    arc
}
fn swap(q: &str) -> String {
    let en = "qwertyuiop[]asdfghjkl;'zxcvbnm,.";
    let ru = "йцукенгшщзхъфывапролджэячсмитьбю";
    q.chars()
        .map(|c| {
            en.chars()
                .zip(ru.chars())
                .find_map(|(a, b)| {
                    if a == c {
                        Some(b)
                    } else if b == c {
                        Some(a)
                    } else {
                        None
                    }
                })
                .unwrap_or(c)
        })
        .collect()
}
fn typo(a: &str, b: &str) -> bool {
    if a.len().abs_diff(b.len()) > 4 {
        return false;
    }
    let a: Vec<_> = a.chars().collect();
    let b: Vec<_> = b.chars().collect();
    if a.len() < 4 || a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let i = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    if i == a.len().min(b.len()) {
        return true;
    }
    if a.len() == b.len() {
        a[i + 1..] == b[i + 1..]
            || (i + 1 < a.len() && a[i] == b[i + 1] && a[i + 1] == b[i] && a[i + 2..] == b[i + 2..])
    } else if a.len() > b.len() {
        a[i + 1..] == b[i..]
    } else {
        a[i..] == b[i + 1..]
    }
}
fn score(text: &str, q: &str) -> u8 {
    if text == q {
        0
    } else if text.starts_with(q) {
        2
    } else if text.split_whitespace().any(|w| w.starts_with(q)) {
        3
    } else if text.contains(q) || q.split_whitespace().all(|w| text.contains(w)) {
        4
    } else if typo(q, text) {
        5
    } else if q.chars().count() >= 3 && {
        let mut chars = text.chars();
        q.chars().all(|c| chars.any(|x| x == c))
    } {
        6
    } else {
        99
    }
}
pub fn search(items: &[Item], query: &str, usage: &HashMap<String, u32>) -> Vec<Item> {
    let q = query.trim().to_lowercase();
    let alt = swap(&q);
    let mut ranked = vec![];
    for i in items {
        let exe = Path::new(i.actual())
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        let aliases = i.aliases.to_lowercase();
        let name = i.name.to_lowercase();
        let rank = |s: &str| {
            aliases
                .split('|')
                .filter(|v| !v.is_empty())
                .chain([name.as_str(), &exe, exe.trim_end_matches(".exe")])
                .map(|v| score(v, s))
                .min()
                .unwrap_or(99)
        };
        let r = rank(&q).min(rank(&alt) + 1);
        // Never silently substitute Windows PowerShell for a requested PowerShell 7.
        if matches!(q.as_str(), "pwsh" | "pwsh.exe" | "ps7" | "powershell 7") && r > 1 {
            continue;
        }
        if r < 8 {
            ranked.push((
                (
                    r,
                    std::cmp::Reverse(usage.get(&i.id()).copied().unwrap_or(0)),
                    i.category == 0,
                    name.len(),
                ),
                i,
            ))
        }
    }
    ranked.sort_by_key(|r| r.0);
    ranked.into_iter().map(|(_, i)| i.clone()).collect()
}
