use std::{
    collections::{HashMap, VecDeque},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

pub struct Cache<T> {
    items: HashMap<String, (T, usize, u64, Option<Instant>)>,
    clock: u64,
    bytes: usize,
}
impl<T> Default for Cache<T> {
    fn default() -> Self {
        Self {
            items: HashMap::new(),
            clock: 0,
            bytes: 0,
        }
    }
}
impl<T> Cache<T> {
    pub fn bytes(&self)->usize{self.bytes}
    pub fn clear(&mut self) {
        *self = Self::default();
    }
    pub fn get(&mut self, k: &str) -> Option<&T> {
        let (obj, _, last, expiry) = self.items.get_mut(k)?;
        if expiry.is_some_and(|t| Instant::now() >= t) {
            return None;
        }
        self.clock += 1;
        *last = self.clock;
        Some(obj)
    }
    pub fn put(&mut self, k: String, obj: T, size: usize) {
        if let Some((_, bytes, ..)) = self.items.remove(&k) {
            self.bytes -= bytes;
        }
        while self.bytes + size > 8 * 1024 * 1024 || self.items.len() >= 384 {
            let Some(key) = self
                .items
                .iter()
                .min_by_key(|(_, v)| v.2)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.bytes -= self.items.remove(&key).unwrap().1;
        }
        self.clock += 1;
        self.bytes += size;
        self.items.insert(
            k,
            (
                obj,
                size,
                self.clock,
                (size == 0).then(|| Instant::now() + Duration::from_secs(3)),
            ),
        );
    }
}

type Job = Box<dyn FnOnce() + Send>;
#[derive(Default)]
struct Queue {
    pending: VecDeque<(u64, Job)>,
    running: usize,
}
pub struct Pool(OnceLock<Mutex<Queue>>, usize);
pub static LOCAL: Pool = Pool(OnceLock::new(), 2);
pub static REMOTE: Pool = Pool(OnceLock::new(), 2);
// A paused animation waits for the viewer. Keep it off the general preview pool.
pub static GIF: Pool = Pool(OnceLock::new(), 1);
pub static PREVIEW: Pool = Pool(OnceLock::new(), 1);
impl Pool {
    // One waiting job per pane. Workers exit when the queue drains.
    pub fn submit(&'static self, key: u64, f: impl FnOnce() + Send + 'static) {
        let lock = self.0.get_or_init(Default::default);
        let mut q = lock.lock().unwrap();
        q.pending.retain(|(k, _)| *k != key);
        q.pending.push_back((key, Box::new(f)));
        if q.running >= self.1 {
            return;
        }
        q.running += 1;
        drop(q);
        std::thread::spawn(move || loop {
            let job = {
                let mut q = lock.lock().unwrap();
                let Some((_, job)) = q.pending.pop_front() else {
                    q.running -= 1;
                    return;
                };
                job
            };
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
        });
    }
}
#[test]
fn eviction_obeys_byte_budget_and_usage() {
    let mut c = Cache::default();
    for i in 0..8 {
        c.put(i.to_string(), i, 1024 * 1024);
    }
    assert_eq!(c.get("0"), Some(&0));
    c.put("8".into(), 8, 1024 * 1024);
    assert_eq!(c.get("1"), None);
    assert_eq!(c.bytes, 8388608);
    c.clear();
    assert_eq!(c.bytes, 0);
}
