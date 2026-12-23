use super::*;
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    os::windows::{fs::MetadataExt, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
};
use windows::core::HSTRING;
type R<T> = std::result::Result<T, &'static str>;
fn data() -> Option<PathBuf> {
    Some(PathBuf::from(crate::lang::base()?).join("rust-explorer"))
}
pub(crate) fn prompts() -> Option<PathBuf> {
    std::env::var_os("RUST_EXPLORER_PROMPTS")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(data()?.join("Prompts")))
}
unsafe fn editor(path: &Path) -> bool {
    let exe = std::env::var_os("RUST_EXPLORER_EDITOR")
        .map(PathBuf::from)
        .or_else(|| {
            let h = FindWindowW(w!("Pierre.TextEdit.NativeTray.3"), None)
                .or_else(|_| FindWindowW(w!("Pierre.TextEdit.NativeMain.4"), None))
                .ok()?;
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&mut pid));
            crate::sys_controls::get_process_exe_path(pid).filter(|p| {
                p.file_name()
                    .is_some_and(|s| s.eq_ignore_ascii_case("TextEdit.exe"))
            })
        });
    exe.filter(|p| p.is_absolute())
        .is_some_and(|p| Command::new(p).arg(path).spawn().is_ok())
}
fn read(p: &Path, n: u64) -> Option<String> {
    let m = p.symlink_metadata().ok()?;
    if !m.is_file() || m.file_attributes() & 0x1400 != 0 || m.len() > n {
        return None;
    }
    let mut s = String::new();
    std::fs::File::open(p)
        .ok()?
        .take(n + 1)
        .read_to_string(&mut s)
        .ok()?;
    (s.len() <= n as usize && !s.contains('\0')).then_some(s)
}
fn render(s: &str, p: &Path) -> R<String> {
    let mut out = String::new();
    for (i, t) in s.split('{').enumerate() {
        if i == 0 {
            out.push_str(t);
            continue;
        }
        if let Some(t) = t.strip_prefix("name}") {
            out.push_str(&p.file_name().unwrap_or_default().to_string_lossy());
            out.push_str(t)
        } else if let Some(t) = t.strip_prefix("path}") {
            out.push_str(&p.to_string_lossy());
            out.push_str(t)
        } else if let Some(t) = t.strip_prefix("text}") {
            out.push_str(&read(p, 8192).ok_or(crate::lang::t("Выберите локальный текст UTF-8 до 8 КиБ","Select a local UTF-8 text up to 8 KiB"))?);
            out.push_str(t)
        } else {
            out.push('{');
            out.push_str(t)
        }
        if out.len() > 16384 {
            return Err(crate::lang::t("Слишком длинный промпт","Prompt too long"));
        }
    }
    Ok(out)
}
fn request(cloud: bool, text: &str, key: &str) -> R<String> {
    let (url, body, header) = if cloud {
        if key.is_empty()
            || !key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
        {
            return Err(crate::lang::t("Проверьте OPENAI_API_KEY","Check OPENAI_API_KEY"));
        }
        (
            "https://api.openai.com/v1/responses",
            json!({"model":"gpt-4.1-mini","input":text,"store":false}),
            format!("header = \"Authorization: Bearer {key}\"\n"),
        )
    } else {
        (
            "http://127.0.0.1:11434/api/generate",
            json!({"model":std::env::var("RUST_EXPLORER_MODEL").unwrap_or("llama3.2".into()),"prompt":text,"stream":false}),
            String::new(),
        )
    };
    let escaped = body.to_string().replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("url = \"{url}\"\n{header}header = \"Content-Type: application/json\"\ndata-binary = \"{escaped}\"\n"))
}
fn answer(cloud: bool, v: &Value) -> Option<&str> {
    if !cloud {
        return v["response"].as_str();
    }
    v["output"]
        .as_array()?
        .iter()
        .flat_map(|x| x["content"].as_array().into_iter().flatten())
        .find_map(|x| x["text"].as_str())
}
fn query(cloud: bool, text: &str) -> R<String> {
    let config = request(
        cloud,
        text,
        &if cloud {
            std::env::var("OPENAI_API_KEY").unwrap_or_default()
        } else {
            String::new()
        },
    )?;
    let err = crate::lang::t("Ошибка модели. Проверьте curl, соединение и настройки","Model error. Check curl, connection and settings");
    let mut child = Command::new(
        PathBuf::from(std::env::var_os("SystemRoot").ok_or(err)?).join(r"System32\curl.exe"),
    )
    .args([
        "--disable",
        "--silent",
        "--fail",
        "--max-time",
        "45",
        "--max-filesize",
        "1048576",
        "--noproxy",
        "*",
        "--config",
        "-",
    ])
    .env_remove("OPENAI_API_KEY")
    .creation_flags(0x08000000)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .spawn()
    .map_err(|_| err)?;
    let sent = child.stdin.take().ok_or(err)?.write_all(config.as_bytes());
    let mut buf = Vec::new();
    let got = child
        .stdout
        .take()
        .ok_or(err)?
        .take(1048577)
        .read_to_end(&mut buf);
    if got.is_err() || buf.len() > 1048576 || sent.is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return Err(err);
    }
    if !child.wait().map_err(|_| err)?.success() {
        return Err(err);
    }
    let v: Value = serde_json::from_slice(&buf).map_err(|_| err)?;
    answer(cloud, &v)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or(err)
}
unsafe fn yes(h: HWND, title: &str, msg: &str) -> bool {
    MessageBoxW(
        h,
        &HSTRING::from(msg),
        &HSTRING::from(title),
        MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
    ) == IDYES
}
fn rules(s: &str) -> Option<Vec<(Vec<Vec<char>>, String)>> {
    let mut v = vec![];
    for line in s.lines() {
        let (mask, folder) = line.split_once('>')?;
        if mask.trim().is_empty() || mask.len() > 256 || folder.trim().len() > 100 || v.len() >= 24
        {
            return None;
        }
        v.push((
            crate::selection::patterns(mask.trim()),
            crate::ops::validate_entry_name_ru(folder.trim()).ok()?,
        ))
    }
    (!v.is_empty()).then_some(v)
}
fn suggestion(p: &Path, i: usize) -> Option<PathBuf> {
    let ext = p.extension()?.to_str()?.to_ascii_lowercase();
    let prefix = match ext.as_str() {
        "jpg" | "jpeg" | "heic" | "png" | "webp" | "bmp" => crate::lang::t("Фото","Photo").to_string(),
        "md" | "txt" | "docx" | "pdf" | "xlsx" => {
            let title = if matches!(ext.as_str(), "md" | "txt") {
                read(p, 8192).unwrap_or_default()
            } else {
                String::new()
            };
            let s: String = title
                .lines()
                .next()
                .unwrap_or("")
                .trim_start_matches(['#', ' '])
                .chars()
                .filter(|c| c.is_alphanumeric() || " -_".contains(*c))
                .take(40)
                .collect();
            if s.trim().is_empty() {
                crate::lang::t("Документ","Document").into()
            } else {
                s
            }
        }
        _ => return None,
    };
    let t = p.metadata().ok()?.last_write_time();
    let ft = windows::Win32::Foundation::FILETIME {
        dwLowDateTime: t as u32,
        dwHighDateTime: (t >> 32) as u32,
    };
    let mut d = windows::Win32::Foundation::SYSTEMTIME::default();
    unsafe { windows::Win32::System::Time::FileTimeToSystemTime(&ft, &mut d).ok()? }
    Some(p.with_file_name(format!(
        "{prefix} {:04}-{:02}-{:02} {i:03}.{ext}",
        d.wYear, d.wMonth, d.wDay
    )))
}
fn plan(
    h: HWND,
    root: &Path,
    selected: Vec<PathBuf>,
    recipe: Option<&str>,
    prog: &FileOpProgress,
) -> R<String> {
    let mut moves = Vec::new();
    if let Some(s) = recipe {
        let rules = rules(s).ok_or(crate::lang::t("Некорректный сценарий","Invalid rules"))?;
        for e in std::fs::read_dir(root)
            .map_err(|_| crate::lang::t("Папка недоступна","Folder unavailable"))?
            .flatten()
        {
            if prog.is_cancelled() {
                return Err(crate::lang::t("Отмена","Cancel"));
            }
            if !e.file_type().is_ok_and(|f| f.is_file()) {
                continue;
            }
            let n = e.file_name();
            if let Some((_, dir)) = rules
                .iter()
                .find(|(mask, _)| crate::selection::matches(mask, &n.to_string_lossy()))
            {
                moves.push((e.path(), root.join(dir).join(n)));
                if moves.len() == 20 {
                    break;
                }
            }
        }
    } else {
        for (i, p) in selected.iter().take(20).enumerate() {
            if let Some(dst) = suggestion(p, i + 1) {
                moves.push((p.clone(), dst))
            }
        }
    }
    let mut valid = vec![];
    let mut report = String::new();
    for (p, d) in moves {
        if !matches!(d.try_exists(), Ok(false)) {
            continue;
        }
        if !p
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.file_attributes() & 0x1400 == 0)
        {
            continue;
        }
        if let Some(st) = crate::history::stamp(&p) {
            report.push_str(&format!("{} → {}\n", p.display(), d.display()));
            valid.push((p, d, st));
        }
    }
    if valid.is_empty() {
        return Err(crate::lang::t("Нет подходящих файлов без конфликтов","No matching files without conflicts"));
    }
    if !unsafe {
        yes(
            h,
            crate::lang::t("Применить изменения? До 20 файлов · отмена Ctrl+Z","Apply up to 20 changes? Undo with Ctrl+Z"),
            &report,
        )
    } {
        return Err(crate::lang::t("Отмена","Cancel"));
    }
    let mut done = 0;
    for (p, d, stamp) in &valid {
        if prog.is_cancelled() {
            break;
        }
        let Some(dir) = d.parent() else { continue };
        if recipe.is_some() {
            let _ = std::fs::create_dir(dir);
            if !dir
                .symlink_metadata()
                .is_ok_and(|m| m.is_dir() && m.file_attributes() & 0x400 == 0)
            {
                continue;
            }
        }
        if crate::history::stamp(p).as_ref() == Some(stamp)
            && crate::history::exclusive(p, d).is_ok()
        {
            crate::history::transfer(p, d, true);
            done += 1
        }
    }
    Ok(format!("Выполнено {done} из {}", valid.len()))
}

impl AppState {
    pub(super) unsafe fn recipe(&mut self, h: HWND, input: &str) {
        let Some(p) = data().map(|d| d.join("rules.txt")) else {
            return;
        };
        if input.contains(['\n', '\r']) || rules(input).is_none() {
            return self.show_toast(h, crate::lang::t("Формат правила  *.jpg;*.png > Фото","Rule format  *.jpg;*.png > Photos"));
        }
        let mut text = read(&p, 16384).unwrap_or_default();
        text.push_str(input);
        text.push('\n');
        if rules(&text).is_none() || crate::settings::save_atomic(&p, &text).is_err() {
            self.show_toast(h, crate::lang::t("Ошибка записи или уже 24 правила","Write failed or 24 rules reached"))
        } else {
            self.show_toast(h, crate::lang::t("Добавлено. Ctrl+Shift+O → Применить правила","Added. Ctrl+Shift+O → Apply rules"))
        }
    }
    pub(super) unsafe fn integrations(&mut self, h: HWND) {
        let Some(dir) = data() else { return };
        let _ = std::fs::create_dir_all(&dir);
        let Some(folder) = prompts() else { return };
        let mut files = vec![];
        if let Ok(items) = std::fs::read_dir(&folder) {
            files = items
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("md")))
                .take(32)
                .collect();
            files.sort()
        }
        let Ok(m) = CreatePopupMenu() else { return };
        for (i, s) in [
            crate::lang::t("Открыть файл в TextEdit","Open file in TextEdit"),
            crate::lang::t("Диктовка · открыть заметку TextEdit для Handy","Dictate · open TextEdit note for Handy"),
            crate::lang::t("Папка шаблонов · создать пример","Templates · create example"),
            crate::lang::t("Предложить имена · до 20 выделенных","Suggest names · up to 20 items"),
            crate::lang::t("Добавить правило сортировки","Add sorting rule"),
            crate::lang::t("Изменить сценарий в TextEdit","Edit rules in TextEdit"),
            crate::lang::t("Применить правила в текущей папке","Apply rules in current folder"),
            crate::lang::t("Сортировать загрузки по правилам","Sort Downloads by rules"),
        ]
        .iter()
        .enumerate()
        {
            let _ = AppendMenuW(m, MF_STRING, i + 1, &HSTRING::from(*s));
        }
        for (i, p) in files.iter().enumerate() {
            let _ = AppendMenuW(
                m,
                MF_STRING,
                100 + i,
                &HSTRING::from(format!(
                    "Промпт · {}",
                    p.file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .replace('&', "&&")
                )),
            );
        }
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, h, None).0;
        let _ = DestroyMenu(m);
        let mut root = self.pane().saved_path.clone();
        let selected = self.selected_paths();
        let p = selected.first().unwrap_or(&root);
        let script = dir.join("rules.txt");
        let err = crate::lang::t("Запустите TextEdit или задайте RUST_EXPLORER_EDITOR","Start TextEdit or set RUST_EXPLORER_EDITOR");
        match id {
            1 => {
                if !p.is_file() || !editor(p) {
                    self.show_toast(h, err)
                }
            }
            2 => {
                if !crate::launcher::note() {
                    self.show_toast(
                        h,
                        "Запустите TextEdit в трее, затем включите диктовку Handy",
                    )
                }
            }
            3 => {
                if std::fs::create_dir_all(&folder).is_err() {
                    return self.show_toast(h, crate::lang::t("Папка недоступна","Folder unavailable"));
                }
                if let Ok(mut f) = std::fs::File::create_new(folder.join(crate::lang::t("Краткое содержание.md","Summary.md")))
                {
                    let _ = f.write_all("Кратко перескажи документ {name}.\n{text}".as_bytes());
                }
                self.navigate_active(folder, true);
            }
            5 => {
                self.prompt = Some(PromptState {
                    kind: PromptKind::Recipe,
                    title: crate::lang::t("Маски > подпапка","Masks > subfolder"),
                    input: crate::lang::t("*.jpg;*.png > Фото","*.jpg;*.png > Photos").into(),
                })
            }
            6 => {
                if !script.exists() || !editor(&script) {
                    self.show_toast(h, crate::lang::t("Добавьте правило и запустите TextEdit","Add a rule and start TextEdit"))
                }
            }
            4 | 7 | 8 => {
                if id == 8 {
                    let Ok(d) = windows::Win32::UI::Shell::SHGetKnownFolderPath(
                        &windows::Win32::UI::Shell::FOLDERID_Downloads,
                        Default::default(),
                        None,
                    ) else {
                        return;
                    };
                    root = PathBuf::from(d.to_string().unwrap_or_default());
                    windows::Win32::System::Com::CoTaskMemFree(Some(d.0.cast()));
                }
                if !root.is_absolute() {
                    return self.show_toast(h, crate::lang::t("Откройте папку","Open a folder"));
                }
                let recipe = if id == 4 {
                    None
                } else {
                    let Some(s) = read(&script, 16384) else {
                        return self.show_toast(h, crate::lang::t("Сначала добавьте правило","Add a rule first"));
                    };
                    Some(s)
                };
                let raw = h.0 as isize;
                self.launch_bg_file_op(
                    h,
                    crate::lang::t("Предпросмотр","Preview"),
                    true,
                    true,
                    move |op_id, prog| {
                        let r = plan(
                            HWND(raw as *mut _),
                            &root,
                            selected,
                            recipe.as_deref(),
                            &prog,
                        );
                        AsyncFileOpOutcome {
                            op_id,
                            toast_msg: Some(r.unwrap_or_else(String::from)),
                            clipboard_text: None,
                            clear_clipboard_hdrop: None,
                            reload_active: true,
                            reload_other_pane: None,
                            refresh_drives: false,
                        }
                    },
                );
            }
            100.. => {
                let Some(file) = files.get((id - 100) as usize) else {
                    return;
                };
                let Ok(m) = CreatePopupMenu() else { return };
                for (i, s) in [
                    crate::lang::t("Скопировать результат подстановки","Copy expanded prompt"),
                    crate::lang::t("Редактировать в TextEdit","Edit in TextEdit"),
                    crate::lang::t("Ollama · локально","Local Ollama"),
                    crate::lang::t("OpenAI · облако","OpenAI cloud"),
                ]
                .iter()
                .enumerate()
                {
                    let _ = AppendMenuW(m, MF_STRING, i + 1, &HSTRING::from(*s));
                }
                let action =
                    TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, h, None).0;
                let _ = DestroyMenu(m);
                if action == 0 {
                    return;
                }
                if action == 2 {
                    if !editor(file) {
                        self.show_toast(h, err)
                    }
                    return;
                }
                let text = match read(file, 8192)
                    .ok_or(crate::lang::t("Нужен шаблон UTF-8 до 8 КиБ","Select a UTF-8 template up to 8 KiB"))
                    .and_then(|s| render(&s, p))
                {
                    Ok(s) => s,
                    Err(e) => return self.show_toast(h, e),
                };
                if action == 1 {
                    if crate::ops::clipboard_set_text(h, &text) {
                        self.show_toast(h, crate::lang::t("Скопировано","Copied"))
                    }
                    return;
                }
                let cloud = action == 4;
                let dest = if cloud {
                    crate::lang::t("https://api.openai.com/v1/responses · возможна оплата","https://api.openai.com/v1/responses · charges may apply")
                } else {
                    "http://127.0.0.1:11434/api/generate"
                };
                let preview = text
                    .chars()
                    .flat_map(char::escape_debug)
                    .collect::<Vec<_>>();
                for page in preview.chunks(400) {
                    if !yes(
                        h,
                        &format!("Проверить текст для {dest} · продолжить?"),
                        &page.iter().collect::<String>(),
                    ) {
                        return;
                    }
                }
                if !yes(
                    h,
                    crate::lang::t("Подтверждение отправки","Confirm sending"),
                    &format!("Отправить просмотренный текст ({}) на {dest}?", text.len()),
                ) {
                    return;
                }
                let raw = h.0 as isize;
                self.launch_bg_file_op(
                    h,
                    crate::lang::t("Обработка промпта","Processing prompt"),
                    false,
                    false,
                    move |op_id, _| {
                        let mut clip = None;
                        let msg = match query(cloud, &text) {
                            Ok(s) => {
                                if yes(
                                    HWND(raw as *mut _),
                                    crate::lang::t("Скопировать весь ответ?","Copy entire answer?"),
                                    &s.chars().take(640).collect::<String>(),
                                ) {
                                    clip = Some(s)
                                }
                                crate::lang::t("Ответ получен","Answer received")
                            }
                            Err(e) => e,
                        };
                        AsyncFileOpOutcome {
                            op_id,
                            toast_msg: Some(msg.into()),
                            clipboard_text: clip,
                            clear_clipboard_hdrop: None,
                            reload_active: false,
                            reload_other_pane: None,
                            refresh_drives: false,
                        }
                    },
                );
            }
            _ => {}
        }
    }
}
#[test]
fn no_command_or_rule_injection() {
    let cfg = request(true, "\"\nurl = hacked\n{path}", "test-demo").unwrap();
    assert_eq!(cfg.lines().count(), 4);
    assert!(request(true, "", "x\nurl").is_err());
    assert!(rules("*.jpg > ..\\escape").is_none());
    assert!(rules("*.jpg;*.png > Фото\n*.pdf > PDF").is_some());
    assert_eq!(
        answer(true, &json!({"output":[{"content":[{"text":"ok"}]}]})),
        Some("ok")
    );
    assert_eq!(answer(false, &json!({"response":"result"})), Some("result"));
    assert_eq!(
        render("{name} {path}", Path::new("x/{path}.md")).unwrap(),
        "{path}.md x/{path}.md"
    );
}
