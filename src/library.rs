use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{LazyLock, RwLock},
};
#[derive(Clone, Default)]
pub struct Library {
    pub tags: BTreeMap<PathBuf, u8>,
    pub icons: BTreeMap<PathBuf, PathBuf>,
    pub queries: Vec<(PathBuf, String)>,
    pub commands: u8,
}
static DATA: LazyLock<RwLock<Library>> = LazyLock::new(Default::default);
fn file() -> Option<PathBuf> {
    Some(
        PathBuf::from(std::env::var_os("APPDATA")?)
            .join("rust-explorer")
            .join("library.txt"),
    )
}
pub fn read() -> std::sync::RwLockReadGuard<'static, Library> {
    DATA.read().unwrap()
}
pub fn init() {
    use std::io::Read;
    if let Some(mut f) = file().and_then(|p| std::fs::File::open(p).ok()) {
        let mut text = String::new();
        if f.by_ref().take(524289).read_to_string(&mut text).is_ok() && text.len() <= 524288 {
            *DATA.write().unwrap() = Library::parse(&text);
        }
    }
}
pub fn update(change: impl FnOnce(&mut Library)) -> bool {
    let Some(path) = file() else { return false };
    let mut state = DATA.write().unwrap();
    let mut next = state.clone();
    change(&mut next);
    if next.tags.len() > 2048 || next.queries.len() > 12 || next.icons.len() > 128 {
        return false;
    }
    let data = next.encode();
    if data.len() > 524288 {
        return false;
    }
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    if crate::settings::save_atomic(&path, &data).is_err() {
        return false;
    }
    *state = next;
    true
}
impl Library {
    fn encode(&self) -> String {
        use std::fmt::Write;
        let mut s = format!("{}\n", self.commands);
        for (p, n) in &self.tags {
            let _ = writeln!(s, "t\t{}\t{}", p.display(), n);
        }
        for (p, icon) in &self.icons {
            let _ = writeln!(s, "i\t{}\t{}", p.display(), icon.display());
        }
        for (p, q) in &self.queries {
            let _ = writeln!(s, "q\t{}\t{}", p.display(), q);
        }
        s
    }
    fn parse(s: &str) -> Self {
        let mut lines = s.lines();
        let mut v = Self {
            commands: lines
                .next()
                .and_then(|x| x.parse().ok())
                .unwrap_or_default(),
            ..Default::default()
        };
        for line in lines {
            let mut fields = line.splitn(3, '\t');
            let (Some(kind), Some(path), Some(value)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            match kind {
                "t" if v.tags.len() < 2048 => {
                    if let Ok(n @ 1..=5) = value.parse::<u8>() {
                        v.tags.insert(path.into(), n);
                    }
                }
                "i" if v.icons.len() < 128 => {
                    v.icons.insert(path.into(), value.into());
                }
                "q" if v.queries.len() < 12 => v.queries.push((path.into(), value.into())),
                _ => {}
            }
        }
        v
    }
    pub fn tag(&self, dir: &Path, name: &str) -> u8 {
        if self.tags.is_empty() {
            return 0;
        }
        self.tags.get(&dir.join(name)).copied().unwrap_or_default()
    }
}
#[test]
fn metadata_round_trip() {
    let mut lib = Library::default();
    let dir = Path::new(r"C:\Работа");
    lib.tags.insert(dir.join("notes.md"), 4);
    lib.icons.insert(dir.to_owned(), r"C:\a.ico".into());
    lib.queries.push((dir.to_owned(), "*.md;*.rs".into()));
    let other = Library::parse(&lib.encode());
    assert_eq!(other.tag(dir, "notes.md"), 4);
    assert_eq!(other.icons, lib.icons);
    assert_eq!(other.queries, lib.queries);
}
