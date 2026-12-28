use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, HBITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA,
    IWICBitmapFrameEncode, IWICImagingFactory, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, GetHGlobalFromStream,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CLSCTX_INPROC_SERVER, STGC_DEFAULT,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_WHEEL, MOUSEINPUT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetCursorPos, GetSystemMetrics, GetWindowLongW, GetWindowRect,
    IsIconic, IsWindowVisible, SetCursorPos, GWL_EXSTYLE, SM_CXSCREEN, SM_CXVIRTUALSCREEN,
    SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WS_EX_APPWINDOW,
    WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

const CF_DIB: u32 = 8;

/// Decorative presentation frames & drop-shadow presets ported from Шот v1.2.0.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum FramePreset {
    #[default]
    None,
    Shadow,
    Ocean,
    Mint,
    Sunset,
    Graphite,
}

impl FramePreset {
    pub fn next(self) -> Self {
        match self {
            Self::None => Self::Shadow,
            Self::Shadow => Self::Ocean,
            Self::Ocean => Self::Mint,
            Self::Mint => Self::Sunset,
            Self::Sunset => Self::Graphite,
            Self::Graphite => Self::None,
        }
    }

    pub fn short_btn(self) -> &'static str {
        match self {
            Self::None => "▣ Фон",
            Self::Shadow => "▣ Тень",
            Self::Ocean => "▣ Океан",
            Self::Mint => "▣ Мята",
            Self::Sunset => "▣ Закат",
            Self::Graphite => "▣ Графит",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "Без рамки",
            Self::Shadow => "Мягкая тень (PNG с прозрачностью)",
            Self::Ocean => "Градиент Океан + тень",
            Self::Mint => "Градиент Мята + тень",
            Self::Sunset => "Градиент Закат + тень",
            Self::Graphite => "Студийный Графит + тень",
        }
    }

    fn gradient_stops(self) -> Option<((f32, f32, f32), (f32, f32, f32))> {
        match self {
            Self::None | Self::Shadow => None,
            Self::Ocean => Some(((24.0, 158.0, 224.0), (18.0, 46.0, 118.0))),
            Self::Mint => Some(((16.0, 148.0, 132.0), (56.0, 224.0, 148.0))),
            Self::Sunset => Some(((246.0, 82.0, 98.0), (252.0, 156.0, 76.0))),
            Self::Graphite => Some(((30.0, 34.0, 44.0), (58.0, 66.0, 84.0))),
        }
    }
}

#[inline]
fn sd_round_rect(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hx - r);
    let qy = (py - cy).abs() - (hy - r);
    let out_d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let in_d = qx.max(qy).min(0.0);
    out_d + in_d - r
}

pub fn format_hex_rgb(r: u8, g: u8, b: u8) -> String {
    format!("#{:02X}{:02X}{:02X}", r, g, b)
}

pub fn format_css_rgb(r: u8, g: u8, b: u8) -> String {
    format!("rgb({}, {}, {})", r, g, b)
}

#[derive(Clone)]
pub struct CapturedImage {
    pub width: u32,
    pub height: u32,
    /// Top-down 32-bit BGRA pixels (stride = width * 4).
    pub bgra: std::sync::Arc<Vec<u8>>,
}

impl CapturedImage {
    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> Self {
        let needed = (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(4);
        if self.width == 0 || self.height == 0 || self.bgra.len() < needed {
            return Self {
                width: 1,
                height: 1,
                bgra: vec![0, 0, 0, 255].into(),
            };
        }
        let x0 = x.min(self.width.saturating_sub(1));
        let y0 = y.min(self.height.saturating_sub(1));
        let cw = w.min(self.width.saturating_sub(x0)).max(1);
        let ch = h.min(self.height.saturating_sub(y0)).max(1);
        if cw == self.width && ch == self.height {
            return self.clone();
        }
        let mut out = vec![0u8; (cw * ch * 4) as usize];
        let src_stride = (self.width * 4) as usize;
        let dst_stride = (cw * 4) as usize;
        for row in 0..ch as usize {
            let s_off = (y0 as usize + row) * src_stride + (x0 as usize * 4);
            let d_off = row * dst_stride;
            out[d_off..d_off + dst_stride].copy_from_slice(&self.bgra[s_off..s_off + dst_stride]);
        }
        Self {
            width: cw,
            height: ch,
            bgra: out.into(),
        }
    }

    /// Applies real mosaic pixelation to a rectangle (e.g. hiding passwords & personal data).
    pub fn pixelate_rect(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, block: u32) {
        let b = block.max(4);
        let lx = x0.min(x1).min(self.width);
        let rx = x0.max(x1).min(self.width);
        let ty = y0.min(y1).min(self.height);
        let by = y0.max(y1).min(self.height);
        let w = self.width as usize;

        let pixels = std::sync::Arc::make_mut(&mut self.bgra);
        let mut y = ty;
        while y < by {
            let y_end = (y + b).min(by);
            let mut x = lx;
            while x < rx {
                let x_end = (x + b).min(rx);
                let mut sb = 0u64;
                let mut sg = 0u64;
                let mut sr = 0u64;
                let mut cnt = 0u64;
                for yy in y..y_end {
                    let row = yy as usize * w;
                    for xx in x..x_end {
                        let off = (row + xx as usize) * 4;
                        sb += pixels[off] as u64;
                        sg += pixels[off + 1] as u64;
                        sr += pixels[off + 2] as u64;
                        cnt += 1;
                    }
                }
                if cnt > 0 {
                    let ab = (sb / cnt) as u8;
                    let ag = (sg / cnt) as u8;
                    let ar = (sr / cnt) as u8;
                    for yy in y..y_end {
                        let row = yy as usize * w;
                        for xx in x..x_end {
                            let off = (row + xx as usize) * 4;
                            pixels[off] = ab;
                            pixels[off + 1] = ag;
                            pixels[off + 2] = ar;
                            pixels[off + 3] = 255;
                        }
                    }
                }
                x = x_end;
            }
            y = y_end;
        }
    }

    /// Samples `(R, G, B)` at `(x, y)`, clamping safely to image bounds.
    pub fn pixel_rgb(&self, x: u32, y: u32) -> (u8, u8, u8) {
        if self.width == 0 || self.height == 0 || self.bgra.len() < 4 {
            return (0, 0, 0);
        }
        let cx = x.min(self.width - 1) as usize;
        let cy = y.min(self.height - 1) as usize;
        let off = (cy * self.width as usize + cx) * 4;
        if off + 2 < self.bgra.len() {
            (self.bgra[off + 2], self.bgra[off + 1], self.bgra[off])
        } else {
            (0, 0, 0)
        }
    }

    /// Renders a decorative card frame (rounded corners + analytical Gaussian drop shadow +
    /// transparent or gradient backdrop). Returns `(framed_image, has_transparent_alpha)`.
    pub fn apply_frame_preset(&self, preset: FramePreset) -> (Self, bool) {
        if preset == FramePreset::None || self.width == 0 || self.height == 0 {
            return (self.clone(), false);
        }
        let short_side = self.width.min(self.height);
        let pad = (short_side / 9).clamp(26, 48);
        let pad_x = pad;
        let pad_top = pad.saturating_sub(4);
        let pad_bot = pad + 6;
        let out_w = self.width + pad_x * 2;
        let out_h = self.height + pad_top + pad_bot;
        let mut out = vec![0u8; (out_w * out_h * 4) as usize];

        let iw = self.width as f32;
        let ih = self.height as f32;
        let hx = iw * 0.5;
        let hy = ih * 0.5;
        let cx = pad_x as f32 + hx;
        let cy = pad_top as f32 + hy;
        let radius = 10.0f32.min(short_side as f32 * 0.22).max(2.0);
        let r_guard = radius.ceil() as u32 + 2;

        let stops = preset.gradient_stops();
        let has_alpha = stops.is_none();
        let inv_diag = 1.0 / ((out_w as f32 + out_h as f32).max(1.0));
        let inv_2sigma2 = 1.0 / (2.0 * 13.5 * 13.5);

        let fast_x0 = pad_x + r_guard;
        let fast_x1 = (pad_x + self.width).saturating_sub(r_guard);
        let fast_y0 = pad_top + r_guard;
        let fast_y1 = (pad_top + self.height).saturating_sub(r_guard);

        for y in 0..out_h {
            let py = y as f32 + 0.5;
            let row_off = (y * out_w * 4) as usize;
            let in_fast_y = fast_x1 > fast_x0 && y >= fast_y0 && y < fast_y1;

            let mut x = 0u32;
            while x < out_w {
                if in_fast_y && x == fast_x0 {
                    // Fast memcpy across flat interior row!
                    let span = (fast_x1 - fast_x0) as usize * 4;
                    let sy = (y - pad_top) as usize;
                    let sx = (fast_x0 - pad_x) as usize;
                    let s_off = (sy * self.width as usize + sx) * 4;
                    let d_off = row_off + (fast_x0 as usize * 4);
                    out[d_off..d_off + span].copy_from_slice(&self.bgra[s_off..s_off + span]);
                    x = fast_x1;
                    continue;
                }

                let px = x as f32 + 0.5;
                let d_card = sd_round_rect(px, py, cx, cy, hx, hy, radius);
                let card_cov = (0.5 - d_card).clamp(0.0, 1.0);

                // Background + soft downward drop shadow (offset +6px Y)
                let (mut bg_r, mut bg_g, mut bg_b, mut bg_a) = if let Some((c0, c1)) = stops {
                    let t = ((px + py) * inv_diag).clamp(0.0, 1.0);
                    let r = c0.0 + (c1.0 - c0.0) * t;
                    let g = c0.1 + (c1.1 - c0.1) * t;
                    let b = c0.2 + (c1.2 - c0.2) * t;
                    (r, g, b, 1.0f32)
                } else {
                    (0.0f32, 0.0f32, 0.0f32, 0.0f32)
                };

                if card_cov < 1.0 {
                    let d_sh = sd_round_rect(px, py - 6.0, cx, cy, hx, hy, radius + 2.0).max(0.0);
                    let raw_sh = (0.44 * (-d_sh * d_sh * inv_2sigma2).exp()).clamp(0.0, 0.44);
                    // Smoothly zero out sub-1% tail before canvas edge so outer PNG border stays 100% transparent
                    let sh_a = if raw_sh < 0.008 { 0.0 } else { raw_sh };
                    if has_alpha {
                        bg_a = sh_a;
                    } else {
                        let keep = 1.0 - sh_a;
                        bg_r *= keep;
                        bg_g *= keep;
                        bg_b *= keep;
                    }
                }

                let d_off = row_off + (x as usize * 4);
                if card_cov <= 0.0 {
                    out[d_off] = bg_b.round().clamp(0.0, 255.0) as u8;
                    out[d_off + 1] = bg_g.round().clamp(0.0, 255.0) as u8;
                    out[d_off + 2] = bg_r.round().clamp(0.0, 255.0) as u8;
                    out[d_off + 3] = (bg_a * 255.0).round().clamp(0.0, 255.0) as u8;
                } else {
                    let sx = (x as i32 - pad_x as i32).clamp(0, self.width as i32 - 1) as u32;
                    let sy = (y as i32 - pad_top as i32).clamp(0, self.height as i32 - 1) as u32;
                    let s_off = ((sy * self.width + sx) * 4) as usize;
                    let mut sr = self.bgra[s_off + 2] as f32;
                    let mut sg = self.bgra[s_off + 1] as f32;
                    let mut sb = self.bgra[s_off] as f32;

                    // Subtle 1px inner glass rim highlight around rounded card edge
                    let rim = (1.0 - (d_card + 0.8).abs()).clamp(0.0, 1.0) * 0.16;
                    if rim > 0.0 {
                        sr = sr + (255.0 - sr) * rim;
                        sg = sg + (255.0 - sg) * rim;
                        sb = sb + (255.0 - sb) * rim;
                    }

                    if card_cov >= 0.999 {
                        out[d_off] = sb.round() as u8;
                        out[d_off + 1] = sg.round() as u8;
                        out[d_off + 2] = sr.round() as u8;
                        out[d_off + 3] = 255;
                    } else if has_alpha {
                        let out_a = card_cov + bg_a * (1.0 - card_cov);
                        if out_a > 0.001 {
                            let inv_a = 1.0 / out_a;
                            out[d_off] = ((sb * card_cov) * inv_a).round().clamp(0.0, 255.0) as u8;
                            out[d_off + 1] = ((sg * card_cov) * inv_a).round().clamp(0.0, 255.0) as u8;
                            out[d_off + 2] = ((sr * card_cov) * inv_a).round().clamp(0.0, 255.0) as u8;
                            out[d_off + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
                        }
                    } else {
                        let inv = 1.0 - card_cov;
                        out[d_off] = (sb * card_cov + bg_b * inv).round().clamp(0.0, 255.0) as u8;
                        out[d_off + 1] = (sg * card_cov + bg_g * inv).round().clamp(0.0, 255.0) as u8;
                        out[d_off + 2] = (sr * card_cov + bg_r * inv).round().clamp(0.0, 255.0) as u8;
                        out[d_off + 3] = 255;
                    }
                }
                x += 1;
            }
        }

        (
            Self {
                width: out_w,
                height: out_h,
                bgra: out.into(),
            },
            has_alpha,
        )
    }

    /// Encodes a compressed PNG directly into a moveable `HGLOBAL` in memory (zero temp files)
    /// so we can place native `"PNG"` clipboard data preserving full 8-bit alpha transparency.
    unsafe fn encode_png_hglobal(&self) -> Option<HGLOBAL> {
        let _apartment = super::ImagingApartment::enter();
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), false).ok()?;
        let ok = (|| -> Result<()> {
            let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let mut frame: Option<IWICBitmapFrameEncode> = None;
            encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
            let frame = frame.ok_or_else(|| Error::from(E_FAIL))?;
            frame.Initialize(None)?;
            frame.SetSize(self.width, self.height)?;
            let mut fmt = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&mut fmt)?;
            frame.WritePixels(self.height, self.width * 4, &self.bgra)?;
            frame.Commit()?;
            encoder.Commit()?;
            stream.Commit(STGC_DEFAULT)?;
            Ok(())
        })();
        let hglobal = GetHGlobalFromStream(&stream).ok();
        drop(stream);
        if ok.is_ok() {
            hglobal
        } else {
            if let Some(hg) = hglobal {
                let _ = GlobalFree(hg);
            }
            None
        }
    }

    /// Copies the image to the Windows Clipboard in BOTH `"PNG"` (preserving full alpha shadow
    /// transparency for Telegram, browsers, Discord, Word) AND `CF_DIB` (composited cleanly over
    /// white when `has_alpha` is true, for Paint and legacy Win32 apps).
    pub fn copy_to_clipboard(&self) -> bool {
        self.copy_to_clipboard_with_alpha(false)
    }

    pub fn copy_to_clipboard_with_alpha(&self, has_alpha: bool) -> bool {
        if self.width == 0 || self.height == 0 {
            return false;
        }
        let hdr_sz = std::mem::size_of::<BITMAPINFOHEADER>();
        let stride = (self.width * 4) as usize;
        let pix_sz = stride * self.height as usize;
        let total = hdr_sz + pix_sz;

        unsafe {
            // Encode in-memory PNG BEFORE opening the clipboard so clipboard lock time stays < 1ms
            let png_hglobal = self.encode_png_hglobal();

            let mut opened = false;
            for attempt in 0..28u64 {
                if OpenClipboard(None).is_ok() {
                    opened = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(12 + (attempt / 4) * 5));
            }
            if !opened {
                if let Some(hg) = png_hglobal {
                    let _ = GlobalFree(hg);
                }
                return false;
            }
            let _ = EmptyClipboard();

            // 1. Place registered "PNG" format first (preferred by Telegram, Chrome, Firefox, Word, Discord)
            let mut placed_any = false;
            if let Some(hg) = png_hglobal {
                let cf_png = RegisterClipboardFormatW(w!("PNG"));
                if cf_png != 0 && SetClipboardData(cf_png, HANDLE(hg.0)).is_ok() {
                    placed_any = true;
                } else {
                    let _ = GlobalFree(hg);
                }
            }

            // 2. Place universal CF_DIB (composited over crisp white when transparent alpha is present)
            let dib_ok = (|| -> Option<()> {
                let hmem = GlobalAlloc(GMEM_MOVEABLE, total).ok()?;
                let ptr = GlobalLock(hmem) as *mut u8;
                if ptr.is_null() {
                    let _ = GlobalFree(hmem);
                    return None;
                }
                let bih = BITMAPINFOHEADER {
                    biSize: hdr_sz as u32,
                    biWidth: self.width as i32,
                    biHeight: self.height as i32, // positive = bottom-up DIB (most compatible)
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    biSizeImage: pix_sz as u32,
                    ..Default::default()
                };
                std::ptr::copy_nonoverlapping(&bih as *const _ as *const u8, ptr, hdr_sz);
                let dst_pix = ptr.add(hdr_sz);
                for row in 0..self.height as usize {
                    let src_row = (self.height as usize - 1 - row) * stride;
                    let dst_row = row * stride;
                    if !has_alpha {
                        std::ptr::copy_nonoverlapping(
                            self.bgra.as_ptr().add(src_row),
                            dst_pix.add(dst_row),
                            stride,
                        );
                    } else {
                        for col in (0..stride).step_by(4) {
                            let b = self.bgra[src_row + col] as u32;
                            let g = self.bgra[src_row + col + 1] as u32;
                            let r = self.bgra[src_row + col + 2] as u32;
                            let a = self.bgra[src_row + col + 3] as u32;
                            let inv = 255 - a;
                            *dst_pix.add(dst_row + col) = ((b * a + 255 * inv + 127) / 255) as u8;
                            *dst_pix.add(dst_row + col + 1) = ((g * a + 255 * inv + 127) / 255) as u8;
                            *dst_pix.add(dst_row + col + 2) = ((r * a + 255 * inv + 127) / 255) as u8;
                            *dst_pix.add(dst_row + col + 3) = 255;
                        }
                    }
                }
                let _ = GlobalUnlock(hmem);
                if SetClipboardData(CF_DIB, HANDLE(hmem.0)).is_ok() {
                    Some(())
                } else {
                    let _ = GlobalFree(hmem);
                    None
                }
            })()
            .is_some();

            let _ = CloseClipboard();
            placed_any || dib_ok
        }
    }

    /// Saves a compressed PNG file using native Windows Imaging Component (WIC).
    pub fn save_png(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _apartment = super::ImagingApartment::enter();
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let stream = factory.CreateStream()?;
            // GENERIC_WRITE = 0x40000000
            stream.InitializeFromFilename(PCWSTR(wide.as_ptr()), 0x4000_0000)?;
            let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let mut frame: Option<IWICBitmapFrameEncode> = None;
            encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
            let frame = frame.ok_or_else(|| Error::from(E_FAIL))?;
            frame.Initialize(None)?;
            frame.SetSize(self.width, self.height)?;
            let mut fmt = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&mut fmt)?;
            frame.WritePixels(self.height, self.width * 4, &self.bgra)?;
            frame.Commit()?;
            encoder.Commit()?;
        }
        Ok(())
    }
}

pub fn capture_rect(x: i32, y: i32, w: i32, h: i32) -> Option<CapturedImage> {
    capture_image(x, y, w, h, false)
}

// A one-shot WGC session is appropriate for stills, not for each recorder frame.
fn capture_still(x: i32, y: i32, w: i32, h: i32) -> Option<CapturedImage> {
    capture_image(x, y, w, h, true)
}

fn capture_image(x: i32, y: i32, w: i32, h: i32, hdr: bool) -> Option<CapturedImage> {
    capture_with(x, y, w, h, hdr, |width, height, bytes| CapturedImage {
        width, height, bgra: bytes.to_vec().into(),
    })
}

fn capture_with<T>(x: i32, y: i32, w: i32, h: i32, hdr: bool, convert: impl FnOnce(u32,u32,&[u8])->T) -> Option<T> {
    let len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if len > isize::MAX as usize { return None; }
    if w <= 0 || h <= 0 {
        return None;
    }
    unsafe {
        let hdc_screen = GetDC(None);
        if hdc_screen.is_invalid() {
            return None;
        }
        let hdc_mem = CreateCompatibleDC(hdc_screen);
        if hdc_mem.is_invalid() {
            ReleaseDC(None, hdc_screen);
            return None;
        }
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w;
        bi.bmiHeader.biHeight = -h; // top-down
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = BI_RGB.0;

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(hdc_mem, &bi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) else {
            let _ = DeleteDC(hdc_mem);
            ReleaseDC(None, hdc_screen);
            return None;
        };
        if hbmp.is_invalid() || bits_ptr.is_null() {
            if !hbmp.is_invalid() {
                let _ = DeleteObject(hbmp);
            }
            let _ = DeleteDC(hdc_mem);
            ReleaseDC(None, hdc_screen);
            return None;
        }
        let old = SelectObject(hdc_mem, hbmp);
        let copied = !old.is_invalid() && (BitBlt(hdc_mem, 0, 0, w, h, hdc_screen, x, y, SRCCOPY | CAPTUREBLT).is_ok()
            || BitBlt(hdc_mem, 0, 0, w, h, hdc_screen, x, y, SRCCOPY).is_ok());
        let _ = windows::Win32::Graphics::Gdi::GdiFlush();
        if !old.is_invalid() { SelectObject(hdc_mem, old); }
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(None, hdc_screen);

        struct Dib(HBITMAP);
        impl Drop for Dib {
            fn drop(&mut self) { unsafe { let _ = DeleteObject(self.0); } }
        }
        let _dib = Dib(hbmp);
        if !copied { return None; }
        // The DIB is deselected and GDI has flushed its pending writes.
        // Consume its pixels directly, before dropping the bitmap.
        let bgra = std::slice::from_raw_parts_mut(bits_ptr.cast::<u8>(), len);
        for px in bgra.chunks_exact_mut(4) { px[3] = 255; }
        if hdr {
            // Keep GDI for SDR monitors, desktop gaps and unavailable capture sessions.
            let area = RECT { left: x, top: y, right: x.checked_add(w)?, bottom: y.checked_add(h)? };
            super::hdr::correct(area, bgra);
        }
        Some(convert(w as u32,h as u32,bgra))
    }
}

/// Enumerates visible top-level windows in Z-order (front-to-back) using `DWMWA_EXTENDED_FRAME_BOUNDS`
/// and `DWMWA_CLOAKED` filtering so hovering in the screenshot overlay highlights exact window bounds
/// and single-clicking selects the hovered window immediately (ported from Шот v1.2.0).
pub fn collect_visible_window_rects() -> Vec<RECT> {
    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return TRUE;
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if (ex & WS_EX_TRANSPARENT.0) != 0 && (ex & WS_EX_LAYERED.0) != 0 {
            return TRUE;
        }
        if (ex & WS_EX_TOOLWINDOW.0) != 0 && (ex & WS_EX_APPWINDOW.0) == 0 {
            return TRUE;
        }
        let mut cloaked: u32 = 0;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return TRUE;
        }

        let mut cbuf = [0u16; 64];
        let clen = GetClassNameW(hwnd, &mut cbuf);
        if clen > 0 {
            let cls = String::from_utf16_lossy(&cbuf[..clen as usize]);
            if matches!(
                cls.as_str(),
                "Progman"
                    | "WorkerW"
                    | "Shell_TrayWnd"
                    | "Shell_SecondaryTrayWnd"
                    | "RustShellTaskbarV3Class"
                    | "RustShotOverlayClass"
                    | "DummyDWMListenerWindow"
            ) {
                return TRUE;
            }
        }

        let mut rc = RECT::default();
        let got_dwm = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut _ as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok();
        if !got_dwm && GetWindowRect(hwnd, &mut rc).is_err() {
            return TRUE;
        }
        if (rc.right - rc.left) >= 32 && (rc.bottom - rc.top) >= 24 {
            let out = &mut *(lparam.0 as *mut Vec<RECT>);
            out.push(rc);
        }
        TRUE
    }

    let mut rects = Vec::with_capacity(32);
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut rects as *mut _ as isize));
    }
    rects
}

/// Captures the entire virtual desktop across all monitors. Returns `(virt_x, virt_y, image)`.
pub fn capture_virtual_screen() -> Option<(i32, i32, CapturedImage)> {
    virtual_with(capture_still)
}

pub(super) fn capture_overlay() -> Option<(i32,i32,super::screen::Screen)> {
    virtual_with(|x,y,w,h| capture_with(x,y,w,h,true,super::screen::Screen::new))
}

fn virtual_with<T>(capture: impl Fn(i32,i32,i32,i32)->Option<T>) -> Option<(i32,i32,T)> {
    unsafe {
        let mut vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let mut vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let mut vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let mut vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if vw <= 0 || vh <= 0 {
            vx = 0;
            vy = 0;
            vw = GetSystemMetrics(SM_CXSCREEN).max(800);
            vh = GetSystemMetrics(SM_CYSCREEN).max(600);
        }
        if let Some(img) = capture(vx, vy, vw, vh) {
            return Some((vx, vy, img));
        }
        // Fallback to primary monitor if multi-monitor virtual canvas failed mid-display-switch
        let pw = GetSystemMetrics(SM_CXSCREEN).max(800);
        let ph = GetSystemMetrics(SM_CYSCREEN).max(600);
        let img = capture(0, 0, pw, ph)?;
        Some((0, 0, img))
    }
}

/// Keep screenshots and recordings together under the user's Pictures folder.
pub fn shot_library_root() -> PathBuf {
    crate::known_folder::path(&windows::Win32::UI::Shell::FOLDERID_Pictures)
        .or_else(|| std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("Pictures")))
        .unwrap_or_else(std::env::temp_dir)
        .join("RustShot")
}

static SHOT_SEQ: AtomicU32 = AtomicU32::new(0);

/// Returns a unique dated path like `Pictures\RustShot\2026-12-08\shot_154512_340.png`
/// that never collides even when taking multiple screenshots per millisecond.
pub fn next_shot_path(prefix: &str, ext: &str) -> PathBuf {
    let st = unsafe { GetLocalTime() };
    let seq = SHOT_SEQ.fetch_add(1, Ordering::Relaxed) % 1000;
    let day_dir = shot_library_root().join(format!("{:04}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay));
    let base = format!(
        "{}_{:02}{:02}{:02}_{:03}",
        prefix, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    );
    let first = if seq == 0 {
        day_dir.join(format!("{base}.{ext}"))
    } else {
        day_dir.join(format!("{base}_{seq}.{ext}"))
    };
    if !first.exists() {
        return first;
    }
    for extra in 2..1000u32 {
        let cand = day_dir.join(format!("{base}_{seq}_{extra}.{ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    first
}

/// Captures a long scrolling screenshot of `rect` by scrolling down with mouse wheel and stitching frames.
pub fn capture_scrolling_region(rect: RECT) -> Option<CapturedImage> {
    let w = (rect.right - rect.left).max(1);
    let h = (rect.bottom - rect.top).max(1);
    let first = capture_still(rect.left, rect.top, w, h)?;

    let mut orig_pt = POINT::default();
    let had_orig_pt = unsafe { GetCursorPos(&mut orig_pt).is_ok() };

    let mut stitched = (*first.bgra).clone();
    let mut total_h = first.height;
    let stride = (first.width * 4) as usize;
    let mut prev = first;

    let cx = rect.left + w / 2;
    let cy = rect.top + h / 2;

    for _step in 0..7 {
        unsafe {
            let _ = SetCursorPos(cx, cy);
            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: (-360i32) as u32, // 3 wheel notches down
                        dwFlags: MOUSEEVENTF_WHEEL,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
        std::thread::sleep(Duration::from_millis(240));
        let Some(next) = capture_still(rect.left, rect.top, w, h) else {
            break;
        };
        if next.bgra == prev.bgra {
            break; // Reached bottom of scrollable area!
        }

        // Find overlap between bottom strip of `prev` and rows of `next`
        let overlap_h = find_vertical_overlap(&prev, &next);
        let new_rows_start = overlap_h.min(next.height);
        let new_rows = next.height.saturating_sub(new_rows_start);
        if new_rows < 8 {
            break;
        }
        let start_byte = (new_rows_start as usize) * stride;
        stitched.extend_from_slice(&next.bgra[start_byte..]);
        total_h += new_rows;
        prev = next;
        if total_h > 9000 {
            break;
        }
    }

    if had_orig_pt {
        unsafe {
            let _ = SetCursorPos(orig_pt.x, orig_pt.y);
        }
    }

    Some(CapturedImage {
        width: w as u32,
        height: total_h,
        bgra: stitched.into(),
    })
}

fn find_vertical_overlap(top: &CapturedImage, bot: &CapturedImage) -> u32 {
    let h = top.height.min(bot.height);
    if h < 24 || top.width == 0 || top.width != bot.width {
        return 0;
    }
    let stride = (top.width * 4) as usize;
    let margin = ((stride / 8) & !3).min(64);
    let x_start = margin;
    let x_end = stride.saturating_sub(margin).max(x_start + 4).min(stride);
    let band = 8usize;
    let top_start_row = (top.height as usize).saturating_sub(band + 4);

    let mut best_row = 0u32;
    let mut best_diff = u64::MAX;

    // Sample every 8th pixel for super fast ~1ms matching
    for cand in 4..(h as usize).saturating_sub(band + 4) {
        let mut diff = 0u64;
        let mut samples = 0u32;
        for b in 0..band {
            let r1 = (top_start_row + b) * stride;
            let r2 = (cand + b) * stride;
            let mut x = x_start;
            while x + 3 < x_end {
                diff += (top.bgra[r1 + x] as i32 - bot.bgra[r2 + x] as i32).unsigned_abs() as u64;
                diff += (top.bgra[r1 + x + 1] as i32 - bot.bgra[r2 + x + 1] as i32).unsigned_abs() as u64;
                diff += (top.bgra[r1 + x + 2] as i32 - bot.bgra[r2 + x + 2] as i32).unsigned_abs() as u64;
                samples += 1;
                x += 32;
            }
            if diff >= best_diff {
                break;
            }
        }
        if samples > 0 && diff < best_diff {
            best_diff = diff;
            best_row = (cand + band + 4) as u32;
        }
    }
    best_row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_eyedropper_and_frame_presets_render_cleanly() {
        let mut bgra = vec![0u8; 64 * 48 * 4];
        for px in bgra.chunks_exact_mut(4) {
            px[0] = 0xF4; // B = 244
            px[1] = 0x9D; // G = 157
            px[2] = 0x2A; // R = 42
            px[3] = 0xFF;
        }
        let img = CapturedImage {
            width: 64,
            height: 48,
            bgra: bgra.into(),
        };
        let mut edited = img.clone();
        assert!(std::sync::Arc::ptr_eq(&edited.bgra, &img.bgra));
        std::sync::Arc::make_mut(&mut edited.bgra)[0] = 0;
        assert_ne!(edited.bgra, img.bgra);
        let (r, g, b) = img.pixel_rgb(10, 10);
        assert_eq!((r, g, b), (0x2A, 0x9D, 0xF4));
        assert_eq!(format_hex_rgb(r, g, b), "#2A9DF4");
        assert_eq!(format_css_rgb(r, g, b), "rgb(42, 157, 244)");

        // Transparent drop-shadow preset keeps alpha=0 at outer corner and preserves center pixel
        let (shadow_img, has_alpha) = img.apply_frame_preset(FramePreset::Shadow);
        assert!(has_alpha);
        assert!(shadow_img.width > img.width && shadow_img.height > img.height);
        assert_eq!(shadow_img.bgra[3], 0); // top-left outer corner transparent
        assert_eq!(
            shadow_img.pixel_rgb(shadow_img.width / 2, shadow_img.height / 2),
            (0x2A, 0x9D, 0xF4)
        );

        // Gradient preset is opaque everywhere
        let (ocean_img, ocean_alpha) = img.apply_frame_preset(FramePreset::Ocean);
        assert!(!ocean_alpha);
        assert_eq!(ocean_img.bgra[3], 255);
        assert_eq!(
            ocean_img.pixel_rgb(ocean_img.width / 2, ocean_img.height / 2),
            (0x2A, 0x9D, 0xF4)
        );
    }

    #[test]
    fn full_crop_shares_pixels_until_an_edit() {
        let img = CapturedImage { width: 8, height: 7, bgra: vec![255; 224].into() };
        let mut crop = img.crop(0, 0, 8, 7);
        assert!(std::sync::Arc::ptr_eq(&img.bgra, &crop.bgra));
        std::sync::Arc::make_mut(&mut crop.bgra)[0] = 0;
        assert_eq!(img.bgra[0], 255);
        assert_eq!(img.crop(1, 0, 8, 7).width, 7);
    }

    #[test]
    fn crop_handles_empty_image_and_next_shot_path_is_unique() {
        let empty = CapturedImage {
            width: 0,
            height: 0,
            bgra: Vec::new().into(),
        };
        let cropped = empty.crop(0, 0, 10, 10);
        assert_eq!((cropped.width, cropped.height, cropped.bgra.len()), (1, 1, 4));

        let p1 = next_shot_path("shot", "png");
        let p2 = next_shot_path("shot", "png");
        assert_ne!(p1, p2);
    }
}
// Layer edits need no pixels. Swapping the affected area implements undo and redo
// without keeping a second copy of the rest of the virtual desktop.
#[derive(Clone)]
pub(super) enum PixelChange {
    Layers,
    Crop(CapturedImage),
    Region(u32, u32, CapturedImage),
}

impl PixelChange {
    pub fn region(img: &CapturedImage, x0: u32, y0: u32, x1: u32, y1: u32) -> Self {
        let (x, y) = (x0.min(x1), y0.min(y1));
        if x >= img.width || y >= img.height || x0 == x1 || y0 == y1 {
            return Self::Layers;
        }
        Self::Region(x, y, img.crop(x, y, x0.abs_diff(x1), y0.abs_diff(y1)))
    }

    pub fn swap(&mut self, img: &mut CapturedImage) {
        match self {
            Self::Layers => {}
            Self::Crop(old) => std::mem::swap(img, old),
            Self::Region(x, y, patch) => {
                let stride = img.width as usize * 4;
                let width = patch.width as usize * 4;
                let dst = std::sync::Arc::make_mut(&mut img.bgra);
                let src = std::sync::Arc::make_mut(&mut patch.bgra);
                for (i, row) in src.chunks_exact_mut(width).enumerate() {
                    let offset = (*y as usize + i) * stride + *x as usize * 4;
                    dst[offset..offset + width].swap_with_slice(row);
                }
            }
        }
    }
}

#[test]
fn blur_history_only_stores_changed_rect_and_round_trips() {
    let mut img = CapturedImage {
        width: 128,
        height: 64,
        bgra: (0..128 * 64 * 4).map(|i| i as u8).collect::<Vec<_>>().into(),
    };
    let before = img.clone();
    let mut change = PixelChange::region(&img, 34, 21, 10, 5);
    assert!(matches!(&change,PixelChange::Region(_,_,patch) if patch.bgra.len()==24*16*4));
    img.pixelate_rect(34, 21, 10, 5, 12);
    let after = img.clone();
    assert_ne!(before.bgra, after.bgra);
    change.swap(&mut img);
    assert_eq!(before.bgra, img.bgra);
    change.swap(&mut img);
    assert_eq!(after.bgra, img.bgra);
}
