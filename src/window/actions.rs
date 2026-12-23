use super::*;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
fn installed(name: &str) -> Option<PathBuf> {
    ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"]
        .iter()
        .filter_map(std::env::var_os)
        .map(|p| PathBuf::from(p).join(name))
        .find(|p| p.is_file())
}
fn github(remote: &str) -> Option<String> {
    let url = remote.trim();
    let path = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("git@github.com:"))?;
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, repo) = path.split_once('/')?;
    if [owner, repo].iter().all(|s| {
        !s.is_empty()
            && !matches!(*s, "." | "..")
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    }) {
        Some(format!("https://github.com/{path}"))
    } else {
        None
    }
}
fn git_output(path: &std::path::Path, args: &[&str]) -> Option<String> {
    use std::io::Read;
    let exe = installed(r"Git\cmd\git.exe")?;
    let mut child = Command::new(exe)
        .current_dir(path)
        .creation_flags(0x08000000)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "--no-optional-locks",
            "--no-pager",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.quotePath=false",
        ])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut data = Vec::new();
    child
        .stdout
        .take()?
        .take(16384)
        .read_to_end(&mut data)
        .ok()?;
    let ok = child.wait().ok()?.success();
    if !ok && data.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&data).into_owned())
}
impl AppState {
    pub(super) fn system_menu(&mut self, hwnd: HWND) {
        let files = self.selected_paths();
        if files.is_empty() {
            return;
        }
        if std::env::current_exe()
            .and_then(|exe| Command::new(exe).arg("--system-menu").args(files).spawn())
            .is_err()
        {
            self.show_toast(hwnd, crate::lang::t("Не удалось открыть меню · попробуйте меньше объектов","Cannot open menu · try fewer items"))
        }
    }
    pub(super) unsafe fn actions(&mut self, hwnd: HWND) {
        let Ok(menu) = CreatePopupMenu() else { return };
        for (id, s) in [
            (1, crate::lang::t("Системное меню Windows","Windows context menu")),
            (2, crate::lang::t("Открыть архив в 7-Zip…","Open archive in 7-Zip…")),
            (3, crate::lang::t("Скопировать имена","Copy names")),
            (4, crate::lang::t("Скопировать пути","Copy paths")),
            (5, crate::lang::t("Ссылки Markdown","Markdown links")),
            (6, crate::lang::t("Упаковать в ZIP","Compress to ZIP")),
            (7, crate::lang::t("Переименовать группу…","Batch rename…")),
            (8, crate::lang::t("Git · изменения и ветка","Git · status and branch")),
            (9, crate::lang::t("Git · список веток","Git · branches")),
            (10, crate::lang::t("Git · открыть origin на GitHub","Git · open origin on GitHub")),
        ] {
            let _ = AppendMenuW(menu, MF_STRING, id, &windows::core::HSTRING::from(s));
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
        match id {
            1 => self.system_menu(hwnd),
            2 => {
                let Some((path, false)) = self.selected_path_and_dir() else {
                    return self.show_toast(hwnd, crate::lang::t("Выберите архив","Select archive"));
                };
                if !path.is_absolute()
                    || !path.extension().is_some_and(|s| {
                        [
                            "zip", "7z", "rar", "tar", "gz", "bz2", "xz", "iso", "zst", "cab",
                            "tgz",
                        ]
                        .iter()
                        .any(|e| s.eq_ignore_ascii_case(e))
                    })
                {
                    return self.show_toast(hwnd, crate::lang::t("Выберите поддерживаемый архив","Select supported archive"));
                }
                if installed(r"7-Zip\7zFM.exe")
                    .and_then(|exe| Command::new(exe).arg(path).spawn().ok())
                    .is_none()
                {
                    self.show_toast(hwnd, crate::lang::t("Для этого действия нужен установленный 7-Zip","Requires 7-Zip"))
                }
            }
            3..=5 => {
                let paths = self.selected_paths();
                if paths.is_empty() {
                    return;
                }
                let text = if id == 3 {
                    paths
                        .iter()
                        .filter_map(|p| p.file_name())
                        .map(|n| n.to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("\r\n")
                } else {
                    crate::preview::links(&paths, id == 5)
                };
                if clipboard_set_text(hwnd, &text) {
                    self.show_toast(hwnd, crate::lang::t("Скопировано","Copied"))
                }
            }
            6 => self.execute_context_action(hwnd, ContextAction::ZipArchive),
            7 => {
                self.prompt = Some(PromptState {
                    kind: PromptKind::Batch(false),
                    title: "{name}-{n} · старое=>новое · re:шаблон=>замена",
                    input: String::new(),
                })
            }
            8..=10 => {
                let dir = self.pane().saved_path.clone();
                if !dir.is_absolute() {
                    return;
                }
                let args: &[&str] = match id {
                    8 => &["status", "--short", "--branch", "--ignore-submodules=all"],
                    9 => &["branch", "--list"],
                    _ => &["remote", "get-url", "origin"],
                };
                let question = format!("Выполнить git {}?\n{}", args.join(" "), dir.display());
                if MessageBoxW(
                    hwnd,
                    &windows::core::HSTRING::from(question),
                    w!("Git"),
                    MB_YESNO | MB_DEFBUTTON2,
                ) != IDYES
                {
                    return;
                }
                let args = args.to_vec();
                let raw = hwnd.0 as isize;
                std::thread::spawn(move || {
                    let hwnd = HWND(raw as *mut _);
                    let mut s = git_output(&dir, &args)
                        .unwrap_or_else(|| crate::lang::t("Проверьте установку Git и наличие репозитория","Check Git installation and repository").into());
                    if id == 10 {
                        if let Some(url) = github(&s) {
                            let link = windows::core::HSTRING::from(url);
                            if MessageBoxW(
                                hwnd,
                                &link,
                                crate::lang::wide(w!("Открыть в браузере?"),w!("Open in browser?")),
                                MB_YESNO | MB_DEFBUTTON2,
                            ) == IDYES
                            {
                                ShellExecuteW(hwnd, w!("open"), &link, None, None, SW_SHOWNORMAL);
                            }
                            return;
                        }
                        s = crate::lang::t("Не найден адрес GitHub для origin","No GitHub URL for origin").into();
                    }
                    let mut msg = s.lines().take(24).collect::<Vec<_>>().join("\n");
                    if s.lines().count() > 24 {
                        msg.push_str("\n… показаны первые 24 строки");
                    }
                    MessageBoxW(hwnd, &windows::core::HSTRING::from(msg), w!("Git"), MB_OK);
                });
            }
            _ => {}
        }
    }
}
#[test]
fn github_origins() {
    assert_eq!(
        github("git@github.com:user/project.git").unwrap(),
        "https://github.com/user/project"
    );
    assert!(github("https://github.com.evil.example/me/x").is_none());
    assert!(github("https://github.com/../y").is_none());
}
