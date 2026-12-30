use super::*;
use crate::{
    lang::t,
    start_index::{self, Item},
};
use std::{
    path::Path,
    sync::{mpsc, Arc},
    time::Instant,
};
use windows::Win32::{
    System::Com::*,
    UI::{Input::KeyboardAndMouse::*, Shell::*},
};
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Prefs {
    pins: Option<Vec<Item>>,
    groups: Vec<(String, Vec<Item>)>,
    usage: HashMap<String, u32>,
    recent: Vec<Item>,
    queries: Vec<String>,
    width: u8,
    height: u8,
    density: u8,
    hide: u32,
    terminal: String,
    history: bool,
    private: bool,
}
fn config() -> Option<PathBuf> {
    Some(
        PathBuf::from(crate::lang::base()?)
            .join("rust-explorer")
            .join("start.json"),
    )
}
impl Prefs {
    fn load() -> Self {
        config()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|s| serde_json::from_slice(&s).ok())
            .unwrap_or_default()
    }
    fn save(&self) {
        if let Some(p) = config() {
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if crate::settings::save_atomic(&p, &serde_json::to_string(self).unwrap()).is_err() {
                error(t(
                    "Не удалось сохранить настройки Пуска",
                    "Could not save Start settings",
                ))
            }
        }
    }
    fn remember(&mut self, i: &Item, q: &str) {
        if !self.private && !i.path.starts_with('@') && !i.path.starts_with('=') {
            let n = self.usage.entry(i.id()).or_default();
            *n = n.saturating_add(1);
            self.recent.retain(|a| a.id() != i.id());
            self.recent.insert(0, i.clone());
            self.recent.truncate(18);
        }
        if self.history && !q.is_empty() {
            self.queries.retain(|x| x != q);
            self.queries.insert(0, q.into());
            self.queries.truncate(15)
        }
        if !self.private || self.history {
            self.save()
        }
    }
}
const FAV: usize = 0;
const SYSTEM: usize = 1;
const PLACES: usize = 2;
const APPS: usize = 3;
const RECENT: usize = 4;
const GROUP: usize = 5;
fn tabs() -> [&'static str; 5] {
    [
        t("Избранное", "Favorites"),
        t("Система", "System"),
        t("Папки", "Places"),
        t("Программы", "Apps"),
        t("Недавние", "Recent"),
    ]
}
fn cats() -> [&'static str; 8] {
    [
        "",
        t("Терминалы", "Terminals"),
        t("Система", "System"),
        t("Сеть", "Network"),
        t("Управление", "Administration"),
        t("Обслуживание", "Maintenance"),
        t("Подключения", "Connections"),
        "Rust Explorer",
    ]
}
type Index = (Arc<Vec<Item>>, Vec<Item>);
#[derive(Default)]
pub(super) struct Menu {
    pub(super) width: f32,
    pub(super) height: f32,
    prefs: Prefs,
    bar: HWND,
    tab: usize,
    cat: usize,
    tools: Vec<Item>,
    places: Vec<Item>,
    windows: Vec<Item>,
    apps: Arc<Vec<Item>>,
    docs: Vec<Item>,
    rows: Vec<Item>,
    rx: Option<mpsc::Receiver<Index>>,
    last: Option<Instant>,
    edit: Option<u8>,
    pub(super) modal: bool,
    pub(super) press: Option<StartAction>,
    notice: String,
}
fn documents() -> Vec<Item> {
    let Some(dir) = crate::known_folder::path(&FOLDERID_Recent) else {
        return vec![];
    };
    let mut links: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if !p.extension()?.eq_ignore_ascii_case("lnk") {
                return None;
            }
            Some((std::cmp::Reverse(e.metadata().ok()?.modified().ok()?), p))
        })
        .collect();
    links.sort_unstable();
    links
        .into_iter()
        .take(24)
        .map(|(_, p)| {
            Item::new(
                &p.file_stem().unwrap_or_default().to_string_lossy(),
                &p.to_string_lossy(),
            )
        })
        .collect()
}
fn places() -> Vec<Item> {
    let mut out = vec![];
    for (id, name) in [
        (FOLDERID_Profile, t("Домашняя папка", "Home")),
        (FOLDERID_Desktop, t("Рабочий стол", "Desktop")),
        (FOLDERID_Downloads, t("Загрузки", "Downloads")),
        (FOLDERID_Documents, t("Документы", "Documents")),
        (FOLDERID_Pictures, t("Изображения", "Pictures")),
        (FOLDERID_Music, t("Музыка", "Music")),
        (FOLDERID_Videos, t("Видео", "Videos")),
        (FOLDERID_RoamingAppData, "AppData"),
        (FOLDERID_Startup, t("Автозагрузка", "Startup")),
    ] {
        if let Some(p) = crate::known_folder::path(&id) {
            out.push(Item::new(name, &p.to_string_lossy()))
        }
    }
    out.push(Item::new(
        "RustShot",
        &crate::shot::capture::shot_library_root().to_string_lossy(),
    ));
    for f in crate::selection::favorites() {
        out.push(Item::new(&f.label, &f.path.to_string_lossy()))
    }
    out
}
fn error(msg: &str) {
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(msg),
            w!("Rust Explorer"),
            MB_OK | MB_ICONWARNING,
        );
    }
}
fn run(item: &Item, admin: bool) -> bool {
    if admin && !item.elevated() {
        return false;
    }
    let args = HSTRING::from(&item.args);
    let code = unsafe {
        ShellExecuteW(
            None,
            if admin { w!("runas") } else { PCWSTR::null() },
            &HSTRING::from(&item.path),
            if item.args.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(args.as_ptr())
            },
            None,
            SW_SHOWNORMAL,
        )
    }
    .0 as isize;
    if code <= 32 {
        error(&format!(
            "{} · {code}\n{}",
            t(
                "Запуск отменён или недоступен",
                "Launch cancelled or unavailable"
            ),
            item.path
        ))
    }
    code > 32
}
fn terminal(p: &Prefs, tools: &[Item]) -> Item {
    tools
        .iter()
        .find(|i| i.category == 1 && i.path == p.terminal)
        .or_else(|| tools.iter().find(|i| i.category == 1))
        .cloned()
        .unwrap_or_else(|| Item::new("PowerShell", "powershell.exe"))
}
fn custom(s: &str) -> Option<Item> {
    let mut fields = s.splitn(3, '|').map(str::trim);
    let label = fields.next()?;
    let path = fields.next().unwrap_or(label).trim_matches('"');
    if !Path::new(path).is_absolute() || label.is_empty() || path.contains('"') {
        return None;
    }
    let mut i = Item::new(
        if s.contains('|') {
            label
        } else {
            Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(label)
        },
        path,
    );
    i.args = fields.next().unwrap_or("").into();
    if path.to_lowercase().ends_with(".ps1") {
        if path.contains('"') {
            return None;
        }
        i.args = format!("-NoProfile -File \"{}\" {}", path, i.args);
        i.path = PathBuf::from(std::env::var_os("SystemRoot")?)
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
            .to_string_lossy()
            .into_owned();
    }
    Some(i)
}
impl Menu {
    fn pins(&self) -> &[Item] {
        self.prefs.pins.as_deref().unwrap_or_default()
    }
    fn list(&mut self) -> &mut Vec<Item> {
        if self.tab >= GROUP {
            &mut self.prefs.groups[self.tab - GROUP].1
        } else {
            self.prefs.pins.get_or_insert_with(Vec::new)
        }
    }
    fn refresh(&mut self) {
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.last = Some(Instant::now());
        let docs = !self.prefs.private;
        std::thread::spawn(move || {
            let _ = tx.send((
                start_index::catalogue(),
                if docs { documents() } else { vec![] },
            ));
        });
    }
    fn cols(&self, q: &str) -> usize {
        if !q.trim().is_empty() || self.tab == APPS || self.tab == RECENT {
            1
        } else {
            3
        }
    }
    fn step(&self) -> f32 {
        [52., 40., 64.][self.prefs.density.min(2) as usize]
    }
    fn offset(&self) -> f32 {
        if self.tab == SYSTEM {
            130.
        } else {
            94.
        }
    }
    fn visible(&self) -> usize {
        ((self.height - self.offset() - 76.) / self.step()).max(1.) as usize
    }
    fn build(&self, q: &str) -> Vec<Item> {
        if let Some(expr) = q.strip_prefix('=') {
            return crate::launcher::calculate(expr)
                .map(|value| {
                    Item::new(
                        &format!("{value}   ·   {}", t("Скопировать", "Copy")),
                        &format!("={value}"),
                    )
                })
                .into_iter()
                .collect();
        }
        if q.starts_with('@') {
            return start_index::search(&self.windows, &q[1..], &self.prefs.usage);
        }
        if Path::new(q.trim_matches('"')).is_absolute() {
            return custom(q).into_iter().collect();
        }
        if !q.is_empty() {
            let mut all = self.tools.clone();
            all.extend(self.places.clone());
            all.extend(self.apps.iter().cloned());
            all.extend_from_slice(self.pins());
            for (_, items) in &self.prefs.groups {
                all.extend_from_slice(items)
            }
            all.extend(self.windows.clone());
            if !self.prefs.private {
                all.extend(self.docs.clone())
            }
            let mut seen = HashSet::new();
            all.retain(|a| seen.insert(a.id()));
            return start_index::search(&all, q, &self.prefs.usage);
        }
        match self.tab {
            FAV => self.pins().to_vec(),
            SYSTEM => self
                .tools
                .iter()
                .chain(self.apps.iter())
                .filter(|i| i.category > 0 && (self.cat == 0 || self.cat == i.category))
                .cloned()
                .collect(),
            PLACES => self.places.clone(),
            APPS => self.apps.to_vec(),
            RECENT => {
                let mut items = self.prefs.recent.clone();
                if !self.prefs.private {
                    items.extend(self.docs.clone())
                }
                items.extend(
                    self.prefs
                        .queries
                        .iter()
                        .map(|q| Item::new(&format!("↻  {q}"), &format!("?{q}"))),
                );
                items
            }
            n => self
                .prefs
                .groups
                .get(n - GROUP)
                .map(|g| g.1.clone())
                .unwrap_or_default(),
        }
    }
}
impl StartMenuState {
    pub(super) fn prepare_start(&mut self, bar: HWND, sw: f32, sh: f32) {
        let prefs = Prefs::load();
        let tools = start_index::tools();
        let places = places();
        let mut pins = vec![terminal(&prefs, &tools)];
        for alias in [
            "cmd.exe",
            "taskmgr.exe",
            "services.msc",
            "regedit.exe",
            "eventvwr.msc",
            "mstsc.exe",
            "ncpa.cpl",
            "#guard",
            "#disk",
            "#shot",
            "#settings",
        ] {
            if let Some(i) = tools.iter().find(|i| i.path.ends_with(alias)) {
                if !pins.contains(i) {
                    pins.push(i.clone())
                }
            }
        }
        pins.extend(places.iter().take(3).cloned());
        let mut m = Menu {
            bar,
            width: [650f32, 560., 780.][prefs.width.min(2) as usize].min(sw.max(500.)),
            height: [538f32, 456., 660.][prefs.height.min(2) as usize].min(sh.max(320.)),
            tools,
            places,
            prefs,
            ..Default::default()
        };
        m.prefs.pins.get_or_insert(pins);
        m.windows = crate::launcher::start_windows()
            .into_iter()
            .map(|(name, h)| Item::new(&name, &format!("@{h}")))
            .collect();
        m.refresh();
        self.menu = m;
        self.query.clear();
        self.apply_query();
        unsafe {
            SetTimer(self.hwnd, 25, 200, None);
        }
    }
    pub(super) fn tick(&mut self) {
        let m = &mut self.menu;
        if m.modal || m.press.is_some() {
            return;
        }
        if let Some((apps, docs)) = m.rx.as_ref().and_then(|r| r.try_recv().ok()) {
            m.rx = None;
            m.apps = apps;
            m.docs = docs;
            m.windows = crate::launcher::start_windows()
                .into_iter()
                .map(|(name, h)| Item::new(&name, &format!("@{h}")))
                .collect();
            if m.edit.is_none() {
                let old = if self.selected_idx == 0 {
                    None
                } else {
                    m.rows.get(self.selected_idx).map(Item::id)
                };
                m.rows = m.build(self.query.trim());
                self.icon_cache.clear();
                self.selected_idx = old
                    .and_then(|id| m.rows.iter().position(|i| i.id() == id))
                    .unwrap_or(0);
                self.scroll(0);
                self.hits.clear();
                self.repaint()
            }
        } else if m.last.is_some_and(|t| t.elapsed().as_secs() >= 32) {
            m.refresh()
        }
    }
    fn repaint(&self) {
        unsafe {
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }
    pub(super) fn apply_query(&mut self) {
        self.menu.rows = if self.menu.edit.is_none() {
            self.menu.build(self.query.trim())
        } else {
            vec![]
        };
        self.hits.clear();
        self.pending_power = None;
        self.hover_hit = None;
        self.icon_cache.clear();
        self.scroll_y = 0.;
        self.selected_idx = 0;
        self.repaint()
    }
    pub(super) fn scroll(&mut self, delta: i32) {
        let m = &self.menu;
        let max = m
            .rows
            .len()
            .div_ceil(m.cols(&self.query))
            .saturating_sub(m.visible());
        self.scroll_y = (self.scroll_y + delta as f32).clamp(0., max as f32);
        self.repaint()
    }
    fn tab(&mut self, n: usize) {
        self.menu.tab = n;
        self.menu.edit = None;
        self.menu.notice.clear();
        self.query.clear();
        self.apply_query()
    }
    fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn execute(&mut self, i: Item, admin: bool) {
        if let Some(q) = i.path.strip_prefix('?') {
            self.query = q.into();
            self.apply_query();
            return;
        }
        if admin && !i.elevated() {
            return;
        }
        let main = self.main_hwnd;
        let hwnd = self.hwnd;
        let guard = self.settings.taskbar_guard;
        let mut prefs = std::mem::take(&mut self.menu.prefs);
        let query = self.query.clone();
        if let Some(result) = i.path.strip_prefix('=') {
            crate::ops::clipboard_set_text(hwnd, result);
        }
        self.hide();
        match i.path.as_str() {
            "#settings" => toggle_settings_from_taskbar(main),
            "#map" => unsafe {
                use windows::Win32::NetworkManagement::WNet::*;
                let _ = WNetConnectionDialog(None, RESOURCETYPE_DISK.0);
            },
            "#guard" => {
                if guard {
                    crate::guard::open_monitor()
                } else {
                    crate::window::open_settings_tab_from_taskbar(main, 1)
                }
            }
            "#disk" => {
                let root = std::env::var("SystemDrive").unwrap_or("C:".into()) + "\\";
                if crate::disk_analysis::launch(Path::new(&root), false).is_err() {
                    error(t("Ошибка анализа", "Analysis error"))
                }
            }
            "#shot" => crate::shot::start_region_shot(main),
            "#record" => crate::shot::start_record_overlay(main),
            "#explorer" => navigate_from_taskbar(
                main,
                PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()),
            ),
            "#launcher" => {
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::process::Command::new(exe).arg("--launcher").spawn();
                }
            }
            "#ssh" => {
                let mut cmd = Item::new(
                    "SSH",
                    &format!(
                        r"{}\System32\cmd.exe",
                        std::env::var("SystemRoot").unwrap_or("C:\\Windows".into())
                    ),
                );
                cmd.args = "/k ssh -V".into();
                run(&cmd, false);
            }
            p if p.starts_with('@') => unsafe {
                if let Ok(h) = p[1..].parse::<isize>() {
                    let h = HWND(h as *mut _);
                    if IsIconic(h).as_bool() {
                        let _ = ShowWindowAsync(h, SW_RESTORE);
                    }
                    let _ = SetForegroundWindow(h);
                }
            },
            p if p.starts_with('=') => {}
            p if !admin && Path::new(p).is_absolute() && Path::new(p).is_dir() => {
                navigate_from_taskbar(main, p.into())
            }
            _ => {
                if !run(&i, admin) {
                    return;
                }
            }
        }
        prefs.remember(&i, &query)
    }
    fn actions(&self, i: &Item) -> Vec<(usize, String)> {
        let mut a = vec![(1, t("Открыть", "Open").into())];
        if i.elevated() {
            a.push((2, t("От администратора", "Run as administrator").into()))
        }
        if i.path.starts_with(['@', '?', '=']) {
            return a;
        }
        let pinned = self.menu.pins().iter().any(|x| x.id() == i.id());
        a.push((
            3,
            if pinned {
                t("Убрать из Пуска", "Unpin from Start")
            } else {
                t("В Пуск", "Pin to Start")
            }
            .into(),
        ));
        if Path::new(&i.path).is_absolute() {
            a.push((4, t("Расположение файла", "Open file location").into()));
            a.push((5, t("Копировать путь", "Copy path").into()));
            if i.actual().to_lowercase().ends_with(".exe") && i.args.is_empty() {
                a.push((
                    6,
                    t("Закрепить / снять с панели задач", "Toggle taskbar pin").into(),
                ))
            }
            a.push((7, t("Ярлык на рабочем столе", "Desktop shortcut").into()));
            a.push((8, t("Свойства", "Properties").into()));
        }
        if i.elevated() || i.path.starts_with("shell:AppsFolder") {
            a.push((9, t("Удаление программ…", "Uninstall apps…").into()))
        }
        for (n, (label, items)) in self.menu.prefs.groups.iter().enumerate() {
            let op = if items.iter().any(|x| x.id() == i.id()) {
                "−"
            } else {
                "+"
            };
            a.push((100 + n, format!("{op}  {label}")))
        }
        a
    }
    fn act(&mut self, i: Item, id: usize) {
        match id {
            1 | 2 => {
                self.execute(i, id == 2);
                return;
            }
            3 | 100.. => {
                let list = if id == 3 {
                    self.menu.prefs.pins.get_or_insert_with(Vec::new)
                } else {
                    &mut self.menu.prefs.groups[id - 100].1
                };
                if let Some(n) = list.iter().position(|v| v.id() == i.id()) {
                    list.remove(n);
                } else {
                    list.push(i)
                }
                self.menu.prefs.save();
                self.apply_query()
            }
            4 => {
                if let Some(dir) = Path::new(&i.path).parent() {
                    let main = self.main_hwnd;
                    self.hide();
                    navigate_from_taskbar(main, dir.into())
                }
            }
            5 => {
                crate::ops::clipboard_set_text(self.hwnd, i.actual());
            }
            6 => {
                let bar = self.menu.bar;
                self.hide();
                toggle_pin_from_taskbar_menu(bar, i.actual().into())
            }
            7 => {
                if unsafe { desktop_link(&i) }.is_err() {
                    error(t("Не удалось создать ярлык", "Cannot create shortcut"))
                }
            }
            8 => {
                self.hide();
                crate::ops::show_windows_properties(HWND::default(), Path::new(&i.path))
            }
            9 => {
                self.hide();
                open_shell_target("ms-settings:appsfeatures")
            }
            _ => {}
        }
    }
    fn choose(&mut self, options: Vec<(usize, String)>) -> usize {
        self.menu.modal = true;
        let n = popup(self.hwnd, &options);
        self.menu.modal = false;
        n
    }
    pub(super) fn context(&mut self, n: usize) {
        if let Some(i) = self.menu.rows.get(n).cloned() {
            self.selected_idx = n;
            self.repaint();
            let id = self.choose(self.actions(&i));
            self.act(i, id)
        }
    }
    fn options(&mut self) {
        let p = &self.menu.prefs;
        let mut a = vec![
            (
                1,
                t(
                    "+ Папка, приложение или команда…",
                    "+ Folder, app or command…",
                )
                .into(),
            ),
            (2, t("+ Создать группу…", "+ Create group…").into()),
        ];
        for (n, (name, _)) in p.groups.iter().enumerate() {
            a.push((100 + n, format!("▸  {name}")))
        }
        if self.menu.tab >= GROUP {
            a.push((
                3,
                t("Удалить текущую группу…", "Delete current group…").into(),
            ))
        }
        a.push((
            4,
            format!(
                "{}  ·  {}",
                t("Терминал", "Terminal"),
                terminal(p, &self.menu.tools).name
            ),
        ));
        for (id, name, value) in [
            (5, t("Ширина", "Width"), p.width),
            (6, t("Высота", "Height"), p.height),
            (7, t("Значки", "Icons"), p.density),
        ] {
            a.push((
                id,
                format!(
                    "{}  ·  {}  ›",
                    name,
                    [
                        t("Обычные", "Standard"),
                        t("Компактные", "Compact"),
                        t("Крупные", "Large")
                    ][value.min(2) as usize]
                ),
            ))
        }
        let check = |v: bool, s: &str| format!("{}  {}", if v { "✓" } else { "  " }, s);
        a.push((
            8,
            check(p.history, t("Сохранять запросы", "Remember queries")),
        ));
        a.push((
            9,
            check(
                !p.private,
                t(
                    "Недавние программы и документы",
                    "Recent apps and documents",
                ),
            ),
        ));
        a.push((
            10,
            t("Очистить историю Пуска", "Clear Start history").into(),
        ));
        for (j, name) in tabs().iter().enumerate().skip(1) {
            a.push((20 + j, check(p.hide & (1 << j) == 0, name)))
        }
        let n = self.choose(a);
        match n {
            0 => return,
            1 | 2 => {
                self.query.clear();
                self.menu.edit = Some(n as u8);
                self.menu.notice.clear();
                self.apply_query();
                return;
            }
            3 => {
                if self.choose(vec![(
                    1,
                    t("Подтвердить удаление группы", "Confirm group removal").into(),
                )]) == 1
                {
                    self.menu.prefs.groups.remove(self.menu.tab - GROUP);
                    self.tab(FAV)
                }
            }
            4 => {
                let items: Vec<_> = self
                    .menu
                    .tools
                    .iter()
                    .filter(|i| i.category == 1)
                    .cloned()
                    .collect();
                let k = self.choose(
                    items
                        .iter()
                        .enumerate()
                        .map(|(n, i)| (n + 1, i.name.clone()))
                        .collect(),
                );
                if k > 0 {
                    self.menu.prefs.terminal = items[k - 1].path.clone()
                }
            }
            5..=7 => {
                let p = &mut self.menu.prefs;
                let s = match n {
                    5 => &mut p.width,
                    6 => &mut p.height,
                    _ => &mut p.density,
                };
                *s = (*s % 3 + 1) % 3;
                self.menu.prefs.save();
                self.hide();
                return;
            }
            8 => {
                let p = &mut self.menu.prefs;
                p.history = !p.history;
                if !p.history {
                    p.queries.clear()
                }
            }
            9 => {
                let p = &mut self.menu.prefs;
                p.private = !p.private;
                if p.private {
                    p.usage.clear();
                    p.recent.clear();
                    self.menu.docs.clear()
                } else {
                    self.menu.refresh()
                }
            }
            10 => {
                let p = &mut self.menu.prefs;
                p.usage.clear();
                p.recent.clear();
                p.queries.clear()
            }
            21..=24 => {
                self.menu.prefs.hide ^= 1 << (n - 20);
                self.tab(FAV)
            }
            100.. => {
                self.tab(GROUP + n - 100);
                return;
            }
            _ => return,
        }
        self.menu.prefs.save();
        self.apply_query()
    }
    fn edit(&mut self, mode: u8) {
        let s = self.query.trim();
        if s.is_empty() {
            return;
        }
        let mut tab = self.menu.tab;
        if mode == 2 {
            let p = &mut self.menu.prefs;
            p.groups.push((s.into(), vec![]));
            tab = GROUP + p.groups.len() - 1
        } else if let Some(i) = custom(s) {
            if tab < GROUP {
                tab = FAV;
                self.menu.tab = tab
            }
            self.menu.list().push(i)
        } else {
            self.menu.notice = t(
                "Нужен полный путь к файлу или папке",
                "Enter an absolute file or folder path",
            )
            .into();
            self.repaint();
            return;
        }
        self.menu.prefs.save();
        self.tab(tab)
    }
    pub(super) fn key(&mut self, k: u16) {
        let ctrl = unsafe { GetKeyState(17) < 0 };
        let shift = unsafe { GetKeyState(16) < 0 };
        let cols = self.menu.cols(&self.query);
        let last = self.menu.rows.len().saturating_sub(1);
        match k {
            27 => {
                if self.query.is_empty() && self.menu.edit.is_none() {
                    self.hide()
                } else {
                    self.tab(self.menu.tab)
                }
                return;
            }
            86 if ctrl => {
                if let Some(s) = crate::ops::clipboard_get_text(self.hwnd) {
                    self.query
                        .extend(s.chars().filter(|c| !c.is_control()).take(2048));
                    self.apply_query()
                }
                return;
            }
            13 => {
                if let Some(m) = self.menu.edit {
                    self.edit(m)
                } else if let Some(i) = self.menu.rows.get(self.selected_idx).cloned() {
                    self.execute(i, ctrl && shift)
                }
                return;
            }
            93 | 121 if k == 93 || shift => {
                self.context(self.selected_idx);
                return;
            }
            9 => {
                let mut n = self.menu.tab.min(4);
                loop {
                    n = (n + if shift { 4 } else { 1 }) % 5;
                    if n == 0 || self.menu.prefs.hide & (1 << n) == 0 {
                        break;
                    }
                }
                self.tab(n);
                return;
            }
            36 => self.selected_idx = 0,
            35 => self.selected_idx = last,
            37 | 38 | 33 => {
                self.selected_idx = self.selected_idx.saturating_sub(match k {
                    37 => 1,
                    38 => cols,
                    _ => cols * self.menu.visible(),
                })
            }
            39 | 40 | 34 => {
                self.selected_idx = (self.selected_idx
                    + match k {
                        39 => 1,
                        40 => cols,
                        _ => cols * self.menu.visible(),
                    })
                .min(last)
            }
            _ => return,
        }
        let row = self.selected_idx / cols;
        self.scroll_y = (self.scroll_y as usize)
            .clamp((row + 1).saturating_sub(self.menu.visible()), row)
            as f32;
        self.repaint()
    }
    pub(super) fn down(&mut self, x: f32, y: f32) {
        self.menu.press = self
            .hits
            .iter()
            .find(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
            .map(|h| h.action.clone());
        if self.menu.press.is_some() {
            unsafe {
                SetCapture(self.hwnd);
            }
        }
    }
    pub(super) fn up(&mut self, a: &Option<StartAction>) -> bool {
        let from = self.menu.press.take();
        unsafe {
            if GetCapture() == self.hwnd {
                let _ = ReleaseCapture();
            }
        }
        if from != *a {
            if let (Some(StartAction::Entry(src)), Some(StartAction::Entry(dst))) = (from, a) {
                if self.query.is_empty() && (self.menu.tab == FAV || self.menu.tab >= GROUP) {
                    let list = self.menu.list();
                    if src < list.len() && *dst < list.len() {
                        let item = list.remove(src);
                        list.insert(*dst, item);
                        self.menu.prefs.save();
                        self.apply_query()
                    }
                }
            }
            return false;
        }
        true
    }
    pub(super) fn click(&mut self, a: StartAction) {
        match a {
            StartAction::Entry(n) => {
                if let Some(i) = self.menu.rows.get(n).cloned() {
                    self.execute(i, false)
                }
            }
            StartAction::Tab(n) => self.tab(n),
            StartAction::More => self.options(),
            StartAction::Category => {
                let n = self.choose(
                    cats()
                        .iter()
                        .enumerate()
                        .map(|(j, s)| {
                            (
                                j + 1,
                                if j == 0 {
                                    t("Все инструменты", "All tools").into()
                                } else {
                                    s.to_string()
                                },
                            )
                        })
                        .collect(),
                );
                if n > 0 {
                    self.menu.cat = n - 1;
                    self.tab(SYSTEM)
                }
            }
            StartAction::Do(n) => {
                if let Some(i) = self.menu.rows.get(self.selected_idx).cloned() {
                    if n == 0 {
                        self.context(self.selected_idx)
                    } else {
                        self.act(i, n)
                    }
                }
            }
            _ => {}
        }
    }

    fn button(
        &mut self,
        r: D2D_RECT_F,
        label: &str,
        a: StartAction,
        active: bool,
        icon: Option<usize>,
    ) {
        let rt = self.target.clone().unwrap();
        let highlight = self.hover_hit == Some(self.hits.len()) || active;
        let brush = if highlight {
            &self.b_soft
        } else {
            &self.b_pill
        };
        unsafe {
            let rr = D2D1_ROUNDED_RECT {
                rect: r,
                radiusX: 7.,
                radiusY: 7.,
            };
            rt.FillRoundedRectangle(&rr, brush.as_ref().unwrap());
            if active {
                rt.DrawRoundedRectangle(&rr, self.b_accent.as_ref().unwrap(), 1., None)
            }
        }
        let mut text = r;
        if let Some(n) = icon {
            let i = &self.menu.rows[n];
            let key = n as isize;
            if self.icon_cache.len() >= 64 {
                self.icon_cache.clear()
            }
            if !self.icon_cache.contains_key(&key)
                && Path::new(&i.path).is_absolute()
                && !i.path.starts_with(r"\\")
            {
                let h = resolve_shortcut_hicon(Path::new(&i.path));
                if h != 0 {
                    unsafe {
                        if let Some(b) = hicon_to_d2d_bitmap(&rt, h) {
                            self.icon_cache.insert(key, b);
                        }
                        let _ = DestroyIcon(HICON(h as _));
                    }
                }
            }
            let x = r.left + 10.;
            let y = (r.top + r.bottom) * 0.5;
            let s = [11., 9., 15.][self.menu.prefs.density.min(2) as usize];
            if let Some(b) = self.icon_cache.get(&key) {
                unsafe {
                    rt.DrawBitmap(
                        b,
                        Some(&rect(x, y - s, x + s * 2., y + s)),
                        1.,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    )
                }
            } else if self.menu.tab == PLACES {
                draw_folder_icon(
                    &rt,
                    x,
                    y - 7.,
                    0.78,
                    self.b_fback.as_ref().unwrap(),
                    self.b_ffront.as_ref().unwrap(),
                )
            } else {
                draw_gear_icon(&rt, x + 10., y, self.b_accent.as_ref().unwrap())
            }
            text.left += 20. + s * 2.;
            text.right -= 5.;
        }
        let fmt = if icon.is_some() {
            self.small_fmt.clone()
        } else {
            self.center_fmt.clone()
        };
        let b = if active {
            self.b_accent.clone()
        } else {
            self.b_text.clone()
        }
        .unwrap();
        self.draw_str(&rt, label, &fmt, text, &b);
        self.hits.push(StartHit {
            left: r.left,
            right: r.right,
            top: r.top,
            bottom: r.bottom,
            action: a,
        })
    }
    pub(super) fn draw_start(&mut self) {
        let w = self.menu.width;
        let h = self.menu.height;
        let rt = self.target.clone().unwrap();
        let tiny = self.tiny_fmt.clone();
        let muted = self.b_muted.clone().unwrap();
        let tab = self.menu.tab;
        let search = !self.query.is_empty() && self.menu.edit.is_none();
        let visible: Vec<_> = (0..5)
            .filter(|n| *n == 0 || self.menu.prefs.hide & (1 << n) == 0)
            .collect();
        let stride = (w - 77.) / visible.len() as f32;
        for (j, n) in visible.into_iter().enumerate() {
            let x = 16. + stride * j as f32;
            self.button(
                rect(x, 57., x + stride - 5., 86.),
                tabs()[n],
                StartAction::Tab(n),
                tab == n && !search,
                None,
            )
        }
        self.button(
            rect(w - 60., 57., w - 16., 86.),
            "•••",
            StartAction::More,
            tab >= GROUP,
            None,
        );
        if tab == SYSTEM && !search {
            let cat = self.menu.cat;
            self.button(
                rect(16., 94., w - 16., 122.),
                if cat == 0 {
                    t("Все инструменты    ▾", "All tools    ▾")
                } else {
                    cats()[cat]
                },
                StartAction::Category,
                false,
                None,
            )
        }
        let top = self.menu.offset();
        let cols = self.menu.cols(&self.query);
        let step = self.menu.step();
        let end = if search { w - 224. } else { w - 16. };
        let width = (end - 11.) / cols as f32;
        let start = self.scroll_y as usize * cols;
        let count = self.menu.rows.len();
        let stop = count.min(start + cols * self.menu.visible());
        for n in start..stop {
            let x = 16. + ((n - start) % cols) as f32 * width;
            let y = top + ((n - start) / cols) as f32 * step;
            let name = self.menu.rows[n].name.clone();
            self.button(
                rect(x, y, x + width - 5., y + step - 5.),
                &name,
                StartAction::Entry(n),
                n == self.selected_idx,
                Some(n),
            );
        }
        if search {
            if let Some(i) = self.menu.rows.get(self.selected_idx).cloned() {
                let x = end + 12.;
                self.draw_str(
                    &rt,
                    &i.name,
                    &self.bold_fmt.clone(),
                    rect(x, 93., w - 16., 122.),
                    &self.b_text.clone().unwrap(),
                );
                self.draw_str(&rt, i.actual(), &tiny, rect(x, 123., w - 16., 152.), &muted);
                let mut y = 158.;
                for (id, name) in self
                    .actions(&i)
                    .into_iter()
                    .filter(|(k, _)| *k <= 5)
                    .chain([(0, t("Все действия…", "All actions…").into())])
                {
                    if y + 30. > h - 77. {
                        break;
                    }
                    self.button(
                        rect(x, y, w - 16., y + 29.),
                        &name,
                        StartAction::Do(id),
                        false,
                        None,
                    );
                    y += 34.;
                }
            }
        }
        let status = if !self.menu.notice.is_empty() {
            self.menu.notice.clone()
        } else if let Some(m) = self.menu.edit {
            if m == 1 {
                t(
                    "Введите путь или Имя | Полный путь | Аргументы   ·   Ctrl+V   ·   Enter",
                    "Enter path or Name | Full path | Arguments   ·   Ctrl+V   ·   Enter",
                )
            } else {
                t(
                    "Введите название группы и нажмите Enter",
                    "Type a group name and press Enter",
                )
            }
            .into()
        } else if count == 0 {
            if self.menu.rx.is_some() {
                t("Обновление…", "Refreshing…")
            } else {
                t(
                    "Пусто   ·   •••  для настройки",
                    "Empty   ·   •••  to customize",
                )
            }
            .into()
        } else {
            let section = if search {
                t("Поиск", "Search")
            } else if tab >= GROUP {
                &self.menu.prefs.groups[tab - GROUP].0
            } else {
                tabs()[tab]
            };
            format!(
                "{}   {}–{} / {}      ·      {}",
                section,
                start + 1,
                stop,
                count,
                t(
                    "ПКМ  действия     ·     Ctrl+Shift+Enter  от администратора",
                    "Right-click  actions     ·     Ctrl+Shift+Enter  run as admin"
                )
            )
        };
        self.draw_str(
            &rt,
            &status,
            &tiny,
            rect(18., h - 76., w - 16., h - 52.),
            &muted,
        );
    }
}
fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}
fn popup(hwnd: HWND, a: &[(usize, String)]) -> usize {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return 0;
        };
        for (id, label) in a {
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                *id,
                &HSTRING::from(label.replace('&', "&&")),
            );
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let n = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        )
        .0;
        let _ = DestroyMenu(menu);
        n as usize
    }
}
unsafe fn desktop_link(i: &Item) -> Result<()> {
    let dir = crate::known_folder::desktop().ok_or_else(Error::from_win32)?;
    let name = i
        .name
        .replace(['\\', '/', ':', '*', '?', '"', '<', '>', '|'], "_");
    let mut dest = dir.join(format!("{name}.lnk"));
    for j in 2..1000 {
        if !dest.exists() {
            break;
        }
        dest = dir.join(format!("{name} ({j}).lnk"))
    }
    if dest.exists() {
        return Err(Error::from_win32());
    }
    if i.path.to_lowercase().ends_with(".lnk") {
        std::fs::copy(&i.path, dest).map_err(|_| Error::from_win32())?;
    } else {
        let obj: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        obj.SetPath(&HSTRING::from(&i.path))?;
        obj.SetArguments(&HSTRING::from(&i.args))?;
        obj.cast::<IPersistFile>()?
            .Save(&HSTRING::from(dest.as_os_str()), true)?
    }
    Ok(())
}
pub(super) fn quick_menu(hwnd: HWND) {
    let tools = start_index::tools();
    let term = terminal(&Prefs::load(), &tools);
    let mut a = vec![
        (1, term.name.clone()),
        (
            2,
            format!("{}  ·  {}", term.name, t("Администратор", "Admin")),
        ),
    ];
    for (n, i) in tools.iter().enumerate().filter(|(_, i)| {
        i.category <= 2 || i.path.ends_with("compmgmt.msc") || i.path.ends_with("ncpa.cpl")
    }) {
        a.push((10 + n, i.name.clone()));
        if i.category == 1 {
            a.push((
                100 + n,
                format!("{}  ·  {}", i.name, t("Администратор", "Admin")),
            ))
        }
    }
    let id = popup(hwnd, &a);
    match id {
        1 | 2 => {
            run(&term, id == 2);
        }
        10.. => {
            run(
                &tools[if id >= 100 { id - 100 } else { id - 10 }],
                id >= 100,
            );
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn start_ranking() {
        let mut ps = Item::new("Windows PowerShell", "powershell.exe");
        ps.aliases = "ps|повершелл".into();
        ps.category = 1;
        let items = [
            Item::new("Developer PowerShell", "dev.lnk"),
            Item::new("Git CMD", "git.exe"),
            Item::new("Command Prompt", "cmd.exe"),
            ps,
        ];
        for q in ["cmd", "сьв", "cmd.exe"] {
            assert_eq!(
                start_index::search(&items, q, &HashMap::new())[0].path,
                "cmd.exe"
            )
        }
        for q in [
            "ps",
            "зы",
            "powershell",
            "powerhsell",
            "powrshell",
            "повершелл",
        ] {
            assert_eq!(
                start_index::search(&items, q, &HashMap::new())[0].path,
                "powershell.exe",
                "{q}"
            )
        }
        assert!(
            start_index::search(&items, "", &HashMap::from([(items[1].id(), 4)]))[0].id()
                == items[1].id()
        );
    }
    #[test]
    fn start_groups_and_actions() {
        let cmd = custom(r#"Dev | C:\Program Files\Dev.exe | --project "a b""#).unwrap();
        assert_eq!(cmd.args, r#"--project "a b""#);
        assert!(cmd.elevated());
        assert!(custom("cmd /c echo test").is_none());
        assert!(!Item::new("test", "ms-settings:").elevated());
        let mut m = Menu::default();
        m.prefs.groups.push(("Dev".into(), vec![cmd.clone()]));
        m.prefs = serde_json::from_str(&serde_json::to_string(&m.prefs).unwrap()).unwrap();
        assert!(!m.prefs.history);
        m.tab = GROUP;
        assert_eq!(m.build(""), [cmd]);
        assert_eq!(m.build("=2+3")[0].path, "=5");
    }
}
