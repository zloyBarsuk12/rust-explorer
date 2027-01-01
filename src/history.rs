use std::{
    os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
};
use windows::{
    core::{Result, HSTRING},
    Win32::{Foundation::*, Storage::FileSystem::*, System::Com::*, UI::Shell::*},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp(u32, u32, u32, u32, u32, u32, u32, u32, u32);
pub fn stamp(path: &Path) -> Option<Stamp> {
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(7)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .ok()?;
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut i).ok()? }
    if i.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || (i.nFileIndexLow == 0 && i.nFileIndexHigh == 0)
    {
        return None;
    }
    Some(Stamp(
        i.dwVolumeSerialNumber,
        i.nFileIndexHigh,
        i.nFileIndexLow,
        i.nFileSizeHigh,
        i.nFileSizeLow,
        i.ftLastWriteTime.dwHighDateTime,
        i.ftLastWriteTime.dwLowDateTime,
        i.ftCreationTime.dwHighDateTime,
        i.ftCreationTime.dwLowDateTime,
    ))
}
fn shell_item(path: &Path) -> Result<IShellItem> {
    unsafe { SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None) }
}
fn bin_item(id: &Stamp) -> Result<IShellItem> {
    unsafe {
        let bin: IShellItem =
            SHGetKnownFolderItem(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None)?;
        let items: IEnumShellItems = bin.BindToHandler(None, &BHID_EnumItems)?;
        loop {
            let mut entry = [None];
            let mut count = 0;
            items.Next(&mut entry, Some(&mut count))?;
            if count == 0 {
                break;
            }
            let Some(item) = entry[0].take() else { break };
            if let Ok(name) = item.GetDisplayName(SIGDN_FILESYSPATH) {
                let path = PathBuf::from(std::ffi::OsString::from_wide(name.as_wide()));
                CoTaskMemFree(Some(name.0.cast()));
                if stamp(&path).as_ref() == Some(id) {
                    return Ok(item);
                }
            }
        }
        Err(E_FAIL.into())
    }
}
fn restore(path: &Path, id: &Stamp) -> Result<()> {
    unsafe {
        if path.try_exists().unwrap_or(true) {
            return Err(E_FAIL.into());
        }
        let item = bin_item(id)?;
        let parent = shell_item(path.parent().ok_or(E_INVALIDARG)?)?;
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
        op.SetOperationFlags(FOF_SILENT | FOF_NOERRORUI | FOF_RENAMEONCOLLISION)?;
        op.MoveItem(
            &item,
            &parent,
            &HSTRING::from(path.file_name().ok_or(E_INVALIDARG)?),
            None,
        )?;
        op.PerformOperations()?;
        if op.GetAnyOperationsAborted()?.as_bool() || stamp(path).as_ref() != Some(id) {
            return Err(E_FAIL.into());
        }
        Ok(())
    }
}

#[test]
#[ignore]
fn bin_round_trip() {
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() }
    let dir = std::env::temp_dir().join(format!(
        "undo-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&dir).unwrap();
    let p = dir.join("undo-sample.txt");
    std::fs::write(&p, b"roundtrip").unwrap();
    let id = stamp(&p).unwrap();
    crate::ops::trash_or_delete_with_progress(std::slice::from_ref(&p), false, None).unwrap();
    assert!(!p.exists());
    bin_item(&id).expect("search in bin");
    restore(&p, &id).expect("restore");
    assert_eq!(std::fs::read(&p).unwrap(), b"roundtrip");
    std::fs::remove_file(p).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
use std::{cell::RefCell, collections::VecDeque, sync::Mutex};
enum Step {
    Move(PathBuf),
    Recycle,
    Restore,
}
struct Change {
    path: PathBuf,
    id: Stamp,
    step: Step,
    tree: Vec<(PathBuf, Stamp)>,
}
#[derive(Default)]
struct Batch {
    title: &'static str,
    items: Vec<Change>,
    bytes: usize,
    overflow: bool,
}
#[derive(Default)]
struct History {
    undo: VecDeque<Batch>,
    redo: VecDeque<Batch>,
    busy: bool,
    revision: u64,
}
static HISTORY: std::sync::LazyLock<Mutex<History>> = std::sync::LazyLock::new(Default::default);
thread_local! {static ACTIVE:RefCell<Option<Batch>>=const{RefCell::new(None)};}
const LIMIT: usize = 512 * 1024;
fn snapshot(
    root: &Path,
    dir: &Path,
    depth: u8,
    tree: &mut Vec<(PathBuf, Stamp)>,
    budget: &mut usize,
) -> Option<()> {
    if depth > 64 {
        return None;
    }
    for e in std::fs::read_dir(dir).ok()? {
        let e = e.ok()?;
        let p = e.path();
        let rel = p.strip_prefix(root).ok()?;
        *budget = budget.checked_sub(rel.as_os_str().len() + 128)?;
        tree.push((rel.to_owned(), stamp(&p)?));
        if e.file_type().ok()?.is_dir() {
            snapshot(root, &p, depth + 1, tree, budget)?
        }
    }
    Some(())
}
impl Batch {
    fn add(&mut self, path: &Path, step: Step) {
        if self.overflow {
            return;
        }
        let cost = 256
            + path.as_os_str().len()
            + match &step {
                Step::Move(p) => p.as_os_str().len(),
                _ => 0,
            };
        let Some(mut budget) = LIMIT.checked_sub(self.bytes + cost) else {
            self.overflow = true;
            return;
        };
        let Some(id) = stamp(path) else {
            self.overflow = true;
            return;
        };
        let mut tree = vec![];
        if !matches!(step, Step::Move(_))
            && path.is_dir()
            && snapshot(path, path, 0, &mut tree, &mut budget).is_none()
        {
            self.overflow = true;
            return;
        }
        self.bytes = LIMIT - budget;
        self.items.push(Change {
            path: path.to_owned(),
            id,
            step,
            tree,
        });
    }
    fn save(self) {
        if self.items.is_empty() && !self.overflow {
            return;
        }
        let mut h = HISTORY.lock().unwrap();
        h.revision += 1;
        h.redo.clear();
        if self.overflow {
            h.undo.clear();
            return;
        }
        h.undo.push_back(self);
        while h.undo.len() > 32 || h.undo.iter().map(|b| b.bytes).sum::<usize>() > LIMIT {
            h.undo.pop_front();
        }
    }
}
pub fn begin(title: &'static str) {
    ACTIVE.with(|a| {
        *a.borrow_mut() = Some(Batch {
            title,
            ..Default::default()
        })
    })
}
pub fn finish() {
    if let Some(b) = ACTIVE.with(|a| a.take()) {
        b.save()
    }
}
pub fn transfer(src: &Path, dst: &Path, moving: bool) {
    ACTIVE.with(|a| {
        if let Some(b) = a.borrow_mut().as_mut() {
            b.add(
                dst,
                if moving {
                    Step::Move(src.to_owned())
                } else {
                    Step::Recycle
                },
            )
        }
    });
}
pub fn trash(paths: &[PathBuf]) {
    ACTIVE.with(|a| {
        if let Some(b) = a.borrow_mut().as_mut() {
            for p in paths {
                b.add(p, Step::Restore)
            }
        }
    });
}
pub fn discard() {
    ACTIVE.with(|a| {
        a.take();
    });
}
pub fn renamed(src: &Path, dst: &Path) {
    let mut b = Batch {
        title: "Переименование",
        ..Default::default()
    };
    b.add(dst, Step::Move(src.to_owned()));
    b.save()
}
pub fn exclusive(src: &Path, dst: &Path) -> Result<()> {
    unsafe {
        MoveFileExW(
            &HSTRING::from(src.as_os_str()),
            &HSTRING::from(dst.as_os_str()),
            MOVE_FILE_FLAGS(0),
        )
    }
}
pub(crate) fn recycle_work(path: &Path) -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let result = recycle(path);
        CoUninitialize();
        result
    }
}
fn recycle(path: &Path) -> Result<()> {
    unsafe {
        let item = shell_item(path)?;
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
        op.SetOperationFlags(FOF_SILENT | FOF_NOERRORUI | FOFX_RECYCLEONDELETE)?;
        op.DeleteItem(&item, None)?;
        op.PerformOperations()?;
        if op.GetAnyOperationsAborted()?.as_bool() || path.try_exists().unwrap_or(true) {
            return Err(E_FAIL.into());
        }
        Ok(())
    }
}
impl Change {
    fn valid(&self) -> bool {
        if matches!(self.step, Step::Restore) {
            return matches!(self.path.try_exists(), Ok(false));
        }
        if stamp(&self.path).as_ref() != Some(&self.id) {
            return false;
        }
        if let Step::Move(dst) = &self.step {
            return !dst.try_exists().unwrap_or(true) || stamp(dst).as_ref() == Some(&self.id);
        }
        let mut current = vec![];
        if self.path.is_dir()
            && snapshot(&self.path, &self.path, 0, &mut current, &mut { LIMIT }).is_none()
        {
            return false;
        }
        current == self.tree
    }
    fn apply(&mut self) -> Result<()> {
        if !self.valid() {
            return Err(E_FAIL.into());
        }
        match &mut self.step {
            Step::Move(dst) => {
                exclusive(&self.path, dst)?;
                std::mem::swap(&mut self.path, dst);
                // DrivePool can assign a new index on rename. Refresh only
                // immediately after our successful, non-replacing move.
                if let Some(mut now) = stamp(&self.path) {
                    let index = (now.1, now.2);
                    (now.1, now.2) = (self.id.1, self.id.2);
                    if now == self.id {
                        (self.id.1, self.id.2) = index;
                    }
                }
            }
            Step::Restore => {
                restore(&self.path, &self.id)?;
                self.step = Step::Recycle
            }
            Step::Recycle => {
                recycle(&self.path)?;
                self.step = Step::Restore
            }
        }
        Ok(())
    }
}
pub fn replay(redo: bool) -> String {
    let (mut batch, revision) = {
        let mut h = HISTORY.lock().unwrap();
        if h.busy {
            return "Журнал занят".into();
        }
        let Some(b) = (if redo { &mut h.redo } else { &mut h.undo }).pop_back() else {
            return "Нет доступных операций".into();
        };
        h.busy = true;
        (b, h.revision)
    };
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
    let mut done = Batch {
        title: batch.title,
        bytes: batch.bytes,
        ..Default::default()
    };
    if batch.items.iter().all(Change::valid) {
        while let Some(c) = batch.items.last_mut() {
            if c.apply().is_err() {
                break;
            }
            done.items.push(batch.items.pop().unwrap());
        }
    }
    if com {
        unsafe { CoUninitialize() }
    }
    let count = done.items.len();
    let left = batch.items.len();
    let mut h = HISTORY.lock().unwrap();
    h.busy = false;
    if revision == h.revision {
        if left > 0 {
            if redo { &mut h.redo } else { &mut h.undo }.push_back(batch)
        }
        if count > 0 {
            if redo { &mut h.undo } else { &mut h.redo }.push_back(done)
        }
    }
    if left > 0 {
        format!(
            "Выполнено {}. Не удалось {} — проверьте пути, изменения и Корзину",
            count, left
        )
    } else {
        format!(
            "{} объектов — {}",
            if redo {
                "Повторено"
            } else {
                "Отменено"
            },
            count
        )
    }
}
pub fn summary() -> String {
    let h = HISTORY.lock().unwrap();
    let mut s = String::from("Журнал текущего сеанса\n");
    for (title, q) in [
        ("Ctrl+Z — отменить", &h.undo),
        ("Ctrl+Y — повторить", &h.redo),
    ] {
        s.push_str(&format!("\n{} ({})\n", title, q.len()));
        for b in q.iter().rev().take(10) {
            let name = b.items[0]
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            s.push_str(&format!(
                "{} · {} · {}\n",
                b.title,
                b.items.len(),
                name.chars().take(50).collect::<String>()
            ));
        }
    }
    s
}

#[cfg(test)]
fn test_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "journal-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&dir).unwrap();
    dir
}
#[test]
fn rename_replay_and_conflict() {
    let dir = test_dir();
    let a = dir.join("a");
    let b = dir.join("b");
    std::fs::write(&a, b"one").unwrap();
    exclusive(&a, &b).unwrap();
    renamed(&a, &b);
    std::fs::write(&a, b"other").unwrap();
    replay(false);
    assert_eq!(std::fs::read(&a).unwrap(), b"other");
    assert_eq!(std::fs::read(&b).unwrap(), b"one");
    std::fs::remove_file(&a).unwrap();
    replay(false);
    assert_eq!(std::fs::read(&a).unwrap(), b"one");
    replay(true);
    assert_eq!(std::fs::read(&b).unwrap(), b"one");
    std::fs::write(&b, b"edited").unwrap();
    replay(false);
    assert!(b.exists());
    std::fs::remove_file(b).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
#[test]
fn changed_descendant_blocks_recycle() {
    let dir = test_dir();
    let a = dir.join("sample");
    std::fs::write(&a, b"one").unwrap();
    let mut batch = Batch::default();
    batch.add(&dir, Step::Recycle);
    assert!(batch.items[0].valid());
    std::fs::write(&a, b"edited").unwrap();
    assert!(!batch.items[0].valid());
    std::fs::remove_file(a).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
#[test]
#[ignore]
fn copy_bin_round_trip() {
    let dir = test_dir();
    let p = dir.join("sample");
    std::fs::write(&p, b"sample").unwrap();
    begin("copy");
    transfer(&dir, &p, false);
    finish();
    let res = replay(false);
    assert!(!p.exists(), "{res}");
    let res = replay(true);
    assert_eq!(std::fs::read(&p).expect(&res), b"sample");
    std::fs::remove_file(p).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
