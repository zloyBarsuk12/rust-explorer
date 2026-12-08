use std::ffi::c_void;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_C, VK_CONTROL, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::shot::capture::CapturedImage;

struct PinState {
    hwnd: HWND,
    img: CapturedImage,
    factory: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    bitmap: Option<ID2D1Bitmap>,
    border_brush: Option<ID2D1SolidColorBrush>,
    zoom: f32,
    width: u32,
    height: u32,
}

/// Opens a borderless Always-on-Top floating screenshot window (drag to move, wheel to zoom, Ctrl+C copy, Esc/DblClick/RMB close).
pub fn open_pinned_screenshot(img: CapturedImage, screen_x: i32, screen_y: i32) {
    let Ok(instance) = (unsafe { GetModuleHandleW(None) }) else {
        return;
    };
    let cls = w!("RustShotPinWindowClass");
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(pin_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_SIZEALL).unwrap_or_default(),
            lpszClassName: cls,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
    let Ok(factory) = (unsafe { D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }) else {
        return;
    };

    let w = img.width.clamp(60, 1400);
    let h = img.height.clamp(40, 900);
    let state = Box::new(PinState {
        hwnd: HWND::default(),
        img,
        factory,
        target: None,
        bitmap: None,
        border_brush: None,
        zoom: 1.0,
        width: w,
        height: h,
    });
    let ptr = Box::into_raw(state);

    let sw = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(800);
    let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(600);
    let px = screen_x.clamp(20, (sw - w as i32 - 20).max(20));
    let py = screen_y.clamp(20, (sh - h as i32 - 20).max(20));

    if let Ok(hwnd) = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cls,
            w!("Rust Shot — Закреплённый снимок"),
            WS_POPUP | WS_VISIBLE,
            px,
            py,
            w as i32,
            h as i32,
            None,
            None,
            instance,
            Some(ptr as *const c_void),
        )
    } {
        unsafe {
            let corner: u32 = 2; // DWMWCP_ROUND
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as *const c_void,
                4,
            );
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
    } else {
        unsafe {
            let _ = Box::from_raw(ptr);
        }
    }
}

impl PinState {
    fn ensure_target(&mut self) -> Result<()> {
        if self.target.is_none() {
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U { width: self.width.max(1), height: self.height.max(1) },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            let rt = unsafe { self.factory.CreateHwndRenderTarget(&rt_props, &hwnd_props)? };
            let base_rt: ID2D1RenderTarget = rt.cast()?;
            let bmp_props = D2D1_BITMAP_PROPERTIES {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                },
                dpiX: 96.0,
                dpiY: 96.0,
            };
            let bmp = unsafe {
                base_rt.CreateBitmap(
                    D2D_SIZE_U { width: self.img.width, height: self.img.height },
                    Some(self.img.bgra.as_ptr() as *const c_void),
                    self.img.width * 4,
                    &bmp_props,
                )?
            };
            let accent = D2D1_COLOR_F { r: 0.35, g: 0.65, b: 1.0, a: 0.92 };
            let brush = unsafe { base_rt.CreateSolidColorBrush(&accent, None)? };
            self.bitmap = Some(bmp);
            self.border_brush = Some(brush);
            self.target = Some(rt);
        }
        Ok(())
    }

    fn render(&mut self) -> Result<()> {
        self.ensure_target()?;
        let rt = self.target.as_ref().unwrap().clone();
        let bmp = self.bitmap.as_ref().unwrap().clone();
        let border = self.border_brush.as_ref().unwrap().clone();
        let w = self.width as f32;
        let h = self.height as f32;

        unsafe {
            rt.BeginDraw();
            rt.DrawBitmap(
                &bmp,
                Some(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
            rt.DrawRectangle(
                &D2D_RECT_F { left: 1.0, top: 1.0, right: w - 1.0, bottom: h - 1.0 },
                &border,
                2.0,
                None,
            );
            if rt.EndDraw(None, None).is_err() {
                self.target = None;
                self.bitmap = None;
            }
        }
        Ok(())
    }
}

unsafe extern "system" fn pin_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let ptr = cs.lpCreateParams as *mut PinState;
        (*ptr).hwnd = hwnd;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PinState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_NCHITTEST => LRESULT(HTCAPTION as isize), // Drag anywhere to move!
        WM_NCLBUTTONDBLCLK | WM_LBUTTONDBLCLK | WM_NCRBUTTONDOWN | WM_RBUTTONDOWN => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as f32;
            st.zoom = (st.zoom + if delta > 0.0 { 0.1 } else { -0.1 }).clamp(0.3, 3.0);
            let nw = ((st.img.width as f32) * st.zoom).round().clamp(60.0, 2200.0) as u32;
            let nh = ((st.img.height as f32) * st.zoom).round().clamp(40.0, 1400.0) as u32;
            st.width = nw;
            st.height = nh;
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, nw as i32, nh as i32, SWP_NOMOVE | SWP_NOACTIVATE);
            if let Some(ref rt) = st.target {
                let _ = rt.Resize(&D2D_SIZE_U { width: nw, height: nh });
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            if vk == VK_ESCAPE.0 {
                let _ = DestroyWindow(hwnd);
            } else if ctrl && vk == VK_C.0 {
                let _ = st.img.copy_to_clipboard();
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let _ = st.render();
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = Box::from_raw(ptr);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
