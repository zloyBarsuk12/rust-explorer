pub mod capture;
pub mod editor;
pub mod ocr;
pub mod overlay;
pub mod pin;
pub mod recorder;

use windows::Win32::Foundation::HWND;

use self::capture::{capture_virtual_screen, shot_library_root};
use self::editor::open_shot_editor;
use self::overlay::{open_capture_overlay, OverlayMode};
use crate::window::navigate_from_taskbar;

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

/// Opens the `Pictures\RustShot` screenshot & recording library right inside Rust Explorer.
pub fn open_shot_library(main_hwnd: HWND) {
    let dir = shot_library_root();
    let _ = std::fs::create_dir_all(&dir);
    navigate_from_taskbar(main_hwnd, dir);
}
