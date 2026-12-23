//! On-demand helper. No shell hooks, history or resident scan cache.
mod scan;
mod view;
use crate::lang::t;
use scan::*;
use serde_json::Value;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc::{self, Receiver},
        Arc,
    },
};
use windows::{
    core::{w, HSTRING},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
};
pub fn launch(path: &Path, smart: bool) -> std::io::Result<()> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("--disk-analysis").arg(path);
    if smart {
        cmd.arg("--smart");
    }
    cmd.spawn().map(|_| ())
}
fn system() -> PathBuf {
    let mut s = [0u16; 512];
    let n = unsafe { windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut s)) }
        as usize;
    PathBuf::from(String::from_utf16_lossy(&s[..n.min(s.len())]))
}
fn health(path: &Path, stop: Arc<AtomicBool>) -> Option<Vec<Value>> {
    use std::{io::Read, os::windows::process::CommandExt, process::Stdio, time::Instant};
    if stop.load(Relaxed) {
        return None;
    }
    let letter = crate::listing::extract_drive_letter(path)?;
    let script = include_str!("disk_analysis/storage.ps1")
        .trim_start_matches('\u{feff}')
        .replace("@LETTER@", &letter.to_string());
    let mut child = Command::new(system().join(r"WindowsPowerShell\v1.0\powershell.exe"))
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &script,
        ])
        .creation_flags(0x08000000)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = String::new();
        out.read_to_string(&mut buf).ok()?;
        Some(buf)
    });
    let start = Instant::now();
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            if !status.success() {
                return None;
            }
            break;
        }
        if stop.load(Relaxed) || start.elapsed().as_secs() > 25 {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let buf = reader.join().ok()??;
    Some(
        buf.lines()
            .filter_map(|s| {
                serde_json::from_str(s.trim_start_matches('\u{feff}'))
                    .ok()
                    .map(|mut d| {
                        nvme(&mut d);
                        d
                    })
            })
            .collect(),
    )
}
#[derive(Clone, Copy, PartialEq)]
enum Action {
    Back,
    Root,
    Smart,
    Refresh,
    Tab(usize),
    Search,
    Select(usize),
    Open,
    Reveal,
    Sort(bool),
    Next,
    Scroll(i32),
    None,
}
enum Update {
    Volume(Volume),
    Done(Report),
    Devices(Vec<Value>),
}
struct App {
    path: PathBuf,
    vol: Volume,
    report: Option<Report>,
    smart: bool,
    devices: Option<Vec<Value>>,
    device: usize,
    source: Option<Receiver<Update>>,
    job: Arc<Job>,
    health_stop: Arc<AtomicBool>,
    queries: Vec<std::thread::JoinHandle<()>>,
    hits: Vec<(RECT, Action)>,
    tab: usize,
    index: usize,
    offset: usize,
    visible: usize,
    query: String,
    search: bool,
    by_name: bool,
    ascending: bool,
    order: Vec<usize>,
    failed: bool,
}
impl App {
    fn new(path: PathBuf, smart: bool) -> Self {
        Self {
            path,
            smart,
            vol: Volume::default(),
            report: None,
            source: None,
            job: Default::default(),
            health_stop: Default::default(),
            queries: vec![],
            devices: None,
            device: 0,
            hits: vec![],
            tab: 0,
            index: 0,
            offset: 0,
            visible: 1,
            query: String::new(),
            search: false,
            by_name: false,
            ascending: false,
            order: vec![],
            failed: false,
        }
    }
    fn start(&mut self) {
        self.job.stop.store(true, Relaxed);
        self.health_stop.store(true, Relaxed);
        self.health_stop = Arc::default();
        self.job = Arc::default();
        let stop = self.health_stop.clone();
        let job = self.job.clone();
        let path = self.path.clone();
        let smart = self.smart;
        self.failed = false;
        if smart {
            self.devices = None;
            self.device = 0
        } else {
            self.report = None;
            self.filter()
        }
        let (tx, rx) = mpsc::channel();
        self.source = Some(rx);
        let worker = std::thread::spawn(move || {
            if tx.send(Update::Volume(volume(&path))).is_err() {
                return;
            }
            let msg = if smart {
                Update::Devices(health(&path, stop).unwrap_or_default())
            } else {
                Update::Done(scan(&path, &job))
            };
            let _ = tx.send(msg);
        });
        self.queries.retain(|q| !q.is_finished());
        if smart {
            self.queries.push(worker);
        }
    }
    fn poll(&mut self) -> bool {
        let Some(rx) = &self.source else { return false };
        match rx.try_recv() {
            Ok(Update::Volume(v)) => {
                self.vol = v;
                return true;
            }
            Ok(Update::Done(r)) => {
                self.report = Some(r);
                self.filter()
            }
            Ok(Update::Devices(d)) => self.devices = Some(d),
            Err(mpsc::TryRecvError::Empty) => return true,
            Err(_) => self.failed = true,
        }
        self.source = None;
        true
    }
    fn filter(&mut self) {
        self.index = 0;
        self.offset = 0;
        self.order.clear();
        if let Some(r) = &self.report {
            let rows = &r.rows[self.tab];
            let q = self.query.to_lowercase();
            self.order.extend(
                (0..rows.len())
                    .filter(|&i| q.is_empty() || rows[i].name.to_lowercase().contains(&q)),
            );
            if self.by_name {
                self.order
                    .sort_by_cached_key(|&i| rows[i].name.to_lowercase());
            }
            if self.ascending != self.by_name {
                self.order.reverse();
            }
        }
    }
    fn selected(&self) -> Option<&Row> {
        self.report.as_ref()?.rows[self.tab].get(*self.order.get(self.index)?)
    }
    fn go(&mut self, path: PathBuf) {
        self.path = path;
        self.query.clear();
        self.tab = 0;
        self.start()
    }
    fn act(&mut self, action: Action, double: bool) {
        self.search = false;
        match action {
            Action::Smart => {
                self.smart = !self.smart;
                if self.smart || self.report.is_none() {
                    self.start()
                } else {
                    self.health_stop.store(true, Relaxed);
                    self.source = None;
                    self.failed = false
                }
            }
            Action::Back if self.smart => self.act(Action::Smart, false),
            Action::Back => {
                if let Some(p) = self.path.parent() {
                    self.go(p.into())
                }
            }
            Action::Root => {
                if let Some(p) = self.path.ancestors().last() {
                    self.go(p.into())
                }
            }
            Action::Refresh => self.start(),
            Action::Next => {
                if let Some(d) = &self.devices {
                    self.device = (self.device + 1) % d.len().max(1)
                }
            }
            Action::Search => self.search = true,
            Action::Sort(name) => {
                self.ascending = if name == self.by_name {
                    !self.ascending
                } else {
                    name
                };
                self.by_name = name;
                self.filter()
            }
            Action::Tab(i) => {
                self.tab = i;
                self.query.clear();
                self.filter()
            }
            Action::Scroll(y) => {
                self.offset = self
                    .offset
                    .saturating_add_signed(y as isize)
                    .min(self.order.len().saturating_sub(self.visible))
            }
            Action::Select(i) => {
                self.index = i;
                if double {
                    self.act(Action::Open, false)
                }
            }
            Action::Open | Action::Reveal => {
                if let Some(path) = self.selected().and_then(|r| r.path.clone()) {
                    if self.tab == 0 && action == Action::Open {
                        self.go(path)
                    } else if let Ok(exe) = std::env::current_exe() {
                        let folder = if self.tab == 1 {
                            path.parent().unwrap_or(&self.path)
                        } else {
                            &path
                        };
                        let _ = Command::new(exe).arg(folder).spawn();
                    }
                }
            }
            Action::None => {}
        }
    }
}
thread_local! {static APP:RefCell<Option<App>>=const{RefCell::new(None)};}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let dpi = GetDpiForWindow(h).max(96) as i32;
    match msg {
        WM_GETMINMAXINFO => {
            (*(lp.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT {
                x: 850 * dpi / 96,
                y: 540 * dpi / 96,
            };
        }
        WM_DPICHANGED => {
            let r = *(lp.0 as *const RECT);
            let _ = SetWindowPos(
                h,
                None,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_DESTROY => {
            APP.with_borrow_mut(|a| {
                if let Some(s) = a.take() {
                    s.job.stop.store(true, Relaxed);
                    s.health_stop.store(true, Relaxed);
                    for _ in 0..30 {
                        if s.queries.iter().all(|q| q.is_finished()) {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                }
            });
            PostQuitMessage(0);
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(h, &mut ps);
            let mut r = RECT::default();
            let _ = GetClientRect(h, &mut r);
            if r.right > 0 && r.bottom > 0 {
                let buf = CreateCompatibleDC(dc);
                let bmp = CreateCompatibleBitmap(dc, r.right, r.bottom);
                let old = SelectObject(buf, bmp);
                let _ = SetMapMode(buf, MM_ANISOTROPIC);
                let _ = SetWindowExtEx(buf, 96, 96, None);
                let _ = SetViewportExtEx(buf, dpi, dpi, None);
                APP.with_borrow_mut(|a| {
                    if let Some(s) = a {
                        view::draw(buf, s, r.right * 96 / dpi, r.bottom * 96 / dpi)
                    }
                });
                let _ = SetMapMode(buf, MM_TEXT);
                let _ = BitBlt(dc, 0, 0, r.right, r.bottom, buf, 0, 0, SRCCOPY);
                SelectObject(buf, old);
                let _ = DeleteObject(bmp);
                let _ = DeleteDC(buf);
            }
            let _ = EndPaint(h, &ps);
        }
        WM_SIZE | WM_TIMER | WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_KEYDOWN | WM_CHAR
        | WM_MOUSEWHEEL => {
            let dirty = APP.with_borrow_mut(|a| {
                let Some(s) = a else { return false };
                match msg {
                    WM_TIMER => return s.poll(),
                    WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                        let x = lp.0 as i16 as i32 * 96 / dpi;
                        let y = (lp.0 >> 16) as i16 as i32 * 96 / dpi;
                        let act = s
                            .hits
                            .iter()
                            .rev()
                            .find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
                            .map_or(Action::None, |p| p.1);
                        if msg == WM_LBUTTONDOWN || matches!(act, Action::Select(_)) {
                            s.act(act, msg == WM_LBUTTONDBLCLK)
                        }
                    }
                    WM_MOUSEWHEEL => s.act(
                        Action::Scroll(-3 * ((wp.0 >> 16) as i16 as i32).signum()),
                        false,
                    ),
                    WM_KEYDOWN => match wp.0 {
                        116 => s.act(Action::Refresh, false),
                        27 if s.search || !s.query.is_empty() => {
                            s.query.clear();
                            s.search = false;
                            s.filter()
                        }
                        27 if !s.smart && s.path.parent().is_none() => {
                            let _ = PostMessageW(h, WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                        27 => s.act(Action::Back, false),
                        8 if !s.search => s.act(Action::Back, false),
                        13 if !s.smart => s.act(Action::Open, false),
                        38 | 40 if !s.smart => {
                            s.index = s
                                .index
                                .saturating_add_signed(if wp.0 == 38 { -1 } else { 1 })
                                .min(s.order.len().saturating_sub(1));
                            s.offset = s
                                .offset
                                .min(s.index)
                                .max((s.index + 1).saturating_sub(s.visible));
                        }
                        _ => return false,
                    },
                    WM_CHAR if !s.smart => {
                        match wp.0 {
                            8 if s.search => {
                                s.query.pop();
                            }
                            6 => s.search = true,
                            c if c >= 32 && s.query.len() < 256 => {
                                if let Some(ch) = char::from_u32(c as u32) {
                                    s.search = true;
                                    s.query.push(ch)
                                }
                            }
                            _ => return false,
                        }
                        s.filter()
                    }
                    _ => {}
                }
                true
            });
            if dirty {
                let _ = InvalidateRect(h, None, false);
            }
        }
        _ => return DefWindowProcW(h, msg, wp, lp),
    }
    LRESULT(0)
}
pub unsafe fn run(path: PathBuf, smart: bool) -> windows::core::Result<()> {
    use windows::Win32::Graphics::Dwm::*;
    let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    let instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?;
    let class = w!("RustExplorerDiskAnalysis");
    RegisterClassW(&WNDCLASSW {
        style: CS_DBLCLKS | CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(proc),
        hInstance: instance.into(),
        lpszClassName: class,
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        ..Default::default()
    });
    let dpi = GetDpiForSystem() as i32;
    let sw = GetSystemMetrics(SM_CXSCREEN);
    let sh = GetSystemMetrics(SM_CYSCREEN);
    let width = (1130 * dpi / 96).min(sw * 95 / 100);
    let height = (740 * dpi / 96).min(sh * 93 / 100);
    let title = HSTRING::from(t(
        "Анализ диска  ·  Rust Explorer",
        "Disk analysis  ·  Rust Explorer",
    ));
    let h = CreateWindowExW(
        WS_EX_APPWINDOW,
        class,
        &title,
        WS_OVERLAPPEDWINDOW,
        (sw - width) / 2,
        (sh - height) / 2,
        width,
        height,
        None,
        None,
        instance,
        None,
    )?;
    let _ = DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &1i32 as *const _ as _, 4);
    let mut s = App::new(path, smart);
    s.start();
    APP.with_borrow_mut(|a| *a = Some(s));
    SetTimer(h, 1, 250, None);
    let _ = ShowWindow(h, SW_SHOW);
    let mut m = MSG::default();
    while GetMessageW(&mut m, None, 0, 0).0 > 0 {
        let _ = TranslateMessage(&m);
        DispatchMessageW(&m);
    }
    Ok(())
}
// Read the controller SMART / Health log (page 02h) without requesting write access.
// https://learn.microsoft.com/windows/win32/fileio/working-with-nvme-devices
fn nvme(d: &mut Value) {
    use windows::Win32::{Storage::FileSystem::*, System::IO::DeviceIoControl};
    if d["bus"] != "NVMe" {
        return;
    }
    let Some(number) = d["number"].as_u64() else {
        return;
    };
    let name = HSTRING::from(format!(r"\\.\PhysicalDrive{number}"));
    let mut buf = [0u32; 140];
    // STORAGE_PROPERTY_QUERY + STORAGE_PROTOCOL_SPECIFIC_DATA + 512 byte log
    buf[..8].copy_from_slice(&[49, 0, 3, 2, 2, 0, 40, 512]);
    let ptr = buf.as_mut_ptr().cast();
    let mut returned = 0;
    unsafe {
        let Ok(handle) = CreateFileW(
            &name,
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        ) else {
            return;
        };
        let ok = DeviceIoControl(
            handle,
            0x002D1400,
            Some(ptr),
            560,
            Some(ptr),
            560,
            Some(&mut returned),
            None,
        );
        let _ = CloseHandle(handle);
        if ok.is_err()
            || returned < 560
            || buf[0] != 48
            || buf[1] != 48
            || buf[6] != 40
            || buf[7] < 512
        {
            return;
        }
        let log = std::slice::from_raw_parts(buf.as_ptr().add(12).cast::<u8>(), 512);
        parse_log(d, log);
    }
}
fn parse_log(d: &mut Value, log: &[u8]) {
    if log.len() < 512 || log.iter().all(|b| *b == 0) || log[0] == 255 {
        return;
    }
    let kelvin = u16::from_le_bytes([log[1], log[2]]);
    if (223..=473).contains(&kelvin) {
        d["temp"] = (kelvin as i32 - 273).into()
    }
    d["warning"] = log[0].into();
    d["spare"] = log[3].into();
    d["wear"] = log[5].into();
    for (key, n) in [
        ("hours", 128),
        ("cycles", 112),
        ("unsafe", 144),
        ("errors", 160),
        ("units", 48),
    ] {
        if log[n + 8..n + 16].iter().all(|b| *b == 0) {
            d[key] = u64::from_le_bytes(log[n..n + 8].try_into().unwrap()).into()
        }
    }
}
#[test]
fn health_log() {
    let mut d = serde_json::json!({});
    let mut log = [0; 512];
    log[1..3].copy_from_slice(&312u16.to_le_bytes());
    log[5] = 12;
    log[128] = 17;
    parse_log(&mut d, &log);
    assert_eq!(d["hours"], 17);
    assert_eq!(d["temp"], 39);
    assert_eq!(d["wear"], 12);
}
#[test]
fn opt_in_drive_check() {
    if let Some(path) = std::env::var_os("RUST_DISK_CHECK") {
        let disks = health(Path::new(&path), Arc::default()).unwrap();
        assert!(!disks.is_empty());
        for d in disks {
            println!(
                "model={} smart={} temp={} hours={}",
                d["model"].is_string(),
                d["warning"].is_number(),
                d["temp"].is_number(),
                d["hours"].is_number()
            );
        }
    }
}
#[test]
fn report_navigation() {
    let path = std::env::temp_dir().join(format!("rust-disk-nav-{}", std::process::id()));
    std::fs::create_dir_all(path.join("Media")).unwrap();
    std::fs::write(path.join("Media/a.jpg"), [0; 4]).unwrap();
    let mut app = App::new(path.clone(), false);
    app.report = Some(scan(&path, &Job::default()));
    app.filter();
    app.act(Action::Tab(1), false);
    app.query = "JPG".into();
    app.filter();
    assert_eq!(app.selected().unwrap().bytes, 4);
    app.smart = true;
    app.act(Action::Back, false);
    assert!(!app.smart && app.report.is_some());
    app.act(Action::Tab(0), false);
    app.act(Action::Select(0), true);
    assert_eq!(app.path, path.join("Media"));
    for _ in 0..2 {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while app.source.is_some() {
            assert!(std::time::Instant::now() < deadline);
            app.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(app.report.as_ref().unwrap().bytes, 4);
        if app.path == path {
            break;
        }
        app.act(Action::Back, false);
    }
    assert_eq!(app.path, path);
    std::fs::remove_dir_all(path).unwrap();
}
