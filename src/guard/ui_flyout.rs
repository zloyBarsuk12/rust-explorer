use super::*;

pub(crate) const OPEN_TAB: u32 = WM_APP + 47;
pub(super) const WIDTH: i32 = 396;
pub(super) const HEIGHT: i32 = 414;
pub(crate) struct Anchor {
    pub x: i32,
    pub top: i32,
    pub bottom: i32,
    pub dpi: i32,
}
impl Anchor {
    fn place(&self, area: RECT) -> (i32, i32, i32, i32) {
        let px = |v: i32| v * self.dpi / 96;
        let (w, h, gap) = (px(WIDTH), px(HEIGHT), px(10));
        let x =
            (self.x - w / 2).clamp(area.left + gap, (area.right - w - gap).max(area.left + gap));
        let y = if self.top - h - gap >= area.top {
            self.top - h - gap
        } else {
            self.bottom + gap
        };
        (x, y.min(area.bottom - h - gap).max(area.top), w, h)
    }
    pub(super) unsafe fn bounds(&self) -> (i32, i32, i32, i32) {
        let monitor = MonitorFromPoint(
            POINT {
                x: self.x,
                y: self.top,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            self.place(info.rcMonitor)
        } else {
            self.place(rect(
                0,
                0,
                GetSystemMetrics(SM_CXSCREEN),
                GetSystemMetrics(SM_CYSCREEN),
            ))
        }
    }
}

pub(super) fn center(c: &Canvas, mut r: RECT, s: &str, col: u32, font: usize) {
    if s.is_empty() {
        return;
    }
    unsafe {
        let old = SelectObject(c.dc, c.fonts[font]);
        SetTextColor(c.dc, color(col));
        let mut text: Vec<_> = s.encode_utf16().collect();
        DrawTextW(
            c.dc,
            &mut text,
            &mut r,
            DT_NOPREFIX | DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_END_ELLIPSIS,
        );
        SelectObject(c.dc, old);
    }
}
pub(super) fn shield(c: &Canvas) {
    c.block(rect(18, 16, 38, 38), 0x163b3e, 22);
    unsafe {
        let pen = CreatePen(PS_SOLID, 2, color(GREEN));
        let old = SelectObject(c.dc, pen);
        for pts in [
            &[
                (37, 24),
                (46, 27),
                (46, 35),
                (44, 40),
                (37, 46),
                (30, 40),
                (28, 35),
                (28, 27),
                (37, 24),
            ][..],
            &[(33, 34), (36, 37), (41, 31)],
        ] {
            let points: Vec<_> = pts.iter().map(|&(x, y)| POINT { x, y }).collect();
            let _ = Polyline(c.dc, &points);
        }
        SelectObject(c.dc, old);
        let _ = DeleteObject(pen);
    }
}
impl View {
    pub(super) fn peek(&mut self, c: &mut Canvas) {
        let l = self.g.log.lock().unwrap();
        let count = l.count();
        let ports = l.current.iter().filter(|r| r.key.peer.is_none()).count();
        let active = l.current.len() - ports;
        let partial = l.missing || l.limited;
        let items: Vec<_> = l
            .history
            .iter()
            .filter(|r| count == 0 || r.id > l.ack && !r.reason.is_empty() && !r.trusted(&l.rules))
            .take(3)
            .cloned()
            .collect();
        self.last = l.id;
        drop(l);
        let hot = |r: RECT| {
            self.pointer
                .is_some_and(|(x, y)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
        };
        c.block(rect(0, 0, WIDTH, HEIGHT), 0x363c50, 0);
        c.block(rect(1, 1, WIDTH - 2, HEIGHT - 2), 0x151822, 18);
        shield(c);
        c.label(rect(68, 11, 190, 27), "Rust Guard", FG, 2, false);
        c.label(
            rect(68, 35, 252, 20),
            if partial {
                t("Неполные данные", "Partial data")
            } else {
                t("Наблюдение активно", "Monitoring active")
            },
            if partial { GOLD } else { GREEN },
            0,
            false,
        );
        let close = rect(346, 17, 32, 32);
        if hot(close) {
            c.block(close, BTN, 14)
        }
        center(c, close, "×", DIM, 2);
        c.hits.push((close, Action::Clear));
        for (i, (tab, n, title, tint)) in [
            (1, active, t("Соединения", "Connections"), 0x86caff),
            (3, ports, t("Порты", "Ports"), 0xb9a7ff),
            (
                0,
                count,
                t("Проверить", "Review"),
                if count == 0 { GREEN } else { GOLD },
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let x = 18 + 122 * i as i32;
            let r = rect(x, 70, 116, 68);
            c.block(r, if hot(r) { BTN } else { 0x222736 }, 20);
            c.label(rect(x + 13, 76, 96, 31), &n.to_string(), tint, 3, false);
            c.label(rect(x + 13, 105, 99, 24), title, DIM, 0, false);
            c.hits.push((r, Action::Tab(tab)));
        }
        c.label(
            rect(20, 149, 203, 26),
            if count == 0 {
                t("Последние события", "Latest events")
            } else {
                t("Новые события", "New events")
            },
            FG,
            1,
            false,
        );
        if count > 0 {
            let ack = rect(224, 149, 151, 26);
            c.label(
                ack,
                t("Всё просмотрено", "Mark all reviewed"),
                if hot(ack) { FG } else { GREEN },
                0,
                true,
            );
            c.hits.push((ack, Action::Ack));
        }
        if items.is_empty() {
            center(
                c,
                rect(18, 178, 360, 154),
                t("Ожидание сетевых событий", "Waiting for network activity"),
                DIM,
                1,
            )
        }
        for (i, e) in items.iter().enumerate() {
            let y = 181 + 54 * i as i32;
            let r = rect(14, y, 368, 52);
            if hot(r) {
                c.block(r, CARD, 14)
            } else if i != 0 {
                c.block(rect(63, y, 309, 1), 0x272d3d, 0)
            }
            let (symbol, tint, fill) = match e.kind {
                Kind::MaybeIn | Kind::In => ("↙", GOLD, 0x423528),
                Kind::Bound | Kind::Listen => ("◎", 0xc0adff, 0x352e4a),
                Kind::Out => ("↗", GREEN, 0x173a3a),
                _ => ("⇄", 0x8bcaff, 0x233349),
            };
            c.block(rect(20, y + 9, 34, 34), fill, 18);
            center(c, rect(20, y + 8, 34, 34), symbol, tint, 2);
            c.label(rect(65, y + 3, 228, 23), e.app(), FG, 1, false);
            c.label(
                rect(294, y + 3, 80, 23),
                e.time.split_whitespace().last().unwrap_or_default(),
                DIM,
                0,
                true,
            );
            let addr = if e.key.peer.is_none() {
                format!("{} {}", e.proto(), e.key.local.port())
            } else {
                e.peer()
            };
            c.label(
                rect(65, y + 25, 309, 22),
                &format!("{} {}  ·  {}", e.kind.title(), e.service(), addr),
                DIM,
                0,
                false,
            );
            c.hits.push((r, Action::Event(e.id)));
        }
        let open = rect(18, 354, 360, 42);
        c.block(open, if hot(open) { 0x435b7b } else { 0x2a3c55 }, 20);
        center(
            c,
            open,
            t("Открыть монитор   ↗", "Open monitor   ↗"),
            0xc7e4ff,
            2,
        );
        c.hits
            .push((open, Action::Tab(if count == 0 { 1 } else { 0 })));
        self.hits = std::mem::take(&mut c.hits);
    }
}
#[test]
fn dock_in_monitor() {
    let mut a = Anchor {
        x: -5,
        top: 1030,
        bottom: 1080,
        dpi: 120,
    };
    let area = rect(-1920, 0, 1920, 1080);
    let (x, y, w, h) = a.place(area);
    assert!(x + w < 0 && y + h < a.top);
    a.top = 0;
    a.bottom = 50;
    a.x = -1919;
    let (x, y, _, _) = a.place(area);
    assert!(x >= -1920 && y > 50);
}
