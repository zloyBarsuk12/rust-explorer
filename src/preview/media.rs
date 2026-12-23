use super::*;
use windows::Win32::{Graphics::GdiPlus as gd, Media::Multimedia::mciSendStringW};
pub(super) const TICK: usize = 71;
pub(super) struct Animation {
    hwnd: HWND,
    token: usize,
    image: *mut gd::GpImage,
    count: u32,
    frame: u32,
    delays: Vec<u32>,
    bounds: RECT,
}
impl Drop for Animation {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(self.hwnd, TICK);
            if !self.image.is_null() {
                gd::GdipDisposeImage(self.image);
            }
            if self.token != 0 {
                gd::GdiplusShutdown(self.token);
            }
        }
    }
}
impl Animation {
    pub(super) unsafe fn open(hwnd: HWND, path: &HSTRING, r: RECT) -> Option<Self> {
        let mut a = Self {
            hwnd,
            token: 0,
            image: std::ptr::null_mut(),
            count: 0,
            frame: 0,
            delays: vec![],
            bounds: r,
        };
        let input = gd::GdiplusStartupInput {
            GdiplusVersion: 1,
            SuppressExternalCodecs: TRUE,
            ..Default::default()
        };
        if gd::GdiplusStartup(&mut a.token, &input, std::ptr::null_mut()) != gd::Ok
            || gd::GdipLoadImageFromFile(path, &mut a.image) != gd::Ok
        {
            return None;
        }
        let (mut w, mut h) = (0, 0);
        gd::GdipGetImageWidth(a.image, &mut w);
        gd::GdipGetImageHeight(a.image, &mut h);
        if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 32_000_000 {
            return None;
        }
        let scale = (r.right as f32 / w as f32)
            .min(r.bottom as f32 / h as f32)
            .min(1.0);
        let width = (w as f32 * scale).round() as i32;
        let height = (h as f32 * scale).round() as i32;
        a.bounds = RECT {
            left: (r.right - width) / 2,
            top: (r.bottom - height) / 2,
            right: width,
            bottom: height,
        };
        if gd::GdipImageGetFrameCount(a.image, &gd::FrameDimensionTime, &mut a.count) != gd::Ok
            || a.count < 2
            || a.count > 10000
        {
            return None;
        }
        let mut bytes = 0;
        if gd::GdipGetPropertyItemSize(a.image, 0x5100, &mut bytes) == gd::Ok
            && (std::mem::size_of::<gd::PropertyItem>()..=65536).contains(&(bytes as usize))
        {
            let mut storage = vec![0usize; (bytes as usize).div_ceil(std::mem::size_of::<usize>())];
            let prop = storage.as_mut_ptr().cast::<gd::PropertyItem>();
            if gd::GdipGetPropertyItem(a.image, 0x5100, bytes, prop) == gd::Ok
                && (*prop).r#type == 4
                && (*prop).length / 4 >= a.count
            {
                let data = (*prop).value.cast::<u32>();
                if data as usize >= prop as usize
                    && (data as usize).saturating_add(4 * a.count as usize)
                        <= prop as usize + bytes as usize
                {
                    a.delays = (0..a.count)
                        .map(|i| {
                            data.add(i as usize)
                                .read_unaligned()
                                .saturating_mul(10)
                                .clamp(20, 60000)
                        })
                        .collect();
                }
            }
        }
        a.schedule();
        let _ = InvalidateRect(hwnd, None, true);
        Some(a)
    }
    unsafe fn schedule(&self) {
        SetTimer(
            self.hwnd,
            TICK,
            self.delays.get(self.frame as usize).copied().unwrap_or(100),
            None,
        );
    }
    pub(super) unsafe fn advance(&mut self) {
        self.frame = (self.frame + 1) % self.count;
        gd::GdipImageSelectActiveFrame(self.image, &gd::FrameDimensionTime, self.frame);
        self.schedule();
        let _ = InvalidateRect(self.hwnd, None, false);
    }
    pub(super) unsafe fn paint(&self) {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(self.hwnd, &mut ps);
        let mut g = std::ptr::null_mut();
        if gd::GdipCreateFromHDC(dc, &mut g) == gd::Ok {
            gd::GdipGraphicsClear(g, 0xff18191c);
            let r = self.bounds;
            gd::GdipDrawImageRectI(g, self.image, r.left, r.top, r.right, r.bottom);
            gd::GdipDeleteGraphics(g);
        }
        let _ = EndPaint(self.hwnd, &ps);
    }
}
unsafe fn command(s: &str) -> bool {
    mciSendStringW(&HSTRING::from(s), None, None) == 0
}
pub(super) struct Player(bool);
impl Drop for Player {
    fn drop(&mut self) {
        unsafe {
            command("close rustpreview");
        }
    }
}
impl Player {
    pub(super) unsafe fn open(hwnd: HWND, p: &Path, ext: &str, r: RECT) -> Option<Self> {
        let path = p.to_str()?;
        if path.contains('"') || path.chars().any(char::is_control) {
            return None;
        }
        let video = matches!(ext, "avi" | "mp4" | "mov" | "mkv" | "webm");
        let kind = if ext == "wav" {
            "waveaudio"
        } else {
            "MPEGVideo"
        };
        let parent = if video {
            format!(" style child parent {}", hwnd.0 as usize)
        } else {
            String::new()
        };
        if !command(&format!(
            "open \"{path}\" type {kind} alias rustpreview{parent}"
        )) {
            return None;
        }
        let player = Self(false);
        if video {
            if !command(&format!(
                "put rustpreview destination at 0 0 {} {}",
                r.right, r.bottom
            )) || !command("window rustpreview state show")
            {
                return None;
            }
        }
        if !command("play rustpreview") {
            return None;
        }
        Some(player)
    }
    pub(super) unsafe fn toggle(&mut self) {
        if command(if self.0 {
            "resume rustpreview"
        } else {
            "pause rustpreview"
        }) {
            self.0 = !self.0
        }
    }
}

#[test]
fn gif_frames() {
    let p = std::env::temp_dir().join(format!("frames-{}.gif", std::process::id()));
    let mut b = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff".to_vec();
    for (delay, index) in [(7, 0x44), (12, 0x4c)] {
        b.extend([
            33, 249, 4, 0, delay, 0, 0, 0, 44, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, index, 1, 0,
        ]);
    }
    b.push(59);
    std::fs::write(&p, b).unwrap();
    unsafe {
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            None,
            WS_POPUP,
            0,
            0,
            100,
            100,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let mut a = Animation::open(
            hwnd,
            &HSTRING::from(p.as_os_str()),
            RECT {
                right: 100,
                bottom: 100,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(a.delays, [70, 120]);
        a.advance();
        assert_eq!(a.frame, 1);
        a.advance();
        assert_eq!(a.frame, 0);
        drop(a);
        DestroyWindow(hwnd).unwrap();
    }
    std::fs::remove_file(p).unwrap()
}
#[test]
#[ignore]
fn silent_audio() {
    let p = std::env::temp_dir().join(format!("silent-{}.wav", std::process::id()));
    let mut b=b"RIFF\x64\x1f\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x40\x1f\0\0\x01\0\x08\0data\x40\x1f\0\0".to_vec();
    b.resize(8044, 128);
    std::fs::write(&p, b).unwrap();
    unsafe {
        let mut player = Player::open(HWND::default(), &p, "wav", RECT::default()).unwrap();
        player.toggle();
        assert!(player.0);
        player.toggle();
        assert!(!player.0);
    }
    std::fs::remove_file(p).unwrap();
}

#[test]
#[ignore]
fn video_preview() {
    fn chunk(id: &[u8; 4], d: Vec<u8>) -> Vec<u8> {
        [id.as_slice(), &(d.len() as u32).to_le_bytes(), d.as_slice()].concat()
    }
    fn ints(v: &[u32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }
    let main = chunk(
        b"avih",
        ints(&[100000, 7680, 0, 16, 10, 0, 1, 768, 16, 16, 0, 0, 0, 0]),
    );
    let stream = chunk(
        b"strh",
        [
            b"vidsDIB ".to_vec(),
            ints(&[0, 0, 0, 1, 10, 0, 10, 768, u32::MAX, 0, 0, 0x00100010]),
        ]
        .concat(),
    );
    let fmt = chunk(b"strf", ints(&[40, 16, 16, 0x00180001, 0, 768, 0, 0, 0, 0]));
    let hdr = chunk(
        b"LIST",
        [
            b"hdrl".to_vec(),
            main,
            chunk(b"LIST", [b"strl".to_vec(), stream, fmt].concat()),
        ]
        .concat(),
    );
    let mut frames = b"movi".to_vec();
    let mut index = vec![];
    for i in 0..10 {
        index.extend(b"00db");
        index.extend(ints(&[16, frames.len() as u32, 768]));
        frames.extend(chunk(b"00db", vec![i * 24; 768]));
    }
    let avi = chunk(
        b"RIFF",
        [
            b"AVI ".to_vec(),
            hdr,
            chunk(b"LIST", frames),
            chunk(b"idx1", index),
        ]
        .concat(),
    );
    let p = std::env::temp_dir().join(format!("preview-{}.avi", std::process::id()));
    std::fs::write(&p, avi).unwrap();
    unsafe {
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            None,
            WS_POPUP,
            0,
            0,
            100,
            100,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let player = Player::open(
            hwnd,
            &p,
            "avi",
            RECT {
                right: 100,
                bottom: 100,
                ..Default::default()
            },
        );
        let success = player.is_some();
        drop(player);
        DestroyWindow(hwnd).unwrap();
        std::fs::remove_file(p).unwrap();
        assert!(success)
    }
}
