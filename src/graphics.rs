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
