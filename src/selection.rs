use crate::listing::{default_favorites, FavoriteItem};
use std::path::PathBuf;

pub fn patterns(query: &str) -> Vec<Vec<char>> {
    query
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase().chars().collect())
        .collect()
}
fn glob(p: &[char], s: &[char]) -> bool {
    let (mut i, mut j, mut star, mut back) = (0, 0, None, 0);
    while j < s.len() {
        if p.get(i) == Some(&'*') {
            i += 1;
            star = Some(i);
            back = j;
        } else if p.get(i).is_some_and(|&ch| ch == '?' || ch == s[j]) {
            i += 1;
            j += 1;
        } else if let Some(k) = star {
            back += 1;
            j = back;
            i = k;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}
pub fn matches(masks: &[Vec<char>], name: &str) -> bool {
    let text: Vec<char> = name.to_lowercase().chars().collect();
    masks.iter().any(|m| glob(m, &text))
}

fn file() -> Option<PathBuf> {
    Some(
        PathBuf::from(std::env::var_os("APPDATA")?)
            .join("rust-explorer")
            .join("favorites.txt"),
    )
}
pub fn pins() -> Vec<PathBuf> {
    file()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default()
        .lines()
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .collect()
}
pub fn save_pins(paths: &[PathBuf]) -> std::io::Result<()> {
    let path = file().ok_or(std::io::ErrorKind::NotFound)?;
    std::fs::create_dir_all(path.parent().unwrap())?;
    let mut body = String::new();
    for p in paths {
        let s = p.to_str().ok_or(std::io::ErrorKind::InvalidData)?;
        if !p.is_absolute() || s.contains(['\n', '\r']) {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        body.push_str(s);
        body.push('\n');
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, body)?;
    std::fs::rename(tmp, path)
}
pub fn favorites() -> Vec<FavoriteItem> {
    let mut favs = default_favorites();
    for path in pins().into_iter().rev() {
        if !favs.iter().any(|f| f.path == path) {
            let label = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned();
            favs.insert(0, FavoriteItem { label, path });
        }
    }
    favs
}
#[test]
fn wildcard_backtracking_case_and_unicode() {
    let p = patterns(" *.RS; отчёт-??.txt; a*b*c ");
    for s in ["Main.rs", "ОТЧЁТ-01.TXT", "abbbc", "abc"] {
        assert!(matches(&p, s))
    }
    for s in ["file.rs.txt", "отчёт-1.txt", "ac", ""] {
        assert!(!matches(&p, s))
    }
    assert!(matches(&patterns("*"), "README"));
}
