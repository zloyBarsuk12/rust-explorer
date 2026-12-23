//! Opaque screenshot backing store. Never keep a second uncompressed desktop
//! while the user is choosing a region. Blocks are independent for the loupe,
//! partial crops and copy-on-write mosaic history.
use super::capture::CapturedImage;
use lz4_flex::block::{compress_into, decompress_into, get_maximum_output_size};
use std::sync::Arc;

const ROWS: u32 = 32;
pub(super) const BAND: u32 = 2 * ROWS;

enum Block {
    Lz4(Box<[u8]>),
    Bgr(Box<[u8]>),
}

impl Block {
    fn pack(src: &[u8], scratch: &mut [u8]) -> Self {
        let n = compress_into(src, scratch).expect("scratch sized for largest block");
        if n < src.len() / 4 * 3 {
            return Self::Lz4(scratch[..n].into());
        }
        // For noisy images omit only the known opaque alpha byte.
        let mut bgr = Vec::with_capacity(src.len() / 4 * 3);
        for px in src.chunks_exact(4) {
            bgr.extend_from_slice(&px[..3]);
        }
        Self::Bgr(bgr.into_boxed_slice())
    }

    fn unpack(&self, out: &mut [u8]) {
        match self {
            Self::Lz4(bytes) => {
                let written = decompress_into(bytes, out).expect("internally encoded block");
                assert_eq!(written, out.len());
            }
            Self::Bgr(bytes) => {
                for (src, dst) in bytes.chunks_exact(3).zip(out.chunks_exact_mut(4)) {
                    dst.copy_from_slice(&[src[0], src[1], src[2], 255]);
                }
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct Screen {
    pub width: u32,
    pub height: u32,
    blocks: Vec<Arc<Block>>,
}

impl Screen {
    pub fn new(width: u32, height: u32, pixels: &[u8]) -> Self {
        let bytes = width as usize * 4 * height.min(ROWS) as usize;
        let mut scratch = vec![0; get_maximum_output_size(bytes)];
        let blocks = pixels
            .chunks(bytes)
            .map(|src| Arc::new(Block::pack(src, &mut scratch)))
            .collect();
        Self {
            width,
            height,
            blocks,
        }
    }

    fn stride(&self) -> usize {
        self.width as usize * 4
    }

    // Called with an aligned first row and a whole number of blocks,
    // except for the last, potentially short band.
    pub fn band(&self, y: u32, out: &mut [u8]) {
        debug_assert_eq!(y % ROWS, 0);
        let chunks = out.chunks_mut(self.stride() * ROWS as usize);
        for (i, dst) in chunks.enumerate() {
            self.blocks[(y / ROWS) as usize + i].unpack(dst);
        }
    }

    pub fn full(&self) -> CapturedImage {
        let mut pixels = vec![0; self.stride() * self.height as usize];
        self.band(0, &mut pixels);
        CapturedImage {
            width: self.width,
            height: self.height,
            bgra: pixels.into(),
        }
    }

    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> CapturedImage {
        let x = x.min(self.width - 1);
        let y = y.min(self.height - 1);
        let width = w.clamp(1, self.width - x);
        let height = h.clamp(1, self.height - y);
        if (width, height) == (self.width, self.height) {
            return self.full();
        }
        let stride = self.stride();
        let dst = width as usize * 4;
        let mut pixels = vec![0; dst * height as usize];
        let mut buf = vec![0; stride * ROWS as usize];
        for i in y / ROWS..(y + height).div_ceil(ROWS) {
            let start = i * ROWS;
            let end = (start + ROWS).min(self.height);
            self.blocks[i as usize].unpack(&mut buf[..(end - start) as usize * stride]);
            for row in start.max(y)..end.min(y + height) {
                let a = (row - start) as usize * stride + x as usize * 4;
                let b = (row - y) as usize * dst;
                pixels[b..b + dst].copy_from_slice(&buf[a..a + dst]);
            }
        }
        CapturedImage {
            width,
            height,
            bgra: pixels.into(),
        }
    }

    pub fn pixel_rgb(&self, x: u32, y: u32) -> (u8, u8, u8) {
        self.crop(x, y, 1, 1).pixel_rgb(0, 0)
    }

    pub fn pixelate_rect(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, block: u32) {
        let x = x0.min(x1);
        let y = y0.min(y1);
        let right = x0.max(x1).min(self.width);
        let bottom = y0.max(y1).min(self.height);
        if x >= right || y >= bottom {
            return;
        }
        let mut patch = self.crop(x, y, right - x, bottom - y);
        patch.pixelate_rect(0, 0, patch.width, patch.height, block);
        let stride = self.stride();
        let src = patch.width as usize * 4;
        let mut buf = vec![0; stride * ROWS as usize];
        let mut scratch = vec![0; get_maximum_output_size(buf.len())];
        for i in y / ROWS..bottom.div_ceil(ROWS) {
            let start = i * ROWS;
            let end = (start + ROWS).min(self.height);
            let dst = &mut buf[..(end - start) as usize * stride];
            let slot = &mut self.blocks[i as usize];
            slot.unpack(dst);
            for row in start.max(y)..end.min(bottom) {
                let a = (row - start) as usize * stride + x as usize * 4;
                let b = (row - y) as usize * src;
                dst[a..a + src].copy_from_slice(&patch.bgra[b..b + src]);
            }
            *slot = Arc::new(Block::pack(dst, &mut scratch));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_crops_loupe_mosaic_and_undo_across_blocks() {
        let mut seed = 421u32;
        let mut pixels = vec![255; 119 * 103 * 4];
        for px in pixels[..119 * 32 * 4].chunks_exact_mut(4) {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            px[..3].copy_from_slice(&seed.to_le_bytes()[1..]);
        }
        let mut plain = CapturedImage {
            width: 119,
            height: 103,
            bgra: pixels.into(),
        };
        let mut s = Screen::new(119, 103, &plain.bgra);
        assert!(matches!(*s.blocks[0], Block::Bgr(_)));
        assert!(matches!(*s.blocks[2], Block::Lz4(_)));
        for (x, y, w, h) in [
            (0, 0, 119, 103),
            (55, 29, 13, 13),
            (99, 63, 100, 60),
            (123, 110, 1, 1),
            (1, 3, 0, 0),
        ] {
            assert_eq!(plain.crop(x, y, w, h).bgra, s.crop(x, y, w, h).bgra);
            assert_eq!(plain.pixel_rgb(x, y), s.pixel_rgb(x, y));
        }
        let old = s.clone();
        let original = plain.clone();
        plain.pixelate_rect(110, 64, 3, 19, 12);
        s.pixelate_rect(110, 64, 3, 19, 12);
        assert_eq!(s.full().bgra, plain.bgra);
        assert!(Arc::ptr_eq(&s.blocks[2], &old.blocks[2]));
        assert_eq!(old.full().bgra, original.bgra);
    }
    #[test]
    fn partial_band_matches_original() {
        let data = vec![255; 91 * 73 * 4];
        let s = Screen::new(91, 73, &data);
        let mut out = vec![0; data.len()];
        for (i, buf) in out.chunks_mut(91 * BAND as usize * 4).enumerate() {
            s.band(i as u32 * BAND, buf);
        }
        assert_eq!(out, data);
    }
}
