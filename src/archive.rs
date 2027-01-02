//! Virtual paths are ordinary pane paths with an existing archive as an ancestor.
//! Never expose these paths to the shell as real files during a drag.
use crate::{
    listing::DirListing,
    ops::{CopyMoveReport, FileOpProgress},
};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{Read, Write},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::Ordering::Relaxed,
};
use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};
type Res<T> = Result<T, String>;
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn zip(p: &Path) -> bool {
    p.extension().is_some_and(|s| s.eq_ignore_ascii_case("zip"))
}
fn tool() -> Option<PathBuf> {
    ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"]
        .iter()
        .filter_map(std::env::var_os)
        .map(|p| PathBuf::from(p).join(r"7-Zip\7z.exe"))
        .find(|p| p.is_file())
}
pub fn supported(p: &Path) -> bool {
    zip(p)
        || p.extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("7z") || s.eq_ignore_ascii_case("rar"))
            && tool().is_some()
}
pub fn root(path: &Path) -> Option<&Path> {
    path.ancestors()
        .filter(|p| supported(p))
        .find(|p| p.is_file())
}
fn safe(n: &str) -> bool {
    let stem = n.split('.').next().unwrap_or("").trim_end().to_uppercase();
    !n.is_empty()
        && n.len() <= 1024
        && !n.ends_with(['.', ' '])
        && !n
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !["COM", "LPT"].iter().any(|p| {
            stem.strip_prefix(p).is_some_and(|d| {
                d.len() <= 2
                    && d.starts_with([
                        '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '¹', '²', '³',
                    ])
            })
        })
}
fn clean(n: &str) -> Res<PathBuf> {
    let s = n.strip_suffix(['\\', '/']).unwrap_or(n);
    if s.len() > 32000 || s.split(['\\', '/']).count() > 128 || !s.split(['\\', '/']).all(safe) {
        return Err("Недопустимый путь в архиве".into());
    }
    Ok(PathBuf::from(s.replace('/', "\\")))
}
struct Entry {
    path: PathBuf,
    dir: bool,
    size: u64,
    index: usize,
    time: u64,
}
#[allow(deprecated)]
fn entries(a: &Path) -> Res<Vec<Entry>> {
    if !zip(a) {
        return seven_list(a);
    }
    let mut z = ZipArchive::new(File::open(a).map_err(err)?).map_err(err)?;
    let mut result = Vec::new();
    for index in 0..z.len() {
        let f = z.by_index_raw(index).map_err(err)?;
        if f.is_symlink() {
            continue;
        }
        let path = clean(f.name())?;
        let time = f
            .last_modified()
            .and_then(|d| d.to_time().ok())
            .map(|d| d.unix_timestamp().max(0) as u64)
            .unwrap_or(0);
        result.push(Entry {
            path,
            dir: f.is_dir(),
            size: f.size(),
            index,
            time,
        });
    }
    Ok(result)
}
pub fn list(path: &Path, a: &Path) -> DirListing {
    let mut l = DirListing::new_empty(path.to_owned());
    l.archive = true;
    l.archive_root = path == a;
    let prefix = path.strip_prefix(a).unwrap();
    let mut rows = BTreeMap::new();
    match entries(a) {
        Err(e) => l.read_error = Some(format!("Архив · {e}")),
        Ok(items) => {
            for e in items {
                let Ok(sub) = e.path.strip_prefix(prefix) else {
                    continue;
                };
                let Some(name) = sub.iter().next() else {
                    continue;
                };
                let dir = e.dir || sub.components().count() > 1;
                let info = (dir, if dir { 0 } else { e.size }, e.time);
                rows.entry(name.to_string_lossy().into_owned())
                    .and_modify(|r| {
                        if dir {
                            *r = info
                        }
                    })
                    .or_insert(info);
            }
        }
    }
    for (name, (dir, size, time)) in rows {
        l.push_entry(&name, size, dir, false, time)
    }
    l
}
fn check(p: Option<&FileOpProgress>) -> Res<()> {
    if p.is_some_and(|p| p.is_cancelled()) {
        Err("Отменено".into())
    } else {
        Ok(())
    }
}
fn stream(mut r: impl Read, mut w: impl Write, size: u64, p: Option<&FileOpProgress>) -> Res<()> {
    let mut buf = vec![0; 128 * 1024];
    let mut left = size;
    loop {
        check(p)?;
        let n = r.read(&mut buf).map_err(err)?;
        if n == 0 {
            break;
        }
        left = left.checked_sub(n as u64).ok_or("Превышен размер файла")?;
        w.write_all(&buf[..n]).map_err(err)?;
        if let Some(p) = p {
            p.bytes_done.fetch_add(n as u64, Relaxed);
        }
    }
    if left != 0 {
        return Err("Неполный файл".into());
    }
    w.flush().map_err(err)
}
fn unpack(a: &Path, src: &[PathBuf], dest: &Path, p: Option<&FileOpProgress>) -> Res<Vec<PathBuf>> {
    let base = src[0].parent().ok_or("Пустой путь")?;
    let prefix = base.strip_prefix(a).map_err(err)?;
    let mut names = HashSet::new();
    for path in src {
        if path.parent() != Some(base) {
            return Err("Выберите файлы из одной папки".into());
        }
        let n = path
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| safe(s))
            .ok_or("Недопустимое имя")?;
        if !names.insert(n.to_lowercase()) || dest.join(n).try_exists().map_err(err)? {
            return Err(format!("Уже существует · {n}"));
        }
    }
    let chosen: HashSet<_> = src.iter().map(|s| s.file_name().unwrap()).collect();
    let items: Vec<_> = entries(a)?
        .into_iter()
        .filter(|e| {
            e.path
                .strip_prefix(prefix)
                .ok()
                .and_then(|r| r.iter().next())
                .is_some_and(|n| chosen.contains(n))
        })
        .collect();
    let total = items
        .iter()
        .try_fold(0u64, |sum, e| sum.checked_add(e.size))
        .ok_or("Слишком большой архив")?;
    if let Some(p) = p {
        p.bytes_total.store(total, Relaxed);
        p.indeterminate.store(false, Relaxed)
    }
    let stage = tempfile::Builder::new()
        .prefix(".rx-unpack-")
        .tempdir_in(dest)
        .map_err(err)?;
    let mut z = if zip(a) {
        Some(ZipArchive::new(File::open(a).map_err(err)?).map_err(err)?)
    } else {
        None
    };
    for item in items {
        check(p)?;
        let rel = item.path.strip_prefix(prefix).map_err(err)?;
        let out = stage.path().join(rel);
        if item.dir {
            fs::create_dir_all(&out).map_err(err)?;
            continue;
        }
        if let Some(p) = p {
            p.set_current(&rel.to_string_lossy())
        }
        fs::create_dir_all(out.parent().unwrap()).map_err(err)?;
        let file = File::create_new(out).map_err(err)?;
        if let Some(z) = &mut z {
            let f = z.by_index(item.index).map_err(err)?;
            if f.is_symlink() || clean(f.name())? != item.path {
                return Err("Архив изменился".into());
            }
            stream(f, file, item.size, p)?;
        } else {
            seven_read(a, &item, file, p)?
        }
    }
    check(p)?;
    let mut files = Vec::new();
    for path in src {
        let n = path.file_name().unwrap();
        let target = dest.join(n);
        let from = stage.path().join(n);
        // MoveFileW never replaces a conflicting file.
        use std::os::windows::ffi::OsStrExt;
        let wide = |p: &Path| {
            p.as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect::<Vec<_>>()
        };
        unsafe {
            windows::Win32::Storage::FileSystem::MoveFileW(
                windows::core::PCWSTR(wide(&from).as_ptr()),
                windows::core::PCWSTR(wide(&target).as_ptr()),
            )
            .map_err(err)?
        }
        files.push(target);
    }
    Ok(files)
}

fn seven(a: &Path, op: &str) -> Res<Command> {
    let mut c = Command::new(tool().ok_or("Нужен 7-Zip")?);
    c.creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .arg(op)
        .args(["-sccUTF-8", "-bd", "-spd", "-p-"])
        .arg(a);
    Ok(c)
}
fn seven_list(a: &Path) -> Res<Vec<Entry>> {
    let out = seven(a, "l")?.args(["-slt", "-ba"]).output().map_err(err)?;
    if !out.status.success() {
        return Err("Проверьте архив или откройте его в 7-Zip".into());
    }
    let s = String::from_utf8(out.stdout)
        .map_err(err)?
        .replace("\r\n", "\n");
    let mut items = Vec::new();
    for block in s.split("\n\n") {
        let val = |k: &str| block.lines().find_map(|s| s.strip_prefix(k));
        let Some(n) = val("Path = ") else { continue };
        if val("Symbolic Link = ").is_some() || val("Hard Link = ").is_some() {
            continue;
        }
        let dir = val("Folder = ") == Some("+")
            || val("Attributes = ").is_some_and(|s| s.starts_with('D'));
        let size = val("Size = ")
            .and_then(|s| s.parse().ok())
            .ok_or("Неизвестный размер")?;
        items.push(Entry {
            path: clean(n)?,
            size,
            dir,
            index: 0,
            time: 0,
        });
    }
    Ok(items)
}
fn seven_read(a: &Path, e: &Entry, file: File, p: Option<&FileOpProgress>) -> Res<()> {
    if e.path.to_string_lossy().starts_with('@') {
        return Err("Для этого имени используйте меню 7-Zip".into());
    }
    let mut c = seven(a, "x")?
        .args(["-so", "--"])
        .arg(&e.path)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(err)?;
    let result = stream(c.stdout.take().unwrap(), file, e.size, p);
    if result.is_err() {
        let _ = c.kill();
    }
    let status = c.wait().map_err(err)?;
    result?;
    if !status.success() {
        return Err("Ошибка 7-Zip при чтении файла".into());
    }
    Ok(())
}
fn add(
    z: &mut ZipWriter<&mut File>,
    src: &Path,
    name: String,
    p: Option<&FileOpProgress>,
    seen: &mut HashSet<String>,
) -> Res<()> {
    check(p)?;
    let meta = fs::symlink_metadata(src).map_err(err)?;
    if meta.file_attributes() & 0x400 != 0 {
        return Err("Ссылки и точки подключения пропущены".into());
    }
    clean(&name)?;
    if !seen.insert(name.to_lowercase()) {
        return Err(format!("Уже есть в архиве · {name}"));
    }
    if meta.is_dir() {
        z.add_directory(format!("{name}/"), SimpleFileOptions::default())
            .map_err(err)?;
        for child in fs::read_dir(src).map_err(err)? {
            let child = child.map_err(err)?;
            let n = child
                .file_name()
                .into_string()
                .map_err(|_| "Недопустимое имя")?;
            add(z, &child.path(), format!("{name}/{n}"), p, seen)?;
        }
    } else {
        if let Some(p) = p {
            p.set_current(&name)
        }
        z.start_file(
            name,
            SimpleFileOptions::default().large_file(meta.len() >= u32::MAX as u64),
        )
        .map_err(err)?;
        stream(File::open(src).map_err(err)?, z, meta.len(), p)?;
    }
    Ok(())
}
fn append(a: &Path, dest: &Path, src: &[PathBuf], p: Option<&FileOpProgress>) -> Res<()> {
    if !zip(a) {
        return Err("Добавление доступно только для ZIP".into());
    }
    if fs::symlink_metadata(a).map_err(err)?.file_attributes() & 0x400 != 0 {
        return Err("Откройте оригинал ZIP вместо ссылки".into());
    }
    let actual = a.canonicalize().map_err(err)?;
    for s in src {
        if actual.starts_with(s.canonicalize().map_err(err)?) {
            return Err("Нельзя добавить архив в себя".into());
        }
    }
    let mut original = File::options()
        .read(true)
        .share_mode(1)
        .open(a)
        .map_err(err)?;
    // Do not silently add an unencrypted file to a protected archive.
    let mut header = ZipArchive::new(File::open(a).map_err(err)?).map_err(err)?;
    for i in 0..header.len() {
        let f = header.by_index_raw(i).map_err(err)?;
        if f.encrypted() || f.is_symlink() {
            return Err("ZIP с паролем или ссылками · используйте 7-Zip".into());
        }
    }
    drop(header);
    let mut seen = HashSet::new();
    for e in entries(a)? {
        for part in e.path.ancestors().filter(|s| !s.as_os_str().is_empty()) {
            seen.insert(part.to_string_lossy().replace('\\', "/").to_lowercase());
        }
    }
    let mut tmp = tempfile::Builder::new()
        .prefix(".rx-zip-")
        .tempfile_in(a.parent().unwrap())
        .map_err(err)?;
    let len = original.metadata().map_err(err)?.len();
    stream(&mut original, tmp.as_file_mut(), len, p)?;
    let mut z = ZipWriter::new_append(tmp.as_file_mut()).map_err(err)?;
    let prefix = dest.strip_prefix(a).map_err(err)?;
    for path in src {
        let n = path.file_name().ok_or("Пустое имя")?;
        let name = prefix
            .join(n)
            .to_str()
            .ok_or("Недопустимое имя")?
            .replace('\\', "/");
        add(&mut z, path, name, p, &mut seen)?;
    }
    z.finish().map_err(err)?.sync_all().map_err(err)?;
    let updated = ZipArchive::new(tmp.reopen().map_err(err)?).map_err(err)?;
    for path in src {
        let key = prefix
            .join(path.file_name().unwrap())
            .to_string_lossy()
            .replace('\\', "/");
        if updated.index_for_name(&key).is_none()
            && updated.index_for_name(&format!("{key}/")).is_none()
        {
            return Err("Проверка ZIP не пройдена".into());
        }
    }
    drop(updated);
    check(p)?;
    drop(original);
    tmp.persist(a).map_err(err)?;
    Ok(())
}
pub fn transfer(
    src: &[PathBuf],
    dest: &Path,
    moving: bool,
    p: Option<&FileOpProgress>,
) -> Option<CopyMoveReport> {
    let from = src.first()?.parent().and_then(root);
    let to = root(dest);
    if from.is_none() && to.is_none() {
        return None;
    }
    let result = (|| -> Res<()> {
        if moving {
            return Err("Для архива используйте копирование без Shift".into());
        }
        check(p)?;
        if let Some(p) = p {
            p.indeterminate.store(true, Relaxed)
        }
        match (from, to) {
            (Some(a), None) => {
                unpack(a, src, dest, p)?;
            }
            (None, Some(a)) => append(a, dest, src, p)?,
            (Some(a), Some(b)) => {
                let tmp = tempfile::tempdir().map_err(err)?;
                let files = unpack(a, src, tmp.path(), p)?;
                if let Some(p) = p {
                    p.indeterminate.store(true, Relaxed)
                }
                append(b, dest, &files, p)?;
            }
            _ => unreachable!(),
        }
        Ok(())
    })();
    Some(CopyMoveReport {
        completed: if result.is_ok() { src.len() } else { 0 },
        partial_errors: result.is_err() as usize,
        cancelled: p.is_some_and(|p| p.cancel.load(Relaxed)),
        first_error: result.err(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(a: &Path) {
        let mut z = ZipWriter::new(File::create_new(a).unwrap());
        z.start_file("Фото/2026/тест.txt", SimpleFileOptions::default())
            .unwrap();
        z.write_all(b"hello").unwrap();
        z.start_file("readme", SimpleFileOptions::default())
            .unwrap();
        z.write_all(b"root").unwrap();
        z.finish().unwrap();
    }
    fn copy(paths: &[PathBuf], dest: &Path) {
        let r = crate::ops::copy_or_move_paths_with_progress(paths, dest, false, None);
        assert_eq!(r.completed, paths.len(), "{:?}", r.first_error);
    }
    #[test]
    fn folders_selection_and_roundtrip() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        let a = d.join("Новый архив.ZIP");
        sample(&a);
        let list = DirListing::load_dir(&a);
        assert!(list.archive && list.entries.len() == 2);
        let sub = a.join(r"Фото\2026");
        let list = DirListing::load_dir(&sub);
        assert_eq!(list.name_of(&list.entries[0]), "тест.txt");
        copy(&[a.join("Фото"), a.join("readme")], d);
        assert_eq!(fs::read(d.join(r"Фото\2026\тест.txt")).unwrap(), b"hello");
        fs::create_dir(d.join("Папка")).unwrap();
        fs::write(d.join("Папка").join("new"), b"new").unwrap();
        copy(&[d.join("Папка"), d.join("readme")], &sub);
        let out = d.join("out");
        fs::create_dir(&out).unwrap();
        copy(
            &[sub.join("Папка"), sub.join("тест.txt"), sub.join("readme")],
            &out,
        );
        assert_eq!(fs::read(out.join(r"Папка\new")).unwrap(), b"new");
        assert_eq!(fs::read(out.join("тест.txt")).unwrap(), b"hello");
        assert_eq!(fs::read(out.join("readme")).unwrap(), b"root");
        let b = d.join("b.zip");
        sample(&b);
        copy(&[sub.join("Папка")], &b);
        assert!(DirListing::load_dir(&b.join("Папка")).archive);
    }
    #[test]
    fn no_overwrite_no_move_and_cancel() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        let a = d.join("test.zip");
        sample(&a);
        let original = fs::read(&a).unwrap();
        fs::write(d.join("readme"), "keep").unwrap();
        assert!(transfer(&[d.join("readme")], &a, false, None)
            .unwrap()
            .first_error
            .is_some());
        assert!(transfer(&[a.join("readme")], d, false, None)
            .unwrap()
            .first_error
            .is_some());
        assert_eq!(fs::read(d.join("readme")).unwrap(), b"keep");
        let p = FileOpProgress::new("ZIP", true);
        p.cancel.store(true, Relaxed);
        assert!(
            transfer(&[d.join("readme")], &a, false, Some(&p))
                .unwrap()
                .cancelled
        );
        assert!(transfer(&[a.join("Фото")], d, true, None)
            .unwrap()
            .first_error
            .is_some());
        assert_eq!(original, fs::read(&a).unwrap());
        assert!(!d.join("Фото").exists());
        let fake = d.join("folder.zip");
        fs::create_dir(&fake).unwrap();
        assert!(!DirListing::load_dir(&fake).archive);
    }
    #[test]
    fn reject_paths() {
        for s in [
            "../escape",
            "a/../xx",
            r"\path",
            "C:/Users",
            "bad:stream",
            "con.txt",
            "a//b",
            "a. /b",
            "a/NUL",
            r"..\file",
            "*",
        ] {
            assert!(clean(s).is_err(), "{s}")
        }
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("bad.zip");
        fs::write(&a, "broken").unwrap();
        assert!(DirListing::load_dir(&a).read_error.is_some());
    }
    #[test]
    #[ignore = "uses installed 7-Zip"]
    fn seven_zip_folder() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        fs::create_dir(d.join("данные")).unwrap();
        fs::write(d.join(r"данные\1.txt"), "abc").unwrap();
        fs::write(d.join(r"данные\2.txt"), "def").unwrap();
        let a = d.join("test.7z");
        assert!(Command::new(tool().unwrap())
            .current_dir(d)
            .args(["a", "test.7z", "данные"])
            .stdout(Stdio::null())
            .status()
            .unwrap()
            .success());
        let sub = a.join("данные");
        let l = DirListing::load_dir(&sub);
        assert_eq!(l.entries.len(), 2, "{:?}", l.read_error);
        copy(&[sub.join("1.txt")], d);
        assert_eq!(fs::read(d.join("1.txt")).unwrap(), b"abc");
    }
}
