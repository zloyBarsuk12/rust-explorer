use crate::{
    listing::{FileEntry, SortColumn},
    settings::ViewMode,
};
use std::path::Path;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pub mode: ViewMode,
    pub sort: SortColumn,
    pub asc: bool,
    pub secondary: Option<SortColumn>,
    pub descending: bool,
    pub groups: bool,
    pub date: bool,
    pub kind: bool,
    pub size: bool,
    pub extension: bool,
    pub bytes: bool,
    pub colors: bool,
    pub checks: bool,
}
impl View {
    pub fn new(mode: ViewMode, sort: SortColumn, asc: bool) -> Self {
        Self {
            mode,
            sort,
            asc,
            secondary: None,
            descending: false,
            groups: false,
            date: true,
            kind: true,
            size: true,
            extension: false,
            bytes: false,
            colors: false,
            checks: false,
        }
    }
    pub fn encode(self) -> String {
        let mut bits = 0u32;
        for v in [
            self.asc,
            self.descending,
            self.groups,
            self.date,
            self.kind,
            self.size,
            self.extension,
            self.bytes,
            self.colors,
            self.checks,
        ] {
            bits = (bits << 1) | v as u32;
        }
        format!(
            "{}{}{}-{}",
            self.mode as u8,
            self.sort as u8,
            self.secondary.map_or(9, |v| v as u8),
            bits
        )
    }
    pub fn decode(s: &str) -> Option<Self> {
        let (cols, bits) = s.split_once('-')?;
        let [m, c, t] = *<&[u8; 3]>::try_from(cols.as_bytes()).ok()?;
        let column = |x: u8| {
            [SortColumn::Name, SortColumn::Date, SortColumn::Size]
                .get(x.checked_sub(b'0')? as usize)
                .copied()
        };
        let mode =
            *[ViewMode::List, ViewMode::Tiles, ViewMode::Grid].get(m.checked_sub(b'0')? as usize)?;
        let n = bits.parse::<u32>().ok()?;
        let bit = |i: u32| n & (1u32 << i) != 0;
        Some(Self {
            mode,
            sort: column(c)?,
            secondary: if t == b'9' { None } else { Some(column(t)?) },
            asc: bit(9),
            descending: bit(8),
            groups: bit(7),
            date: bit(6),
            kind: bit(5),
            size: bit(4),
            extension: bit(3),
            bytes: bit(2),
            colors: bit(1),
            checks: bit(0),
        })
    }
}
pub fn extension(s: &str) -> &str {
    Path::new(s)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
}
pub fn group(e: &FileEntry, s: &str) -> u8 {
    if e.is_dir {
        return 0;
    }
    let ext = extension(s);
    for (i, suffixes) in [
        "jpg jpeg png gif bmp webp svg heic tiff",
        "avi mp4 mov mkv webm mp3 flac wav m4a",
        "txt md pdf doc docx xlsx pptx csv rtf odt",
        "rs py js ts cpp c h json yaml toml css html ps1",
        "zip rar 7z tar gz bz2 xz",
        "exe msi bat cmd com",
    ]
    .iter()
    .enumerate()
    {
        if suffixes
            .split_ascii_whitespace()
            .any(|v| v.eq_ignore_ascii_case(ext))
        {
            return i as u8 + 1;
        }
    }
    7
}
pub fn groups()->[&'static str; 8] { [
    crate::lang::t("Папки","Folders"),
    crate::lang::t("Изображения","Images"),
    crate::lang::t("Аудио и видео","Audio and video"),
    crate::lang::t("Документы","Documents"),
    crate::lang::t("Код и данные","Code and data"),
    crate::lang::t("Архивы","Archives"),
    crate::lang::t("Программы","Applications"),
    crate::lang::t("Прочее","Other"),
]}
#[test]
fn view_round_trip() {
    let mut v = View::new(ViewMode::Grid, SortColumn::Date, false);
    v.secondary = Some(SortColumn::Size);
    v.groups = true;
    v.checks = true;
    assert_eq!(View::decode(&v.encode()), Some(v));
    assert!(View::decode("bad-1").is_none());
}
#[test]
fn separate_folder_settings() {
    let a = Path::new(r"C:\docs=work");
    let b = Path::new(r"C:\other");
    let mut s = crate::settings::AppSettings::default();
    s.set_view_for_path(b, ViewMode::Tiles);
    let mut v = View::new(ViewMode::Grid, SortColumn::Size, false);
    v.checks = true;
    v.groups = true;
    s.folders.push((a.to_owned(), v));
    s.set_view_for_path(a, ViewMode::List);
    let saved = crate::settings::AppSettings::parse_ini(&s.to_ini_string());
    assert_eq!(saved.view_for_path(a), ViewMode::List);
    assert_eq!(saved.view_for_path(b), ViewMode::Tiles);
    assert!(saved.folder(a).unwrap().checks);
}
