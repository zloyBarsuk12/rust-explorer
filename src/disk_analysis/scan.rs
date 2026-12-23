use super::*;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::os::windows::fs::MetadataExt;
use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetVolumeInformationW};

#[derive(Default)]
pub(super) struct Volume {
    pub total: u64,
    pub free: u64,
    pub label: String,
    pub fs: String,
}
pub(super) fn volume(path: &Path) -> Volume {
    let mut v = Volume::default();
    let root = path.ancestors().last().unwrap_or(path);
    let name = HSTRING::from(root.as_os_str());
    let (mut label, mut fs) = ([0u16; 261], [0u16; 64]);
    unsafe {
        let _ = GetDiskFreeSpaceExW(&name, None, Some(&mut v.total), Some(&mut v.free));
        let _ = GetVolumeInformationW(&name, Some(&mut label), None, None, None, Some(&mut fs));
    }
    v.label = String::from_utf16_lossy(&label)
        .trim_end_matches('\0')
        .to_string();
    v.fs = String::from_utf16_lossy(&fs)
        .trim_end_matches('\0')
        .to_string();
    v
}
#[derive(Default)]
pub(super) struct Row {
    pub name: String,
    pub bytes: u64,
    pub path: Option<PathBuf>,
    pub parts: Vec<(String, u64)>,
}
#[derive(Default)]
pub(super) struct Report {
    pub rows: [Vec<Row>; 3],
    pub bytes: u64,
    pub files: u64,
    pub skipped: u64,
}
#[derive(Default)]
pub(super) struct Job {
    pub stop: AtomicBool,
    pub count: AtomicU64,
}
#[derive(Default)]
struct Walk<'a> {
    report: Report,
    large: BinaryHeap<Reverse<(u64, PathBuf)>>,
    types: HashMap<String, u64>,
    job: Option<&'a Job>,
}
fn record(row: &mut Row, name: String, size: u64) {
    if size == 0 {
        return;
    }
    let pos = row.parts.partition_point(|p| p.1 >= size);
    if pos < 8 {
        row.parts.insert(pos, (name, size));
        row.parts.truncate(8);
    }
}
pub(super) fn finish(mut row: Row) -> Row {
    let rest = row.bytes - row.parts.iter().map(|p| p.1).sum::<u64>();
    if rest > 0 {
        row.parts.push((t("Прочее", "Other").into(), rest))
    }
    row
}
impl Walk<'_> {
    fn dir(&mut self, path: &Path, depth: u16, owner: &mut Row) -> u64 {
        let job = self.job.unwrap();
        let Ok(entries) = std::fs::read_dir(path) else {
            self.report.skipped += 1;
            return 0;
        };
        let mut total = 0u64;
        for entry in entries {
            if job.stop.load(Relaxed) {
                break;
            }
            let Ok(e) = entry else {
                self.report.skipped += 1;
                continue;
            };
            let Ok(meta) = e.metadata() else {
                self.report.skipped += 1;
                continue;
            };
            if meta.file_attributes() & 0x1400 != 0 || (meta.is_dir() && depth >= 192) {
                self.report.skipped += 1;
                continue;
            }
            let p = e.path();
            let size = if meta.is_dir() {
                if depth == 0 {
                    let mut row = Row {
                        name: e.file_name().to_string_lossy().into_owned(),
                        path: Some(p.clone()),
                        ..Default::default()
                    };
                    row.bytes = self.dir(&p, 1, &mut row);
                    let size = row.bytes;
                    self.report.rows[0].push(finish(row));
                    size
                } else {
                    self.dir(&p, depth + 1, owner)
                }
            } else {
                let size = meta.len();
                self.report.files += 1;
                if self.report.files.is_multiple_of(256) {
                    job.count.store(self.report.files, Relaxed)
                }
                let mut key = p
                    .extension()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(t("Без расширения", "No extension"))
                    .to_lowercase();
                if self.types.len() >= 2048 && !self.types.contains_key(&key) {
                    key = t("Прочие типы", "Other types").into();
                }
                *self.types.entry(key).or_default() += size;
                if self.large.len() < 200
                    || self.large.peek().is_some_and(|Reverse((n, _))| size > *n)
                {
                    if self.large.len() == 200 {
                        self.large.pop();
                    }
                    self.large.push(Reverse((size, p)));
                }
                if depth == 0 {
                    owner.bytes += size;
                }
                size
            };
            if depth == 1 || (depth == 0 && !meta.is_dir()) {
                record(owner, e.file_name().to_string_lossy().into_owned(), size)
            }
            total += size;
        }
        total
    }
}
pub(super) fn scan(path: &Path, job: &Job) -> Report {
    let mut walk = Walk {
        job: Some(job),
        ..Default::default()
    };
    let mut direct = Row {
        name: t("Файлы в этой папке", "Files here").into(),
        ..Default::default()
    };
    let bytes = walk.dir(path, 0, &mut direct);
    let mut r = walk.report;
    r.bytes = bytes;
    if direct.bytes > 0 {
        r.rows[0].push(finish(direct));
    }
    for Reverse((bytes, path)) in walk.large {
        r.rows[1].push(Row {
            name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            bytes,
            path: Some(path),
            ..Default::default()
        })
    }
    for (name, bytes) in walk.types {
        r.rows[2].push(Row {
            name,
            bytes,
            ..Default::default()
        })
    }
    for list in &mut r.rows {
        list.sort_unstable_by_key(|r| Reverse(r.bytes))
    }
    r
}
#[test]
fn report_totals() {
    let path = std::env::temp_dir().join(format!("rust-disk-test-{}", std::process::id()));
    std::fs::create_dir_all(path.join("a/b")).unwrap();
    for i in 1..=205 {
        std::fs::write(path.join(format!("a/b/{i}.TXT")), vec![1; i]).unwrap();
    }
    std::fs::write(path.join("root.txt"), [1, 2]).unwrap();
    let r = scan(&path, &Job::default());
    assert_eq!((r.bytes, r.files, r.skipped), (21117, 206, 0));
    assert_eq!(r.rows[0][0].parts[0], ("b".into(), 21115));
    assert_eq!(r.rows[1].len(), 200);
    assert_eq!(r.rows[1][0].bytes, 205);
    assert_eq!(r.rows[2][0].bytes, r.bytes);
    let job = Job::default();
    job.stop.store(true, Relaxed);
    assert_eq!(scan(&path, &job).files, 0);
    std::fs::remove_dir_all(path).unwrap();
}
