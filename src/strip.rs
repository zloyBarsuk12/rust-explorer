//! A reusable top-down BGRA band shared by the software painting paths.
use windows::core::{Error, Result};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::{E_FAIL, HWND};
use windows::Win32::Graphics::{Direct2D::*, Gdi::*, Imaging::*};
use windows::Win32::System::Com::*;

pub(crate) struct WindowDc(HWND, pub HDC);
impl WindowDc {
    pub fn new(hwnd: HWND) -> Result<Self> {
        let dc = unsafe { GetDC(hwnd) };
        if dc.is_invalid() {
            return Err(Error::from_win32());
        }
        Ok(Self(hwnd, dc))
    }
}
impl Drop for WindowDc {
    fn drop(&mut self) {
        unsafe {
            ReleaseDC(self.0, self.1);
        }
    }
}

pub(crate) struct Strip {
    pixels: IWICBitmap,
    pub width: u32,
    pub height: u32,
}

impl Strip {
    pub fn new(
        factory: &ID2D1Factory,
        props: &D2D1_RENDER_TARGET_PROPERTIES,
        width: u32,
        height: u32,
    ) -> Result<(Self, ID2D1RenderTarget)> {
        if width == 0
            || height == 0
            || width
                .checked_mul(height)
                .and_then(|n| n.checked_mul(4))
                .is_none()
        {
            return Err(E_FAIL.into());
        }
        unsafe {
            let wic: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let pixels = wic.CreateBitmap(
                width,
                height,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnLoad,
            )?;
            let rt = factory.CreateWicBitmapRenderTarget(&pixels, props)?;
            Ok((
                Self {
                    pixels,
                    width,
                    height,
                },
                rt,
            ))
        }
    }

    pub fn position(rt: &ID2D1RenderTarget, top: f32) {
        unsafe {
            rt.SetTransform(&Matrix3x2 {
                M11: 1.,
                M22: 1.,
                M32: -top,
                ..Default::default()
            });
        }
    }

    // The address is valid only until the WIC lock is released. Require a
    // packed stride because the GDI header describes exactly width * 4 bytes.
    fn with_pixels(
        &self,
        flags: WICBitmapLockFlags,
        f: impl FnOnce(*mut u8, usize) -> Result<()>,
    ) -> Result<()> {
        unsafe {
            let lock = self.pixels.Lock(std::ptr::null(), flags.0 as u32)?;
            let mut size = 0;
            let mut ptr = std::ptr::null_mut();
            lock.GetDataPointer(&mut size, &mut ptr)?;
            let len = self.width * self.height * 4;
            if ptr.is_null() || size < len || lock.GetStride()? != self.width * 4 {
                return Err(E_FAIL.into());
            }
            f(ptr, len as usize)
        }
    }

    pub fn fill_band(&self, rows: u32, fill: impl FnOnce(&mut [u8])) -> Result<()> {
        let used = self.width as usize * 4 * rows.min(self.height) as usize;
        self.with_pixels(WICBitmapLockWrite, |ptr, len| {
            // The lock owns this packed bitmap for the duration of the callback.
            let dst = unsafe { std::slice::from_raw_parts_mut(ptr, len) };
            fill(&mut dst[..used]);
            dst[used..].fill(0);
            Ok(())
        })
    }

    pub fn background(&self, bgra: &[u8], y: u32, rows: u32) -> Result<()> {
        let stride = self.width as usize * 4;
        let start = (y as usize)
            .checked_mul(stride)
            .ok_or(Error::from(E_FAIL))?;
        let source = bgra
            .get(start..)
            .and_then(|s| s.get(..stride * rows.min(self.height) as usize))
            .ok_or(Error::from(E_FAIL))?;
        self.with_pixels(WICBitmapLockWrite, |ptr, len| {
            unsafe {
                std::ptr::copy_nonoverlapping(source.as_ptr(), ptr, source.len());
                std::ptr::write_bytes(ptr.add(source.len()), 0, len - source.len());
            }
            Ok(())
        })
    }

    pub fn read_rows(&self, out: &mut [u8]) -> Result<()> {
        self.with_pixels(WICBitmapLockRead, |ptr, len| {
            if out.len() > len {
                return Err(E_FAIL.into());
            }
            unsafe {
                std::ptr::copy_nonoverlapping(ptr, out.as_mut_ptr(), out.len());
            }
            Ok(())
        })
    }

    pub fn present(&self, dc: HDC, y: u32, rows: u32) -> Result<()> {
        let rows = rows.min(self.height);
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = self.width as i32;
        info.bmiHeader.biHeight = -(rows as i32);
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        self.with_pixels(WICBitmapLockRead, |ptr, _| {
            let n = unsafe {
                SetDIBitsToDevice(
                    dc,
                    0,
                    y as i32,
                    self.width,
                    rows,
                    0,
                    0,
                    0,
                    rows,
                    ptr.cast(),
                    &info,
                    DIB_RGB_COLORS,
                )
            };
            // Zero is also returned for a fully clipped (occluded) band.
            if n == -1 {
                return Err(E_FAIL.into());
            }
            Ok(())
        })
    }
}
