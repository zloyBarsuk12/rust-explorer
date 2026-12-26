use super::*;
#[path = "ui_flyout.rs"]
pub(super) mod flyout;
use std::sync::mpsc::Receiver;
use windows::{
    core::{w, HSTRING},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::GetDpiForWindow, Shell::ShellExecuteW, WindowsAndMessaging::*},
    },
};
const BG: u32 = 0x151822;
const CARD: u32 = 0x1e2331;
const BTN: u32 = 0x30364f;
const FG: u32 = 0xf1f3ff;
const DIM: u32 = 0xadb5d4;
const GREEN: u32 = 0x67e2c3;
const GOLD: u32 = 0xffc475;
#[derive(Clone, Copy)]
enum Action {
    Tab(usize),
    Event(u64),
    Row(usize),
    Ack,
    Quiet,
    Trust(bool),
    Details(bool),
    Admin,
    Export(bool),
    Clear,
    Search,
    Rules,
}
fn rect(left: i32, top: i32, w: i32, h: i32) -> RECT {
    RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}
fn color(c: u32) -> COLORREF {
    COLORREF(c.swap_bytes() >> 8)
}
struct Canvas {
    dc: HDC,
    fonts: [HFONT; 4],
    hits: Vec<(RECT, Action)>,
}
impl Canvas {
    unsafe fn new(dc: HDC) -> Self {
        SetBkMode(dc, TRANSPARENT);
        let fonts = [13, 15, 17, 23].map(|n| {
            CreateFontW(
                -n,
                0,
                0,
                0,
                if n > 15 { 600 } else { 400 },
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                0,
                0,
                CLEARTYPE_QUALITY.0 as u32,
                0,
                w!("Segoe UI"),
            )
        });
        Self {
            dc,
            fonts,
            hits: vec![],
        }
    }
    fn block(&self, r: RECT, c: u32, rad: i32) {
        if r.right <= r.left || r.bottom <= r.top {
            return;
        }
        unsafe {
            let b = CreateSolidBrush(color(c));
            if rad == 0 {
                FillRect(self.dc, &r, b);
            } else {
                let old = SelectObject(self.dc, b);
                let pen = SelectObject(self.dc, GetStockObject(NULL_PEN));
                let _ = RoundRect(self.dc, r.left, r.top, r.right + 1, r.bottom + 1, rad, rad);
                SelectObject(self.dc, pen);
                SelectObject(self.dc, old);
            }
            let _ = DeleteObject(b);
        }
    }
    fn label(&self, r: RECT, s: &str, c: u32, font: usize, right: bool) {
        if s.is_empty() || r.right <= r.left {
            return;
        }
        unsafe {
            let old = SelectObject(self.dc, self.fonts[font]);
            SetTextColor(self.dc, color(c));
            let mut txt: Vec<u16> = s.encode_utf16().collect();
            let mut area = r;
            DrawTextW(
                self.dc,
                &mut txt,
                &mut area,
                DT_NOPREFIX
                    | DT_SINGLELINE
                    | DT_VCENTER
                    | DT_END_ELLIPSIS
                    | if right { DT_RIGHT } else { DT_LEFT },
            );
            SelectObject(self.dc, old);
        }
    }
}
impl Drop for Canvas {
    fn drop(&mut self) {
        for f in self.fonts {
            unsafe {
                let _ = DeleteObject(f);
            }
        }
    }
}
impl Canvas {
    fn btn(&mut self, r: RECT, title: &str, a: Action, active: bool) {
        if matches!(a, Action::Tab(_)) {
            flyout::center(self, r, title, if active { GREEN } else { DIM }, 1);
            if active {
                self.block(
                    rect(r.left + 7, r.bottom - 2, r.right - r.left - 14, 3),
                    GREEN,
                    3,
                )
            }
        } else {
            self.block(r, if active { 0x1c4143 } else { 0x282e40 }, 14);
            if matches!(a, Action::Search) {
                self.label(
                    RECT {
                        left: r.left + 12,
                        ..r
                    },
                    title,
                    if active { FG } else { DIM },
                    0,
                    false,
                );
            } else {
                flyout::center(self, r, title, if active { GREEN } else { FG }, 0);
            }
        }
        self.hits.push((r, a))
    }
}
#[derive(Clone)]
enum Line {
    Event(Row),
    Bytes(u32, u64, u64, Arc<str>),
}
impl Line {
    fn id(&self) -> u64 {
        match self {
            Self::Event(r) => r.id,
            Self::Bytes(pid, ..) => u64::from(*pid),
        }
    }
    fn matches(&self, q: &str) -> bool {
        if q.is_empty() {
            return true;
        }
        match self {
            Self::Event(r) => format!(
                "{} {} {} {} {} {} {} {}",
                r.path,
                r.key.pid,
                r.local_label(),
                r.peer(),
                r.proto(),
                r.kind.title(),
                r.reason,
                r.time
            )
            .to_lowercase()
            .contains(q),
            Self::Bytes(pid, _, _, app) => format!("{pid} {app}").to_lowercase().contains(q),
        }
    }
    fn fields(&self) -> Vec<String> {
        match self {
            Self::Event(r) => vec![
                r.time.clone(),
                r.path.to_string(),
                r.key.pid.to_string(),
                r.proto().into(),
                r.kind.title().into(),
                r.key.local.to_string(),
                r.peer(),
                r.service().into(),
                r.reason.into(),
            ],
            Self::Bytes(pid, d, u, p) => {
                vec![p.to_string(), pid.to_string(), d.to_string(), u.to_string()]
            }
        }
    }
}
fn csv(s: &str) -> String {
    let guard = if s.trim_start().starts_with(['=', '+', '-', '@']) {
        "'"
    } else {
        ""
    };
    format!("\"{guard}{}\"", s.replace('"', "\"\""))
}
fn export(lines: &[Line], json: bool) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let mut dir = crate::known_folder::path(&windows::Win32::UI::Shell::FOLDERID_Downloads)
        .unwrap_or_else(folder);
    std::fs::create_dir_all(&dir)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    dir.push(format!(
        "RustGuard-{stamp}.{}",
        if json { "json" } else { "csv" }
    ));
    let mut f = std::io::BufWriter::new(std::fs::File::create_new(&dir)?);
    let headers: &[&str] = if matches!(lines.first(), Some(Line::Bytes(..))) {
        &["application", "pid", "received_bytes", "sent_bytes"]
    } else {
        &[
            "time",
            "application",
            "pid",
            "protocol",
            "direction",
            "local",
            "peer",
            "service_hint",
            "reason",
        ]
    };
    if json {
        write!(f, "[")?
    } else {
        write!(f, "\u{feff}{}\r\n", headers.join(","))?
    }
    for (i, line) in lines.iter().enumerate() {
        let fields = line.fields();
        if json {
            if i > 0 {
                write!(f, ",")?
            }
            let obj: std::collections::BTreeMap<_, _> =
                headers.iter().copied().zip(fields).collect();
            serde_json::to_writer(&mut f, &obj)?;
        } else {
            write!(
                f,
                "{}\r\n",
                fields.iter().map(|s| csv(s)).collect::<Vec<_>>().join(",")
            )?
        }
    }
    if json {
        write!(f, "]")?
    }
    f.flush()?;
    Ok(dir)
}
fn data(l: &Log, tab: usize, q: &str) -> Vec<Line> {
    let q = q.to_lowercase();
    if tab == 7 {
        let mut v: Vec<_> = l
            .traffic
            .iter()
            .map(|(&pid, (d, u, p))| Line::Bytes(pid, *d, *u, p.clone()))
            .filter(|x| x.matches(&q))
            .collect();
        v.sort_by_key(|x| match x {
            Line::Bytes(_, d, u, _) => std::cmp::Reverse(d.saturating_add(*u)),
            _ => unreachable!(),
        });
        return v;
    }
    let base: Box<dyn Iterator<Item = &Row> + '_> = if matches!(tab, 1 | 3) {
        Box::new(l.current.iter())
    } else {
        Box::new(l.history.iter())
    };
    base.filter(|r| match tab {
        0 => r.id > l.ack && !r.reason.is_empty() && !r.trusted(&l.rules),
        1 => r.key.peer.is_some(),
        3 => r.key.peer.is_none(),
        4 => matches!(r.kind, Kind::In | Kind::MaybeIn),
        5 => r.kind == Kind::Out,
        6 => r.kind.blocked(),
        _ => true,
    })
    .map(|r| Line::Event(r.clone()))
    .filter(|x| x.matches(&q))
    .collect()
}
struct View {
    g: Arc<Guard>,
    hits: Vec<(RECT, Action)>,
    tab: usize,
    q: String,
    scroll: usize,
    lines: Vec<Line>,
    selected: u64,
    details: String,
    pending: Option<(u64, Receiver<String>)>,
    scale: f32,
    last: u64,
    search: bool,
    popup: bool,
    pointer: Option<(i32, i32)>,
    reveal: bool,
}
impl View {
    fn reset(&mut self) {
        self.scroll = 0;
        self.selected = 0;
        self.details.clear()
    }
    fn choose(&mut self, _h: HWND, a: Action) {
        let g = self.g.clone();
        self.search = matches!(a, Action::Search);
        match a {
            Action::Tab(i) => {
                self.tab = i;
                self.reset()
            }
            Action::Event(_) => {}
            Action::Search => {}
            Action::Clear => {
                self.q.clear();
                self.reset()
            }
            Action::Row(i) => {
                if let Some(row) = self.lines.get(i) {
                    self.selected = row.id();
                    self.details.clear()
                }
            }
            Action::Ack => {
                let mut l = g.log.lock().unwrap();
                l.ack = self.last;
                notify(&g, &l);
                self.reset()
            }
            Action::Quiet => {
                let mut l = g.log.lock().unwrap();
                l.quiet = !l.quiet
            }
            Action::Export(json) => {
                if !self.lines.is_empty() {
                    self.details = match export(&self.lines, json) {
                        Ok(p) => p.display().to_string(),
                        Err(e) => e.to_string(),
                    }
                }
            }
            Action::Admin => {}
            Action::Rules => {
                if !g.admin {
                    self.change_rules(None)
                }
            }
            Action::Trust(app) => {
                if let Some(Line::Event(r)) = self.lines.iter().find(|r| r.id() == self.selected) {
                    let rule = if app {
                        Some(r.app_rule())
                    } else {
                        r.peer_rule()
                    };
                    if !g.admin && rule.is_some() {
                        self.change_rules(rule)
                    }
                }
            }
            Action::Details(dns) => {
                if self.pending.is_none() {
                    if let Some(Line::Event(r)) =
                        self.lines.iter().find(|r| r.id() == self.selected)
                    {
                        let r = r.clone();
                        let (tx, rx) = std::sync::mpsc::channel();
                        self.pending = Some((r.id, rx));
                        self.details = "…".into();
                        std::thread::spawn(move || {
                            let _ = tx.send(system::details(&r, dns));
                        });
                    }
                }
            }
        }
    }
    fn change_rules(&mut self, key: Option<String>) {
        let mut rules = self.g.log.lock().unwrap().rules.clone();
        if let Some(k) = key {
            if !rules.remove(&k) {
                if rules.len() >= 2048 {
                    return;
                }
                rules.insert(k);
            }
        } else {
            rules.clear()
        }
        let text = rules.iter().cloned().collect::<Vec<_>>().join("\n");
        match std::fs::create_dir_all(folder())
            .and_then(|_| crate::settings::save_atomic(&rules_path(), &text))
        {
            Ok(()) => {
                let mut l = self.g.log.lock().unwrap();
                l.rules = rules;
                notify(&self.g, &l);
                self.details = t(
                    "Изменены только уведомления Rust Guard",
                    "Only Rust Guard notifications changed",
                )
                .into()
            }
            Err(e) => self.details = e.to_string(),
        }
    }
    fn paint(&mut self, c: &mut Canvas, w: i32, h: i32) {
        if let Some((id, rx)) = &self.pending {
            match rx.try_recv() {
                Ok(s) => {
                    if *id == self.selected {
                        self.details = s
                    }
                    self.pending = None
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.pending = None,
                _ => {}
            }
        }
        let admin = self.g.admin;
        let l = self.g.log.lock().unwrap();
        self.last = l.id;
        self.lines = data(&l, self.tab, &self.q);
        let (count, quiet, etw, audit, limited, drops, rules) = (
            l.count(),
            l.quiet,
            l.etw,
            l.audit,
            l.limited || l.missing,
            l.dropped,
            l.rules.clone(),
        );
        drop(l);
        let lines = &self.lines;
        if !lines.iter().any(|r| r.id() == self.selected) {
            if self.selected != 0 {
                self.details.clear()
            }
            self.selected = lines.first().map_or(0, Line::id)
        }
        c.block(rect(0, 0, w, h), BG, 0);
        flyout::shield(c);
        c.label(rect(68, 13, 135, 38), "Rust Guard", FG, 3, false);
        c.label(
            rect(208, 16, w - 665, 34),
            &format!(
                "●  {}   ·   {}",
                if admin { "Live +" } else { "TCP / UDP" },
                lines.len()
            ),
            GREEN,
            1,
            false,
        );
        if !admin {
            c.btn(
                rect(w - 452, 14, 144, 30),
                t("Расширенный ↗", "Advanced ↗"),
                Action::Admin,
                false,
            );
            c.btn(
                rect(w - 300, 14, 122, 30),
                if quiet {
                    t("Без звука", "Silent")
                } else {
                    t("Уведомления", "Notifications")
                },
                Action::Quiet,
                !quiet,
            );
        } else {
            c.label(
                rect(w - 463, 13, 284, 30),
                &format!(
                    "ETW {}    ·    5157 {}",
                    if etw { "✓" } else { "—" },
                    if audit { "✓" } else { "—" }
                ),
                DIM,
                1,
                false,
            );
        }
        c.btn(
            rect(w - 170, 14, 150, 30),
            t("Всё просмотрено", "Mark all reviewed"),
            Action::Ack,
            true,
        );
        let tabs = [
            format!("{}  {count}", t("Проверить", "Review")),
            t("Активные", "Active").into(),
            t("История", "History").into(),
            t("Порты", "Ports").into(),
            t("Входящие", "Incoming").into(),
            t("Исходящие", "Outgoing").into(),
            t("Блокировки", "Blocked").into(),
            t("Трафик", "Traffic").into(),
        ];
        c.block(rect(20, 89, w - 40, 1), BTN, 0);
        let tw = (w - 36) / 8;
        for (i, s) in tabs.iter().enumerate() {
            c.btn(
                rect(20 + i as i32 * tw, 58, tw - 4, 32),
                s,
                Action::Tab(i),
                i == self.tab,
            )
        }
        c.btn(
            rect(20, 101, w - 202, 31),
            if self.q.is_empty() {
                t(
                    "Поиск по IP, порту, программе, PID или службе…",
                    "Search IP, port, app, PID or service…",
                )
            } else {
                &self.q
            },
            Action::Search,
            self.search,
        );
        c.btn(rect(w - 177, 101, 28, 31), "×", Action::Clear, false);
        c.btn(
            rect(w - 142, 101, 54, 31),
            "CSV",
            Action::Export(false),
            false,
        );
        c.btn(
            rect(w - 82, 101, 62, 31),
            "JSON",
            Action::Export(true),
            false,
        );
        let b = h - 169;
        let cap = ((b - 170) / 32).max(0) as usize;
        self.scroll = self.scroll.min(lines.len().saturating_sub(cap));
        if self.reveal {
            if let Some(i) = lines.iter().position(|v| v.id() == self.selected) {
                self.scroll = i
                    .saturating_sub(cap / 2)
                    .min(lines.len().saturating_sub(cap));
            }
            self.reveal = false
        }
        let cols = [
            28,
            110,
            w * 29 / 100,
            w * 40 / 100,
            w * 64 / 100,
            w - 126,
            w - 19,
        ];
        let traffic = self.tab == 7;
        let heads = if traffic {
            [
                "PID",
                t("Программа", "Application"),
                "",
                t("Принято, байт", "Received, bytes"),
                t("Отдано, байт", "Sent, bytes"),
                "",
            ]
        } else {
            [
                t("Время", "Time"),
                t("Программа", "Application"),
                t("Событие", "Event"),
                t("Локальный адрес", "Local endpoint"),
                t("Удалённый адрес", "Remote endpoint"),
                t("Служба", "Service"),
            ]
        };
        for i in 0..6 {
            c.label(
                rect(cols[i], 136, cols[i + 1] - cols[i] - 4, 30),
                heads[i],
                DIM,
                0,
                false,
            )
        }
        if lines.is_empty() {
            let msg = match self.tab {
                6 | 7 if !admin => t(
                    "Откройте расширенный режим с правами администратора",
                    "Open advanced mode as administrator",
                ),
                6 if !audit => t("Журнал безопасности недоступен", "Security log unavailable"),
                6 => t(
                    "Нет событий 5157. Необходим включённый аудит отказов Windows.",
                    "No 5157 events. Windows failure auditing must be enabled.",
                ),
                7 if !etw => t(
                    "Сеанс ETW недоступен или уже открыт",
                    "ETW unavailable or already in use",
                ),
                0 if self.q.is_empty() => t("Нет новых предупреждений", "No new alerts"),
                5 if !etw => t(
                    "Для подтверждения направления нужен режим ETW",
                    "ETW is required to confirm direction",
                ),
                _ => t("Нет совпадений", "No matches"),
            };
            c.label(rect(32, 178, w - 64, 34), msg, DIM, 2, false)
        }
        for (i, r) in lines.iter().enumerate().skip(self.scroll).take(cap) {
            let y = 167 + (i - self.scroll) as i32 * 32;
            let a = rect(19, y, w - 40, 31);
            let selected = self.selected == r.id();
            if selected || i % 2 == 0 {
                c.block(a, if selected { 0x263e50 } else { CARD }, 7)
            }
            let (values, accent) = match r {
                Line::Event(e) => (
                    [
                        e.time.split_whitespace().last().unwrap_or_default().into(),
                        e.app().into(),
                        e.kind.title().into(),
                        e.key.local.to_string(),
                        e.peer(),
                        format!("{} {}", e.proto(), e.service()),
                    ],
                    if e.kind.blocked() || !e.reason.is_empty() && !e.trusted(&rules) {
                        GOLD
                    } else {
                        GREEN
                    },
                ),
                Line::Bytes(pid, d, u, p) => (
                    [
                        pid.to_string(),
                        p.rsplit('\\').next().unwrap_or(p).into(),
                        String::new(),
                        d.to_string(),
                        u.to_string(),
                        String::new(),
                    ],
                    GREEN,
                ),
            };
            for j in 0..6 {
                c.label(
                    rect(cols[j], y, cols[j + 1] - cols[j] - 6, 31),
                    &values[j],
                    if j == 2 {
                        accent
                    } else if j == 0 {
                        DIM
                    } else {
                        FG
                    },
                    0,
                    false,
                )
            }
            c.hits.push((a, Action::Row(i)));
        }
        if lines.len() > cap {
            let n = lines.len() as i32;
            let v = b - 170;
            let thumb = (v * cap as i32 / n).max(8);
            c.block(
                rect(
                    w - 14,
                    167 + (v - thumb) * self.scroll as i32 / (n - cap as i32),
                    4,
                    thumb,
                ),
                DIM,
                4,
            );
        }
        c.block(rect(18, b, w - 36, 130), CARD, 14);
        match lines.iter().find(|r| r.id() == self.selected) {
            Some(Line::Event(r)) => {
                let reason = if r.trusted(&rules) {
                    t("Доверенное", "Trusted")
                } else if !r.reason.is_empty() {
                    r.reason
                } else {
                    r.kind.title()
                };
                c.label(
                    rect(30, b + 3, w - 60, 27),
                    &format!(
                        "{}  ·  PID {}  ·  {}  ·  {}  ·  {}",
                        reason,
                        r.key.pid,
                        r.proto(),
                        r.local_label(),
                        r.peer()
                    ),
                    GREEN,
                    1,
                    false,
                );
                c.label(rect(30, b + 30, w - 60, 26), &r.path, FG, 0, false);
                c.btn(
                    rect(30, b + 60, 144, 28),
                    t("Подпись и GeoIP", "Signature & GeoIP"),
                    Action::Details(false),
                    false,
                );
                if r.key.peer.is_some() {
                    c.btn(
                        rect(180, b + 60, 78, 28),
                        "DNS PTR",
                        Action::Details(true),
                        false,
                    )
                }
                if !admin {
                    if let Some(k) = r.peer_rule() {
                        let on = rules.contains(&k);
                        c.btn(
                            rect(265, b + 60, 136, 28),
                            if on {
                                t("Забыть IP", "Untrust IP")
                            } else {
                                t("Доверять IP", "Trust IP")
                            },
                            Action::Trust(false),
                            on,
                        )
                    }
                    if std::path::Path::new(r.path.as_ref()).is_absolute() {
                        let on = rules.contains(&r.app_rule());
                        c.btn(
                            rect(407, b + 60, 188, 28),
                            if on {
                                t("Забыть программу", "Untrust app")
                            } else {
                                t("Доверять программе", "Trust application")
                            },
                            Action::Trust(true),
                            on,
                        )
                    }
                }
            }
            Some(Line::Bytes(pid, _, _, p)) => c.label(
                rect(30, b + 9, w - 60, 30),
                &format!("PID {pid}  ·  {p}"),
                FG,
                1,
                false,
            ),
            _ => c.label(
                rect(30, b + 8, w - 60, 35),
                t(
                    "Выберите строку для подробностей",
                    "Select a row for details",
                ),
                DIM,
                1,
                false,
            ),
        }
        if !admin && !rules.is_empty() {
            c.btn(
                rect(w - 207, b + 60, 176, 28),
                &format!("{} ({})", t("Сброс доверия", "Clear trusted"), rules.len()),
                Action::Rules,
                false,
            )
        }
        c.label(rect(30, b + 94, w - 60, 28), &self.details, DIM, 0, false);
        let s = if limited || drops > 0 {
            format!(
                "{} · {drops}",
                t("Неполные данные. Потери ETW", "Partial results. ETW drops")
            )
        } else if traffic {
            t(
                "Суммарно за расширенный сеанс  ·  TCP и UDP",
                "Advanced session totals  ·  TCP and UDP",
            )
            .into()
        } else {
            t("Обновление 1 с   ·   Вход? — оценка по порту   ·   Связь — направление неизвестно   ·   История до 512 событий","Refresh 1 s   ·   In? — inferred from port   ·   Connected — unknown direction   ·   Last 512 events").into()
        };
        c.label(rect(20, b + 132, w - 40, 34), &s, DIM, 0, false);
        self.hits = std::mem::take(&mut c.hits)
    }
}
unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut View;
    if ptr.is_null() {
        return DefWindowProcW(h, msg, wp, lp);
    }
    let s = &mut *ptr;
    match msg {
        flyout::OPEN_TAB if !s.popup && wp.0 < 8 => {
            s.q.clear();
            s.choose(h, Action::Tab(wp.0));
            s.selected = lp.0 as u64;
            s.reveal = s.selected != 0;
        }
        WM_MOUSEMOVE if s.popup => {
            s.pointer = Some((
                (lp.0 as i16 as f32 / s.scale) as i32,
                ((lp.0 >> 16) as i16 as f32 / s.scale) as i32,
            ));
        }
        WM_ACTIVATE if s.popup && wp.0 & 65535 == 0 => {
            let _ = PostMessageW(h, WM_CLOSE, WPARAM(0), LPARAM(0));
            return LRESULT(0);
        }
        WM_CHAR if s.popup => {
            if wp.0 == 27 {
                let _ = DestroyWindow(h);
            }
            return LRESULT(0);
        }
        WM_GETMINMAXINFO if !s.popup => {
            let info = &mut *(lp.0 as *mut MINMAXINFO);
            info.ptMinTrackSize = POINT {
                x: (850. * s.scale) as i32,
                y: (510. * s.scale) as i32,
            };
            return LRESULT(0);
        }
        WM_DESTROY => {
            SetWindowLongPtrW(h, GWLP_USERDATA, 0);
            PostQuitMessage(0);
            return LRESULT(0);
        }
        WM_TIMER => {
            if s.g.stop.load(Acquire) {
                let _ = DestroyWindow(h);
                return LRESULT(0);
            }
            if IsIconic(h).as_bool() {
                return LRESULT(0);
            }
        }
        WM_SIZE => {}
        WM_MOUSEWHEEL => {
            s.scroll = s
                .scroll
                .saturating_add_signed(if (wp.0 >> 16) as i16 > 0 { -3 } else { 3 })
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wp.0 as u32) {
                match ch {
                    '\u{3}' => {
                        if let Some(line) = s.lines.iter().find(|line| line.id() == s.selected) {
                            crate::punto::copy_text_to_clipboard(&line.fields().join("\t"));
                        }
                        return LRESULT(0);
                    }
                    '\u{8}' => {
                        s.q.pop();
                    }
                    '\u{1b}' => {
                        s.q.clear();
                        s.search = false
                    }
                    x if !x.is_control() && s.q.len() < 256 => {
                        s.q.push(x);
                        s.search = true
                    }
                    _ => {}
                }
                s.reset()
            }
        }
        WM_LBUTTONDOWN => {
            let x = (lp.0 as i16 as f32 / s.scale) as i32;
            let y = ((lp.0 >> 16) as i16 as f32 / s.scale) as i32;
            if let Some((_, a)) = s
                .hits
                .iter()
                .find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
                .copied()
            {
                if s.popup && !matches!(a, Action::Ack) {
                    match a {
                        Action::Tab(i) => super::show(Some((i, 0))),
                        Action::Event(id) => super::show(Some((2, id))),
                        _ => {}
                    }
                    let _ = DestroyWindow(h);
                    return LRESULT(0);
                } else if matches!(a, Action::Admin) {
                    if let Ok(p) = std::env::current_exe() {
                        let rc = ShellExecuteW(
                            h,
                            w!("runas"),
                            &HSTRING::from(p.as_os_str()),
                            w!("--guard-live"),
                            None,
                            SW_SHOWNORMAL,
                        );
                        if rc.0 as isize <= 32 && GetWindowLongPtrW(h, GWLP_USERDATA) != 0 {
                            (*ptr).details =
                                t("Расширенный режим не запущен", "Advanced mode not started")
                                    .into()
                        }
                    }
                } else if matches!(a, Action::Rules) {
                    let ok = MessageBoxW(
                        h,
                        &HSTRING::from(t(
                            "Удалить все исключения Rust Guard?",
                            "Remove all Rust Guard exceptions?",
                        )),
                        w!("Rust Guard"),
                        MB_YESNO | MB_DEFBUTTON2,
                    ) == IDYES;
                    if ok && GetWindowLongPtrW(h, GWLP_USERDATA) != 0 {
                        (*ptr).choose(h, a)
                    }
                } else {
                    s.choose(h, a)
                }
            }
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(h, &mut ps);
            let mut r = RECT::default();
            let _ = GetClientRect(h, &mut r);
            let (w, hg) = (r.right, r.bottom);
            if w > 0 && hg > 0 {
                let mem = CreateCompatibleDC(dc);
                let bmp = CreateCompatibleBitmap(dc, w, hg);
                if !mem.0.is_null() && !bmp.0.is_null() {
                    let old = SelectObject(mem, bmp);
                    let dpi = GetDpiForWindow(h).max(96) as i32;
                    s.scale = dpi as f32 / 96.;
                    SetMapMode(mem, MM_ANISOTROPIC);
                    let _ = SetWindowExtEx(mem, 96, 96, None);
                    let _ = SetViewportExtEx(mem, dpi, dpi, None);
                    if s.popup {
                        s.peek(&mut Canvas::new(mem))
                    } else {
                        s.paint(
                            &mut Canvas::new(mem),
                            (w * 96 + dpi - 1) / dpi,
                            (hg * 96 + dpi - 1) / dpi,
                        );
                    }
                    SetMapMode(mem, MM_TEXT);
                    let _ = BitBlt(dc, 0, 0, w, hg, mem, 0, 0, SRCCOPY);
                    SelectObject(mem, old);
                }
                let _ = DeleteObject(bmp);
                let _ = DeleteDC(mem);
            }
            let _ = EndPaint(h, &ps);
            return LRESULT(0);
        }
        _ => return DefWindowProcW(h, msg, wp, lp),
    }
    let _ = InvalidateRect(h, None, false);
    LRESULT(0)
}
pub(super) fn run(
    g: Arc<Guard>,
    anchor: Option<flyout::Anchor>,
    selection: Option<(usize, u64)>,
) -> windows::core::Result<()> {
    unsafe {
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        let popup = anchor.is_some();
        let name = if popup {
            w!("RustGuardFlyout")
        } else {
            w!("RustExplorerGuard")
        };
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: name,
            ..Default::default()
        });
        let dpi = windows::Win32::UI::HiDpi::GetDpiForSystem().max(96) as i32;
        let width = (1070 * dpi / 96).min(GetSystemMetrics(SM_CXSCREEN));
        let height = (713 * dpi / 96).min(GetSystemMetrics(SM_CYSCREEN) - 60);
        let (x, y, width, height) = anchor.as_ref().map(|a| a.bounds()).unwrap_or((
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            width,
            height,
        ));
        let h = CreateWindowExW(
            if popup {
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST
            } else {
                Default::default()
            },
            name,
            if g.admin {
                w!("Rust Guard   ·   Live +")
            } else {
                w!("Rust Guard   ·   Rust Explorer")
            },
            if popup { WS_POPUP } else { WS_OVERLAPPEDWINDOW },
            x,
            y,
            width,
            height,
            None,
            None,
            instance,
            None,
        )?;
        use windows::Win32::Graphics::Dwm::*;
        let _ = DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &1i32 as *const _ as _, 4);
        let _ = DwmSetWindowAttribute(h, DWMWA_WINDOW_CORNER_PREFERENCE, &2i32 as *const _ as _, 4);
        let tab = if let Some((i, _)) = selection {
            i
        } else if g.admin {
            7
        } else if g.count.load(Relaxed) > 0 {
            0
        } else {
            1
        };
        let mut state = Box::new(View {
            g: g.clone(),
            hits: vec![],
            tab,
            q: String::new(),
            scroll: 0,
            lines: vec![],
            selected: selection.map_or(0, |(_, id)| id),
            popup,
            pointer: None,
            reveal: selection.is_some(),
            details: String::new(),
            pending: None,
            scale: dpi as f32 / 96.,
            last: 0,
            search: false,
        });
        SetWindowLongPtrW(h, GWLP_USERDATA, (&mut *state as *mut View) as isize);
        if popup {
            POPUP.store(h.0 as isize, Release)
        } else {
            g.window.store(h.0 as isize, Release);
        }
        SetTimer(h, 1, 1000, None);
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetForegroundWindow(h);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Row {
        Row {
            key: Key {
                pid: 42,
                udp: false,
                local: "192.0.2.1:3389".parse().unwrap(),
                peer: Some("192.0.2.2:9090".parse().unwrap()),
            },
            path: r"C:\Demo.exe".into(),
            kind: Kind::MaybeIn,
            time: "12:20:32".into(),
            reason: "",
            id: 0,
        }
    }
    #[test]
    fn filters_trust_review_baseline_and_limits() {
        let mut l = Log::default();
        let mut r = sample();
        assert_eq!(r.service(), "RDP");
        l.add(r.clone(), true);
        l.add(r.clone(), false);
        assert_eq!(l.count(), 0);
        r.key.peer = Some("192.0.2.3:90".parse().unwrap());
        l.add(r.clone(), false);
        assert_eq!(data(&l, 0, "DeMo").len(), 1);
        assert_eq!(data(&l, 4, "rdp").len(), 3);
        assert!(data(&l, 5, "").is_empty());
        l.rules.insert(r.peer_rule().unwrap());
        assert_eq!(l.count(), 0);
        l.rules.clear();
        assert_eq!(l.count(), 1);
        l.ack = l.id;
        assert_eq!(l.count(), 0);
        for _ in 0..600 {
            l.add(r.clone(), false);
        }
        assert_eq!(l.history.len(), LIMIT);
        assert_eq!(csv("=12"), "\"'=12\"");
        assert_eq!(csv("a\"b"), "\"a\"\"b\"");
    }
    #[test]
    fn guard_setting() {
        use crate::settings::AppSettings;
        let s = AppSettings::parse_ini("taskbar_guard=false\ntaskbar_network=true\n");
        assert!(!s.taskbar_guard && s.taskbar_network);
        assert!(!AppSettings::parse_ini(&s.to_ini_string()).taskbar_guard);
        assert!(AppSettings::parse_ini("").taskbar_guard);
    }
    #[test]
    fn local_tcp_udp_owners() {
        use std::net::*;
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(tcp.local_addr().unwrap()).unwrap();
        let (_socket, remote) = tcp.accept().unwrap();
        let (keys, _) = system::snapshot();
        for (local, peer, udp) in [
            (tcp.local_addr().unwrap(), None, false),
            (udp.local_addr().unwrap(), None, true),
            (
                client.local_addr().unwrap(),
                Some(tcp.local_addr().unwrap()),
                false,
            ),
            (tcp.local_addr().unwrap(), Some(remote), false),
        ] {
            assert!(keys.contains(&Key {
                pid: std::process::id(),
                local,
                peer,
                udp
            }));
        }
    }
}
#[test]
#[ignore = "local desktop smoke test: use isolated APPDATA"]
fn guard_smoke() {
    let before = crate::renderer::process_memory().PrivateWorkingSetSize;
    let g = new(false, 0);
    std::thread::sleep(Duration::from_millis(3400));
    let collected = crate::renderer::process_memory().PrivateWorkingSetSize;
    assert!(!g.log.lock().unwrap().current.is_empty());
    g.stop.store(true, Release);
    let mut view = View {
        g,
        hits: vec![],
        tab: 0,
        q: String::new(),
        scroll: 0,
        lines: vec![],
        selected: 0,
        popup: false,
        pointer: None,
        reveal: false,
        details: String::new(),
        pending: None,
        scale: 1.,
        last: 0,
        search: false,
    };
    unsafe {
        let screen = GetDC(HWND::default());
        let mem = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, 1000, 620);
        let old = SelectObject(mem, bmp);
        for i in 0..8 {
            view.choose(HWND::default(), Action::Tab(i));
            view.paint(&mut Canvas::new(mem), 1000, 620);
            assert_eq!(
                view.hits
                    .iter()
                    .filter(|(_, a)| matches!(a, Action::Tab(_)))
                    .count(),
                8
            );
            assert!(view
                .hits
                .iter()
                .all(|(r, _)| r.left >= 0 && r.right <= 1000 && r.bottom <= 620));
            assert_eq!(GetPixel(mem, 1, 1), color(BG));
        }
        SelectObject(mem, old);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem);
        ReleaseDC(HWND::default(), screen);
    }
    println!(
        "Guard standalone private working set delta (KiB) {}",
        collected.saturating_sub(before) / 1024
    );
}
#[test]
#[ignore = "desktop test, opens Rust Guard without changing taskbar settings"]
fn guard_flyout_desktop() {
    fn wait(ok: impl Fn() -> bool) {
        for _ in 0..100 {
            if ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(40))
        }
        panic!("Guard window transition timed out");
    }
    let g = new(false, 0);
    *INSTANCE.lock().unwrap() = Some(g.clone());
    let open = || {
        toggle(450, 650, 700, 96);
        wait(|| !matches!(POPUP.load(Acquire), 0 | -1));
        std::thread::sleep(Duration::from_millis(280));
        let h = HWND(POPUP.load(Acquire) as *mut _);
        assert!(unsafe { IsWindowVisible(h) }.as_bool());
        h
    };
    let closed = || wait(|| POPUP.load(Acquire) == 0);
    open();
    toggle(450, 650, 700, 96);
    closed();
    let h = open();
    unsafe {
        PostMessageW(h, WM_CHAR, WPARAM(27), LPARAM(0)).unwrap();
    }
    closed();
    let h = open();
    unsafe {
        let d = GetDpiForWindow(h) as isize;
        PostMessageW(
            h,
            WM_LBUTTONDOWN,
            WPARAM(1),
            LPARAM(200 * d / 96 + ((370 * d / 96) << 16)),
        )
        .unwrap();
    }
    closed();
    wait(|| g.window.load(Acquire) != 0);
    let monitor = HWND(g.window.load(Acquire) as *mut _);
    std::thread::sleep(Duration::from_millis(220));
    assert!(unsafe { IsWindowVisible(monitor) }.as_bool());
    unsafe {
        PostMessageW(monitor, WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap();
    }
    wait(|| !g.opened.load(Acquire));
    enable(HWND::default(), false);
}
