use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use windows::{
    core::*,
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Input::KeyboardAndMouse::SetFocus, Shell::ShellExecuteW, WindowsAndMessaging::*},
    },
};
mod dashboard;
mod find;
pub(crate) mod windows_view;
enum Action {
    Volume(u32),
    Process(u32),
    System(&'static str, &'static str),
    Query(&'static str),
    Folder(PathBuf),
    App(PathBuf),
    Copy(String),
    Web(String),
    Switch(isize),
    Everything(PathBuf, String),
    Note,
    Prompts,
}
struct Row(String, Action);
fn web(text: &str) -> String {
    use std::fmt::Write;
    let mut url = String::from("https://www.google.com/search?q=");
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() {
            url.push(b as char)
        } else {
            let _ = write!(url, "%{b:02X}");
        }
    }
    url
}
unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
    if IsWindowVisible(hwnd).as_bool()
        && GetWindowLongW(hwnd, GWL_EXSTYLE) & WS_EX_TOOLWINDOW.0 as i32 == 0
    {
        let mut buf = [0u16; 240];
        let n = GetWindowTextW(hwnd, &mut buf);
        if n > 0 {
            let rows = &mut *(data.0 as *mut Vec<Row>);
            let title = String::from_utf16_lossy(&buf[..n as usize]);
            if !title.starts_with("Rust Launcher") && title != "Program Manager" {
                rows.push(Row(
                    local_format!("Окно · {title}","Window · {title}"),
                    Action::Switch(hwnd.0 as isize),
                ));
            }
        }
    }
    TRUE
}
pub(crate) fn calculate(s:&str)->Option<String>{find::calc(s)}
pub(crate) fn start_windows()->Vec<(String,isize)>{
    let mut rows:Vec<Row>=vec![];
    unsafe{let _=EnumWindows(Some(collect),LPARAM(std::ptr::addr_of_mut!(rows) as isize));}
    rows.into_iter().filter_map(|Row(name,a)|if let Action::Switch(h)=a{Some((name,h))}else{None}).collect()
}
fn results(raw: &str, cancel: &AtomicBool) -> Vec<Row> {
    let text = raw.trim();
    let q = text.to_lowercase();
    if let Some(sub) = q.strip_prefix(':') {
        if let Some(term) = sub.strip_prefix("tasks") {
            return unsafe { dashboard::processes(term.trim()) };
        }
        if let Some(term) = sub.strip_prefix("audio") {
            return unsafe { dashboard::audio(term.trim()) };
        }
        if sub == "net" {
            return vec![Row(
                crate::lang::t("Трафик приложений · открыть монитор ресурсов Windows","App traffic · open Resource Monitor").into(),
                Action::System("resmon.exe", ""),
            )];
        }
        return dashboard::tools(sub.trim());
    }
    let mut rows: Vec<Row> = vec![];
    if let Some(query) = q.strip_prefix('@') {
        unsafe {
            let _ = EnumWindows(Some(collect), LPARAM(std::ptr::addr_of_mut!(rows) as isize));
        }
        let targets = std::env::args()
            .skip(2)
            .filter_map(|s| s.parse::<isize>().ok())
            .collect::<Vec<_>>();
        rows.retain(|row| {
            matches!(row.1,Action::Switch(h) if targets.is_empty()||targets.contains(&h))
                && find::fuzzy(&row.0, query)
        });
        return rows;
    }
    if let Some(s) = q.strip_prefix('=') {
        if let Some(n) = find::calc(s) {
            rows.push(Row(local_format!("Скопировать результат · {n}","Copy result · {n}"), Action::Copy(n)));
        }
        return rows;
    }
    if let Some(s) = text.strip_prefix('?') {
        return vec![Row(local_format!("Искать в Google · {s}","Google search · {s}"), Action::Web(web(s)))];
    }
    if let Some(s) = text.strip_prefix('!') {
        for base in ["ProgramFiles", "ProgramFiles(x86)"]
            .into_iter()
            .filter_map(std::env::var_os)
        {
            let exe = PathBuf::from(base).join(r"Everything\Everything.exe");
            if exe.is_file() {
                return vec![Row(
                    format!("Everything · {s}"),
                    Action::Everything(exe, s.trim().into()),
                )];
            }
        }
        return rows;
    }
    if let Some(s) = text.strip_prefix('/') {
        let (root, needle) = match s.split_once('|') {
            Some((folder, needle)) => (PathBuf::from(folder.trim()), needle),
            None => (
                PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default()),
                s,
            ),
        };
        if root.is_absolute() && !needle.trim().is_empty() {
            return find::scan(&root, &needle.trim().to_lowercase(), false, cancel);
        }
        return rows;
    }
    if Path::new(text).is_absolute() && Path::new(text).is_dir() {
        rows.push(Row(local_format!("Папка · {text}","Folder · {text}"), Action::Folder(text.into())))
    }
    for f in crate::selection::favorites() {
        rows.push(Row(local_format!("Папка · {}","Folder · {}", f.label), Action::Folder(f.path)));
    }
    rows.push(Row(
        crate::lang::t("Настройки Windows","Windows Settings").into(),
        Action::Web("ms-settings:".into()),
    ));
    rows.push(Row(crate::lang::t("Заметка · TextEdit и Handy","Note · TextEdit and Handy").into(), Action::Note));
    rows.push(Row(crate::lang::t("Промпты · открыть папку","Prompts · open folder").into(), Action::Prompts));
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(std::ptr::addr_of_mut!(rows) as isize));
    }
    rows.retain(|row| find::fuzzy(&row.0, &q));
    if !q.is_empty() {
        let mut apps=crate::start_index::tools();
        apps.retain(|i|!i.path.starts_with('#'));
        apps.extend(crate::start_index::catalogue().iter().cloned());
        let mut matches:Vec<_>=crate::start_index::search(&apps,&q,&Default::default()).into_iter()
            .map(|i|Row(i.name,Action::App(i.path.into()))).collect();
        matches.append(&mut rows);
        rows=matches;
    }
    rows.truncate(80);
    rows
}
pub(crate) unsafe fn note()->bool{go(HWND::default(),&Action::Note)}
unsafe fn go(hwnd: HWND, a: &Action) -> bool {
    let open =
        |s: &HSTRING| ShellExecuteW(hwnd, w!("open"), s, None, None, SW_SHOWNORMAL).0 as usize > 32;
    let folder = |p: &Path| {
        p.is_dir()
            && std::env::current_exe()
                .and_then(|exe| Command::new(exe).arg("--open").arg(p).spawn())
                .is_ok()
    };
    match a {
        Action::System(exe, arg) => {
            let Some(win) = std::env::var_os("SystemRoot") else {
                return false;
            };
            let mut cmd = Command::new(PathBuf::from(win).join("System32").join(exe));
            if !arg.is_empty() {
                if MessageBoxW(
                    hwnd,
                    &HSTRING::from(local_format!("Изменить конфигурацию экранов ({arg})?","Change displays ({arg})?")),
                    crate::lang::wide(w!("Мониторы"),w!("Displays")),
                    MB_YESNO | MB_DEFBUTTON2,
                ) != IDYES
                {
                    return true;
                }
                cmd.arg(arg);
            }
            cmd.spawn().is_ok()
        }
        Action::Process(pid) => crate::sys_controls::get_process_exe_path(*pid)
            .and_then(|p| p.parent().map(folder))
            .unwrap_or_default(),
        Action::Query(_) | Action::Volume(_) => false,
        Action::Folder(p) => folder(p),
        Action::App(p) => open(&HSTRING::from(p.as_os_str())),
        Action::Web(url) => open(&HSTRING::from(url)),
        Action::Copy(s) => crate::ops::clipboard_set_text(hwnd, s),
        Action::Everything(exe, s) => Command::new(exe).arg("-search").arg(s).spawn().is_ok(),
        Action::Switch(h) => {
            let h = HWND(*h as *mut _);
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            SetForegroundWindow(h).as_bool()
        }
        Action::Note => {
            if let Ok(tray) = FindWindowW(w!("Pierre.TextEdit.NativeTray.3"), None) {
                let mut pid = 0;
                GetWindowThreadProcessId(tray, Some(&mut pid));
                let _ = AllowSetForegroundWindow(pid);
                PostMessageW(tray, WM_APP + 11, WPARAM(0), LPARAM(0)).is_ok()
            } else {
                false
            }
        }
        Action::Prompts => {
            let Some(p)=crate::window::integrations::prompts()else{return false};
            std::fs::create_dir_all(&p).is_ok() && folder(&p)
        }
    }
}
unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if matches!(m, WM_CTLCOLORSTATIC | WM_CTLCOLORLISTBOX | WM_CTLCOLOREDIT) {
        let dc = HDC(w.0 as *mut _);
        let bg = if m == WM_CTLCOLOREDIT {
            COLORREF(0x41342f)
        } else {
            COLORREF(0x231e1b)
        };
        SetTextColor(
            dc,
            if m == WM_CTLCOLORSTATIC {
                COLORREF(0xd0b8a9)
            } else {
                COLORREF(0xfaf5ef)
            },
        );
        SetBkColor(dc, bg);
        SetDCBrushColor(dc, bg);
        return LRESULT(GetStockObject(DC_BRUSH).0 as isize);
    }
    if m == WM_DESTROY {
        PostQuitMessage(0);
        return LRESULT(0);
    }
    if m == WM_COMMAND && w.0 >> 16 == LBN_DBLCLK as usize {
        let _ = PostMessageW(h, WM_KEYDOWN, WPARAM(13), LPARAM(0));
        return LRESULT(0);
    }
    DefWindowProcW(h, m, w, l)
}
pub unsafe fn run() -> Result<()> {
    let class = w!("RustExplorerLauncher");
    if let Ok(other) = FindWindowW(class, None) {
        let _ = ShowWindow(other, SW_RESTORE);
        let _ = SetForegroundWindow(other);
        return Ok(());
    }
    let instance = GetModuleHandleW(None)?;
    RegisterClassW(&WNDCLASSW {
        lpfnWndProc: Some(proc),
        hInstance: instance.into(),
        lpszClassName: class,
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        hbrBackground: CreateSolidBrush(COLORREF(0x231e1b)),
        ..Default::default()
    });
    let sw = GetSystemMetrics(SM_CXSCREEN);
    let sh = GetSystemMetrics(SM_CYSCREEN);
    let width = 720.min(sw - 16);
    let height = 450.min(sh - 24);
    let hwnd = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
        class,
        crate::lang::wide(w!("Rust Launcher    ·    Enter выбрать    ·    Esc закрыть"),w!("Rust Launcher    ·    Enter select    ·    Esc close")),
        WS_CAPTION | WS_SYSMENU,
        (sw - width) / 2,
        (sh - height) / 3,
        width,
        height,
        None,
        None,
        instance,
        None,
    )?;
    let dark = 1i32;
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        (&dark as *const i32).cast(),
        4,
    );
    let edit = CreateWindowExW(
        WS_EX_CLIENTEDGE,
        w!("EDIT"),
        None,
        WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        12,
        12,
        width - 38,
        29,
        hwnd,
        None,
        None,
        None,
    )?;
    let help = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        w!("STATIC"),
        crate::lang::wide(w!("@ окна   ·   : система   ·   / файлы    ·   ! Everything   ·   ? веб   ·   = 3*5"),w!("@ windows   ·   : system   ·   / files    ·   ! Everything   ·   ? web   ·   = 3*5")),
        WS_CHILD | WS_VISIBLE,
        14,
        49,
        width - 40,
        25,
        hwnd,
        None,
        None,
        None,
    )?;
    let list = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        w!("LISTBOX"),
        None,
        WS_CHILD
            | WS_VISIBLE
            | WS_VSCROLL
            | WINDOW_STYLE((LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32),
        12,
        76,
        width - 38,
        height - 126,
        hwnd,
        None,
        None,
        None,
    )?;
    let mut spec = LOGFONTW {
        lfHeight: -17,
        lfWeight: 400,
        ..Default::default()
    };
    for (out, c) in spec.lfFaceName.iter_mut().zip("Segoe UI".encode_utf16()) {
        *out = c;
    }
    let font = CreateFontIndirectW(&spec);
    for h in [edit, help, list] {
        SendMessageW(h, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1));
    }
    let _ = ShowWindow(hwnd, SW_SHOW);
    let _ = SetForegroundWindow(hwnd);
    let _ = SetFocus(edit);
    if std::env::args_os().nth(2).is_some() {
        let _ = SetWindowTextW(
            edit,
            if std::env::args().nth(2).as_deref() == Some(":") {
                w!(":")
            } else {
                w!("@")
            },
        );
    }
    let mut net = dashboard::Net::default();
    let mut next = std::time::Instant::now();
    let mut preview = windows_view::Preview::default();
    let mut rows: Vec<Row> = vec![];
    let mut prev = String::from("\0");
    let mut delay = 0;
    let (tx, rx) = std::sync::mpsc::channel::<(String, Vec<Row>)>();
    let mut cancel = Arc::new(AtomicBool::new(false));
    let mut running = false;
    let mut msg = MSG::default();
    SetTimer(hwnd, 1, 55, None);
    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
        if msg.message == WM_TIMER && msg.hwnd == hwnd {
            let mut buf = [0u16; 1024];
            let len = GetWindowTextW(edit, &mut buf);
            let text = String::from_utf16_lossy(&buf[..len as usize]);
            if text != prev {
                if prev.trim() == ":net" {
                    net = dashboard::Net::default();
                    let _=SetWindowTextW(help,crate::lang::wide(w!("@ окна   ·   : система   ·   / файлы    ·   ! Everything   ·   ? веб   ·   = 3*5"),w!("@ windows   ·   : system   ·   / files    ·   ! Everything   ·   ? web   ·   = 3*5")));
                }
                cancel.store(true, Ordering::Relaxed);
                prev = text.clone();
                delay = 3;
                rows.clear();
                SendMessageW(list, LB_RESETCONTENT, WPARAM(0), LPARAM(0));
            }
            if let Ok((key, set)) = rx.try_recv() {
                running = false;
                if key == text {
                    rows = set;
                    for r in &rows {
                        let s = HSTRING::from(&r.0);
                        SendMessageW(list, LB_ADDSTRING, WPARAM(0), LPARAM(s.as_ptr() as isize));
                    }
                    if rows.is_empty() {
                        SendMessageW(
                            list,
                            LB_ADDSTRING,
                            WPARAM(0),
                            LPARAM(crate::lang::wide(w!("Нет результатов или источник недоступен"),w!("No matches or source unavailable")).as_ptr() as isize),
                        );
                    }
                    SendMessageW(list, LB_SETCURSEL, WPARAM(0), LPARAM(0));
                }
            }
            let index = SendMessageW(list, LB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize;
            let source = match rows.get(index) {
                Some(Row(_, Action::Switch(src))) => *src,
                _ => 0,
            };
            preview.update(hwnd, list, help, width, height, source);
            if text.trim() == ":net" && std::time::Instant::now() >= next {
                if let Some(rate) = net.sample() {
                    let _ = SetWindowTextW(help, &HSTRING::from(rate));
                }
                next = std::time::Instant::now() + std::time::Duration::from_secs(1);
            }
            if delay > 0 && !running {
                delay -= 1;
                if delay == 0 {
                    running = true;
                    let tx = tx.clone();
                    cancel = Arc::new(AtomicBool::new(false));
                    let c = cancel.clone();
                    std::thread::spawn(move || {
                        let out = results(&text, &c);
                        let _ = tx.send((text, out));
                    });
                }
            }
            continue;
        }
        if msg.message == WM_KEYDOWN {
            let i = SendMessageW(list, LB_GETCURSEL, WPARAM(0), LPARAM(0))
                .0
                .max(0) as usize;
            if matches!(msg.wParam.0, 49..=55 | 0x57)
                && windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(17) < 0
            {
                if let Some(Row(_, Action::Switch(src))) = rows.get(i) {
                    windows_view::act(hwnd, *src, msg.wParam.0);
                    prev = "\0".to_owned();
                    continue;
                }
            }
            match msg.wParam.0 {
                27 => break,
                38 | 40 => {
                    let n = if msg.wParam.0 == 38 {
                        i.saturating_sub(1)
                    } else {
                        (i + 1).min(rows.len().saturating_sub(1))
                    };
                    SendMessageW(list, LB_SETCURSEL, WPARAM(n), LPARAM(0));
                    continue;
                }
                13 => {
                    let mut check = [0u16; 1024];
                    let len = GetWindowTextW(edit, &mut check);
                    if prev != String::from_utf16_lossy(&check[..len as usize]) {
                        continue;
                    }
                    if let Some(row) = rows.get(i) {
                        if let Action::Query(q) = row.1 {
                            let _ = SetWindowTextW(edit, &HSTRING::from(q));
                            let _ = SetFocus(edit);
                            SendMessageW(edit, 0xb1, WPARAM(q.len()), LPARAM(q.len() as isize));
                            continue;
                        }
                        if let Action::Volume(pid) = row.1 {
                            dashboard::volume(hwnd, pid);
                            prev = "\0".to_owned();
                            continue;
                        }
                        if go(hwnd, &row.1) {
                            break;
                        }
                        MessageBoxW(hwnd,crate::lang::wide(w!("Не удалось открыть выбранный объект. Для заметок нужен запущенный TextEdit в трее."),w!("Could not open item. Notes require TextEdit running in the tray.")),w!("Rust Launcher"),MB_OK);
                    }
                    continue;
                }
                _ => {}
            }
        }
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    cancel.store(true, Ordering::Relaxed);
    drop(preview);
    let _ = DestroyWindow(hwnd);
    let _ = DeleteObject(font);
    Ok(())
}
