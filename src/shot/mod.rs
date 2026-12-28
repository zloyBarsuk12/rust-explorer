// Balance S_OK and S_FALSE, but leave an existing MTA alone.
pub(crate) struct ImagingApartment(bool, std::marker::PhantomData<*mut ()>);
impl ImagingApartment {
    pub(crate) fn enter() -> Self {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() }, std::marker::PhantomData)
    }
}
impl Drop for ImagingApartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

pub mod capture;
mod hdr;
pub mod editor;
pub mod ocr;
pub mod overlay;
pub mod pin;
pub mod recorder;
mod screen;

use windows::Win32::Foundation::HWND;

use self::capture::capture_virtual_screen;
use self::editor::open_shot_editor;
use self::overlay::{open_capture_overlay, OverlayMode};

/// Launches the full-screen region/window screenshot overlay (`PrintScreen`).
pub fn start_region_shot(main_hwnd: HWND) {
    open_capture_overlay(main_hwnd, OverlayMode::Screenshot);
}

/// Immediately captures the entire screen and opens it in the Vector Layer Editor (`Ctrl+PrintScreen`).
pub fn start_fullscreen_shot(main_hwnd: HWND) {
    if let Some((_, _, img)) = capture_virtual_screen() {
        open_shot_editor(img, main_hwnd);
    }
}

/// Launches the screen region selector for GIF / MP4 screen recording (`Win+Shift+R`).
pub fn start_record_overlay(main_hwnd: HWND) {
    open_capture_overlay(main_hwnd, OverlayMode::Record);
}
