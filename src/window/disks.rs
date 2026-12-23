use super::*;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap},
    io::Read,
    os::windows::fs::MetadataExt,
    path::Path,
};
type Biggest = BinaryHeap<Reverse<(u64, PathBuf)>>;
fn retain(big: &mut Biggest, size: u64, path: &Path) {
    if big.len() < 20 || big.peek().is_some_and(|x| size > x.0 .0) {
        big.push(Reverse((size, path.to_owned())));
        if big.len() > 20 {
            big.pop();
        }
    }
}
#[derive(Default)]
struct Index {
    folders: Biggest,
    big: Biggest,
    files: Vec<(u64, PathBuf)>,
    skipped: u64,
    total: u64,
    bytes: usize,
}
impl Index {
    fn walk(&mut self, root: &Path, depth: u8, store: bool, prog: &FileOpProgress) -> u64 {
        if depth > 80 || prog.is_cancelled() {
            self.skipped += 1;
            return 0;
        }
        let Ok(entries) = std::fs::read_dir(root) else {
            self.skipped += 1;
            return 0;
        };
        if depth <= 1 {
            prog.set_current(&root.file_name().unwrap_or_default().to_string_lossy());
        }
        let mut total = 0u64;
        for entry in entries {
            if prog.is_cancelled() {
                break;
            }
            let Ok(e) = entry else {
                self.skipped += 1;
                continue;
            };
            let Ok(m) = e.metadata() else {
                self.skipped += 1;
                continue;
            };
            if m.file_attributes() & 0x1400 != 0 {
                self.skipped += 1;
                continue;
            }
            if m.is_dir() {
                let p = e.path();
                let n = self.walk(&p, depth + 1, store, prog);
                total = total.saturating_add(n);
                if depth == 0 {
                    retain(&mut self.folders, n, &p)
                }
            } else if m.is_file() {
                total = total.saturating_add(m.len());
                self.total += 1;
                let p = e.path();
                retain(&mut self.big, m.len(), &p);
                if store {
                    let cost = p.as_os_str().len() + 192;
                    if self.bytes + cost > 4 * 1024 * 1024 {
                        self.skipped += 1;
                        continue;
                    }
                    self.bytes += cost;
                    self.files.push((m.len(), p));
                }
            }
        }
        total
    }
}
fn chart(big: Biggest) -> String {
    use std::fmt::Write;
    let mut text = String::new();
    let sorted = big.into_sorted_vec();
    let peak = sorted.first().map_or(1, |x| x.0 .0.max(1));
    for Reverse((n, path)) in sorted {
        let mut size = String::new();
        format_size(n, false, &mut size);
        let blocks = "▰".repeat((n as f64 / peak as f64 * 12.).ceil() as usize);
        let _ = writeln!(text, "{blocks}   {size}   {}", path.display());
    }
    text
}
fn equal(a: &Path, b: &Path, prog: &FileOpProgress) -> std::io::Result<bool> {
    use std::os::windows::fs::OpenOptionsExt;
    let read = |path: &Path| {
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(path)
    };
    let mut f = read(a)?;
    let mut g = read(b)?;
    if f.metadata()?.len() != g.metadata()?.len() {
        return Ok(false);
    }
    let mut buf = vec![0; 128 * 1024];
    let (x, y) = buf.split_at_mut(65536);
    loop {
        if prog.is_cancelled() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let n = f.read(x)?;
        if n == 0 {
            return Ok(g.read(y)? == 0);
        }
        g.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
    }
}
fn signature(img: &crate::icons::RawPremulBitmap) -> Option<(u64, u32)> {
    if img.width < 9 || img.height < 8 {
        return None;
    }
    let mut bits = 0;
    let mut sum = 0;
    for y in 0..8 {
        let sample = |x: u32| {
            let pos = (y * img.height / 8 * img.width + x * img.width / 9) as usize * 4;
            let rgb = &img.pbgra[pos..pos + 3];
            (rgb[0] as u32 + 2 * rgb[1] as u32 + rgb[2] as u32) / 4
        };
        for x in 0..8 {
            let p = sample(x);
            sum += p;
            bits = (bits << 1) | u64::from(p > sample(x + 1));
        }
    }
    Some((bits, sum / 64))
}
fn duplicates(hwnd: HWND, index: &mut Index, photos: bool, prog: &FileOpProgress) -> String {
    use windows::Win32::System::Com::*;
    let mut names = index.files.iter().collect::<Vec<_>>();
    names.sort_unstable_by_key(|x| x.0);
    let mut seen = BTreeMap::new();
    let mut images = vec![];
    let mut count = 0;
    let mut removed = 0;
    let com = photos && unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
    let mut pairs = Vec::new();
    for (i, &&(size, ref path)) in names.iter().enumerate() {
        if prog.is_cancelled() {
            break;
        }
        let previous = if photos {
            if !crate::icons::is_thumbnail_image_ext(
                &crate::views::extension(&path.to_string_lossy()).to_ascii_lowercase(),
            ) {
                continue;
            }
            let Some((bits, avg)) = crate::icons::decode_wic_thumbnail(path, 48)
                .as_ref()
                .and_then(signature)
            else {
                index.skipped += 1;
                continue;
            };
            let matched = images
                .iter()
                .find(|&&(k, v, _): &&(u64, u32, &PathBuf)| {
                    (k ^ bits).count_ones() <= 5 && avg.abs_diff(v) <= 15
                })
                .map(|p| p.2);
            images.push((bits, avg, path));
            matched
        } else {
            if (i == 0 || names[i - 1].0 != size) && names.get(i + 1).is_none_or(|n| n.0 != size) {
                continue;
            }
            if i > 0 && names[i - 1].0 != size {
                seen.clear()
            }
            let Ok(hash) = compute_sha256_hex_with_progress(path, Some(prog)) else {
                index.skipped += 1;
                continue;
            };
            if let Some(&first) = seen.get(&hash) {
                Some(first)
            } else {
                seen.insert(hash, path);
                None
            }
        };
        if let Some(first) = previous {
            if crate::history::stamp(first) == crate::history::stamp(path) {
                continue;
            }
            count += 1;
            if pairs.len() < 128 {
                pairs.push((first, path))
            }
        }
    }
    if com {
        unsafe { CoUninitialize() }
    }
    for (a, b) in pairs {
        if prog.is_cancelled() {
            break;
        }
        let Some(id) = crate::history::stamp(b) else {
            continue;
        };
        if !photos && !equal(a, b, prog).unwrap_or(false) {
            continue;
        }
        let msg = windows::core::HSTRING::from(format!(
            "{}\n{}\n\n{}\n\n{}",
            if photos {
                crate::lang::t("Возможно похожие фотографии","Possible matches")
            } else {
                crate::lang::t("Файлы совпадают побайтово","Files are byte-identical")
            },
            a.display(),
            b.display(),
            if photos {
                "Открыть пару в просмотре? Удаление недоступно для приблизительных совпадений."
            } else {
                "Переместить второй файл в Корзину? Отмена завершает просмотр."
            }
        ));
        let result = unsafe {
            MessageBoxW(hwnd, &msg, crate::lang::wide(w!("Сравнение"),w!("Compare")), MB_YESNOCANCEL | MB_DEFBUTTON2)
        };
        if result == IDCANCEL {
            break;
        }
        if result == IDYES {
            if photos {
                let _ = crate::preview::launch(vec![a.clone(), b.clone()], 0);
            } else if crate::history::stamp(b).as_ref() == Some(&id)
                && equal(a, b, prog).unwrap_or(false)
                && !prog.is_cancelled()
                && crate::history::stamp(b).as_ref() == Some(&id)
                && crate::history::recycle_work(b).is_ok()
            {
                removed += 1;
            }
        }
    }
    format!(
        "Совпадений {count} · показ до 128 · удалено {removed} · пропущено {}",
        index.skipped
    )
}
fn compatible(left: &Path, right: &Path) -> bool {
    let (Ok(a), Ok(b)) = (left.canonicalize(), right.canonicalize()) else {
        return false;
    };
    !a.starts_with(&b) && !b.starts_with(&a) && a.is_dir() && b.is_dir()
}
fn missing_copy(src: &Path, rel: &Path, to: &Path, prog: &FileOpProgress) -> bool {
    if !rel
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return false;
    }
    let mut parent = to.to_owned();
    for part in rel.parent().unwrap_or(Path::new("")).components() {
        parent.push(part);
        if !parent.exists() && std::fs::create_dir(&parent).is_err() {
            return false;
        }
        if !parent.is_dir() || crate::history::stamp(&parent).is_none() {
            return false;
        }
    }
    if to.join(rel).try_exists().unwrap_or(true) {
        return false;
    }
    let result = copy_or_move_paths_with_progress(&[src.to_owned()], &parent, false, Some(prog));
    result.completed == 1 && result.partial_errors == 0
}
fn sync(hwnd: HWND, left: &Path, right: &Path, index: &mut Index, prog: &FileOpProgress) -> String {
    if !compatible(left, right) {
        return crate::lang::t("Выберите две разные невложенные папки","Choose two separate folders").into();
    }
    let mut other = Index::default();
    other.walk(right, 0, true, prog);
    if index.skipped + other.skipped != 0 {
        return format!(
            "Сравнение неполное · пропущено {}. Синхронизация отключена",
            index.skipped + other.skipped
        );
    }
    let mut unique = 0;
    let mut changed = 0;
    let mut copied = 0;
    let mut errors = 0;
    for (source, target, items) in [(left, right, &index.files), (right, left, &other.files)] {
        for (_, p) in items {
            if prog.is_cancelled() {
                return crate::lang::t("Сравнение остановлено","Comparison stopped").into();
            }
            let Ok(rel) = p.strip_prefix(source) else {
                continue;
            };
            let dst = target.join(rel);
            match dst.try_exists() {
                Ok(true) => {
                    if source == left {
                        match equal(p, &dst, prog) {
                            Ok(true) => {}
                            Ok(false) => {
                                changed += 1;
                                if changed <= 20 {
                                    unsafe {
                                        MessageBoxW(
                                            hwnd,
                                            &windows::core::HSTRING::from(format!(
                                                "Различается · {}\nОбе версии будут сохранены.",
                                                rel.display()
                                            )),
                                            crate::lang::wide(w!("Сравнение"),w!("Compare")),
                                            MB_OK,
                                        );
                                    }
                                }
                            }
                            Err(_) => errors += 1,
                        }
                    }
                }
                Ok(false) => {
                    unique += 1;
                    let Some(id) = crate::history::stamp(p) else {
                        errors += 1;
                        continue;
                    };
                    let text = windows::core::HSTRING::from(format!(
                        "Только в одной папке. Скопировать?\n{}\n→ {}",
                        p.display(),
                        dst.display()
                    ));
                    let answer = unsafe {
                        MessageBoxW(
                            hwnd,
                            &text,
                            crate::lang::wide(w!("Синхронизация без замены"),w!("Sync without replacing")),
                            MB_YESNOCANCEL | MB_DEFBUTTON2,
                        )
                    };
                    if answer == IDCANCEL {
                        return format!("Остановлено · скопировано {copied}");
                    }
                    if answer == IDYES {
                        if crate::history::stamp(p) == Some(id)
                            && missing_copy(p, rel, target, prog)
                        {
                            copied += 1
                        } else {
                            errors += 1
                        }
                    }
                }
                Err(_) => errors += 1,
            }
        }
    }
    format!("Отличаются {changed} · уникальных {unique} · скопировано {copied} · ошибок {errors}")
}
impl AppState {
    pub(super) unsafe fn disk_menu(&mut self, hwnd: HWND) {
        let Ok(menu) = CreatePopupMenu() else { return };
        for (i, s) in [
            crate::lang::t("Занятое место и крупные файлы","Disk usage and large files"),
            crate::lang::t("Точные дубликаты","Exact duplicates"),
            crate::lang::t("Похожие фотографии","Similar photos"),
            crate::lang::t("Сравнить обе панели и дополнить папки","Compare panes and add missing files"),
            crate::lang::t("S.M.A.R.T. и сведения о диске","S.M.A.R.T. and drive details"),
        ]
        .iter()
        .enumerate()
        {
            let _ = AppendMenuW(menu, MF_STRING, i + 1, &windows::core::HSTRING::from(*s));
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
        if id == 0 {
            return;
        }
        self.disk_tool(hwnd,id);
    }
    pub(super) unsafe fn disk_tool(&mut self,hwnd:HWND,id:i32){
        let mut root=self.pane().saved_path.clone();
        if !root.is_absolute(){
            if let Some((p,true))=self.selected_path_and_dir(){root=p;}
            else{return self.show_toast(hwnd,crate::lang::t("Выберите диск или откройте папку","Select a drive or open a folder"));}
        }
        if root.is_absolute() && matches!(id,1|5) {
            if crate::disk_analysis::launch(&root,id==5).is_ok(){return;}
            if id==5{return self.show_toast(hwnd,crate::lang::t("Не удалось открыть окно","Could not open window"));}
        }
        let other = self.tab().panes[1 - self.active_pane_idx()]
            .saved_path
            .clone();
        if !root.is_absolute() || id == 4 && (!self.settings.dual_pane || !other.is_absolute()) {
            return self.show_toast(hwnd, crate::lang::t("Откройте папку в каждой нужной панели","Open a folder in each pane"));
        }
        let raw = hwnd.0 as isize;
        self.launch_bg_file_op(
            hwnd,
            crate::lang::t("Анализ файлов","Analyzing files"),
            true,
            true,
            move |op_id, prog| {
                let hwnd = HWND(raw as *mut _);
                let mut index = Index::default();
                let size = index.walk(&root, 0, id != 1, &prog);
                let result = if prog.is_cancelled() {
                    crate::lang::t("Отменено","Cancelled").to_owned()
                } else {
                    match id {
                        1 => {
                            let mut total = String::new();
                            format_size(size, false, &mut total);
                            for (heading, chart_data) in
                                [(crate::lang::t("Папки","Folders"), index.folders), (crate::lang::t("Крупные файлы","Large files"), index.big)]
                            {
                                if chart_data.is_empty() {
                                    continue;
                                }
                                let report = windows::core::HSTRING::from(format!(
                                    "{heading} · всего {total} · файлов {} · пропущено {}\n\n{}",
                                    index.total,
                                    index.skipped,
                                    chart(chart_data)
                                ));
                                if MessageBoxW(
                                    hwnd,
                                    &report,
                                    crate::lang::wide(w!("Занятое место · до 20 позиций"),w!("Disk usage · top 20")),
                                    MB_OKCANCEL,
                                ) == IDCANCEL
                                {
                                    break;
                                }
                            }
                            format!(
                                "Всего {total} · файлов {} · пропущено {}",
                                index.total, index.skipped
                            )
                        }
                        2 | 3 => duplicates(hwnd, &mut index, id == 3, &prog),
                        _ => sync(hwnd, &root, &other, &mut index, &prog),
                    }
                };
                AsyncFileOpOutcome {
                    op_id,
                    toast_msg: Some(result),
                    clipboard_text: None,
                    clear_clipboard_hdrop: None,
                    reload_active: id == 2 || id == 4,
                    reload_other_pane: None,
                    refresh_drives: false,
                }
            },
        );
    }
}
#[test]
fn compare_no_overwrite() {
    let root = std::env::temp_dir().join(format!("compare-{}", std::process::id()));
    let a = root.join("l");
    let b = root.join("r");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    let p = a.join("data.txt");
    let q = b.join("data.txt");
    std::fs::write(&p, b"abc").unwrap();
    let prog = FileOpProgress::new("test", true);
    assert!(compatible(&a, &b));
    assert!(!compatible(&root, &a));
    assert!(missing_copy(&p, Path::new("data.txt"), &b, &prog));
    assert!(equal(&p, &q, &prog).unwrap());
    std::fs::write(&q, b"def").unwrap();
    assert!(!missing_copy(&p, Path::new("data.txt"), &b, &prog));
    assert!(!equal(&p, &q, &prog).unwrap());
    let mut index = Index::default();
    assert_eq!(index.walk(&root, 0, true, &prog), 6);
    assert_eq!(index.files.len(), 2);
    std::fs::remove_file(p).unwrap();
    std::fs::remove_file(q).unwrap();
    std::fs::remove_dir(a).unwrap();
    std::fs::remove_dir(b).unwrap();
    std::fs::remove_dir(root).unwrap();
}
#[test]
fn photo_matching_and_bound() {
    let mut img = crate::icons::RawPremulBitmap {
        width: 9,
        height: 8,
        pbgra: vec![0; 9 * 8 * 4],
    };
    for (i, c) in img.pbgra.chunks_exact_mut(4).enumerate() {
        c.fill((i % 9 * 20) as u8);
    }
    let (a, avg) = signature(&img).unwrap();
    img.pbgra.iter_mut().for_each(|c| *c += 1);
    let (b, new_avg) = signature(&img).unwrap();
    assert_eq!(a, b);
    assert_eq!(avg + 1, new_avg);
    let mut big = Biggest::new();
    for i in 0..1000 {
        retain(&mut big, i, Path::new("big"));
    }
    assert_eq!(big.len(), 20);
    assert_eq!(big.peek().unwrap().0 .0, 980);
}
