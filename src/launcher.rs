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
mod find;
enum Action {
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
                    format!("Окно · {title}"),
                    Action::Switch(hwnd.0 as isize),
                ));
            }
        }
    }
    TRUE
}
fn results(raw: &str, cancel: &AtomicBool) -> Vec<Row> {
    let text = raw.trim();
    let q = text.to_lowercase();
    let mut rows = vec![];
    if let Some(s) = q.strip_prefix('=') {
        if let Some(n) = find::calc(s) {
            rows.push(Row(format!("Скопировать результат · {n}"), Action::Copy(n)));
        }
        return rows;
    }
    if let Some(s) = text.strip_prefix('?') {
        return vec![Row(format!("Искать в Google · {s}"), Action::Web(web(s)))];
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
        rows.push(Row(format!("Папка · {text}"), Action::Folder(text.into())))
    }
    for f in crate::selection::favorites() {
        rows.push(Row(format!("Папка · {}", f.label), Action::Folder(f.path)));
    }
    rows.push(Row(
        "Настройки Windows".into(),
        Action::Web("ms-settings:".into()),
    ));
    rows.push(Row("Заметка · TextEdit и Handy".into(), Action::Note));
    rows.push(Row("Промпты · открыть папку".into(), Action::Prompts));
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(std::ptr::addr_of_mut!(rows) as isize));
    }
    rows.retain(|row| find::fuzzy(&row.0, &q));
    if !q.is_empty() {
        for k in ["APPDATA", "ProgramData"] {
            if let Some(p) = std::env::var_os(k) {
                let dir = PathBuf::from(p).join(r"Microsoft\Windows\Start Menu\Programs");
                rows.extend(find::scan(&dir, &q, true, cancel));
            }
        }
        rows.sort_by_key(|r| !r.0.to_lowercase().contains(&q));
    }
    rows.truncate(80);
    rows
}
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
            let Some(base) = std::env::var_os("APPDATA") else {
                return false;
            };
            let p = PathBuf::from(base).join(r"rust-explorer\Prompts");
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
        w!("Rust Launcher    ·    Enter выбрать    ·    Esc закрыть"),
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
    let help=CreateWindowExW(WINDOW_EX_STYLE(0),w!("STATIC"),w!("/ файлы    ·    ext:pdf    ·    ! Everything    ·    ? веб    ·    = 3*5    ·    = 5 km m"),WS_CHILD|WS_VISIBLE,14,49,width-40,25,hwnd,None,None,None)?;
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
                            LPARAM(w!("Нет результатов или источник недоступен").as_ptr() as isize),
                        );
                    }
                    SendMessageW(list, LB_SETCURSEL, WPARAM(0), LPARAM(0));
                }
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
                        if go(hwnd, &row.1) {
                            break;
                        }
                        MessageBoxW(hwnd,w!("Не удалось открыть выбранный объект. Для заметок нужен запущенный TextEdit в трее."),w!("Rust Launcher"),MB_OK);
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
    let _ = DestroyWindow(hwnd);
    let _ = DeleteObject(font);
    Ok(())
}
