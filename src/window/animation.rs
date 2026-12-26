//! Stream an indexed GIF onto a bounded transparent canvas. The consumer
//! acknowledges a frame only once displayed, so the queue cannot grow.
use super::{Picture, RawPremulBitmap};
use gif::{DecodeOptions, DisposalMethod, MemoryLimit, Repeat};
use std::io::{Read, Seek};
use std::num::NonZeroU64;

pub(super) fn play(
    mut input: impl Read + Seek,
    mut display: impl FnMut(Picture, u32) -> bool,
) -> Option<()> {
    let mut repeats = 0u32;
    loop {
        let mut options = DecodeOptions::new();
        options.check_frame_consistency(true);
        options.set_memory_limit(MemoryLimit::Bytes(NonZeroU64::new(32 * 1024 * 1024)?));
        let mut decoder = options.read_info(&mut input).ok()?;
        let (w, h) = (decoder.width() as usize, decoder.height() as usize);
        if w == 0 || h == 0 {
            return None;
        }
        let scale = (1_500_000. / (w * h) as f64)
            .sqrt()
            .min(1.)
            .min(4096. / w.max(h) as f64);
        let (dw, dh) = (
            ((w as f64 * scale) as usize).max(1),
            ((h as f64 * scale) as usize).max(1),
        );
        let mut canvas = vec![0u8; dw * dh * 4];
        let global = decoder.global_palette().unwrap_or(&[]).to_vec();
        let mut frames = 0usize;
        while let Some(frame) = decoder.read_next_frame().ok()? {
            let pal = frame.palette.as_deref().unwrap_or(&global);
            let (left, top, fw, fh) = (
                frame.left as usize,
                frame.top as usize,
                frame.width as usize,
                frame.height as usize,
            );
            if fw == 0 || fh == 0 || left + fw > w || top + fh > h || frame.buffer.len() != fw * fh
            {
                return None;
            }
            // ceil at both edges keeps the same sampling grid across partial frames.
            let xs = (left * dw).div_ceil(w)..((left + fw) * dw).div_ceil(w);
            let ys = (top * dh).div_ceil(h)..((top + fh) * dh).div_ceil(h);
            let saved = (frame.dispose == DisposalMethod::Previous).then(|| canvas.clone());
            for y in ys.clone() {
                let row = (y * h / dh - top) * fw;
                for x in xs.clone() {
                    let index = frame.buffer[row + (x * w / dw - left)];
                    if Some(index) == frame.transparent {
                        continue;
                    }
                    let i = usize::from(index) * 3;
                    let rgb = pal.get(i..i + 3)?;
                    let dst = (y * dw + x) * 4;
                    canvas[dst..dst + 4].copy_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
                }
            }
            let delay = if frame.delay < 2 {
                100
            } else {
                u32::from(frame.delay) * 10
            };
            let raw = RawPremulBitmap {
                width: dw as u32,
                height: dh as u32,
                pbgra: canvas.clone(),
            };
            if !display((raw, w as u32, h as u32), delay) {
                return Some(());
            }
            frames += 1;
            if let Some(previous) = saved {
                canvas = previous;
            } else if frame.dispose == DisposalMethod::Background {
                for y in ys {
                    canvas[(y * dw + xs.start) * 4..(y * dw + xs.end) * 4].fill(0);
                }
            }
        }
        if frames < 2 || matches!(decoder.repeat(),Repeat::Finite(n) if repeats>=u32::from(n)) {
            return Some(());
        }
        drop(decoder);
        repeats = repeats.saturating_add(1);
        input.rewind().ok()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{borrow::Cow, io::Cursor};
    fn example(repeat: Repeat) -> Vec<u8> {
        let mut data = vec![];
        {
            let mut enc =
                gif::Encoder::new(&mut data, 3, 1, &[0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255])
                    .unwrap();
            enc.set_repeat(repeat).unwrap();
            for (left, indices, dispose, delay) in [
                (0, vec![1, 1, 1], DisposalMethod::Keep, 5),
                (1, vec![2, 0], DisposalMethod::Previous, 12),
                (2, vec![3], DisposalMethod::Background, 0),
                (0, vec![2], DisposalMethod::Keep, 3),
            ] {
                enc.write_frame(&gif::Frame {
                    width: indices.len() as u16,
                    height: 1,
                    left,
                    dispose,
                    delay,
                    transparent: Some(0),
                    buffer: Cow::Owned(indices),
                    ..Default::default()
                })
                .unwrap();
            }
        }
        data
    }
    #[test]
    fn timing_transparency_disposal_and_loops() {
        let mut frames = vec![];
        play(
            Cursor::new(example(Repeat::Finite(1))),
            |(raw, _, _), delay| {
                frames.push((raw.pbgra, delay));
                true
            },
        )
        .unwrap();
        assert_eq!(frames.len(), 8);
        assert_eq!(frames[..4], frames[4..]);
        assert_eq!(
            frames[1],
            (vec![0, 0, 255, 255, 0, 255, 0, 255, 0, 0, 255, 255], 120)
        );
        assert_eq!(
            frames[2],
            (vec![0, 0, 255, 255, 0, 0, 255, 255, 255, 0, 0, 255], 100)
        );
        assert_eq!(
            frames[3],
            (vec![0, 255, 0, 255, 0, 0, 255, 255, 0, 0, 0, 0], 30)
        );
    }
    #[test]
    fn infinite_loop_can_be_cancelled() {
        let mut n = 0;
        play(Cursor::new(example(Repeat::Infinite)), |_, _| {
            n += 1;
            n < 9
        })
        .unwrap();
        assert_eq!(n, 9);
        assert!(play(Cursor::new(b"invalid"), |_, _| true).is_none());
    }
}
