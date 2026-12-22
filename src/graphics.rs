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
        let factory: ID2D1Factory = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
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
