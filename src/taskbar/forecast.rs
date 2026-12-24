//! The taskbar owns the forecast. Hover only renders a snapshot, never performs I/O.
use super::{TaskAction, TaskbarState, WM_APP_WEATHER};
use crate::lang::t;
use serde_json::Value;
use std::sync::mpsc::{self, Receiver};
use windows::{
    core::{w, Result},
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, SystemInformation::GetLocalTime},
        UI::WindowsAndMessaging::*,
    },
};

mod speed;
use crate::widgets::network::History;
pub(super) use speed::{Network, NETWORK_TIMER, NETWORK_WIDTH};
pub(super) const TIMER: usize = 0x5A19;
#[derive(Clone, Copy, Debug, PartialEq)]
enum Sky {
    Clear,
    Partly,
    Cloud,
    Fog,
    Rain,
    Snow,
    Storm,
    Unknown,
}
impl Sky {
    fn from(code: i32) -> Self {
        match code {
            113 => Self::Clear,
            116 => Self::Partly,
            119 | 122 => Self::Cloud,
            143 | 248 | 260 => Self::Fog,
            200 | 386 | 389 | 392 | 395 => Self::Storm,
            179 | 182 | 185 | 227 | 230 | 281 | 284 | 311 | 314 | 317 | 320 | 323 | 326 | 329
            | 332 | 335 | 338 | 350 | 362 | 365 | 368 | 371 | 374 | 377 => Self::Snow,
            176 | 263 | 266 | 293 | 296 | 299 | 302 | 305 | 308 | 353 | 356 | 359 => Self::Rain,
            _ => Self::Unknown,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Clear => t("Ясно", "Clear"),
            Self::Partly => t("Малооблачно", "Partly cloudy"),
            Self::Cloud => t("Облачно", "Cloudy"),
            Self::Fog => t("Туман", "Fog"),
            Self::Rain => t("Дождь", "Rain"),
            Self::Snow => t("Снег или мокрый снег", "Snow or sleet"),
            Self::Storm => t("Гроза", "Thunderstorm"),
            Self::Unknown => t("Погода", "Weather"),
        }
    }
}
#[derive(Clone)]
struct Day {
    date: String,
    sky: Sky,
    low: i32,
    high: i32,
}
#[derive(Clone)]
struct Forecast {
    place: String,
    temp: String,
    sky: Sky,
    feels: String,
    wind: String,
    humidity: String,
    days: Vec<Day>,
    stamp: String,
}
fn number(v: &Value) -> Option<i32> {
    v.as_str()?.parse().ok()
}
fn place(city: &str) -> String {
    if crate::lang::english() {
        return city.replace('+', " ");
    }
    match city {
        "Moscow" => "Москва",
        "Saint+Petersburg" => "Санкт-Петербург",
        "Kazan" => "Казань",
        "Yekaterinburg" => "Екатеринбург",
        "Novosibirsk" => "Новосибирск",
        _ => return city.replace('+', " "),
    }
    .into()
}
fn parse(city: &str, s: &str) -> Option<Forecast> {
    let v: Value = serde_json::from_str(s).ok()?;
    let c = &v["current_condition"][0];
    let deg = number(&c["temp_C"])?;
    if !(-100..=80).contains(&deg) {
        return None;
    }
    let place = if city.is_empty() {
        v["nearest_area"][0]["areaName"][0]["value"]
            .as_str()
            .unwrap_or(t("По IP", "By IP"))
            .chars()
            .take(64)
            .collect()
    } else {
        place(city)
    };
    let sky = |x: &Value| Sky::from(number(&x["weatherCode"]).unwrap_or(0));
    let mut days = vec![];
    if let Some(list) = v["weather"].as_array() {
        for day in list.iter().take(3) {
            let (Some(low), Some(high), Some(date)) = (
                number(&day["mintempC"]),
                number(&day["maxtempC"]),
                day["date"].as_str(),
            ) else {
                continue;
            };
            let mut parts = date.rsplit('-');
            let (Some(d), Some(m)) = (parts.next(), parts.next()) else {
                continue;
            };
            let noon = day["hourly"].as_array().and_then(|h| {
                h.iter()
                    .min_by_key(|x| (i64::from(number(&x["time"]).unwrap_or(0)) - 1200).abs())
            });
            days.push(Day {
                low,
                high,
                date: format!("{d}.{m}"),
                sky: noon.map_or(Sky::Unknown, sky),
            });
        }
    }
    let now = unsafe { GetLocalTime() };
    Some(Forecast {
        place,
        temp: format!("{deg:+}°C"),
        sky: sky(c),
        feels: number(&c["FeelsLikeC"]).map_or("—".into(), |x| format!("{x:+}°")),
        humidity: number(&c["humidity"]).map_or("—".into(), |x| format!("{x}%")),
        wind: number(&c["windspeedKmph"]).map_or("—".into(), |x| {
            format!("{:.1} {}", x as f32 / 3.6, t("м/с", "m/s"))
        }),
        days,
        stamp: format!("{:02}:{:02}", now.wHour, now.wMinute),
    })
}

#[derive(Default)]
pub(super) struct Weather {
    city: String,
    last: Option<Forecast>,
    short: Option<String>,
    pending: Option<Receiver<(Option<Forecast>, Option<String>)>>,
    failed: bool,
    popup: HWND,
    armed: bool,
    network_hover: bool,
}
impl Weather {
    pub(super) fn label(&self) -> &str {
        self.short
            .as_deref()
            .or_else(|| self.last.as_ref().map(|f| f.temp.as_str()))
            .unwrap_or(if self.failed { "— °C" } else { "°C…" })
    }
    pub(super) fn fetch(&mut self, hwnd: HWND, city: &str) {
        if self.city != city {
            self.city = city.into();
            self.last = None;
            self.short = None;
            self.pending = None;
            self.failed = false;
            self.close(hwnd);
        }
        if self.pending.is_some() {
            return;
        }
        let city = city.to_owned();
        let raw = hwnd.0 as isize;
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        std::thread::spawn(move || {
            let full =
                crate::sys_controls::fetch_weather(&city, true).and_then(|s| parse(&city, &s));
            let brief = if full.is_none() {
                crate::sys_controls::fetch_weather(&city, false)
            } else {
                None
            };
            if tx.send((full, brief)).is_ok() {
                unsafe {
                    let _ = PostMessageW(HWND(raw as *mut _), WM_APP_WEATHER, WPARAM(0), LPARAM(0));
                }
            }
        });
    }
    pub(super) fn receive(&mut self) {
        let Some(rx) = &self.pending else { return };
        let Ok((full, short)) = rx.try_recv() else {
            return;
        };
        self.pending = None;
        self.failed = full.is_none();
        self.short = short;
        if full.is_some() {
            self.last = full;
        }
        if self.network_hover {
            return;
        }
        if !self.popup.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.popup);
            }
            self.popup = HWND::default();
        }
    }
    pub(super) fn close(&mut self, hwnd: HWND) {
        unsafe {
            if self.armed {
                let _ = KillTimer(hwnd, TIMER);
                self.armed = false;
            }
            if !self.popup.is_invalid() {
                let _ = DestroyWindow(self.popup);
                self.popup = HWND::default();
            }
        }
    }
    pub(super) unsafe fn update_network(&self, points: &History) {
        if !self.network_hover || self.popup.is_invalid() {
            return;
        }
        let ptr = GetWindowLongPtrW(self.popup, GWLP_USERDATA) as *mut Card;
        if let Some(history) = ptr.as_mut().and_then(|card| card.network.as_mut()) {
            history.clone_from(points);
            let _ = InvalidateRect(self.popup, None, false);
        }
    }
    pub(super) fn hover(&mut self, h: HWND, weather: bool, network: bool) {
        if self.network_hover != network {
            self.close(h);
            self.network_hover = network;
        }
        if !weather && !network {
            self.close(h)
        } else if !self.armed {
            self.armed = unsafe { SetTimer(h, TIMER, 340, None) != 0 };
        }
    }
}
pub(super) unsafe fn tick(s: &mut TaskbarState) {
    let hwnd = s.hwnd;
    if !s.weather.armed {
        return;
    }
    let mut pt = POINT::default();
    let mut bar = RECT::default();
    let visible = GetCursorPos(&mut pt).is_ok()
        && GetWindowRect(hwnd, &mut bar).is_ok()
        && WindowFromPoint(pt) == hwnd;
    let scale = (s.dpi / 96.).max(1.);
    let x = (pt.x - bar.left) as f32 / scale;
    let hit = s.hits.iter().find(|h| {
        let wanted = if s.weather.network_hover {
            matches!(h.action, TaskAction::NetworkSpeed)
        } else {
            matches!(h.action, TaskAction::RefreshWeather)
        };
        wanted && x >= h.left && x <= h.right
    });
    if !visible
        || s.hidden_for_fullscreen
        || !(if s.weather.network_hover {
            s.settings.taskbar_network
        } else {
            s.settings.widget_weather
        })
        || s.dragging
        || hit.is_none()
    {
        s.weather.close(hwnd);
        s.hover_hit = None;
        let _ = InvalidateRect(hwnd, None, false);
        return;
    }
    let hit = hit.unwrap();
    if s.weather.popup.is_invalid() {
        let center = bar.left + ((hit.left + hit.right) * 0.5 * scale) as i32;
        if let Ok(p) = show(
            hwnd,
            &s.weather,
            bar,
            center,
            scale,
            s.weather.network_hover.then_some(&s.network.meter.points),
        ) {
            s.weather.popup = p;
            SetTimer(hwnd, TIMER, 100, None);
        } else {
            s.weather.close(hwnd)
        }
    }
}
#[derive(Clone)]
struct Card {
    network: Option<History>,
    data: Option<Forecast>,
    status: String,
    scale: i32,
}
unsafe fn show(
    hwnd: HWND,
    state: &Weather,
    bar: RECT,
    x: i32,
    scale: f32,
    history: Option<&History>,
) -> Result<HWND> {
    let instance = GetModuleHandleW(None)?;
    let class = w!("RustExplorerWeatherPeek");
    RegisterClassW(&WNDCLASSW {
        lpfnWndProc: Some(proc),
        hInstance: instance.into(),
        lpszClassName: class,
        ..Default::default()
    });
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi).ok()?;
    let bounds = mi.rcMonitor;
    let (width, height) = ((388. * scale).round() as i32, (312. * scale).round() as i32);
    let left = (x - width / 2).clamp(
        bounds.left + 8,
        (bounds.right - width - 8).max(bounds.left + 8),
    );
    let top = if bar.top - height - 9 >= bounds.top {
        bar.top - height - 9
    } else {
        bar.bottom + 9
    };
    let p = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TRANSPARENT,
        class,
        None,
        WS_POPUP,
        left,
        top,
        width,
        height,
        None,
        None,
        instance,
        None,
    )?;
    let status = if state.pending.is_some() {
        t("Обновление…", "Updating…")
    } else if state.failed {
        t(
            "Нет свежего прогноза · нажмите для повтора",
            "Forecast unavailable · click to retry",
        )
    } else {
        ""
    };
    let card = Box::new(Card {
        network: history.cloned(),
        data: if history.is_none() {
            state.last.clone()
        } else {
            None
        },
        status: status.into(),
        scale: (96. * scale).round() as i32,
    });
    SetWindowLongPtrW(p, GWLP_USERDATA, Box::into_raw(card) as isize);
    let radius = (30. * scale) as i32;
    let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, radius, radius);
    if SetWindowRgn(p, region, false) == 0 {
        let _ = DeleteObject(region);
    }
    let _ = ShowWindow(p, SW_SHOWNOACTIVATE);
    Ok(p)
}
unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut Card;
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT if !ptr.is_null() => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(h, &mut ps);
            let scale = (*ptr).scale;
            SetMapMode(dc, MM_ANISOTROPIC);
            let _ = SetWindowExtEx(dc, 96, 96, None);
            let _ = SetViewportExtEx(dc, scale, scale, None);
            draw(dc, &*ptr);
            let _ = EndPaint(h, &ps);
            LRESULT(0)
        }
        WM_NCDESTROY if !ptr.is_null() => {
            SetWindowLongPtrW(h, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            DefWindowProcW(h, msg, wp, lp)
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

fn rgb(c: u32) -> COLORREF {
    COLORREF(c.swap_bytes() >> 8)
}
fn mix(a: u32, b: u32, k: i32) -> u32 {
    let mut value = 0;
    for shift in [0, 8, 16] {
        let x = (a >> shift) & 255;
        let y = (b >> shift) & 255;
        value |= ((x * (100 - k as u32) + y * k as u32) / 100) << shift;
    }
    value
}
struct Paint(HDC);
impl Paint {
    unsafe fn rect(&self, x: i32, y: i32, w: i32, h: i32, c: u32) {
        SetDCBrushColor(self.0, rgb(c));
        let _ = Rectangle(self.0, x, y, x + w + 1, y + h + 1);
    }
    unsafe fn disk(&self, x: i32, y: i32, r: i32, c: u32) {
        SetDCBrushColor(self.0, rgb(c));
        let _ = Ellipse(self.0, x - r, y - r, x + r + 1, y + r + 1);
    }
    unsafe fn poly(&self, points: &[(i32, i32)], c: u32) {
        let shape: Vec<_> = points.iter().map(|&(x, y)| POINT { x, y }).collect();
        SetDCBrushColor(self.0, rgb(c));
        let _ = Polygon(self.0, &shape);
    }
    unsafe fn text(&self, x: i32, y: i32, width: i32, s: &str, sz: i32, c: u32) {
        let font = CreateFontW(
            -sz,
            0,
            0,
            0,
            if sz >= 17 { 600 } else { 400 },
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            0,
            0,
            CLEARTYPE_QUALITY.0 as u32,
            0,
            w!("Segoe UI"),
        );
        let old = SelectObject(self.0, font);
        SetTextColor(self.0, rgb(c));
        let mut area = RECT {
            left: x,
            top: y,
            right: x + width,
            bottom: y + sz + 9,
        };
        let mut chars: Vec<_> = s.encode_utf16().collect();
        DrawTextW(
            self.0,
            &mut chars,
            &mut area,
            DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        SelectObject(self.0, old);
        let _ = DeleteObject(font);
    }
    unsafe fn symbol(&self, x: i32, y: i32, r: i32, sky: Sky) {
        let pt = |dx: i32| dx * r / 24;
        if sky == Sky::Unknown {
            self.text(x - 5, y - 12, 16, "—", 15, 0xc3cbe3);
            return;
        }
        if matches!(sky, Sky::Clear | Sky::Partly) {
            let (sx, sy, rad) = if sky == Sky::Clear {
                (x, y, r * 3 / 4)
            } else {
                (x + pt(9), y - pt(10), r / 2)
            };
            self.disk(sx, sy, rad, 0xffcf73);
            self.disk(sx - pt(2), sy - pt(2), rad * 4 / 5, 0xffe6a8);
            if sky == Sky::Clear {
                return;
            }
        }
        let y = y - if matches!(sky, Sky::Rain | Sky::Snow | Sky::Storm | Sky::Fog) {
            pt(6)
        } else {
            0
        };
        let cloud = if sky == Sky::Storm {
            0xb3bddc
        } else {
            0xe0ebff
        };
        self.disk(x - pt(12), y + pt(4), pt(9), cloud);
        self.disk(x, y - pt(3), pt(13), cloud);
        self.disk(x + pt(13), y + pt(4), pt(9), cloud);
        self.rect(x - pt(12), y + pt(2), pt(25), pt(11), cloud);
        self.disk(x - pt(3), y - pt(5), pt(9), 0xf5f8ff);
        match sky {
            Sky::Snow | Sky::Rain => {
                for i in [-1, 0, 1] {
                    let x = x + i * pt(11);
                    let y = y + pt(if i == 0 { 23 } else { 19 });
                    if sky == Sky::Snow {
                        self.disk(x, y, pt(3).max(1), 0xffffff)
                    } else {
                        self.poly(
                            &[
                                (x, y),
                                (x + pt(4), y),
                                (x, y + pt(8)),
                                (x - pt(4), y + pt(8)),
                            ],
                            0x72d9ff,
                        )
                    }
                }
            }
            Sky::Storm => self.poly(
                &[
                    (x, y + pt(7)),
                    (x - pt(7), y + pt(20)),
                    (x, y + pt(20)),
                    (x - pt(3), y + pt(30)),
                    (x + pt(10), y + pt(16)),
                    (x + pt(3), y + pt(16)),
                    (x + pt(7), y + pt(7)),
                ],
                0xffda73,
            ),
            Sky::Fog => {
                for dy in [17, 23] {
                    self.rect(x - pt(13), y + pt(dy), pt(26), pt(2).max(1), 0xbbccea)
                }
            }
            _ => {}
        }
    }
}
unsafe fn draw(dc: HDC, card: &Card) {
    let saved = SaveDC(dc);
    SelectObject(dc, GetStockObject(NULL_PEN));
    SelectObject(dc, GetStockObject(DC_BRUSH));
    SetBkMode(dc, TRANSPARENT);
    let p = Paint(dc);
    if let Some(history) = &card.network {
        speed::draw(&p, history);
        let _ = RestoreDC(dc, saved);
        return;
    }
    let sky = card.data.as_ref().map_or(Sky::Unknown, |f| f.sky);
    let (top, horizon) = match sky {
        Sky::Clear => (0x2449a6, 0xffb57a),
        Sky::Snow => (0x405e96, 0xa7cddd),
        Sky::Rain | Sky::Storm => (0x1e2c57, 0x617b96),
        _ => (0x364785, 0xa787c7),
    };
    p.rect(0, 0, 389, 313, 0x161a2c);
    for y in 0..138 {
        p.rect(0, y, 389, 1, mix(top, horizon, y * 100 / 138))
    }
    if sky != Sky::Unknown {
        p.symbol(302, 55, 43, sky);
    }
    p.poly(
        &[
            (0, 110),
            (84, 102),
            (169, 118),
            (227, 68),
            (268, 106),
            (327, 89),
            (354, 105),
            (390, 74),
            (390, 145),
            (0, 145),
        ],
        0x515e96,
    );
    p.poly(
        &[
            (198, 93),
            (227, 68),
            (249, 89),
            (231, 82),
            (223, 88),
            (218, 84),
        ],
        0xc3d1ef,
    );
    p.poly(
        &[
            (0, 92),
            (62, 104),
            (130, 124),
            (179, 107),
            (245, 122),
            (312, 99),
            (340, 110),
            (390, 88),
            (390, 145),
            (0, 145),
        ],
        0x343e72,
    );
    p.poly(
        &[
            (0, 112),
            (99, 113),
            (180, 132),
            (260, 125),
            (390, 107),
            (390, 145),
            (0, 145),
        ],
        0x22294a,
    );
    for (x, y, r) in [
        (245, 137, 19),
        (258, 137, 26),
        (272, 138, 20),
        (331, 139, 17),
        (342, 138, 31),
        (359, 137, 47),
        (378, 137, 33),
        (312, 137, 14),
    ] {
        for k in 0..3 {
            let top = y - r + k * r / 5;
            let dx = r * (3 + k) / 20;
            p.poly(
                &[(x, top), (x - dx, top + r / 2), (x + dx, top + r / 2)],
                0x161a2c,
            );
        }
    }
    p.poly(
        &[
            (0, 123),
            (65, 126),
            (183, 138),
            (270, 134),
            (350, 126),
            (389, 117),
            (389, 145),
            (0, 145),
        ],
        0x161a2c,
    );
    const WHITE: u32 = 0xf5f7ff;
    const DIM: u32 = 0xabb7d9;
    if let Some(f) = &card.data {
        p.text(20, 10, 224, &f.place, 18, WHITE);
        p.text(18, 33, 178, &f.temp, 42, WHITE);
        p.text(21, 86, 216, f.sky.name(), 17, WHITE);
        for (i, (k, v)) in [
            (t("Ощущается", "Feels like"), &f.feels),
            (t("Влажность", "Humidity"), &f.humidity),
            (t("Ветер", "Wind"), &f.wind),
        ]
        .iter()
        .enumerate()
        {
            let x = 20 + i as i32 * 124;
            p.text(x, 144, 112, k, 13, DIM);
            p.text(x, 165, 112, v, 17, WHITE);
            if i != 0 {
                p.rect(x - 16, 150, 1, 36, 0x30374f)
            }
        }
        p.rect(20, 198, 348, 1, 0x30374f);
        for (i, d) in f.days.iter().enumerate() {
            let x = 20 + i as i32 * 124;
            p.text(
                x,
                206,
                113,
                if i == 0 {
                    t("Сегодня", "Today")
                } else if i == 1 {
                    t("Завтра", "Tomorrow")
                } else {
                    &d.date
                },
                14,
                DIM,
            );
            p.symbol(x + 15, 250, 16, d.sky);
            p.text(x + 37, 226, 66, &format!("{:+}°", d.high), 17, WHITE);
            p.text(x + 37, 249, 66, &format!("{:+}°", d.low), 14, DIM);
        }
        if f.days.is_empty() {
            p.text(
                20,
                220,
                350,
                t("Прогноз по дням недоступен", "Daily forecast unavailable"),
                15,
                DIM,
            )
        }
        p.rect(20, 278, 348, 1, 0x30374f);
        if card.status.is_empty() {
            p.text(
                20,
                282,
                194,
                &format!("{}  {}", t("Обновлено", "Updated"), f.stamp),
                12,
                DIM,
            );
            p.text(
                227,
                282,
                155,
                t("ПКМ · Выбрать город", "Right-click · City"),
                12,
                0xb5baff,
            );
        } else {
            p.text(20, 282, 350, &card.status, 13, 0xffce88)
        }
    } else {
        p.text(20, 28, 300, t("Погода", "Weather"), 26, WHITE);
        p.text(20, 166, 353, &card.status, 15, WHITE);
        p.text(
            20,
            212,
            350,
            t("Левая кнопка — обновить", "Click to refresh"),
            14,
            DIM,
        );
        p.text(
            20,
            238,
            350,
            t(
                "Правая кнопка — выбрать город",
                "Right-click to choose a city",
            ),
            14,
            DIM,
        );
    }
    let _ = RestoreDC(dc, saved);
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Forecast {
        parse("Moscow",r#"{"current_condition":[{"temp_C":"18","weatherCode":"116","humidity":"63","FeelsLikeC":"16","windspeedKmph":"12"}],"weather":[{"date":"2026-06-05","maxtempC":"21","mintempC":"10","hourly":[{"time":"0","weatherCode":"113"},{"time":"1200","weatherCode":"116"}]},{"date":"2026-06-06","maxtempC":"16","mintempC":"9","hourly":[{"time":"1200","weatherCode":"296"}]},{"date":"2026-06-07","maxtempC":"24","mintempC":"15","hourly":[{"time":"1200","weatherCode":"113"}]}]}"#).unwrap()
    }
    #[test]
    fn forecast_and_noon() {
        let f = sample();
        assert_eq!(f.days.len(), 3);
        assert_eq!(f.days[0].sky, Sky::Partly);
        assert_eq!(f.days[1].sky, Sky::Rain);
        assert_eq!(f.temp, "+18°C");
        assert!(parse("", "{}").is_none());
        assert!(parse("", "<html>").is_none());
    }
    #[test]
    #[ignore = "uses the configured weather provider with a fixed test city"]
    fn live_forecast() {
        let raw = crate::sys_controls::fetch_weather("Moscow", true).unwrap();
        let f = parse("Moscow", &raw).unwrap();
        assert_eq!(f.days.len(), 3);
    }
    #[test]
    #[ignore = "creates a temporary no-activate popup"]
    fn popup_lifecycle() {
        unsafe {
            let before = GetForegroundWindow();
            let mut weather = Weather {
                last: Some(sample()),
                ..Default::default()
            };
            let host = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("STATIC"),
                None,
                WS_POPUP,
                0,
                0,
                388,
                40,
                None,
                None,
                GetModuleHandleW(None).unwrap(),
                None,
            )
            .unwrap();
            weather.hover(host, true, false);
            assert!(weather.armed);
            let popup = show(
                host,
                &weather,
                RECT {
                    left: 0,
                    top: 0,
                    right: 388,
                    bottom: 40,
                },
                -9000,
                1.0,
                None,
            )
            .unwrap();
            weather.popup = popup;
            let _ = UpdateWindow(popup);
            let focused = GetForegroundWindow();
            let visible = IsWindowVisible(popup).as_bool();
            let mut rc = RECT::default();
            let _ = GetWindowRect(popup, &mut rc);
            weather.hover(host, false, true);
            assert!(!IsWindow(popup).as_bool() && weather.armed && weather.network_hover);
            let mut network = Network::default();
            network.enable(host, true);
            assert_eq!(network.labels.len(), 2);
            network.meter.demo();
            let speed_popup = show(
                host,
                &weather,
                RECT {
                    left: 0,
                    top: 0,
                    right: 388,
                    bottom: 40,
                },
                -9000,
                1.0,
                Some(&network.meter.points),
            )
            .unwrap();
            weather.popup = speed_popup;
            let _ = UpdateWindow(speed_popup);
            assert!(IsWindowVisible(speed_popup).as_bool() && GetForegroundWindow() != speed_popup);
            network.meter.points.pop_front();
            weather.update_network(&network.meter.points);
            let card = GetWindowLongPtrW(speed_popup, GWLP_USERDATA) as *const Card;
            assert_eq!((*card).network.as_ref().unwrap().len(), 59);
            let _ = UpdateWindow(speed_popup);
            weather.hover(host, false, false);
            network.enable(host, false);
            assert!(!IsWindow(speed_popup).as_bool());
            let _ = DestroyWindow(host);
            assert!(!IsWindow(popup).as_bool() && !weather.armed);
            assert!(visible && rc.left >= 0 && rc.top >= 40);
            assert!(focused != popup && before != popup);
        }
    }

    #[test]
    fn preview() {
        let Some(dir) = std::env::var_os("RUST_WIDGET_PREVIEW") else {
            return;
        };
        unsafe {
            let dc = CreateCompatibleDC(None);
            let (w, h) = (776, 624);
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
            SetMapMode(dc, MM_ANISOTROPIC);
            let _ = SetWindowExtEx(dc, 96, 96, None);
            let _ = SetViewportExtEx(dc, 192, 192, None);
            let mut f = sample();
            f.stamp = "14:30".into();
            draw(
                dc,
                &Card {
                    data: Some(f),
                    network: None,
                    status: String::new(),
                    scale: 192,
                },
            );
            if std::env::var_os("RUST_SPEED_PREVIEW").is_some() {
                let mut meter = crate::widgets::network::Meter::default();
                meter.demo();
                draw(
                    dc,
                    &Card {
                        network: Some(meter.points),
                        data: None,
                        status: String::new(),
                        scale: 192,
                    },
                );
            }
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
            .save_png(&std::path::Path::new(&dir).join(
                if std::env::var_os("RUST_SPEED_PREVIEW").is_some() {
                    "speed.png"
                } else {
                    "weather.png"
                },
            ))
            .unwrap();
            SelectObject(dc, old);
            let _ = DeleteObject(bmp);
            let _ = DeleteDC(dc);
        }
    }
}
