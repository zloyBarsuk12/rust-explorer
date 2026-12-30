//! Rust Guard. Only local socket metadata is sampled. The taskbar never waits on the collector.
mod system;
mod trace;
mod ui;
use crate::lang::t;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering::*},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use windows::Win32::Foundation::HWND;

const LIMIT: usize = 512;
const MAX_ACTIVE: usize = 8192;
static INSTANCE: Mutex<Option<Arc<Guard>>> = Mutex::new(None);
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
struct Key {
    pid: u32,
    local: SocketAddr,
    peer: Option<SocketAddr>,
    udp: bool,
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Listen,
    Bound,
    In,
    Out,
    MaybeIn,
    Unknown,
    DeniedIn,
    DeniedOut,
}
impl Kind {
    fn title(self) -> &'static str {
        use Kind::*;
        match self {
            Listen => t("Слушает", "Listen"),
            Bound => t("UDP · порт", "UDP port"),
            In => t("↙ Вход", "↙ In"),
            Out => t("↗ Выход", "↗ Out"),
            MaybeIn => t("↙ Вход?", "↙ In?"),
            Unknown => t("Связь", "Connected"),
            DeniedIn => t("× Вход", "× In"),
            DeniedOut => t("× Выход", "× Out"),
        }
    }
    fn blocked(self) -> bool {
        matches!(self, Self::DeniedIn | Self::DeniedOut)
    }
}
#[derive(Clone)]
struct Row {
    key: Key,
    kind: Kind,
    path: Arc<str>,
    time: String,
    id: u64,
    reason: &'static str,
}
impl Row {
    fn app(&self) -> &str {
        self.path.rsplit(['\\', '/']).next().unwrap_or(&self.path)
    }
    fn app_rule(&self) -> String {
        format!("app:{}", self.path.to_lowercase())
    }
    fn peer_rule(&self) -> Option<String> {
        self.key.peer.map(|s| format!("ip:{}", s.ip()))
    }
    fn trusted(&self, rules: &HashSet<String>) -> bool {
        rules.contains(&self.app_rule()) || self.peer_rule().is_some_and(|s| rules.contains(&s))
    }
    fn service(&self) -> &'static str {
        if self.kind == Kind::Unknown {
            return "";
        }
        let port = if matches!(self.kind, Kind::Out | Kind::DeniedOut) {
            self.key.peer.map(|s| s.port()).unwrap_or_default()
        } else {
            self.key.local.port()
        };
        match port {
            22 => "SSH",
            3389 => "RDP",
            445 | 139 => "SMB",
            5985 | 5986 => "WinRM",
            5900 => "VNC",
            _ => "",
        }
    }
    fn proto(&self) -> &'static str {
        if self.key.udp {
            "UDP"
        } else {
            "TCP"
        }
    }
    fn peer(&self) -> String {
        self.key
            .peer
            .map(|s| s.to_string())
            .unwrap_or_else(|| "—".into())
    }
}
#[derive(Default)]
struct Log {
    current: Vec<Row>,
    history: VecDeque<Row>,
    rules: HashSet<String>,
    seen: HashSet<String>,
    id: u64,
    ack: u64,
    quiet: bool,
    etw: bool,
    audit: bool,
    limited: bool,
    missing: bool,
    traffic: HashMap<u32, (u64, u64, Arc<str>)>,
    dropped: u64,
}
impl Log {
    fn add(&mut self, mut row: Row, baseline: bool) -> Row {
        self.id += 1;
        row.id = self.id;
        let outside = !row.key.local.ip().is_loopback()
            && !row.key.peer.is_some_and(|p| p.ip().is_loopback());
        let incoming = matches!(row.kind, Kind::In | Kind::MaybeIn | Kind::DeniedIn);
        let listen = matches!(row.kind, Kind::Listen | Kind::Bound);
        let key = if incoming || listen {
            format!(
                "{:?}:{}:{}:{}",
                row.kind,
                row.path,
                row.key.local.port(),
                row.key.peer.map(|p| p.ip().to_string()).unwrap_or_default()
            )
        } else {
            row.app_rule()
        };
        if self.seen.len() >= 4096 {
            self.seen.clear()
        }
        let new = self.seen.insert(key);
        if outside && !baseline && new {
            row.reason = if row.kind.blocked() {
                t("Блокировка Windows", "Windows blocked")
            } else if incoming && !row.service().is_empty() {
                t("Новый адрес удалённого доступа", "New remote access peer")
            } else if incoming {
                t("Новый источник подключения", "New incoming peer")
            } else if listen && (!row.key.udp || row.key.local.port() < 49152) {
                t("Новый сетевой порт", "New network port")
            } else if row.kind == Kind::Out || row.kind == Kind::Unknown {
                t("Новая сетевая программа", "New network app")
            } else {
                ""
            };
        }
        if self.history.len() >= LIMIT {
            self.history.pop_back();
        }
        self.history.push_front(row.clone());
        row
    }
    fn count(&self) -> usize {
        self.history
            .iter()
            .take_while(|r| r.id > self.ack)
            .filter(|r| !r.reason.is_empty() && !r.trusted(&self.rules))
            .count()
    }
}
struct Guard {
    log: Mutex<Log>,
    stop: AtomicBool,
    opened: AtomicBool,
    window: AtomicIsize,
    count: AtomicUsize,
    admin: bool,
    taskbar: isize,
}
fn folder() -> PathBuf {
    PathBuf::from(crate::lang::base().unwrap_or_default())
        .join("rust-explorer")
        .join("guard")
}
fn rules_path() -> PathBuf {
    folder().join("trusted.txt")
}
fn new(admin: bool, taskbar: isize) -> Arc<Guard> {
    let g = Arc::new(Guard {
        log: Mutex::new(Log::default()),
        stop: AtomicBool::new(false),
        opened: AtomicBool::new(false),
        window: AtomicIsize::new(0),
        count: AtomicUsize::new(0),
        admin,
        taskbar,
    });
    let worker = g.clone();
    let handle = std::thread::spawn(move || collect(worker));
    if admin {
        *TRACE_WORKER.lock().unwrap() = Some(handle);
    }
    g
}
pub fn enable(hwnd: HWND, on: bool) {
    let Ok(mut slot) = INSTANCE.lock() else {
        return;
    };
    if !on {
        if let Some(g) = slot.take() {
            g.stop.store(true, Release);
        }
    } else if slot.is_none() {
        *slot = Some(new(false, hwnd.0 as isize));
    }
}
pub fn badge() -> usize {
    INSTANCE
        .try_lock()
        .ok()
        .and_then(|v| v.as_ref().map(|g| g.count.load(Relaxed)))
        .unwrap_or(0)
}
static POPUP: AtomicIsize = AtomicIsize::new(0);
pub fn dismiss() {
    let raw = POPUP.load(Acquire);
    if raw != 0 && raw != -1 {
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::*;
            let _ = PostMessageW(
                HWND(raw as *mut _),
                WM_CLOSE,
                windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM(0),
            );
        }
    }
}
pub fn toggle(x: i32, top: i32, bottom: i32, dpi: i32) {
    let Some(g) = INSTANCE.lock().ok().and_then(|s| s.clone()) else {
        return;
    };
    if POPUP.compare_exchange(0, -1, AcqRel, Acquire).is_err() {
        dismiss();
        return;
    }
    std::thread::spawn(move || {
        let _ = ui::run(
            g,
            Some(ui::flyout::Anchor {
                x,
                top,
                bottom,
                dpi,
            }),
            None,
        );
        POPUP.store(0, Release);
    });
}
pub fn open_monitor(){ show(None) }
fn show(selection: Option<(usize, u64)>) {
    let Some(g) = INSTANCE.lock().ok().and_then(|s| s.clone()) else {
        return;
    };
    if g.opened.swap(true, AcqRel) {
        let h = HWND(g.window.load(Acquire) as *mut _);
        if !h.0.is_null() {
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::*;
                if let Some((tab, id)) = selection {
                    let _ = PostMessageW(
                        h,
                        ui::flyout::OPEN_TAB,
                        windows::Win32::Foundation::WPARAM(tab),
                        windows::Win32::Foundation::LPARAM(id as isize),
                    );
                }
                let _ = ShowWindowAsync(h, SW_RESTORE);
                let _ = SetForegroundWindow(h);
            }
        }
        return;
    }
    std::thread::spawn(move || {
        let _ = ui::run(g.clone(), None, selection);
        g.window.store(0, Release);
        g.opened.store(false, Release);
    });
}
pub fn extended() {
    let g = new(true, 0);
    let _ = ui::run(g.clone(), None, None);
    g.stop.store(true, Release);
    // The trace controller is owned by the worker. Join before leaving this process.
    if let Some(handle) = TRACE_WORKER.lock().unwrap().take() {
        let _ = handle.join();
    }
}
static TRACE_WORKER: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
fn notify(g: &Guard, log: &Log) {
    let n = log.count();
    if g.count.swap(n, Relaxed) != n && g.taskbar != 0 {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                HWND(g.taskbar as *mut _),
                None,
                false,
            );
        }
    }
}
fn path(pid: u32) -> Arc<str> {
    match pid {
        0 => "System".into(),
        4 => "System".into(),
        _ => crate::sys_controls::get_process_exe_path(pid)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("PID {pid}"))
            .into(),
    }
}
fn collect(g: Arc<Guard>) {
    let mut first = true;
    let mut last_notice = None::<Instant>;
    let mut watermark = 0;
    let mut cycle = 0u32;
    let mut trace = if g.admin {
        trace::Session::start()
    } else {
        None
    };
    let rules = std::fs::read_to_string(rules_path()).unwrap_or_default();
    {
        let mut l = g.log.lock().unwrap();
        l.rules = rules.lines().take(2048).map(String::from).collect();
        l.etw = trace.is_some();
    }
    while !g.stop.load(Acquire) {
        let now = Instant::now();
        let (keys, missing) = system::snapshot();
        let listeners: HashSet<_> = keys
            .iter()
            .filter(|k| k.peer.is_none() && !k.udp)
            .map(|k| (k.pid, k.local.port(), k.local.ip()))
            .collect();
        let mut processes = HashMap::new();
        let mut exe = |pid| processes.entry(pid).or_insert_with(|| path(pid)).clone();
        let stamp = system::time();
        let mut rows: Vec<_> = keys
            .iter()
            .map(|&key| {
                let ip = key.local.ip();
                let any = if ip.is_ipv4() {
                    IpAddr::from([0; 4])
                } else {
                    IpAddr::from([0; 16])
                };
                let listening = [ip, any]
                    .iter()
                    .any(|a| listeners.contains(&(key.pid, key.local.port(), *a)));
                let kind = if key.udp {
                    Kind::Bound
                } else if key.peer.is_none() {
                    Kind::Listen
                } else if listening {
                    Kind::MaybeIn
                } else {
                    Kind::Unknown
                };
                Row {
                    key,
                    kind,
                    path: exe(key.pid),
                    id: 0,
                    time: stamp.clone(),
                    reason: "",
                }
            })
            .collect();
        let audit = if g.admin && cycle % 3 == 0 {
            Some(system::blocked(&mut watermark))
        } else {
            None
        };
        let (mut events, totals, drops) = trace.as_mut().map(|s| s.drain()).unwrap_or_default();
        let traffic: Vec<_> = totals
            .into_iter()
            .map(|(pid, (down, up))| (pid, down, up, exe(pid)))
            .collect();
        let mut extra = Vec::new();
        for (mut key, kind) in events.drain(..) {
            if kind == Kind::In && !keys.contains(&key) {
                if let Some(peer) = key.peer {
                    let reversed = Key {
                        local: peer,
                        peer: Some(key.local),
                        ..key
                    };
                    if keys.contains(&reversed) {
                        key = reversed
                    }
                }
            }
            extra.push(Row {
                key,
                kind,
                path: exe(key.pid),
                id: 0,
                time: stamp.clone(),
                reason: "",
            });
        }
        if g.stop.load(Acquire) {
            break;
        }
        {
            let mut l = g.log.lock().unwrap();
            let start_id = l.id;
            l.missing = missing;
            l.limited = keys.len() >= MAX_ACTIVE;
            l.dropped += drops;
            if let Some(a) = audit {
                l.audit = a.is_some();
                if let Some(records) = a {
                    for r in records {
                        l.add(r, first);
                    }
                }
            }
            for (pid, down, up, name) in traffic {
                if l.traffic.len() >= 1024 && !l.traffic.contains_key(&pid) {
                    l.dropped += 1;
                    continue;
                }
                let e = l.traffic.entry(pid).or_insert((0, 0, name.clone()));
                if e.2 != name {
                    *e = (0, 0, name)
                }
                e.0 = e.0.saturating_add(down);
                e.1 = e.1.saturating_add(up);
            }
            let mut previous: HashMap<_, _> = std::mem::take(&mut l.current)
                .into_iter()
                .map(|r| (r.key, r))
                .collect();
            for event in extra {
                if let Some(old) = previous
                    .get_mut(&event.key)
                    .filter(|r| r.path == event.path)
                {
                    old.kind = event.kind;
                    if let Some(row) = l.history.iter_mut().find(|r| r.id == old.id) {
                        row.kind = event.kind;
                    }
                    continue;
                }
                let updated = l.add(event, first);
                previous.insert(updated.key, updated);
            }
            for r in &mut rows {
                if let Some(prev) = previous.remove(&r.key).filter(|p| p.path == r.path) {
                    *r = prev;
                } else {
                    *r = l.add(r.clone(), first);
                }
            }
            rows.sort_unstable_by_key(|r| std::cmp::Reverse(r.id));
            l.current = rows;
            notify(&g, &l);
            if !g.admin && !l.quiet && last_notice.is_none_or(|d| d.elapsed().as_secs() >= 30) {
                if let Some(r) = l.history.iter().take_while(|r| r.id > start_id).find(|r| {
                    !r.reason.is_empty()
                        && !r.trusted(&l.rules)
                        && matches!(r.kind, Kind::In | Kind::MaybeIn | Kind::Listen)
                }) {
                    crate::tray_host::notify_shell_toast_app(
                        "Rust Guard",
                        r.reason,
                        &format!(
                            "{} · {} · {} · {}",
                            r.app(),
                            r.kind.title(),
                            r.local_label(),
                            r.peer()
                        ),
                    );
                    last_notice = Some(Instant::now());
                }
            }
        }
        first = false;
        cycle = cycle.wrapping_add(1);
        std::thread::sleep(
            Duration::from_secs(1)
                .saturating_sub(now.elapsed())
                .max(Duration::from_millis(100)),
        );
    }
}
impl Row {
    fn local_label(&self) -> String {
        format!("{} {}", self.key.local, self.service())
    }
}
