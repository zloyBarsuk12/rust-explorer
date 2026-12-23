use std::{
    io::{Read, Write},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use windows::{
    core::*,
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{Com::*, LibraryLoader::GetModuleHandleW},
        UI::{
            Shell::{PropertiesSystem::*, *},
            WindowsAndMessaging::*,
        },
    },
};
pub fn launch(paths: Vec<PathBuf>, index: usize) -> std::io::Result<()> {
    let mut child = Command::new(std::env::current_exe()?)
        .args(["--quick-look", &index.to_string()])
        .creation_flags(0x08000000)
        .stdin(Stdio::piped())
        .spawn()?;
    let mut pipe = child.stdin.take().unwrap();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        for p in paths {
            for c in p.as_os_str().encode_wide().chain([0]) {
                out.extend(c.to_le_bytes())
            }
        }
        let _ = pipe.write_all(&out);
    });
    Ok(())
}
fn paths(data: &[u8]) -> Vec<PathBuf> {
    let units = data
        .chunks_exact(2)
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .collect::<Vec<_>>();
    units
        .split(|&v| v == 0)
        .filter(|s| !s.is_empty())
        .take(501)
        .map(|s| PathBuf::from(std::ffi::OsString::from_wide(s)))
        .collect()
}
fn text_preview(p: &Path) -> Option<String> {
    let f = std::fs::File::open(p).ok()?;
    let mut data = vec![];
    f.take(65536).read_to_end(&mut data).ok()?;
    let s = if data.starts_with(&[255, 254]) {
        String::from_utf16_lossy(
            &data[2..]
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect::<Vec<_>>(),
        )
    } else {
        if data.contains(&0) {
            return None;
        }
        String::from_utf8_lossy(&data)
            .trim_start_matches('\u{feff}')
            .to_owned()
    };
    Some(s.replace("\r\n", "\n").replace('\n', "\r\n"))
}
unsafe fn contents(item: &IShellItem) -> Result<String> {
    let files: IEnumShellItems = item.BindToHandler(None, &BHID_EnumItems)?;
    let mut s = String::new();
    for _ in 0..500 {
        let mut entry = [None];
        let mut count = 0;
        files.Next(&mut entry, Some(&mut count))?;
        if count == 0 {
            break;
        }
        let name = entry[0]
            .take()
            .ok_or(E_FAIL)?
            .GetDisplayName(SIGDN_NORMALDISPLAY)?;
        s.push_str(&String::from_utf16_lossy(name.as_wide()));
        s.push_str("\r\n");
        CoTaskMemFree(Some(name.0.cast()));
    }
    Ok(s)
}
unsafe fn handler(
    hwnd: HWND,
    item: &IShellItem,
    path: &HSTRING,
    ext: &str,
    r: &RECT,
) -> Result<IPreviewHandler> {
    let mut cls = [0u16; 80];
    let mut len = 80;
    AssocQueryStringW(
        ASSOCF_NONE,
        ASSOCSTR_SHELLEXTENSION,
        &HSTRING::from(format!(".{ext}")),
        w!("{8895b1c6-b41f-4c1c-a562-0d564250836f}"),
        PWSTR(cls.as_mut_ptr()),
        &mut len,
    )
    .ok()?;
    let guid = CLSIDFromString(PCWSTR(cls.as_ptr()))?;
    let h: IPreviewHandler = CoCreateInstance(&guid, None, CLSCTX_LOCAL_SERVER)?;
    if let Ok(init) = h.cast::<IInitializeWithStream>() {
        let stream: IStream = item.BindToHandler(None, &BHID_Stream)?;
        init.Initialize(&stream, 0)?;
    } else if let Ok(init) = h.cast::<IInitializeWithItem>() {
        init.Initialize(item, 0)?
    } else {
        h.cast::<IInitializeWithFile>()?.Initialize(path, 0)?
    }
    h.SetWindow(hwnd, r)?;
    h.DoPreview()?;
    Ok(h)
}
mod media;
#[derive(Default)]
struct View {
    animation: Option<media::Animation>,
    player: Option<media::Player>,
    handler: Option<IPreviewHandler>,
    child: HWND,
    bitmap: HBITMAP,
}
impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            if let Some(h) = self.handler.take() {
                let _ = h.Unload();
            }
            if !self.child.0.is_null() {
                let _ = DestroyWindow(self.child);
            }
            if !self.bitmap.0.is_null() {
                let _ = DeleteObject(self.bitmap);
            }
        }
    }
}
unsafe fn render(hwnd: HWND, p: &Path) -> Result<View> {
    let path = HSTRING::from(p.as_os_str());
    let ext = p
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let mut r = RECT::default();
    GetClientRect(hwnd, &mut r)?;
    let mut view = View::default();
    let item: IShellItem = SHCreateItemFromParsingName(&path, None)?;
    let media = matches!(
        ext.as_str(),
        "pdf" | "mp4" | "mkv" | "avi" | "mov" | "mp3" | "wav" | "flac" | "m4a" | "webm" | "gif"
    );
    if ext == "gif" {
        view.animation = media::Animation::open(hwnd, &path, r);
        if view.animation.is_some() {
            return Ok(view);
        }
    }
    if media && ext != "gif" && ext != "pdf" {
        view.player = media::Player::open(hwnd, p, &ext, r);
        if view.player.is_some() {
            if matches!(ext.as_str(), "wav" | "mp3" | "flac" | "m4a") {
                view.child = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!("♪   Воспроизведение     ·     P   пауза / продолжить"),
                    WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0x201),
                    0,
                    0,
                    r.right,
                    r.bottom,
                    hwnd,
                    None,
                    None,
                    None,
                )?;
            }
            return Ok(view);
        }
    }
    if media {
        if let Ok(h) = handler(hwnd, &item, &path, &ext, &r) {
            view.handler = Some(h);
            return Ok(view);
        }
    }
    let folder = p.is_dir() || matches!(ext.as_str(), "zip" | "7z" | "tar" | "rar");
    let text = if folder {
        contents(&item).ok()
    } else if media
        || matches!(
            ext.as_str(),
            "jpg" | "jpeg" | "png" | "webp" | "bmp" | "heic" | "tiff"
        )
    {
        None
    } else {
        text_preview(p)
    };
    if text.is_none() {
        if let Ok(factory) = item.cast::<IShellItemImageFactory>() {
            if let Ok(b) = factory.GetImage(
                SIZE {
                    cx: r.bottom,
                    cy: r.bottom,
                },
                SIIGBF_THUMBNAILONLY,
            ) {
                view.bitmap = b;
                view.child = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    None,
                    WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0x20e),
                    0,
                    0,
                    r.right,
                    r.bottom,
                    hwnd,
                    None,
                    None,
                    None,
                )?;
                SendMessageW(view.child, STM_SETIMAGE, WPARAM(0), LPARAM(b.0 as isize));
                return Ok(view);
            }
        }
    }
    let content = HSTRING::from(
        text.unwrap_or_else(|| "Нет доступного обработчика предпросмотра Windows".into()),
    );
    view.child = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        w!("EDIT"),
        &content,
        WS_CHILD
            | WS_VISIBLE
            | WS_VSCROLL
            | WS_HSCROLL
            | WINDOW_STYLE((ES_READONLY | ES_MULTILINE | ES_AUTOHSCROLL | ES_AUTOVSCROLL) as u32),
        0,
        0,
        r.right,
        r.bottom,
        hwnd,
        None,
        None,
        None,
    )?;
    SendMessageW(
        view.child,
        WM_SETFONT,
        WPARAM(GetStockObject(ANSI_FIXED_FONT).0 as usize),
        LPARAM(1),
    );
    Ok(view)
}
unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_DESTROY {
        PostQuitMessage(0);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, w, l)
}
pub unsafe fn run(mut index: usize) -> Result<()> {
    let mut data = vec![];
    std::io::stdin()
        .take(34_000_000)
        .read_to_end(&mut data)
        .map_err(|_| Error::from(E_FAIL))?;
    let list = paths(&data);
    if index >= list.len() {
        return Ok(());
    }
    CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    let class = w!("RustExplorerQuickLook");
    let instance = GetModuleHandleW(None)?;
    RegisterClassW(&WNDCLASSW {
        lpfnWndProc: Some(proc),
        hInstance: instance.into(),
        lpszClassName: class,
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as *mut _),
        ..Default::default()
    });
    let sw = GetSystemMetrics(SM_CXSCREEN);
    let sh = GetSystemMetrics(SM_CYSCREEN);
    let width = 900.min(sw * 9 / 10);
    let height = 680.min(sh * 8 / 10);
    let hwnd = CreateWindowExW(
        WS_EX_APPWINDOW,
        class,
        None,
        WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
        (sw - width) / 2,
        (sh - height) / 2,
        width,
        height,
        None,
        None,
        instance,
        None,
    )?;
    let mut msg = MSG::default();
    'show: loop {
        let p = &list[index];
        let label = format!(
            "{}    ·    {} / {}    ·    ← →  листать     Пробел  закрыть",
            p.file_name().unwrap_or_default().to_string_lossy(),
            index + 1,
            list.len()
        );
        SetWindowTextW(hwnd, &HSTRING::from(label))?;
        let _ = InvalidateRect(hwnd, None, true);
        let mut _view = render(hwnd, p);
        if _view.is_err() {
            SetWindowTextW(hwnd, w!("Объект недоступен · ← → листать · Esc закрыть"))?;
        }
        loop {
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                break 'show;
            }
            if let Ok(ref mut view) = _view {
                if let Some(a) = view.animation.as_mut() {
                    if msg.hwnd == hwnd && msg.message == WM_PAINT {
                        a.paint();
                        continue;
                    }
                    if msg.message == WM_TIMER && msg.wParam.0 == media::TICK {
                        a.advance();
                        continue;
                    }
                }
                if msg.message == WM_KEYDOWN && msg.wParam.0 == 0x50 {
                    if let Some(player) = view.player.as_mut() {
                        player.toggle();
                        continue;
                    }
                }
            }
            if msg.message == WM_KEYDOWN {
                match msg.wParam.0 {
                    27 | 32 => break 'show,
                    37 => {
                        index = (index + list.len() - 1) % list.len();
                        continue 'show;
                    }
                    39 => {
                        index = (index + 1) % list.len();
                        continue 'show;
                    }
                    _ => {}
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let _ = DestroyWindow(hwnd);
    CoUninitialize();
    Ok(())
}

pub fn links(items: &[PathBuf], markdown: bool) -> String {
    items
        .iter()
        .map(|p| {
            if !markdown {
                return format!("\"{}\"", p.display());
            }
            let title = p
                .file_name()
                .unwrap_or(p.as_os_str())
                .to_string_lossy()
                .replace('[', "\\[")
                .replace(']', "\\]");
            let raw = p.to_string_lossy().replace('\\', "/");
            let prefix = if raw.starts_with("//") {
                "file:"
            } else {
                "file:///"
            };
            let mut url = String::from(prefix);
            use std::fmt::Write;
            for b in raw.bytes() {
                if b.is_ascii_alphanumeric() || b"-._~/:".contains(&b) {
                    url.push(b as char)
                } else {
                    let _ = write!(url, "%{b:02X}");
                }
            }
            format!("[{title}]({url})")
        })
        .collect::<Vec<_>>()
        .join("\r\n")
}
#[test]
fn link_escaping() {
    let paths = [
        PathBuf::from(r"C:\docs\a #1[2].md"),
        PathBuf::from(r"\\host\share\b"),
    ];
    assert_eq!(
        links(&paths, true),
        "[a #1\\[2\\].md](file:///C:/docs/a%20%231%5B2%5D.md)\r\n[b](file://host/share/b)"
    );
    assert_eq!(
        links(&paths, false),
        "\"C:\\docs\\a #1[2].md\"\r\n\"\\\\host\\share\\b\""
    );
}
#[test]
fn preview_hidden_window() {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            None,
            WS_POPUP,
            0,
            0,
            640,
            480,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let p = std::env::temp_dir().join(format!("preview-{}.md", std::process::id()));
        std::fs::write(&p, "# Тест\nвторая строка").unwrap();
        let v = render(hwnd, &p).unwrap();
        let mut buf = [0u16; 80];
        let n = GetWindowTextW(v.child, &mut buf);
        assert_eq!(
            String::from_utf16_lossy(&buf[..n as usize]),
            "# Тест\r\nвторая строка"
        );
        drop(v);
        std::fs::remove_file(&p).unwrap();
        let unknown = p.with_extension("unknown-rust-explorer");
        std::fs::write(&unknown, [0, 1, 2, 3]).unwrap();
        let v = render(hwnd, &unknown).unwrap();
        let n = GetWindowTextW(v.child, &mut buf);
        assert!(String::from_utf16_lossy(&buf[..n as usize]).contains("обработчика"));
        drop(v);
        std::fs::remove_file(unknown).unwrap();
        DestroyWindow(hwnd).unwrap();
        CoUninitialize();
    }
}

pub fn sizes(items: &[PathBuf], prog: &crate::ops::FileOpProgress) -> String {
    use std::os::windows::fs::MetadataExt;
    #[derive(Default)]
    struct Size {
        bytes: u64,
        count: u64,
        skipped: u64,
    }
    fn walk(p: &Path, progress: &crate::ops::FileOpProgress, total: &mut Size, depth: usize) {
        if progress.is_cancelled() {
            return;
        }
        let Ok(m) = std::fs::symlink_metadata(p) else {
            total.skipped += 1;
            return;
        };
        if depth > 128 || m.file_attributes() & 0x400 != 0 {
            total.skipped += 1;
            return;
        }
        if !m.is_dir() {
            total.count += 1;
            total.bytes = total.bytes.saturating_add(m.len());
            return;
        }
        let Ok(entries) = std::fs::read_dir(p) else {
            total.skipped += 1;
            return;
        };
        for e in entries {
            if progress.is_cancelled() {
                return;
            }
            match e {
                Ok(e) => walk(&e.path(), progress, total, depth + 1),
                Err(_) => total.skipped += 1,
            }
        }
    }
    let mut total = Size::default();
    for p in items {
        prog.set_current(&p.file_name().unwrap_or_default().to_string_lossy());
        walk(p, prog, &mut total, 0);
        if prog.is_cancelled() {
            return "Подсчёт отменён".into();
        }
    }
    let mut size = String::new();
    crate::listing::format_size(total.bytes, false, &mut size);
    format!(
        "{size} · файлов {} · пропущено {}",
        total.count, total.skipped
    )
}
#[test]
fn size_and_cancel() {
    let dir = std::env::temp_dir().join(format!("sizes-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let file = dir.join("item");
    std::fs::write(&file, b"12345").unwrap();
    let prog = crate::ops::FileOpProgress::new("test", true);
    assert_eq!(
        sizes(std::slice::from_ref(&dir), &prog),
        "5 B · файлов 1 · пропущено 0"
    );
    prog.cancel
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(sizes(std::slice::from_ref(&dir), &prog), "Подсчёт отменён");
    std::fs::remove_file(file).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
pub fn display_name(name: &str, dir: bool, hide: bool) -> &str {
    if !dir && hide {
        if let Some((base, ext)) = name.rsplit_once('.') {
            if !base.is_empty()
                && [
                    "txt", "md", "jpg", "jpeg", "png", "webp", "bmp", "gif", "mp3", "mp4", "wav",
                    "flac", "pdf", "docx", "xlsx", "pptx",
                ]
                .iter()
                .any(|e| ext.eq_ignore_ascii_case(e))
            {
                return base;
            }
        }
    }
    name
}
#[test]
fn extension_visibility() {
    assert_eq!(display_name("a.JPG", false, true), "a");
    for s in ["a.jpg.exe", "a.txt.lnk", ".md", "test.cmd"] {
        assert_eq!(display_name(s, false, true), s);
    }
    assert_eq!(display_name("images.png", true, true), "images.png");
}
