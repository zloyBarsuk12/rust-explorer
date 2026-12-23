use super::*;
use std::path::Path;
type Outcome<T> = std::result::Result<T, String>;
struct Change {
    src: Option<(PathBuf, crate::history::Stamp)>,
    dst: PathBuf,
}
fn plan(base: &Path, items: &[PathBuf], rule: &str, create: bool) -> Outcome<Vec<Change>> {
    if rule.len() > 2048 || !base.is_absolute() {
        return Err(crate::lang::t("Проверьте папку и длину правила","Check folder and rule length").into());
    }
    let mut output = vec![];
    let mut unique = HashSet::new();
    let mut add = |src: Option<&Path>, name: &str| -> Outcome<()> {
        if output.len() >= 1000 {
            return Err(crate::lang::t("За один раз доступно 1000 изменений","Up to 1000 changes at once").into());
        }
        let valid = validate_entry_name_ru(name).map_err(str::to_string)?;
        if valid != name || name.encode_utf16().count() > 255 {
            return Err(format!("Недопустимое имя · {name}"));
        }
        let dst = base.join(name);
        if src == Some(dst.as_path()) {
            return Ok(());
        }
        if !unique.insert(name.to_lowercase()) || dst.try_exists().unwrap_or(true) {
            return Err(format!("Имя занято · {name}"));
        }
        let src = if let Some(path) = src {
            Some((
                path.to_owned(),
                crate::history::stamp(path).ok_or(crate::lang::t("Недоступный объект или ссылка","Item missing or link"))?,
            ))
        } else {
            None
        };
        output.push(Change { src, dst });
        Ok(())
    };
    if create {
        for s in rule
            .split([';', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            add(None, s)?
        }
    } else {
        let replace = rule.split_once("=>");
        let regex = match replace {
            Some((from, _)) if from.starts_with("re:") => Some(
                regex::RegexBuilder::new(&from[3..])
                    .size_limit(1024 * 1024)
                    .build()
                    .map_err(|e| e.to_string())?,
            ),
            Some(("", _)) => return Err(crate::lang::t("Укажите строку поиска","Enter search text").into()),
            _ => None,
        };
        for (i, p) in items.iter().enumerate() {
            if p.parent() != Some(base) {
                return Err(crate::lang::t("Выберите объекты в одной папке","Select items in the same folder").into());
            }
            let original = p
                .file_name()
                .and_then(|v| v.to_str())
                .ok_or(crate::lang::t("Недоступное имя","Name unavailable"))?;
            let (stem, suffix) = if p.is_dir() {
                (original, String::new())
            } else {
                (
                    p.file_stem().and_then(|n| n.to_str()).unwrap_or(original),
                    p.extension()
                        .and_then(|n| n.to_str())
                        .map(|e| format!(".{e}"))
                        .unwrap_or_default(),
                )
            };
            let name = if let Some((from, to)) = replace {
                if let Some(re) = &regex {
                    re.replace_all(original, to).into_owned()
                } else {
                    original.replace(from, to)
                }
            } else {
                format!(
                    "{}{}",
                    rule.replace("{n}", &format!("{:03}", i + 1))
                        .replace("{name}", stem),
                    suffix
                )
            };
            add(Some(p), &name)?;
        }
    }
    if output.is_empty() {
        return Err(crate::lang::t("Нет изменений","No changes").into());
    }
    Ok(output)
}
impl AppState {
    pub(super) fn batch(&mut self, hwnd: HWND, rule: &str, create: bool) {
        if self.active_file_op.is_some() {
            return self.show_toast(hwnd, crate::lang::t("Дождитесь окончания операции","Wait for operation to finish"));
        }
        let items = self.selected_paths();
        let dir = self.pane().saved_path.clone();
        let rule = rule.to_owned();
        let raw = hwnd.0 as isize;
        self.launch_bg_file_op(
            hwnd,
            if create {
                crate::lang::t("Создание папок","Creating folders")
            } else {
                crate::lang::t("Пакетное переименование","Batch rename")
            },
            true,
            true,
            move |op_id, prog| {
                let stop = |msg: String| AsyncFileOpOutcome {
                    op_id,
                    toast_msg: Some(msg),
                    clipboard_text: None,
                    clear_clipboard_hdrop: None,
                    reload_active: false,
                    reload_other_pane: None,
                    refresh_drives: false,
                };
                let hwnd = HWND(raw as *mut _);
                let changes = match plan(&dir, &items, &rule, create) {
                    Ok(c) => c,
                    Err(e) => return stop(e),
                };
                for (page, chunk) in changes.chunks(14).enumerate() {
                    let mut text = String::new();
                    for c in chunk {
                        if let Some((src, _)) = &c.src {
                            text.push_str(&format!(
                                "{}   →   ",
                                src.file_name().unwrap_or_default().to_string_lossy()
                            ));
                        }
                        text.push_str(&c.dst.file_name().unwrap_or_default().to_string_lossy());
                        text.push('\n');
                    }
                    if (page + 1) * 14 >= changes.len() {
                        text.push_str(&format!("\nПрименить все изменения ({})?", changes.len()))
                    } else {
                        text.push_str("\nПоказать следующую страницу?")
                    }
                    if prog.is_cancelled()
                        || unsafe {
                            MessageBoxW(
                                hwnd,
                                &windows::core::HSTRING::from(text),
                                crate::lang::wide(w!("Предпросмотр изменений"),w!("Preview changes")),
                                MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
                            )
                        } != IDYES
                    {
                        return stop(crate::lang::t("Изменения отменены","Changes cancelled").into());
                    }
                }
                let mut count = 0;
                for change in &changes {
                    if prog.is_cancelled() {
                        break;
                    }
                    if let Some((src, id)) = &change.src {
                        if crate::history::stamp(src).as_ref() != Some(id)
                            || crate::history::exclusive(src, &change.dst).is_err()
                        {
                            break;
                        }
                        crate::history::transfer(src, &change.dst, true);
                    } else {
                        if std::fs::create_dir(&change.dst).is_err() {
                            break;
                        }
                        crate::history::transfer(&change.dst, &change.dst, false);
                    }
                    count += 1;
                }
                AsyncFileOpOutcome {
                    op_id,
                    toast_msg: Some(format!(
                        "Выполнено {} из {}{}",
                        count,
                        changes.len(),
                        if count < changes.len() {
                            crate::lang::t(" · остановлено"," · stopped")
                        } else {
                            ""
                        }
                    )),
                    clipboard_text: None,
                    clear_clipboard_hdrop: None,
                    reload_active: true,
                    reload_other_pane: None,
                    refresh_drives: false,
                }
            },
        );
    }
}
#[test]
fn preview_rules() {
    let base = std::env::temp_dir().join(format!("batch-{}", std::process::id()));
    std::fs::create_dir(&base).unwrap();
    let p = base.join("test-1.txt");
    std::fs::write(&p, b"abc").unwrap();
    for (rule, want) in [
        ("{name}-{n}", "test-1-001.txt"),
        ("test=>doc", "doc-1.txt"),
        (r"re:test-(\d)=>файл$1", "файл1.txt"),
    ] {
        let result = plan(&base, std::slice::from_ref(&p), rule, false).unwrap();
        assert_eq!(result[0].dst, base.join(want));
    }
    for bad in ["sub;SUB", "..", "test-1.txt", "dir/sub"] {
        assert!(plan(&base, &[], bad, true).is_err());
    }
    assert_eq!(plan(&base, &[], "один;два", true).unwrap().len(), 2);
    std::fs::remove_file(p).unwrap();
    std::fs::remove_dir(base).unwrap()
}
