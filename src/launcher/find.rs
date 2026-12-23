use super::*;
use std::os::windows::fs::MetadataExt;
pub(super) fn fuzzy(text: &str, needle: &str) -> bool {
    let mut chars = text.chars().flat_map(char::to_lowercase);
    needle
        .chars()
        .filter(|c| !c.is_whitespace())
        .all(|n| chars.any(|c| c == n))
}
pub(super) fn calc(query: &str) -> Option<String> {
    let q = query.trim().replace(',', ".");
    let words = q.split_whitespace().collect::<Vec<_>>();
    let units = |u: &str| {
        Some(match u {
            "mm" | "мм" => (1, 0.001),
            "cm" | "см" => (1, 0.01),
            "m" | "м" => (1, 1.),
            "km" | "км" => (1, 1000.),
            "mi" => (1, 1609.344),
            "in" => (1, 0.0254),
            "ft" => (1, 0.3048),
            "g" | "г" => (2, 1.),
            "kg" | "кг" => (2, 1000.),
            "lb" => (2, 453.59237),
            "kb" => (3, 1.),
            "mb" => (3, 1024.),
            "gb" => (3, 1048576.),
            "tb" => (3, 1073741824.),
            _ => return None,
        })
    };
    let result = if words.len() == 3 && units(words[1]).is_some() {
        let (n, from, to) = (words[0], words[1], words[2]);
        let (a, x) = units(from)?;
        let (b, y) = units(to)?;
        if a != b {
            return None;
        }
        n.parse::<f64>().ok()? * x / y
    } else {
        let mut sum = 0.;
        let mut term = 0.;
        let mut op = '+';
        let mut s = q.as_str();
        loop {
            s = s.trim_start();
            let count = s
                .bytes()
                .enumerate()
                .take_while(|(i, c)| {
                    c.is_ascii_digit() || *c == b'.' || (*i == 0 && matches!(*c, b'-' | b'+'))
                })
                .count();
            let n = s.get(..count)?.parse::<f64>().ok()?;
            match op {
                '+' => {
                    sum += term;
                    term = n
                }
                '-' => {
                    sum += term;
                    term = -n
                }
                '*' => term *= n,
                '/' => term /= n,
                _ => return None,
            }
            s = s[count..].trim_start();
            if s.is_empty() {
                break;
            }
            op = s.chars().next()?;
            s = &s[op.len_utf8()..];
        }
        sum + term
    };
    result.is_finite().then(|| {
        format!("{result:.9}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    })
}
pub(super) fn scan(
    root: &Path,
    query: &str,
    apps: bool,
    cancel: &std::sync::atomic::AtomicBool,
) -> Vec<Row> {
    let words = query.split_whitespace().collect::<Vec<_>>();
    let ext = words.iter().find_map(|s| s.strip_prefix("ext:"));
    let folders = words.contains(&"dir:");
    let files = words.contains(&"file:");
    let filter = words
        .into_iter()
        .filter(|s| !s.starts_with("ext:") && *s != "dir:" && *s != "file:")
        .collect::<Vec<_>>()
        .join(" ");
    struct Walk<'a> {
        q: &'a str,
        ext: Option<&'a str>,
        folders: bool,
        files: bool,
        apps: bool,
        cancel: &'a std::sync::atomic::AtomicBool,
        rows: Vec<Row>,
        seen: usize,
    }
    impl Walk<'_> {
        fn walk(&mut self, root: &Path, depth: u8) {
            if depth > 40 {
                return;
            }
            let Ok(entries) = std::fs::read_dir(root) else {
                return;
            };
            for e in entries.flatten() {
                if self.cancel.load(std::sync::atomic::Ordering::Relaxed)
                    || self.rows.len() >= 60
                    || self.seen >= 150000
                {
                    return;
                }
                self.seen += 1;
                let Ok(m) = e.metadata() else { continue };
                if m.file_attributes() & 0x400 != 0 {
                    continue;
                }
                let path = e.path();
                let name = e.file_name();
                let title = name.to_string_lossy();
                let suffix = crate::views::extension(&title);
                if (!self.apps || suffix.eq_ignore_ascii_case("lnk"))
                    && (!self.folders || m.is_dir())
                    && (!self.files || m.is_file())
                    && self.ext.is_none_or(|x| suffix.eq_ignore_ascii_case(x))
                    && fuzzy(&title, self.q)
                {
                    self.rows.push(if self.apps {
                        Row(
                            format!(
                                "Приложение · {}",
                                path.file_stem().unwrap_or_default().to_string_lossy()
                            ),
                            Action::App(path.clone()),
                        )
                    } else {
                        Row(
                            format!("{}    ·    {}", title, root.display()),
                            Action::Folder(if m.is_dir() {
                                path.clone()
                            } else {
                                root.to_owned()
                            }),
                        )
                    });
                }
                if m.is_dir() {
                    self.walk(&path, depth + 1)
                }
            }
        }
    }
    let mut w = Walk {
        q: &filter,
        ext,
        folders,
        files,
        apps,
        cancel,
        rows: vec![],
        seen: 0,
    };
    w.walk(root, 0);
    w.rows
}
#[test]
fn arithmetic_and_fuzzy() {
    assert_eq!(calc("2+3*4").unwrap(), "14");
    assert_eq!(calc("10 km m").unwrap(), "10000");
    assert_eq!(calc("10 / 2").unwrap(), "5");
    assert!(calc("5/0").is_none());
    assert!(calc("2 km kg").is_none());
    assert!(fuzzy("Документы", "дкм"));
    assert!(!fuzzy("Документы", "мкд"));
}
#[test]
fn filtered_search() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let cancel = AtomicBool::new(false);
    let found = scan(&dir, "ext:rs file: lnchr", false, &cancel);
    assert!(found.iter().any(|r| r.0.contains("launcher.rs")));
    assert!(scan(&dir, "dir: lnchr", false, &cancel)
        .iter()
        .any(|r| r.0.contains("launcher")));
    cancel.store(true, Ordering::Relaxed);
    assert!(scan(&dir, "", false, &cancel).is_empty());
}
