use super::*;
const BG: u32 = 0x141624;
const CARD: u32 = 0x1b1e30;
const EDGE: u32 = 0x31354d;
const FG: u32 = 0xf2f3ff;
const MUTE: u32 = 0xadb5d4;
const BLUE: u32 = 0x969cff;
const MINT: u32 = 0x62dfcc;
const GOLD: u32 = 0xffcf80;
const PALETTE: [u32; 9] = [
    0x535ac4, 0x297e83, 0x356aa4, 0x885789, 0x846548, 0x4c766d, 0x705db1, 0x924e61, 0x52596c,
];
fn size(n: u64) -> String {
    let units = if crate::lang::english() {
        ["B", "KB", "MB", "GB", "TB", "PB", "EB"]
    } else {
        ["Б", "КБ", "МБ", "ГБ", "ТБ", "ПБ", "ЭБ"]
    };
    let mut f = n as f64;
    let mut i = 0;
    while f >= 1024. {
        f /= 1024.;
        i += 1;
    }
    if i == 0 {
        format!("{n} {}", units[0])
    } else {
        format!("{f:.2} {}", units[i])
    }
}
fn percent(n: u64, total: u64) -> String {
    let f = n as f64 * 100. / total.max(1) as f64;
    if n > 0 && f < 0.1 {
        "< 0.1".into()
    } else {
        format!("{f:.1}")
    }
}
fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}
fn color(c: u32) -> COLORREF {
    COLORREF(c.swap_bytes() >> 8)
}
struct Canvas {
    dc: HDC,
    fonts: [HFONT; 4],
    hits: Vec<(RECT, Action)>,
}
impl Canvas {
    unsafe fn new(dc: HDC) -> Self {
        SetBkMode(dc, TRANSPARENT);
        let fonts = [13, 15, 17, 23].map(|n| {
            CreateFontW(
                -n,
                0,
                0,
                0,
                if n > 15 { 600 } else { 400 },
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                0,
                0,
                CLEARTYPE_QUALITY.0 as u32,
                0,
                w!("Segoe UI"),
            )
        });
        Self {
            dc,
            fonts,
            hits: vec![],
        }
    }
    fn block(&self, r: RECT, c: u32, rad: i32) {
        if r.right <= r.left || r.bottom <= r.top {
            return;
        }
        unsafe {
            let b = CreateSolidBrush(color(c));
            if rad == 0 {
                FillRect(self.dc, &r, b);
            } else {
                let old = SelectObject(self.dc, b);
                let pen = SelectObject(self.dc, GetStockObject(NULL_PEN));
                let _ = RoundRect(self.dc, r.left, r.top, r.right + 1, r.bottom + 1, rad, rad);
                SelectObject(self.dc, pen);
                SelectObject(self.dc, old);
            }
            let _ = DeleteObject(b);
        }
    }
    fn label(&self, r: RECT, s: &str, c: u32, font: usize, right: bool) {
        if r.right <= r.left {
            return;
        }
        unsafe {
            let old = SelectObject(self.dc, self.fonts[font]);
            SetTextColor(self.dc, color(c));
            let mut txt: Vec<u16> = s.encode_utf16().collect();
            let mut area = r;
            DrawTextW(
                self.dc,
                &mut txt,
                &mut area,
                DT_NOPREFIX
                    | DT_SINGLELINE
                    | DT_VCENTER
                    | DT_END_ELLIPSIS
                    | if right { DT_RIGHT } else { DT_LEFT },
            );
            SelectObject(self.dc, old);
        }
    }
    fn button(&mut self, r: RECT, s: &str, act: Action) {
        self.block(r, EDGE, 12);
        self.block(
            rect(
                r.left + 1,
                r.top + 1,
                r.right - r.left - 2,
                r.bottom - r.top - 2,
            ),
            0x212539,
            11,
        );
        self.label(
            RECT {
                left: r.left + 12,
                right: r.right - 5,
                ..r
            },
            s,
            FG,
            1,
            false,
        );
        self.hits.push((r, act))
    }
    fn bar(&self, r: RECT, n: u64, total: u64) {
        self.block(r, EDGE, 7);
        if n > 0 {
            let w = ((r.right - r.left) as f64 * n as f64 / total.max(1) as f64) as i32;
            self.block(
                RECT {
                    right: (r.left + w.max(2)).min(r.right),
                    ..r
                },
                BLUE,
                7,
            )
        }
    }
    fn map(&self, r: RECT, parts: &[(String, u64)], base: usize) {
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        if parts.is_empty() || w < 5 || h < 5 {
            return;
        }
        if parts.len() == 1 {
            let (name, n) = &parts[0];
            self.block(r, PALETTE[base % 9], 12);
            if w > 40 && h >= 22 {
                self.label(
                    rect(
                        r.left + 10,
                        r.top + if h > 52 { 7 } else { 0 },
                        w - 16,
                        h.min(26),
                    ),
                    name,
                    FG,
                    2,
                    false,
                )
            }
            if h > 52 {
                self.label(
                    rect(r.left + 10, r.top + 30, w - 16, 20),
                    &size(*n),
                    FG,
                    0,
                    false,
                )
            }
            return;
        }
        let total = parts.iter().map(|p| p.1).sum::<u64>();
        let mut sum = parts[0].1;
        let mut i = 1;
        while i + 1 < parts.len() && sum + parts[i].1 / 2 < total / 2 {
            sum += parts[i].1;
            i += 1
        }
        let f = sum as f64 / total.max(1) as f64;
        let (mut a, mut b) = (r, r);
        if w >= h {
            a.right = r.left + (f * w as f64) as i32 - 2;
            b.left = a.right + 4
        } else {
            a.bottom = r.top + (f * h as f64) as i32 - 2;
            b.top = a.bottom + 4
        }
        self.map(a, &parts[..i], base);
        self.map(b, &parts[i..], base + i);
    }
}
impl Drop for Canvas {
    fn drop(&mut self) {
        for f in self.fonts {
            unsafe {
                let _ = DeleteObject(f);
            }
        }
    }
}
pub(super) unsafe fn draw(dc: HDC, s: &mut App, w: i32, h: i32) {
    let mut c = Canvas::new(dc);
    c.block(rect(0, 0, w, h), BG, 0);
    let root = s.path.ancestors().last().unwrap_or(&s.path);
    let title = if s.smart {
        format!("S.M.A.R.T.   /   {}  {}", root.display(), s.vol.label)
    } else if root == s.path {
        format!(
            "{}   /   {}  {}",
            t("Этот компьютер", "This PC"),
            root.display(),
            s.vol.label
        )
    } else {
        s.path.display().to_string()
    };
    c.button(
        rect(22, 18, 40, 36),
        if !s.smart && root == s.path {
            "↻"
        } else {
            "←"
        },
        if !s.smart && root == s.path {
            Action::Refresh
        } else {
            Action::Back
        },
    );
    c.label(rect(78, 16, w - 355, 40), &title, FG, 2, false);
    if !s.smart {
        c.hits.push((rect(78, 16, w - 355, 40), Action::Root));
    }
    c.button(
        rect(w - 266, 18, 122, 36),
        if s.smart {
            t("Занятое место", "Disk usage")
        } else {
            "S.M.A.R.T."
        },
        Action::Smart,
    );
    c.button(
        rect(w - 134, 18, 112, 36),
        t("↻   Обновить", "↻   Refresh"),
        Action::Refresh,
    );
    if s.smart {
        devices(&mut c, s, w, h)
    } else {
        usage(&mut c, s, w, h)
    }
    c.block(rect(0, h - 42, w, 42), 0x101220, 0);
    let msg = if s.failed {
        t(
            "Ошибка чтения. Повторите запрос",
            "Read failed. Try refreshing",
        )
    } else if s.source.is_some() {
        if s.smart {
            t("Запрос данных накопителя…", "Querying drive…")
        } else {
            t("Сканирование…", "Scanning…")
        }
    } else if s.smart {
        t(
            "Только чтение   ·   Прочерк означает, что данные недоступны",
            "Read only   ·   A dash indicates missing data",
        )
    } else {
        t("Анализ завершён", "Analysis complete")
    };
    c.label(rect(22, h - 42, w - 44, 42), msg, MINT, 0, false);
    if !s.smart {
        c.label(
            rect(230, h - 42, w - 252, 42),
            t(
                "Двойной щелчок — открыть   ·   Ctrl+F — поиск   ·   F5 — обновить",
                "Double-click to open   ·   Ctrl+F to search   ·   F5 to refresh",
            ),
            MUTE,
            0,
            true,
        );
    }
    s.hits = std::mem::take(&mut c.hits);
}
fn usage(c: &mut Canvas, s: &mut App, w: i32, h: i32) {
    let v = &s.vol;
    let used = v.total.saturating_sub(v.free);
    let left = w * 45 / 100;
    if v.total > 0 {
        c.label(
            rect(22, 70, left - 114, 25),
            &format!("{} {} / {}", t("Занято", "Used"), size(used), size(v.total)),
            FG,
            1,
            false,
        );
        c.label(
            rect(left - 85, 70, 75, 25),
            &format!("{} %", percent(used, v.total)),
            MUTE,
            0,
            true,
        );
        c.bar(rect(22, 103, left - 32, 9), used, v.total);
        c.label(
            rect(22, 118, left - 108, 25),
            &format!("{} {}", t("Свободно", "Free"), size(v.free)),
            MUTE,
            1,
            false,
        );
        c.label(rect(left - 85, 118, 75, 25), &v.fs, MUTE, 0, true);
    } else {
        c.label(
            rect(22, 75, left - 40, 50),
            t("Объём тома недоступен", "Volume capacity unavailable"),
            MUTE,
            1,
            false,
        )
    }
    let r = s.report.as_ref();
    let step = (w - left - 30) / 3;
    for (i, (label, value)) in [
        (
            t("Размер файлов", "File size"),
            r.map_or("…".into(), |r| size(r.bytes)),
        ),
        (
            t("Файлов найдено", "Files found"),
            r.map_or_else(
                || s.job.count.load(Relaxed).to_string(),
                |r| r.files.to_string(),
            ),
        ),
        (
            t("Пропущено", "Skipped"),
            r.map_or("…".into(), |r| r.skipped.to_string()),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let x = left + 12 + i as i32 * step;
        c.block(rect(x, 75, 1, 60), EDGE, 0);
        c.label(rect(x + 14, 72, step - 16, 26), label, MUTE, 0, false);
        c.label(
            rect(x + 14, 96, step - 16, 40),
            &value,
            if i == 2 { GOLD } else { FG },
            if step < 166 { 2 } else { 3 },
            false,
        );
    }
    c.block(rect(22, 202, w - 44, 1), EDGE, 0);
    for (i, name) in [
        t("Папки", "Folders"),
        t("Крупные файлы", "Largest files"),
        t("Типы файлов", "File types"),
    ]
    .iter()
    .enumerate()
    {
        let x = [22, 112, 265][i];
        let width = [80, 142, 130][i];
        let r = rect(x, 152, width, 48);
        c.label(r, name, if i == s.tab { FG } else { MUTE }, 1, false);
        if i == s.tab {
            c.block(rect(x, 200, width - 14, 3), BLUE, 0)
        }
        c.hits.push((r, Action::Tab(i)));
    }
    let query = if s.search {
        format!("{}│", s.query)
    } else if s.query.is_empty() {
        t("Поиск по имени", "Search by name").into()
    } else {
        s.query.clone()
    };
    c.button(rect(w - 244, 155, 222, 34), &query, Action::Search);
    let split = w * 56 / 100;
    let bottom = h - 58;
    c.block(rect(22, 217, split - 22, bottom - 217), CARD, 16);
    c.block(
        rect(split + 16, 217, w - split - 38, bottom - 217),
        CARD,
        16,
    );
    let bar = split * 47 / 100;
    let arrow = if s.ascending { " ↑" } else { " ↓" };
    for (x, width, name, right) in [
        (36, bar - 40, t("Название", "Name"), false),
        (split - 109, 95, t("Размер", "Size"), true),
    ] {
        let r = rect(x, 217, width, 40);
        c.label(
            r,
            &format!("{}{}", name, if s.by_name != right { arrow } else { "" }),
            MUTE,
            0,
            right,
        );
        c.hits.push((r, Action::Sort(!right)));
    }
    c.label(
        rect(bar, 217, split - 110 - bar, 40),
        t("Доля, %", "Share, %"),
        MUTE,
        0,
        false,
    );
    let Some(report) = r else {
        c.label(
            rect(40, 261, split - 60, 50),
            t("Чтение папок…", "Reading folders…"),
            MUTE,
            1,
            false,
        );
        return;
    };
    let count = s.order.len();
    let avail = bottom - 258;
    s.visible = (avail / 41).max(1) as usize;
    s.offset = s.offset.min(count.saturating_sub(s.visible));
    let rh = (avail / s.visible as i32).clamp(35, 47);
    if count == 0 {
        c.label(
            rect(40, 261, split - 60, 50),
            t("Нет результатов", "No results"),
            MUTE,
            1,
            false,
        )
    }
    for (j, &idx) in s.order.iter().skip(s.offset).take(s.visible).enumerate() {
        let row = &report.rows[s.tab][idx];
        let y = 257 + j as i32 * rh;
        let area = rect(22, y, split - 22, rh);
        let i = j + s.offset;
        if i == s.index {
            c.block(area, 0x303558, 0);
            c.block(rect(22, y, 3, rh), BLUE, 0)
        } else {
            c.block(rect(34, y, split - 46, 1), 0x25283b, 0)
        }
        let mut x = 37;
        if s.tab == 0 && row.path.is_some() {
            c.block(rect(x, y + rh / 2 - 7, 8, 6), GOLD, 3);
            c.block(rect(x, y + rh / 2 - 5, 17, 11), GOLD, 3);
            x += 26;
        }
        c.label(rect(x, y, bar - x - 8, rh), &row.name, FG, 1, false);
        c.bar(
            rect(bar, y + rh / 2 - 3, split - bar - 178, 7),
            row.bytes,
            report.bytes,
        );
        c.label(
            rect(split - 175, y, 60, rh),
            &percent(row.bytes, report.bytes),
            MUTE,
            0,
            true,
        );
        c.label(rect(split - 110, y, 97, rh), &size(row.bytes), FG, 1, true);
        c.hits.push((area, Action::Select(i)));
    }
    if count > s.visible {
        let th = (avail * s.visible as i32 / count as i32).max(20);
        let y = 257 + ((avail - th) as usize * s.offset / (count - s.visible)) as i32;
        c.block(rect(split - 5, y, 4, th), BLUE, 4);
    }
    let x = split + 32;
    let width = w - x - 38;
    if let Some(row) = s.selected() {
        let link = row.path.is_some();
        c.label(
            rect(x, 223, width - if link { 105 } else { 0 }, 35),
            &row.name,
            FG,
            2,
            false,
        );
        if link {
            let b = rect(x + width - 104, 224, 104, 34);
            c.label(
                b,
                if s.tab == 0 {
                    t("Открыть →", "Open →")
                } else {
                    t("К папке →", "Go to folder →")
                },
                BLUE,
                1,
                true,
            );
            c.hits.push((b, Action::Open));
        }
        c.label(
            rect(x, 257, width, 26),
            &format!(
                "{}   ·   {} %",
                size(row.bytes),
                percent(row.bytes, report.bytes)
            ),
            MUTE,
            1,
            false,
        );
        let area = rect(x, 292, width, bottom - 335);
        if s.tab == 0 {
            c.map(area, &row.parts, 0);
            if row.parts.is_empty() {
                c.label(
                    area,
                    t("Нет доступных файлов", "No readable files"),
                    MUTE,
                    1,
                    false,
                )
            }
            if link {
                c.hits.push((area, Action::Open))
            }
        } else if s.tab == 1 {
            if let Some(p) = &row.path {
                let mut b = area;
                let mut txt: Vec<u16> = p.as_os_str().to_string_lossy().encode_utf16().collect();
                unsafe {
                    let old = SelectObject(c.dc, c.fonts[1]);
                    DrawTextW(
                        c.dc,
                        &mut txt,
                        &mut b,
                        DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL | DT_END_ELLIPSIS,
                    );
                    SelectObject(c.dc, old);
                }
            }
        } else {
            let mut types = Row {
                bytes: report.bytes,
                ..Default::default()
            };
            types.parts = report.rows[2]
                .iter()
                .take(8)
                .filter(|r| r.bytes > 0)
                .map(|r| (r.name.clone(), r.bytes))
                .collect();
            c.map(area, &scan::finish(types).parts, 0)
        }
        let foot = rect(x, bottom - 40, width, 36);
        if link && s.tab == 0 {
            c.label(
                foot,
                t("Показать в Rust Explorer →", "Show in Rust Explorer →"),
                BLUE,
                0,
                false,
            );
            c.hits.push((foot, Action::Reveal))
        } else {
            c.label(
                foot,
                if s.tab == 1 {
                    t("До 200 крупнейших файлов", "Up to 200 largest files")
                } else {
                    t("Распределение объёма", "Size breakdown")
                },
                MUTE,
                0,
                false,
            )
        }
    }
}
fn devices(c: &mut Canvas, s: &App, w: i32, h: i32) {
    let Some(disks) = &s.devices else {
        c.label(
            rect(25, 88, w - 50, 60),
            t(
                "Чтение параметров накопителя…",
                "Reading device information…",
            ),
            MUTE,
            2,
            false,
        );
        return;
    };
    let Some(d) = disks.get(s.device) else {
        c.label(
            rect(25, 90, w - 50, 46),
            t(
                "Не удалось определить физический накопитель",
                "No physical drive identified",
            ),
            FG,
            3,
            false,
        );
        c.label(
            rect(25, 144, w - 50, 36),
            t(
                "Проверьте доступ к диску. Сетевые и виртуальные тома могут скрывать оборудование.",
                "Check disk access. Network and virtual drives may hide hardware details.",
            ),
            MUTE,
            1,
            false,
        );
        return;
    };
    let val = |key: &str| {
        let a = &d[key];
        match a {
            Value::String(s) if !s.trim().is_empty() => s.trim().into(),
            Value::Number(n) => n.to_string(),
            _ => "—".to_string(),
        }
    };
    let unit = |key: &str, suffix: &str| {
        if d[key].is_number() {
            format!("{} {}", val(key), suffix)
        } else {
            "—".into()
        }
    };
    c.label(rect(22, 72, w - 220, 44), &val("model"), FG, 3, false);
    if disks.len() > 1 {
        c.button(
            rect(w - 190, 76, 165, 36),
            &format!(
                "{} {} / {}   →",
                t("Диск", "Drive"),
                s.device + 1,
                disks.len()
            ),
            Action::Next,
        )
    }
    let warning = d["warning"].as_u64().unwrap_or(0);
    let health = if warning != 0 {
        format!("SMART  0x{warning:02X}")
    } else if d["health"] == "Healthy" {
        t("Исправен", "Healthy").into()
    } else {
        val("health")
    };
    let step = (w - 32) / 4;
    for (i, (key, value)) in [
        (t("Состояние", "Health"), health),
        (t("Температура", "Temperature"), unit("temp", "°C")),
        (t("Износ", "Wear"), unit("wear", "%")),
        (t("Наработка", "Power-on time"), unit("hours", t("ч", "h"))),
    ]
    .into_iter()
    .enumerate()
    {
        let x = 22 + step * i as i32;
        c.block(rect(x, 128, step - 12, 92), CARD, 14);
        c.label(rect(x + 16, 137, step - 36, 27), key, MUTE, 1, false);
        c.label(
            rect(x + 16, 164, step - 36, 42),
            &value,
            if i != 0 {
                FG
            } else if warning == 0 && d["health"] == "Healthy" {
                MINT
            } else {
                GOLD
            },
            3,
            false,
        );
    }
    let nv = d["warning"].is_number();
    let stats = if nv {
        [
            (t("Резерв", "Available spare"), unit("spare", "%")),
            (t("Включений", "Power cycles"), val("cycles")),
            (t("Аварийных выключений", "Unsafe shutdowns"), val("unsafe")),
            (t("Ошибок носителя", "Media errors"), val("errors")),
            (
                t("Записано", "Host writes"),
                d["units"]
                    .as_u64()
                    .map_or("—".into(), |u| size(u.saturating_mul(512000))),
            ),
        ]
    } else {
        [
            (t("Ошибок чтения¹", "Read errors¹"), val("read")),
            (t("Ошибок записи¹", "Write errors¹"), val("write")),
            ("", "".into()),
            ("", "".into()),
            ("¹", t("Неисправленные", "Uncorrected").into()),
        ]
    };
    let height = h - 300;
    let row = (height - 52) / 5;
    for (col, items) in [
        [
            (t("Тип", "Media"), val("media")),
            (t("Интерфейс", "Bus"), val("bus")),
            (
                t("Ёмкость", "Capacity"),
                d["size"].as_u64().map_or("—".into(), size),
            ),
            (t("Прошивка", "Firmware"), val("firmware")),
            (t("Серийный номер", "Serial number"), val("serial")),
        ],
        stats,
    ]
    .into_iter()
    .enumerate()
    {
        let x = 22 + col as i32 * step * 2;
        let width = step * 2 - 12;
        c.block(rect(x, 236, width, height), CARD, 16);
        c.label(
            rect(x + 16, 240, width - 32, 40),
            if col == 0 {
                t("Накопитель", "Device")
            } else if nv {
                "NVMe  /  S.M.A.R.T."
            } else {
                t("Счётчики Windows", "Windows counters")
            },
            BLUE,
            2,
            false,
        );
        for (i, (k, v)) in items.into_iter().enumerate() {
            let y = 280 + i as i32 * row;
            c.block(rect(x + 16, y, width - 32, 1), EDGE, 0);
            c.label(rect(x + 16, y, width / 2 - 20, row), k, MUTE, 1, false);
            c.label(rect(x + width / 2, y, width / 2 - 16, row), &v, FG, 1, true);
        }
    }
}
#[test]
fn preview() {
    let Some(dir) = std::env::var_os("RUST_DISK_PREVIEW") else {
        return;
    };
    let gb = 1u64 << 30;
    let mut app = App::new(PathBuf::from("D:\\"), false);
    app.vol = Volume {
        total: 1024 * gb,
        free: 364 * gb,
        label: "Studio".into(),
        fs: "NTFS".into(),
    };
    let mut r = Report {
        files: 112408,
        skipped: 3,
        ..Default::default()
    };
    for (name, n) in [
        ("Проекты", 332),
        ("Архив", 125),
        ("Фотографии", 88),
        ("Документы", 39),
        ("Загрузки", 27),
        ("Музыка", 22),
        ("Ресурсы", 12),
        ("Программы", 6),
        ("Другое", 3),
    ] {
        r.rows[0].push(Row {
            name: name.into(),
            bytes: n * gb,
            path: Some(app.path.join(name)),
            parts: vec![],
        });
        r.bytes += n * gb;
    }
    r.rows[0][0].parts = [
        ("Видео", 125),
        ("Графика", 84),
        ("Макеты", 68),
        ("Аудио", 36),
        ("Прочее", 19),
    ]
    .into_iter()
    .map(|(k, n)| (k.to_string(), n * gb))
    .collect();
    app.report = Some(r);
    app.filter();
    app.devices = Some(vec![
        serde_json::json!({"model":"Studio NVMe SSD  •  Demo","size":1024*gb,"media":"SSD","bus":"NVMe","firmware":"1.20","serial":"DEMO-0001","health":"Healthy","warning":0,"temp":39,"wear":4,"hours":2860,"spare":100,"cycles":325,"unsafe":2,"errors":0,"units":60200000}),
    ]);
    unsafe {
        let dc = CreateCompatibleDC(None);
        let (w, h) = (1110, 694);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: 40,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut ptr = std::ptr::null_mut();
        let bmp = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut ptr, None, 0).unwrap();
        let old = SelectObject(dc, bmp);
        for file in ["disk.png", "smart.png"] {
            draw(dc, &mut app, w, h);
            let _ = GdiFlush();
            let mut bytes =
                std::slice::from_raw_parts(ptr.cast::<u8>(), (w * h * 4) as usize).to_vec();
            for a in bytes.iter_mut().skip(3).step_by(4) {
                *a = 255
            }
            crate::shot::capture::CapturedImage {
                width: w as u32,
                height: h as u32,
                bgra: bytes.into(),
            }
            .save_png(&Path::new(&dir).join(file))
            .unwrap();
            app.smart = true;
        }
        SelectObject(dc, old);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(dc);
    }
}
