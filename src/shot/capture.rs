use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA,
    IWICBitmapFrameEncode, IWICImagingFactory, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_WHEEL, MOUSEINPUT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SetCursorPos, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN,
};

const CF_DIB: u32 = 8;

#[derive(Clone)]
pub struct CapturedImage {
    pub width: u32,
    pub height: u32,
    /// Top-down 32-bit BGRA pixels (stride = width * 4).
    pub bgra: Vec<u8>,
}

impl CapturedImage {
    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> Self {
        let x0 = x.min(self.width.saturating_sub(1));
        let y0 = y.min(self.height.saturating_sub(1));
        let cw = w.min(self.width.saturating_sub(x0)).max(1);
        let ch = h.min(self.height.saturating_sub(y0)).max(1);
        let mut out = vec![0u8; (cw * ch * 4) as usize];
        let src_stride = (self.width * 4) as usize;
        let dst_stride = (cw * 4) as usize;
        for row in 0..ch as usize {
            let s_off = (y0 as usize + row) * src_stride + (x0 as usize * 4);
            let d_off = row * dst_stride;
            out[d_off..d_off + dst_stride]
                .copy_from_slice(&self.bgra[s_off..s_off + dst_stride]);
        }
        Self { width: cw, height: ch, bgra: out }
    }

    /// Applies real mosaic pixelation to a rectangle (e.g. hiding passwords & personal data).
    pub fn pixelate_rect(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, block: u32) {
        let b = block.max(4);
        let lx = x0.min(x1).min(self.width);
        let rx = x0.max(x1).min(self.width);
        let ty = y0.min(y1).min(self.height);
        let by = y0.max(y1).min(self.height);
        let w = self.width as usize;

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
                        sb += self.bgra[off] as u64;
                        sg += self.bgra[off + 1] as u64;
                        sr += self.bgra[off + 2] as u64;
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
                            self.bgra[off] = ab;
                            self.bgra[off + 1] = ag;
                            self.bgra[off + 2] = ar;
                            self.bgra[off + 3] = 255;
                        }
                    }
                }
                x = x_end;
            }
            y = y_end;
        }
    }

    /// Copies the image to the Windows Clipboard (`CF_DIB`) so Ctrl+V works in every app.
    pub fn copy_to_clipboard(&self) -> bool {
        if self.width == 0 || self.height == 0 {
            return false;
        }
        let hdr_sz = std::mem::size_of::<BITMAPINFOHEADER>();
        let stride = (self.width * 4) as usize;
        let pix_sz = stride * self.height as usize;
        let total = hdr_sz + pix_sz;

        unsafe {
            let mut opened = false;
            for _ in 0..15 {
                if OpenClipboard(None).is_ok() {
                    opened = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            if !opened {
                return false;
            }
            let _ = EmptyClipboard();
            let ok = (|| -> Option<()> {
                let hmem = GlobalAlloc(GMEM_MOVEABLE, total).ok()?;
                let ptr = GlobalLock(hmem) as *mut u8;
                if ptr.is_null() {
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
                // Flip top-down -> bottom-up for universal CF_DIB compatibility
                let dst_pix = ptr.add(hdr_sz);
                for row in 0..self.height as usize {
                    let src_row = (self.height as usize - 1 - row) * stride;
                    std::ptr::copy_nonoverlapping(
                        self.bgra.as_ptr().add(src_row),
                        dst_pix.add(row * stride),
                        stride,
                    );
                }
                let _ = GlobalUnlock(hmem);
                let _ = SetClipboardData(CF_DIB, HANDLE(hmem.0));
                Some(())
            })()
            .is_some();
            let _ = CloseClipboard();
            ok
        }
    }

    /// Saves a compressed PNG file using native Windows Imaging Component (WIC).
    pub fn save_png(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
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
        if BitBlt(hdc_mem, 0, 0, w, h, hdc_screen, x, y, SRCCOPY | CAPTUREBLT).is_err() {
            // Fallback without CAPTUREBLT if DWM / RDP / mixed-DPI rejects layered BitBlt
            let _ = BitBlt(hdc_mem, 0, 0, w, h, hdc_screen, x, y, SRCCOPY);
        }
        SelectObject(hdc_mem, old);

        let len = (w as usize) * (h as usize) * 4;
        let mut bgra = vec![0u8; len];
        std::ptr::copy_nonoverlapping(bits_ptr as *const u8, bgra.as_mut_ptr(), len);
        // Ensure opaque alpha = 255
        for px in bgra.chunks_exact_mut(4) {
            px[3] = 255;
        }

        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(None, hdc_screen);

        Some(CapturedImage {
            width: w as u32,
            height: h as u32,
            bgra,
        })
    }
}

/// Captures the entire virtual desktop across all monitors. Returns `(virt_x, virt_y, image)`.
pub fn capture_virtual_screen() -> Option<(i32, i32, CapturedImage)> {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        let img = capture_rect(vx, vy, vw, vh)?;
        Some((vx, vy, img))
    }
}

/// Returns `%USERPROFILE%\Pictures\RustShot` (the screenshot library root).
pub fn shot_library_root() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\"));
    home.join("Pictures").join("RustShot")
}

/// Returns a dated path like `%USERPROFILE%\Pictures\RustShot\2026-12-08\shot_154512.png`.
pub fn next_shot_path(prefix: &str, ext: &str) -> PathBuf {
    let st = unsafe { GetLocalTime() };
    let day = format!("{:04}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay);
    let name = format!("{}_{:02}{:02}{:02}.{}", prefix, st.wHour, st.wMinute, st.wSecond, ext);
    shot_library_root().join(day).join(name)
}

/// Captures a long scrolling screenshot of `rect` by scrolling down with mouse wheel and stitching frames.
pub fn capture_scrolling_region(rect: RECT) -> Option<CapturedImage> {
    let w = (rect.right - rect.left).max(1);
    let h = (rect.bottom - rect.top).max(1);
    let first = capture_rect(rect.left, rect.top, w, h)?;

    let mut stitched = first.bgra.clone();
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
        let Some(next) = capture_rect(rect.left, rect.top, w, h) else {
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

    Some(CapturedImage {
        width: w as u32,
        height: total_h,
        bgra: stitched,
    })
}

fn find_vertical_overlap(top: &CapturedImage, bot: &CapturedImage) -> u32 {
    let h = top.height.min(bot.height);
    if h < 24 {
        return 0;
    }
    let stride = (top.width * 4) as usize;
    let band = 8usize;
    let top_start_row = (top.height as usize).saturating_sub(band + 4);

    let mut best_row = 0u32;
    let mut best_diff = u64::MAX;

    // Sample every 8th pixel for super fast ~1ms matching
    for cand in 4..(h as usize).saturating_sub(band + 4) {
        let mut diff = 0u64;
        for b in 0..band {
            let r1 = (top_start_row + b) * stride;
            let r2 = (cand + b) * stride;
            let mut x = 16 * 4;
            while x + 4 < stride.saturating_sub(64) {
                diff += (top.bgra[r1 + x] as i32 - bot.bgra[r2 + x] as i32).unsigned_abs() as u64;
                diff += (top.bgra[r1 + x + 1] as i32 - bot.bgra[r2 + x + 1] as i32).unsigned_abs() as u64;
                diff += (top.bgra[r1 + x + 2] as i32 - bot.bgra[r2 + x + 2] as i32).unsigned_abs() as u64;
                x += 32;
            }
            if diff >= best_diff {
                break;
            }
        }
        if diff < best_diff {
            best_diff = diff;
            best_row = (cand + band + 4) as u32;
        }
    }
    best_row
}
