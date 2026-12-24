//! Keep the shell's regular HWND surfaces off the 3D driver. The existing
//! Direct2D drawing commands, alpha mode, DPI and DWM backdrops stay the same.
use windows::core::Result;
use windows::Win32::Graphics::Direct2D::*;

pub(crate) fn hwnd_target(
    factory: &ID2D1Factory,
    original: &D2D1_RENDER_TARGET_PROPERTIES,
    hwnd: &D2D1_HWND_RENDER_TARGET_PROPERTIES,
) -> Result<ID2D1HwndRenderTarget> {
    static AUTO: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let auto =
        *AUTO.get_or_init(|| std::env::var("RUST_EXPLORER_RENDERER").as_deref() == Ok("auto"));
    if !auto {
        let software = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            ..*original
        };
        if let Ok(target) = unsafe { factory.CreateHwndRenderTarget(&software, hwnd) } {
            return Ok(target);
        }
    }
    unsafe { factory.CreateHwndRenderTarget(original, hwnd) }
}

/// Share Direct2D caches across active file and settings windows, without
/// letting the permanent taskbar keep them resident during idle periods.
pub(crate) fn frame_factory() -> Result<std::rc::Rc<ID2D1Factory>> {
    use std::rc::{Rc, Weak};
    thread_local! {
        static FRAME: std::cell::RefCell<Weak<ID2D1Factory>> = const { std::cell::RefCell::new(Weak::new()) };
    }
    FRAME.with(|slot| {
        if let Some(factory) = slot.borrow().upgrade() {
            return Ok(factory);
        }
        let factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let factory = Rc::new(factory);
        *slot.borrow_mut() = Rc::downgrade(&factory);
        Ok(factory)
    })
}

#[test]
fn frame_cache_lives_only_until_last_surface_is_released() {
    let a = frame_factory().unwrap();
    let b = frame_factory().unwrap();
    assert!(std::rc::Rc::ptr_eq(&a, &b));
    let weak = std::rc::Rc::downgrade(&a);
    drop(a);
    drop(b);
    assert!(weak.upgrade().is_none());
}

/// A single-threaded Direct2D factory is reusable within one UI thread.
/// Each HWND still owns its own target, brushes and bitmaps. Keep the
/// file manager's factory separate: its large buffers must die on hide.
pub(crate) fn shell_factory() -> Result<ID2D1Factory> {
    thread_local! {
        static FACTORY: std::cell::OnceCell<ID2D1Factory> = const { std::cell::OnceCell::new() };
    }
    FACTORY.with(|slot| {
        if let Some(factory) = slot.get() {
            return Ok(factory.clone());
        }
        let factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let _ = slot.set(factory.clone());
        Ok(factory)
    })
}

#[test]
fn shell_windows_reuse_the_factory_on_the_ui_thread() {
    use windows::core::Interface;
    let first = shell_factory().unwrap();
    let second = shell_factory().unwrap();
    assert_eq!(first.as_raw(), second.as_raw());
}

/// Small always-visible shell windows need only one backing bitmap.
/// Keep the HWND renderer available if the display cannot present a DIB.
#[derive(Default)]
pub(crate) struct ShellBuffer {
    pixels: Option<crate::strip::Strip>,
    use_hwnd: bool,
}

impl ShellBuffer {
    pub fn clear(&mut self) {
        self.pixels = None;
    }

    pub fn create(
        &mut self,
        factory: &ID2D1Factory,
        props: &D2D1_RENDER_TARGET_PROPERTIES,
        hwnd: &D2D1_HWND_RENDER_TARGET_PROPERTIES,
    ) -> Result<ID2D1RenderTarget> {
        use windows::core::Interface;
        self.clear();
        if !self.use_hwnd && std::env::var("RUST_EXPLORER_RENDERER").as_deref() != Ok("auto") {
            if let Ok((pixels, target)) = crate::strip::Strip::new(
                factory,
                props,
                hwnd.pixelSize.width,
                hwnd.pixelSize.height,
            ) {
                self.pixels = Some(pixels);
                return Ok(target);
            }
        }
        hwnd_target(factory, props, hwnd)?.cast()
    }

    pub fn present(&mut self, hwnd: windows::Win32::Foundation::HWND) -> Result<()> {
        let Some(pixels) = &self.pixels else {
            return Ok(());
        };
        let result =
            crate::strip::WindowDc::new(hwnd).and_then(|dc| pixels.present(dc.1, 0, pixels.height));
        if result.is_err() {
            self.use_hwnd = true;
        }
        result
    }
}

#[test]
fn shell_bitmap_releases_and_recreates_at_new_size() -> Result<()> {
    use windows::Win32::Graphics::Direct2D::Common::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    if std::env::var("RUST_EXPLORER_RENDERER").as_deref() == Ok("auto") {
        return Ok(());
    }
    let _apartment = crate::shot::ImagingApartment::enter();
    let factory = shell_factory()?;
    let mut buffer = ShellBuffer::default();
    let props = D2D1_RENDER_TARGET_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 120.,
        dpiY: 120.,
        ..Default::default()
    };
    for width in [5120, 232] {
        let target = buffer.create(
            &factory,
            &props,
            &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                pixelSize: D2D_SIZE_U { width, height: 52 },
                ..Default::default()
            },
        )?;
        unsafe {
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F {
                r: 1.,
                g: 0.,
                b: 0.,
                a: 1.,
            }));
            target.EndDraw(None, None)?;
        }
        let pixels = buffer.pixels.as_ref().unwrap();
        assert_eq!(pixels.width, width);
        let mut sample = [0; 4];
        pixels.read_rows(&mut sample)?;
        assert_eq!(sample, [0, 0, 255, 255]);
        drop(target);
        buffer.clear();
        assert!(buffer.pixels.is_none());
    }
    Ok(())
}
#[cfg(test)]
impl ShellBuffer {
    pub(crate) fn snapshot_clock(&self) -> Result<()> {
        let Some(dir) = std::env::var_os("RUST_WIDGET_PREVIEW") else { return Ok(()) };
        let p = self.pixels.as_ref().unwrap();
        let mut bytes = vec![0; (p.width * p.height * 4) as usize];
        p.read_rows(&mut bytes)?;
        let r = p.width as f32 * 0.5;
        for (i,pixel) in bytes.chunks_exact_mut(4).enumerate() {
            let x=(i as u32%p.width) as f32+0.5-r;
            let y=(i as u32/p.width) as f32+0.5-r;
            if x*x+y*y <= r*r { pixel[3]=255; } else { pixel.fill(0); }
        }
        crate::shot::capture::CapturedImage{width:p.width,height:p.height,bgra:bytes.into()}.save_png(&std::path::Path::new(&dir).join("clock.png"))
    }
}
