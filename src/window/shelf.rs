use super::*;
use std::collections::VecDeque;
use std::sync::Mutex;
use windows::Win32::System::{
    DataExchange::*,
    Memory::{GlobalLock, GlobalSize, GlobalUnlock},
    Ole::CF_UNICODETEXT,
};
#[derive(Default)]
pub(super) struct Shelf {
    files: Vec<PathBuf>,
    clips: VecDeque<(String, bool)>,
    enabled: bool,
    query: String,
    epoch: u64,
    pending: Arc<Mutex<Option<(u64, String)>>>,
}
pub(super) const READY: u32 = WM_APP + 438;
fn sensitive(text: &str) -> bool {
    if text.len() > 4096 || text.trim().is_empty() {
        return true;
    }
    let lower = text.to_lowercase();
    [
        "password",
        "passwd",
        "пароль",
        "token",
        "secret",
        "private key",
        "api_key",
        "api-key",
        "sk-",
        "ghp_",
        "bearer ",
        "otpauth:",
        "одноразов",
        "код входа",
        "код подтверждения",
        "pin:",
        "pin=",
        "authorization:",
    ]
    .iter()
    .any(|s| lower.contains(s))
        || (4..=19).contains(&text.chars().filter(char::is_ascii_digit).count())
            && text
                .chars()
                .all(|c| c.is_ascii_digit() || " -+".contains(c))
        || text.split_whitespace().any(|s| {
            s.len() >= 12
                && s.is_ascii()
                && s.chars().any(|c| c.is_ascii_digit())
                && s.chars().any(|c| c.is_ascii_alphabetic())
                && !s.contains(['/', '\\'])
        })
}
unsafe fn read_clip(seq: u32) -> Option<String> {
    if GetClipboardSequenceNumber() != seq
        || IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err()
    {
        return None;
    }
    let owner = GetClipboardOwner().ok()?;
    let mut pid = 0;
    GetWindowThreadProcessId(owner, Some(&mut pid));
    if pid == std::process::id() {
        return None;
    }
    let source = crate::sys_controls::get_process_exe_path(pid)?
        .file_name()?
        .to_string_lossy()
        .to_lowercase();
    if [
        "keepass",
        "bitwarden",
        "1password",
        "dashlane",
        "lastpass",
        "protonpass",
        "enpass",
        "authenticator",
        "password",
        "vault",
    ]
    .iter()
    .any(|n| source.contains(n))
    {
        return None;
    }
    OpenClipboard(None).ok()?;
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }
    let _guard = Guard;
    if seq != GetClipboardSequenceNumber() || GetClipboardOwner().ok() != Some(owner) {
        return None;
    }
    for name in [
        w!("ExcludeClipboardContentFromMonitorProcessing"),
        w!("CanIncludeInClipboardHistory"),
        w!("CanUploadToCloudClipboard"),
        w!("Clipboard Viewer Ignore"),
    ] {
        let fmt = RegisterClipboardFormatW(name);
        if fmt == 0 || IsClipboardFormatAvailable(fmt).is_ok() {
            return None;
        }
    }
    let h = HGLOBAL(GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?.0);
    let len = GlobalSize(h) / 2;
    if !(2..=4097).contains(&len) {
        return None;
    }
    let ptr = GlobalLock(h).cast::<u16>();
    if ptr.is_null() {
        return None;
    }
    let units = std::slice::from_raw_parts(ptr, len);
    let text = units
        .iter()
        .position(|&n| n == 0)
        .and_then(|n| String::from_utf16(&units[..n]).ok());
    let _ = GlobalUnlock(h);
    text.filter(|s| !sensitive(s))
}
impl Shelf {
    pub(super) unsafe fn capture(&self, hwnd: HWND) {
        if !self.enabled {
            return;
        }
        let epoch = self.epoch;
        let slot = self.pending.clone();
        let raw = hwnd.0 as isize;
        let seq = GetClipboardSequenceNumber();
        crate::memory::PREVIEW.submit(7, move || {
            if let Some(text) = read_clip(seq) {
                if let Ok(mut lock) = slot.lock() {
                    *lock = Some((epoch, text));
                }
                let _ = PostMessageW(HWND(raw as *mut _), READY, WPARAM(0), LPARAM(0));
            }
        });
    }
    pub(super) fn receive(&mut self) {
        let msg = self.pending.lock().unwrap().take();
        if let Some((epoch, text)) = msg {
            if !self.enabled || epoch != self.epoch || self.clips.iter().any(|v| v.0 == text) {
                return;
            }
            if self.clips.len() == 32 {
                let Some(i) = self.clips.iter().rposition(|v| !v.1) else {
                    return;
                };
                self.clips.remove(i);
            }
            self.clips.push_front((text, false));
        }
    }
    fn clear(&mut self) {
        self.clips.clear();
        self.query.clear();
        self.epoch = self.epoch.wrapping_add(1);
        self.pending = Arc::default();
    }
}
impl AppState {
    pub(super) unsafe fn shelf_menu(&mut self, hwnd: HWND) {
        let Ok(menu) = CreatePopupMenu() else { return };
        let add = |id: usize, s: &str, on: bool| {
            let _ = AppendMenuW(
                menu,
                if on { MF_CHECKED } else { MF_STRING },
                id,
                &windows::core::HSTRING::from(s.replace('&', "&&")),
            );
        };
        add(1, crate::lang::t("Добавить выделение на полку","Add selection to shelf"), false);
        add(
            2,
            &format!("Копировать файлы с полки ({})", self.shelf.files.len()),
            false,
        );
        add(3, crate::lang::t("Очистить полку ссылок","Clear shelf"), false);
        if let Ok(files) = CreatePopupMenu() {
            for (i, p) in self.shelf.files.iter().enumerate() {
                let _ = AppendMenuW(
                    files,
                    MF_STRING,
                    i + 100,
                    &windows::core::HSTRING::from(p.to_string_lossy().replace('&', "&&")),
                );
            }
            let _ = AppendMenuW(
                menu,
                MF_POPUP,
                files.0 as usize,
                crate::lang::wide(w!("Убрать ссылку с полки"),w!("Remove from shelf")),
            );
        }
        add(4, crate::lang::t("Открыть рабочую папку","Open work folder"), false);
        add(5, crate::lang::t("Предложить очистку старых файлов…","Review old files…"), false);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        add(6, crate::lang::t("История текста на этот сеанс","Text history for this session"), self.shelf.enabled);
        if self.shelf.enabled {
            add(7, crate::lang::t("Найти в истории…","Search history…"), false);
            add(8, crate::lang::t("Сбросить поиск","Reset search"), false);
            add(9, crate::lang::t("Очистить всю историю","Clear history"), false);
            for pinned in [true, false] {
                for (i, (text, pin)) in self.shelf.clips.iter().enumerate() {
                    if *pin != pinned || !text.to_lowercase().contains(&self.shelf.query) {
                        continue;
                    }
                    if let Ok(sub) = CreatePopupMenu() {
                        let _ = AppendMenuW(sub, MF_STRING, 1000 + i, crate::lang::wide(w!("Копировать"),w!("Copy")));
                        let _ = AppendMenuW(
                            sub,
                            MF_STRING,
                            1100 + i,
                            if *pin {
                                crate::lang::wide(w!("Открепить"),w!("Unpin"))
                            } else {
                                crate::lang::wide(w!("Закрепить"),w!("Pin"))
                            },
                        );
                        let _ = AppendMenuW(sub, MF_STRING, 1200 + i, crate::lang::wide(w!("Удалить из истории"),w!("Remove from history")));
                        let sample = text
                            .chars()
                            .take(60)
                            .map(|c| if c.is_control() { ' ' } else { c })
                            .collect::<String>()
                            .replace('&', "&&");
                        let _ = AppendMenuW(
                            menu,
                            MF_POPUP,
                            sub.0 as usize,
                            &windows::core::HSTRING::from(format!(
                                "{}{}",
                                if *pin { "◆ " } else { "" },
                                sample
                            )),
                        );
                    }
                }
            }
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let id = TrackPopupMenu(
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
        match id{
 1=>{for p in self.selected_paths(){if self.shelf.files.len()>=256{break}if !self.shelf.files.contains(&p){self.shelf.files.push(p);}}
 self.show_toast(hwnd,format!("На полке · {} из 256",self.shelf.files.len()));}
 2=>{if !self.shelf.files.is_empty()&&clipboard_copy_files(hwnd,&self.shelf.files,false){self.show_toast(hwnd,crate::lang::t("Вставьте файлы через Ctrl+V","Paste files with Ctrl+V"))}}
 3=>self.shelf.files.clear(),
 4|5=>{
 let Some(root)=crate::lang::portable_base().map(PathBuf::into_os_string).or_else(||std::env::var_os("LOCALAPPDATA"))else{return};
 let root=PathBuf::from(root).join("rust-explorer").join("Work");
 if std::fs::create_dir_all(&root).is_err()||crate::history::stamp(&root).is_none(){return self.show_toast(hwnd,crate::lang::t("Рабочая папка недоступна","Work folder unavailable"))}
 if id==4{self.navigate_active(root,true)}else{self.clean_work(hwnd,root)}
 }
 6=>{
 if self.shelf.enabled{
 let _=RemoveClipboardFormatListener(hwnd);self.shelf.enabled=false;self.shelf.clear();
 }else if MessageBoxW(hwnd,w!("Сохранять до 32 скопированных текстов в памяти до выхода? Фильтр пропускает известные менеджеры паролей и некоторые секреты, но не распознаёт всё. При отключении список очищается."),crate::lang::wide(w!("История буфера"),w!("Clipboard history")),MB_YESNO|MB_DEFBUTTON2)==IDYES{
 self.shelf.enabled=AddClipboardFormatListener(hwnd).is_ok();if !self.shelf.enabled{self.show_toast(hwnd,crate::lang::t("Не удалось включить историю","Could not enable history"))}}
 }
 7=>self.prompt=Some(PromptState{kind:PromptKind::Clips,title:crate::lang::t("Поиск по истории текста","Search clipboard history"),input:String::new()}),
 8=>self.shelf.query.clear(),9=>self.shelf.clear(),
 100..=355=>{self.shelf.files.remove(id as usize-100);}
 1000..=1031=>{if let Some((s,_))=self.shelf.clips.get(id as usize-1000){let _=clipboard_set_text(hwnd,s);}}
 1100..=1131=>{if let Some((_,pin))=self.shelf.clips.get_mut(id as usize-1100){*pin^=true;}}
 1200..=1231=>{self.shelf.clips.remove(id as usize-1200);}
 _=>{}
 }
    }
    pub(super) unsafe fn search_clips(&mut self, hwnd: HWND, text: &str) {
        self.shelf.query = text.to_lowercase();
        self.shelf_menu(hwnd)
    }
    fn clean_work(&mut self, hwnd: HWND, root: PathBuf) {
        let raw = hwnd.0 as isize;
        self.launch_bg_file_op(
            hwnd,
            crate::lang::t("Очистка рабочей папки","Clean work folder"),
            true,
            true,
            move |op_id, prog| {
                let mut count = 0;
                for e in std::fs::read_dir(root).into_iter().flatten().flatten() {
                    if prog.is_cancelled() {
                        break;
                    }
                    let p = e.path();
                    let Ok(m) = e.metadata() else { continue };
                    if !m.is_file()
                        || !m
                            .modified()
                            .ok()
                            .and_then(|t| t.elapsed().ok())
                            .is_some_and(|age| age.as_secs() >= 7 * 86400)
                    {
                        continue;
                    }
                    let Some(stamp) = crate::history::stamp(&p) else {
                        continue;
                    };
                    let msg = windows::core::HSTRING::from(format!(
                        "Файл не менялся 7 дней. Переместить в Корзину?\n{}",
                        p.display()
                    ));
                    let answer = unsafe {
                        MessageBoxW(
                            HWND(raw as *mut _),
                            &msg,
                            crate::lang::wide(w!("Рабочая папка"),w!("Work folder")),
                            MB_YESNOCANCEL | MB_DEFBUTTON2,
                        )
                    };
                    if answer == IDCANCEL {
                        break;
                    }
                    if answer == IDYES
                        && !prog.is_cancelled()
                        && crate::history::stamp(&p) == Some(stamp)
                        && crate::history::recycle_work(&p).is_ok()
                    {
                        count += 1;
                    }
                }
                AsyncFileOpOutcome {
                    op_id,
                    toast_msg: Some(format!("В Корзину перемещено · {count}")),
                    clipboard_text: None,
                    clear_clipboard_hdrop: None,
                    reload_active: count > 0,
                    reload_other_pane: None,
                    refresh_drives: false,
                }
            },
        );
    }
}
#[test]
fn filters_and_pins() {
    for value in [
        "123456",
        "password: fake",
        "token=placeholder",
        "-----BEGIN PRIVATE KEY-----",
    ] {
        assert!(sensitive(value))
    }
    assert!(!sensitive("Обычная заметка"));
    let mut s = Shelf {
        enabled: true,
        ..Default::default()
    };
    s.clips.push_front(("keep".into(), true));
    for i in 0..50 {
        *s.pending.lock().unwrap() = Some((0, i.to_string()));
        s.receive();
    }
    assert_eq!(s.clips.len(), 32);
    assert!(s.clips.back().unwrap().1);
    s.clear();
    assert!(s.clips.is_empty());
}
