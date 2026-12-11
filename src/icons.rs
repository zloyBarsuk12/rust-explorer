use std::ffi::c_void;
use windows::core::Interface;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::UI::WindowsAndMessaging::{DrawIconEx, DI_NORMAL, HICON};

/// Converts any Win32 HICON cleanly to a premultiplied Direct2D bitmap using DrawIconEx.
pub unsafe fn hicon_to_d2d_bitmap(
    target: &ID2D1HwndRenderTarget,
    hicon_val: isize,
) -> Option<ID2D1Bitmap> {
    hicon_to_d2d_bitmap_sized(target, hicon_val, 48)
}

/// Converts any Win32 HICON cleanly to a `size x size` premultiplied Direct2D bitmap for crisp Hi-DPI rendering.
pub unsafe fn hicon_to_d2d_bitmap_sized(
    target: &ID2D1HwndRenderTarget,
    hicon_val: isize,
    size: i32,
) -> Option<ID2D1Bitmap> {
    if hicon_val == 0 || size <= 0 {
        return None;
    }
    let hicon = HICON(hicon_val as *mut c_void);

    let mut bi = BITMAPINFO::default();
    bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = size;
    bi.bmiHeader.biHeight = -size; // top-down
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB.0;

    let mut bits_ptr: *mut c_void = std::ptr::null_mut();
    let hdc = CreateCompatibleDC(None);
    let hbmp = CreateDIBSection(hdc, &bi, DIB_RGB_COLORS, &mut bits_ptr, None, 0).ok()?;
    if hbmp.is_invalid() || bits_ptr.is_null() {
        let _ = DeleteDC(hdc);
        return None;
    }

    let old = SelectObject(hdc, hbmp);
    let byte_len = (size * size * 4) as usize;
    std::ptr::write_bytes(bits_ptr as *mut u8, 0, byte_len);

    let drawn = DrawIconEx(hdc, 0, 0, hicon, size, size, 0, None, DI_NORMAL);
    SelectObject(hdc, old);

    if drawn.is_err() {
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(hdc);
        return None;
    }

    let slice = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, byte_len);
    let mut has_alpha = false;
    for px in slice.chunks_exact(4) {
        if px[3] != 0 {
            has_alpha = true;
            break;
        }
    }

    for px in slice.chunks_exact_mut(4) {
        if !has_alpha {
            if px[0] != 0 || px[1] != 0 || px[2] != 0 {
                px[3] = 255;
            }
        } else {
            let a = px[3] as u16;
            if a < 255 {
                px[0] = ((px[0] as u16 * a) / 255) as u8;
                px[1] = ((px[1] as u16 * a) / 255) as u8;
                px[2] = ((px[2] as u16 * a) / 255) as u8;
            }
        }
    }

    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    let rt: ID2D1RenderTarget = target.cast().ok()?;
    let bmp = rt
        .CreateBitmap(
            D2D_SIZE_U { width: size as u32, height: size as u32 },
            Some(slice.as_ptr() as *const c_void),
            (size * 4) as u32,
            &props,
        )
        .ok();

    let _ = DeleteObject(hbmp);
    let _ = DeleteDC(hdc);
    bmp
}

/// Counts vivid red notification-badge pixels in the right half (`x >= 14`) of a 32×32 `HICON`
/// so apps like Bitrix24 Desktop that draw an unread circle onto their System Tray icon can be
/// compared against their clean base `.exe` icon (cached per `HICON` handle, <0.03ms).
pub unsafe fn count_hicon_badge_red_pixels(hicon_val: isize) -> usize {
    if hicon_val == 0 {
        return 0;
    }
    let size: i32 = 32;
    let hicon = HICON(hicon_val as *mut c_void);
    let mut bi = BITMAPINFO::default();
    bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = size;
    bi.bmiHeader.biHeight = -size;
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB.0;

    let mut bits_ptr: *mut c_void = std::ptr::null_mut();
    let hdc = CreateCompatibleDC(None);
    let Ok(hbmp) = CreateDIBSection(hdc, &bi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) else {
        let _ = DeleteDC(hdc);
        return 0;
    };
    if hbmp.is_invalid() || bits_ptr.is_null() {
        let _ = DeleteDC(hdc);
        return 0;
    }

    let old = SelectObject(hdc, hbmp);
    let byte_len = (size * size * 4) as usize;
    std::ptr::write_bytes(bits_ptr as *mut u8, 0, byte_len);
    let drawn = DrawIconEx(hdc, 0, 0, hicon, size, size, 0, None, DI_NORMAL);
    SelectObject(hdc, old);

    let mut red_cnt = 0usize;
    if drawn.is_ok() {
        let slice = std::slice::from_raw_parts(bits_ptr as *const u8, byte_len);
        let mut has_alpha = false;
        for px in slice.chunks_exact(4) {
            if px[3] != 0 {
                has_alpha = true;
                break;
            }
        }
        for y in 0..32usize {
            for x in 14..32usize {
                let off = (y * 32 + x) * 4;
                let b = slice[off];
                let g = slice[off + 1];
                let r = slice[off + 2];
                let a = if has_alpha { slice[off + 3] } else { 255 };
                if a >= 160 && r >= 195 && r >= g.saturating_add(90) && r >= b.saturating_add(85) {
                    red_cnt += 1;
                }
            }
        }
    }

    let _ = DeleteObject(hbmp);
    let _ = DeleteDC(hdc);
    red_cnt
}

/// Crisp two-tone Fluent-style vector folder icon.
pub fn draw_folder_icon(
    target: &ID2D1HwndRenderTarget,
    x: f32,
    y: f32,
    scale: f32,
    back_brush: &ID2D1SolidColorBrush,
    front_brush: &ID2D1SolidColorBrush,
) {
    let w = 20.0 * scale;
    let h = 16.0 * scale;
    unsafe {
        // Back tab
        target.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: x,
                    top: y,
                    right: x + w * 0.46,
                    bottom: y + h * 0.45,
                },
                radiusX: 2.2 * scale,
                radiusY: 2.2 * scale,
            },
            back_brush,
        );
        // Back body
        target.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: x,
                    top: y + h * 0.16,
                    right: x + w,
                    bottom: y + h,
                },
                radiusX: 2.8 * scale,
                radiusY: 2.8 * scale,
            },
            back_brush,
        );
        // Front flap
        target.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: x,
                    top: y + h * 0.30,
                    right: x + w,
                    bottom: y + h,
                },
                radiusX: 2.8 * scale,
                radiusY: 2.8 * scale,
            },
            front_brush,
        );
    }
}

/// Crisp styled file icon with accent stripe and inner document lines.
pub fn draw_file_icon(
    target: &ID2D1HwndRenderTarget,
    x: f32,
    y: f32,
    scale: f32,
    accent: &ID2D1SolidColorBrush,
    soft: &ID2D1SolidColorBrush,
    muted: &ID2D1SolidColorBrush,
) {
    let w = 15.0 * scale;
    let h = 18.0 * scale;
    let r = D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h };
    unsafe {
        target.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT { rect: r, radiusX: 2.8 * scale, radiusY: 2.8 * scale },
            soft,
        );
        target.DrawRoundedRectangle(
            &D2D1_ROUNDED_RECT { rect: r, radiusX: 2.8 * scale, radiusY: 2.8 * scale },
            accent,
            1.2 * scale,
            None,
        );
        for (idx, frac) in [0.72_f32, 0.72, 0.48].iter().enumerate() {
            let ly = y + (5.5 + idx as f32 * 3.6) * scale;
            target.DrawLine(
                D2D_POINT_2F { x: x + 3.0 * scale, y: ly },
                D2D_POINT_2F { x: x + 3.0 * scale + (w - 6.0 * scale) * frac, y: ly },
                muted,
                1.2 * scale,
                None,
            );
        }
    }
}

pub fn draw_gear_icon(target: &ID2D1HwndRenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
    unsafe {
        target.DrawEllipse(
            &D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: 4.5, radiusY: 4.5 },
            brush,
            1.5,
            None,
        );
        target.FillEllipse(
            &D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: 1.6, radiusY: 1.6 },
            brush,
        );
        for i in 0..8 {
            let ang = (i as f32) * std::f32::consts::FRAC_PI_4;
            let (s, c) = ang.sin_cos();
            target.DrawLine(
                D2D_POINT_2F { x: cx + c * 4.5, y: cy + s * 4.5 },
                D2D_POINT_2F { x: cx + c * 6.4, y: cy + s * 6.4 },
                brush,
                1.5,
                None,
            );
        }
    }
}

pub fn draw_search_icon(target: &ID2D1HwndRenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
    unsafe {
        target.DrawEllipse(
            &D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx - 1.2, y: cy - 1.2 }, radiusX: 4.4, radiusY: 4.4 },
            brush,
            1.5,
            None,
        );
        target.DrawLine(
            D2D_POINT_2F { x: cx + 2.1, y: cy + 2.1 },
            D2D_POINT_2F { x: cx + 5.5, y: cy + 5.5 },
            brush,
            1.6,
            None,
        );
    }
}

pub fn draw_drive_icon(target: &ID2D1HwndRenderTarget, x: f32, y: f32, brush: &ID2D1SolidColorBrush) {
    unsafe {
        target.DrawRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: x, top: y, right: x + 15.0, bottom: y + 10.0 },
                radiusX: 2.0,
                radiusY: 2.0,
            },
            brush,
            1.3,
            None,
        );
        target.FillEllipse(
            &D2D1_ELLIPSE { point: D2D_POINT_2F { x: x + 4.0, y: y + 5.0 }, radiusX: 1.2, radiusY: 1.2 },
            brush,
        );
    }
}

pub fn draw_view_list_icon(target: &ID2D1HwndRenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
    unsafe {
        for dy in [-4.0_f32, 0.0, 4.0] {
            target.FillEllipse(
                &D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx - 5.5, y: cy + dy }, radiusX: 1.0, radiusY: 1.0 },
                brush,
            );
            target.DrawLine(
                D2D_POINT_2F { x: cx - 2.5, y: cy + dy },
                D2D_POINT_2F { x: cx + 6.0, y: cy + dy },
                brush,
                1.4,
                None,
            );
        }
    }
}

pub fn draw_view_grid_icon(target: &ID2D1HwndRenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
    unsafe {
        for (dx, dy) in [(-5.5, -5.5), (1.0, -5.5), (-5.5, 1.0), (1.0, 1.0)] {
            target.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: cx + dx, top: cy + dy, right: cx + dx + 4.5, bottom: cy + dy + 4.5 },
                    radiusX: 1.0,
                    radiusY: 1.0,
                },
                brush,
                1.3,
                None,
            );
        }
    }
}

pub fn draw_view_dual_icon(target: &ID2D1HwndRenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
    unsafe {
        target.DrawRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: cx - 6.5, top: cy - 5.0, right: cx + 6.5, bottom: cy + 5.0 },
                radiusX: 1.8,
                radiusY: 1.8,
            },
            brush,
            1.3,
            None,
        );
        target.DrawLine(
            D2D_POINT_2F { x: cx, y: cy - 5.0 },
            D2D_POINT_2F { x: cx, y: cy + 5.0 },
            brush,
            1.3,
            None,
        );
    }
}

pub fn draw_wifi_icon(target: &ID2D1HwndRenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
    unsafe {
        target.FillEllipse(
            &D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy + 4.0 }, radiusX: 1.4, radiusY: 1.4 },
            brush,
        );
        target.DrawLine(D2D_POINT_2F { x: cx - 3.5, y: cy + 1.0 }, D2D_POINT_2F { x: cx, y: cy - 1.2 }, brush, 1.3, None);
        target.DrawLine(D2D_POINT_2F { x: cx, y: cy - 1.2 }, D2D_POINT_2F { x: cx + 3.5, y: cy + 1.0 }, brush, 1.3, None);
        target.DrawLine(D2D_POINT_2F { x: cx - 6.0, y: cy - 1.8 }, D2D_POINT_2F { x: cx, y: cy - 4.8 }, brush, 1.3, None);
        target.DrawLine(D2D_POINT_2F { x: cx, y: cy - 4.8 }, D2D_POINT_2F { x: cx + 6.0, y: cy - 1.8 }, brush, 1.3, None);
    }
}

pub fn draw_speaker_icon(target: &ID2D1HwndRenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
    unsafe {
        target.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: cx - 5.5, top: cy - 2.5, right: cx - 2.0, bottom: cy + 2.5 },
                radiusX: 0.8,
                radiusY: 0.8,
            },
            brush,
        );
        target.DrawLine(D2D_POINT_2F { x: cx - 2.0, y: cy - 2.5 }, D2D_POINT_2F { x: cx + 1.5, y: cy - 5.2 }, brush, 1.4, None);
        target.DrawLine(D2D_POINT_2F { x: cx + 1.5, y: cy - 5.2 }, D2D_POINT_2F { x: cx + 1.5, y: cy + 5.2 }, brush, 1.4, None);
        target.DrawLine(D2D_POINT_2F { x: cx + 1.5, y: cy + 5.2 }, D2D_POINT_2F { x: cx - 2.0, y: cy + 2.5 }, brush, 1.4, None);
        target.DrawLine(D2D_POINT_2F { x: cx + 4.0, y: cy - 2.8 }, D2D_POINT_2F { x: cx + 4.8, y: cy }, brush, 1.3, None);
        target.DrawLine(D2D_POINT_2F { x: cx + 4.8, y: cy }, D2D_POINT_2F { x: cx + 4.0, y: cy + 2.8 }, brush, 1.3, None);
    }
}
