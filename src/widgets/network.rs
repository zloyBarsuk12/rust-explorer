//! Per-interface deltas avoid spikes when an adapter reconnects or counters reset.
use super::*;
use std::collections::VecDeque;
use std::sync::{
    mpsc::{self, SyncSender},
    Mutex, Weak,
};
use std::time::{Duration, Instant};
use windows::Win32::NetworkManagement::IpHelper::*;

#[derive(Clone, Copy, Default)]
pub(crate) struct Rate {
    pub rx: f64,
    pub tx: f64,
}
type Counters = Vec<(u64, u64, u64)>;

fn sample() -> Option<Counters> {
    unsafe {
        let mut table = std::ptr::null_mut();
        if GetIfTable2(&mut table) != ERROR_SUCCESS || table.is_null() {
            return None;
        }
        let mut physical = vec![];
        let mut other = vec![];
        for row in std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize)
        {
            if row.OperStatus.0 != 1 || matches!(row.Type, 24 | 131) {
                continue;
            }
            let point = (row.InterfaceLuid.Value, row.InOctets, row.OutOctets);
            // HardwareInterface is the low bit. Don't count a VPN on top of its uplink.
            if row.InterfaceAndOperStatusFlags._bitfield & 1 != 0 {
                physical.push(point)
            } else {
                other.push(point)
            }
        }
        FreeMibTable(table.cast());
        Some(if physical.is_empty() { other } else { physical })
    }
}
fn delta(prev: &Counters, cur: &Counters, elapsed: Duration) -> Option<Rate> {
    let sec = elapsed.as_secs_f64();
    if !(0.1..=4.0).contains(&sec) {
        return None;
    }
    let mut rate = Rate::default();
    let mut matched = false;
    for &(id, input, output) in cur {
        if let Some(&(_, a, b)) = prev.iter().find(|row| row.0 == id) {
            matched = true;
            rate.rx += input.saturating_sub(a) as f64 / sec;
            rate.tx += output.saturating_sub(b) as f64 / sec;
        }
    }
    matched.then_some(rate)
}
pub(crate) fn speed(bytes: f64) -> String {
    let bits = bytes * 8.;
    let (amount, unit) = if bits >= 1e9 {
        (bits / 1e9, crate::lang::t("Гбит/с", "Gbps"))
    } else if bits >= 1e6 {
        (bits / 1e6, crate::lang::t("Мбит/с", "Mbps"))
    } else {
        (bits / 1e3, crate::lang::t("Кбит/с", "Kbps"))
    };
    if amount >= 100. || amount == 0. {
        format!("{amount:.0} {unit}")
    } else {
        format!("{amount:.1} {unit}")
    }
}
pub(crate) type History = VecDeque<Option<Rate>>;
struct Worker {
    _stop: SyncSender<()>,
    history: Arc<Mutex<History>>,
}
impl Worker {
    fn shared() -> Option<Arc<Self>> {
        // The last hidden/disabled view drops the sender and wakes the sleeping sampler.
        static SHARED: Mutex<Weak<Worker>> = Mutex::new(Weak::new());
        let mut slot = SHARED.lock().ok()?;
        if let Some(worker) = slot.upgrade() {
            return Some(worker);
        }
        let (stop, rx) = mpsc::sync_channel(0);
        let history = Arc::new(Mutex::new(History::with_capacity(60)));
        let samples = history.clone();
        std::thread::Builder::new()
            .name("network-meter".into())
            .spawn(move || {
                let mut last = sample();
                let mut when = Instant::now();
                while matches!(
                    rx.recv_timeout(Duration::from_secs(1)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    let cur = sample();
                    let now = Instant::now();
                    let rate = last
                        .as_ref()
                        .zip(cur.as_ref())
                        .and_then(|(a, b)| delta(a, b, now.duration_since(when)));
                    if let Ok(mut points) = samples.lock() {
                        if points.len() == 60 {
                            points.pop_front();
                        }
                        points.push_back(rate);
                    }
                    last = cur;
                    when = now;
                }
            })
            .ok()?;
        let worker = Arc::new(Self {
            _stop: stop,
            history,
        });
        *slot = Arc::downgrade(&worker);
        Some(worker)
    }
}
#[derive(Default)]
pub(crate) struct Meter {
    worker: Option<Arc<Worker>>,
    pub(crate) points: History,
}
impl Meter {
    pub(crate) fn tick(&mut self) {
        if self.worker.is_none() {
            self.worker = Worker::shared();
        }
        if let Some(worker) = &self.worker {
            if let Ok(points) = worker.history.lock() {
                self.points.clone_from(&points);
            }
        }
    }
    #[cfg(test)]
    pub(crate) fn demo(&mut self) {
        self.points = (0..60)
            .map(|i| {
                let x = i as f64;
                let peak = |c: f64, r: f64| (-((x - c) / r).powi(2)).exp();
                Some(Rate {
                    rx: 1e6
                        * (1.
                            + 0.5 * x.sin()
                            + 8. * peak(16., 4.)
                            + 4. * peak(35., 7.)
                            + 6. * peak(58., 5.)),
                    tx: 1e6 * (0.6 + 0.25 * x.cos() + 3. * peak(26., 5.) + 1.6 * peak(49., 7.)),
                })
            })
            .collect();
    }
}

impl WidgetState {
    pub(super) fn draw_network(&mut self, target: &ID2D1RenderTarget, w: f32) {
        let muted = self.b_muted.as_ref().unwrap().clone();
        let text = self.b_text.as_ref().unwrap().clone();
        let line = self.b_border.as_ref().unwrap().clone();
        let rx = self.b_accent.as_ref().unwrap().clone();
        let tx = self.b_success.as_ref().unwrap().clone();
        let hdr = self.hdr_fmt.clone();
        let fmt = self.text_fmt.clone();
        let bounds = |x, y, width, height| D2D_RECT_F {
            left: x,
            top: y,
            right: x + width,
            bottom: y + height,
        };
        self.draw_str(
            target,
            crate::lang::t("СКОРОСТЬ СЕТИ", "NETWORK SPEED"),
            &hdr,
            bounds(15., 9., 165., 18.),
            &text,
        );
        self.draw_str(
            target,
            crate::lang::t("60 с", "60 s"),
            &hdr,
            bounds(w - 43., 9., 38., 18.),
            &muted,
        );
        let latest = self.meter.points.back().copied().flatten();
        for (x, label, brush, value) in [
            (
                15.,
                crate::lang::t("↓  Загрузка", "↓  Download"),
                &rx,
                latest.map(|v| v.rx),
            ),
            (
                w / 2. + 7.,
                crate::lang::t("↑  Отдача", "↑  Upload"),
                &tx,
                latest.map(|v| v.tx),
            ),
        ] {
            self.draw_str(target, label, &fmt, bounds(x, 31., 111., 18.), brush);
            let number = value.map_or_else(|| "—".into(), speed);
            self.draw_str(target, &number, &fmt, bounds(x, 50., 114., 20.), &text);
        }
        let peak = self
            .meter
            .points
            .iter()
            .flatten()
            .map(|p| p.rx.max(p.tx))
            .fold(1024., f64::max);
        unsafe {
            for y in [78., 97., 116.] {
                target.DrawLine(
                    D2D_POINT_2F { x: 15., y },
                    D2D_POINT_2F { x: w - 15., y },
                    &line,
                    1.,
                    None,
                );
            }
            for (is_rx, color) in [(true, &rx), (false, &tx)] {
                let mut prev = None;
                for (i, p) in self.meter.points.iter().rev().enumerate() {
                    let Some(rate) = p else {
                        prev = None;
                        continue;
                    };
                    let value = if is_rx { rate.rx } else { rate.tx };
                    let point = D2D_POINT_2F {
                        x: w - 15. - i as f32 * (w - 30.) / 59.,
                        y: 116. - 38. * (value / peak) as f32,
                    };
                    if let Some(a) = prev {
                        target.DrawLine(a, point, color, 1.7, None);
                    }
                    if i == 0 {
                        target.FillEllipse(
                            &D2D1_ELLIPSE {
                                point,
                                radiusX: 2.5,
                                radiusY: 2.5,
                            },
                            color,
                        );
                    }
                    prev = Some(point);
                }
            }
        }
    }
}
#[test]
fn reconnect_and_counter_reset() {
    let prev = vec![(1, 100, 500), (2, 5, 5)];
    let next = vec![(1, 300, 10), (3, 9999999, 1000)];
    let rate = delta(&prev, &next, Duration::from_secs(2)).unwrap();
    assert_eq!((rate.rx, rate.tx), (100., 0.));
    assert!(delta(&prev, &next, Duration::from_secs(15)).is_none());
    assert!(delta(&vec![], &next, Duration::from_secs(1)).is_none());
    assert!(speed(125000.).starts_with("1.0 "));
}

#[test]
#[ignore = "reads Windows interface counters"]
fn system_counters() {
    let mut meter = Meter::default();
    meter.tick();
    let mut second = Meter::default();
    second.tick();
    assert!(Arc::ptr_eq(
        meter.worker.as_ref().unwrap(),
        second.worker.as_ref().unwrap()
    ));
    std::thread::sleep(Duration::from_millis(1300));
    meter.tick();
    second.tick();
    assert!(!meter.points.is_empty());
    assert_eq!(meter.points.len(), second.points.len());
    drop(meter);
    assert_eq!(Arc::strong_count(second.worker.as_ref().unwrap()), 1);
    assert!(sample().is_some());
}
