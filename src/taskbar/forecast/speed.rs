use super::*;
use crate::widgets::network::{speed, History, Meter};

pub(crate) const NETWORK_TIMER: usize = 0x5A1A;
pub(crate) const NETWORK_WIDTH: f32 = 104.;
#[derive(Default)]
pub(crate) struct Network {
    pub meter: Meter,
    pub labels: [String; 2],
    active: bool,
}
impl Network {
    pub fn enable(&mut self, host: HWND, on: bool) {
        if self.active == on {
            return;
        }
        unsafe {
            if on {
                self.active = SetTimer(host, NETWORK_TIMER, 1000, None) != 0;
                if self.active {
                    self.sample();
                }
            } else {
                let _ = KillTimer(host, NETWORK_TIMER);
                *self = Self::default();
            }
        }
    }
    pub fn sample(&mut self) {
        self.meter.tick();
        self.labels = labels(&self.meter.points);
    }
}
fn labels(history: &History) -> [String; 2] {
    match history.back().copied().flatten() {
        Some(rate) => [
            format!("↓ {}", speed(rate.rx)),
            format!("↑ {}", speed(rate.tx)),
        ],
        None => ["↓ —".into(), "↑ —".into()],
    }
}
unsafe fn trace(p: &Paint, points: &History, download: bool, peak: f64, color: u32) {
    let pen = CreatePen(PS_SOLID, 2, rgb(color));
    let old = SelectObject(p.0, pen);
    let mut prev = false;
    let mut end = None;
    for (i, s) in points.iter().rev().take(60).enumerate() {
        let Some(v) = s else {
            prev = false;
            continue;
        };
        let rate = if download { v.rx } else { v.tx };
        let x = 364 - (342 * i as i32 + 29) / 59;
        let y = 235 - (rate * 94. / peak).round() as i32;
        if prev {
            let _ = LineTo(p.0, x, y);
        } else {
            let _ = MoveToEx(p.0, x, y, None);
        }
        if i == 0 {
            end = Some((x, y));
        }
        prev = true;
    }
    SelectObject(p.0, old);
    let _ = DeleteObject(pen);
    if let Some((x, y)) = end {
        p.disk(x, y, 4, color)
    }
}
pub(super) unsafe fn draw(p: &Paint, points: &History) {
    const WHITE: u32 = 0xf5f7ff;
    const DIM: u32 = 0xadb7d3;
    const DOWN: u32 = 0x9ca5ff;
    const UP: u32 = 0x5adebf;
    p.rect(0, 0, 390, 314, 0x15192a);
    p.text(20, 10, 250, t("Скорость сети", "Network speed"), 19, WHITE);
    p.text(308, 15, 66, t("60 сек", "60 sec"), 14, DIM);
    let last = points.back().copied().flatten();
    for (x, color, title, amount) in [
        (
            20,
            DOWN,
            t("↓  Загрузка", "↓  Download"),
            last.map(|r| r.rx),
        ),
        (204, UP, t("↑  Отдача", "↑  Upload"), last.map(|r| r.tx)),
    ] {
        p.text(x, 49, 164, title, 15, color);
        p.text(
            x,
            72,
            168,
            &amount.map_or_else(|| "—".into(), speed),
            22,
            WHITE,
        );
    }
    let peak = points
        .iter()
        .flatten()
        .map(|r| r.rx.max(r.tx))
        .fold(0., f64::max);
    p.text(
        20,
        111,
        342,
        &format!(
            "{}   {}",
            t("Пик за минуту", "Peak in last minute"),
            if points.iter().any(Option::is_some) {
                speed(peak)
            } else {
                "—".into()
            }
        ),
        13,
        DIM,
    );
    for x in [22, 108, 193, 279, 364] {
        p.rect(x, 141, 1, 95, 0x232940)
    }
    for y in [141, 188, 235] {
        p.rect(22, y, 343, 1, 0x323952)
    }
    trace(p, points, true, peak.max(1.), DOWN);
    trace(p, points, false, peak.max(1.), UP);
    if !points.iter().any(Option::is_some) {
        p.text(
            94,
            174,
            225,
            if points.is_empty() {
                t("Собираем данные…", "Collecting data…")
            } else {
                t("Нет данных от сети", "No network data")
            },
            15,
            DIM,
        );
    }
    p.text(20, 240, 92, t("−60 с", "−60 s"), 12, DIM);
    p.text(173, 240, 82, t("−30 с", "−30 s"), 12, DIM);
    p.text(316, 240, 61, t("Сейчас", "Now"), 12, DIM);
    p.rect(20, 270, 348, 1, 0x30374f);
    p.text(
        20,
        276,
        355,
        t(
            "Учитывается и трафик локальной сети",
            "Includes local network traffic",
        ),
        13,
        DIM,
    );
}
#[test]
fn separate_switches() {
    let settings =
        crate::settings::AppSettings::parse_ini("desk_network=true\ntaskbar_network=false\n");
    let restored = crate::settings::AppSettings::parse_ini(&settings.to_ini_string());
    assert!(restored.desk_network && !restored.taskbar_network);
    let settings =
        crate::settings::AppSettings::parse_ini("desk_network=false\ntaskbar_network=true\n");
    assert!(settings.taskbar_network && !settings.desk_network);
    let data = History::from([Some(crate::widgets::network::Rate {
        rx: 125000.,
        tx: 250000.,
    })]);
    let [rx, tx] = labels(&data);
    assert!(rx.starts_with("↓ 1.0") && tx.starts_with("↑ 2.0"));
}
