use std::ffi::c_void;
use windows::core::Interface;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetObjectW, SelectObject, BITMAP,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetIconInfo, DI_NORMAL, HICON, ICONINFO,
};

/// Converts an `ITaskbarList3::SetOverlayIcon` `HICON` at its true native pixel resolution
/// (typically 16×16, 20×20, 24×24, or 32×32) so small rendered numbers ("1", "3", "15", "99+")
/// never suffer blurry GDI double-resampling before Direct2D draws them!
pub unsafe fn hicon_overlay_to_d2d_bitmap(
    target: &ID2D1HwndRenderTarget,
    hicon_val: isize,
) -> Option<ID2D1Bitmap> {
    if hicon_val == 0 {
        return None;
    }
    let hicon = HICON(hicon_val as *mut c_void);
    let mut native_sz: i32 = 32;
    let mut ii = ICONINFO::default();
    if GetIconInfo(hicon, &mut ii).is_ok() {
        let mut bm = BITMAP::default();
        if !ii.hbmColor.is_invalid()
            && GetObjectW(
                ii.hbmColor,
                std::mem::size_of::<BITMAP>() as i32,
                Some(&mut bm as *mut _ as *mut c_void),
            ) > 0
            && bm.bmWidth >= 12
            && bm.bmWidth <= 64
        {
            native_sz = bm.bmWidth;
        } else if !ii.hbmMask.is_invalid()
            && GetObjectW(
                ii.hbmMask,
                std::mem::size_of::<BITMAP>() as i32,
                Some(&mut bm as *mut _ as *mut c_void),
            ) > 0
            && bm.bmWidth >= 12
            && bm.bmWidth <= 64
        {
            native_sz = bm.bmWidth;
        }
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(ii.hbmColor);
        }
        if !ii.hbmMask.is_invalid() {
            let _ = DeleteObject(ii.hbmMask);
        }
    }
    hicon_to_d2d_bitmap_sized(target, hicon_val, native_sz)
}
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
    if hdc.is_invalid() {
        return None;
    }
    let Ok(hbmp) = CreateDIBSection(hdc, &bi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) else {
        let _ = DeleteDC(hdc);
        return None;
    };
    if hbmp.is_invalid() || bits_ptr.is_null() {
        if !hbmp.is_invalid() {
            let _ = DeleteObject(hbmp);
        }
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
    let bmp = target.cast::<ID2D1RenderTarget>().ok().and_then(|rt| {
        rt.CreateBitmap(
            D2D_SIZE_U {
                width: size as u32,
                height: size as u32,
            },
            Some(slice.as_ptr() as *const c_void),
            (size * 4) as u32,
            &props,
        )
        .ok()
    });

    let _ = DeleteObject(hbmp);
    let _ = DeleteDC(hdc);
    bmp
}

/// Raw 32×32 BGRA pixel buffer (normalized so alpha channel is populated even for legacy mask icons).
pub type IconBgra32 = [u8; 32 * 32 * 4];

/// Renders a Win32 `HICON` into a normalized 32×32 BGRA buffer (~0.02ms) for live pixel hashing
/// and color-agnostic unread-badge comparison against an app's clean disk `.exe` icon.
pub unsafe fn render_hicon_bgra32(hicon_val: isize) -> Option<Box<IconBgra32>> {
    if hicon_val == 0 {
        return None;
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
    if hdc.is_invalid() {
        return None;
    }
    let Ok(hbmp) = CreateDIBSection(hdc, &bi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) else {
        let _ = DeleteDC(hdc);
        return None;
    };
    if hbmp.is_invalid() || bits_ptr.is_null() {
        if !hbmp.is_invalid() {
            let _ = DeleteObject(hbmp);
        }
        let _ = DeleteDC(hdc);
        return None;
    }

    let old = SelectObject(hdc, hbmp);
    let byte_len = (size * size * 4) as usize;
    std::ptr::write_bytes(bits_ptr as *mut u8, 0, byte_len);
    let drawn = DrawIconEx(hdc, 0, 0, hicon, size, size, 0, None, DI_NORMAL);
    SelectObject(hdc, old);

    let mut out = Box::new([0u8; 32 * 32 * 4]);
    let ok = drawn.is_ok();
    if ok {
        let slice = std::slice::from_raw_parts(bits_ptr as *const u8, byte_len);
        out.copy_from_slice(slice);
        let has_alpha = out.chunks_exact(4).any(|px| px[3] != 0);
        if !has_alpha {
            for px in out.chunks_exact_mut(4) {
                if px[0] != 0 || px[1] != 0 || px[2] != 0 {
                    px[3] = 255;
                }
            }
        }
    }

    let _ = DeleteObject(hbmp);
    let _ = DeleteDC(hdc);
    if ok { Some(out) } else { None }
}

/// Fast 64-bit FNV-1a fingerprint of a 32×32 icon buffer so in-place / reused-handle `HICON`
/// updates (Bitrix24, Telegram, Discord) are detected immediately without stale handle caches.
pub fn hash_bgra32(px: &IconBgra32) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in px.iter() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    if h == 0 { 1 } else { h }
}

/// Color-agnostic unread-badge detector comparing a live 32×32 window/tray icon against one or more
/// clean disk `.exe` reference renders (e.g., 32×32 and 16×16-upscaled).
/// Detects red (`#FF3B30` / `#FF5752`), Bitrix24 pink/magenta (`#F5487F`), Bitrix24 cyan (`#2FC6F6`),
/// and muted gray (`#8E959E`) unread badges while ignoring green "Online" and yellow "Away" status dots!
pub fn detect_bgra32_badge_vs_bases(live: &IconBgra32, bases: &[&IconBgra32]) -> bool {
    if !bases.is_empty() {
        let mut best_min_quad_diff = usize::MAX;
        for base in bases {
            let mut quad_strong = [0usize; 4];
            let mut quad_presence = [0usize; 4];
            let mut quad_any = [0usize; 4];
            for y in 0..32usize {
                let qy = if y >= 16 { 2 } else { 0 };
                for x in 0..32usize {
                    let q = qy + if x >= 16 { 1 } else { 0 };
                    let off = (y * 32 + x) * 4;
                    let lb = live[off] as i32;
                    let lg = live[off + 1] as i32;
                    let lr = live[off + 2] as i32;
                    let la = live[off + 3] as i32;

                    let bb = base[off] as i32;
                    let bg = base[off + 1] as i32;
                    let br = base[off + 2] as i32;
                    let ba = base[off + 3] as i32;

                    let rgb_delta = (lr - br).abs() + (lg - bg).abs() + (lb - bb).abs();
                    let alpha_delta = (la - ba).abs();

                    if la >= 145 && (ba < 45 || rgb_delta >= 105) {
                        // Ignore pure green "Online" or amber-yellow "Away" availability presence dots
                        // (e.g. Bitrix24 SetIconStatus('online'/'away'), Teams/Skype presence)
                        let is_online_green = lg >= 130 && lg >= lr + 25 && lg >= lb + 15;
                        let is_away_yellow =
                            lr >= 180 && lg >= 145 && lb <= 95 && (lr - lg).abs() <= 60;
                        if is_online_green || is_away_yellow {
                            quad_presence[q] += 1;
                        } else {
                            quad_strong[q] += 1;
                        }
                    }
                    if alpha_delta >= 80 || (la >= 120 && rgb_delta >= 85) {
                        quad_any[q] += 1;
                    }
                }
            }
            // Discount quadrants whose changed pixels are dominated by a green/yellow presence dot (anti-aliased white border < 12px)
            for q in 0..4 {
                if quad_presence[q] >= 8 && quad_strong[q] <= quad_presence[q] / 2 + 6 {
                    quad_strong[q] = 0;
                }
            }
            let max_strong = quad_strong.into_iter().max().unwrap_or(0);
            if max_strong < 12 {
                // Matches this clean base reference (or only has an online/away presence dot) — no unread badge!
                return false;
            }
            let min_any = quad_any.into_iter().min().unwrap_or(0);
            if min_any < best_min_quad_diff {
                best_min_quad_diff = min_any;
            }
        }
        // True badge modifies 1–2 corners (>= 12 pixels) while leaving at least one opposite corner intact!
        return best_min_quad_diff <= 75;
    }

    // Fallback when clean disk `.exe` icon is unavailable: detect red / pink / magenta / orange badge cluster
    let mut badge_px = 0usize;
    for y in 0..32usize {
        for x in 14..32usize {
            let off = (y * 32 + x) * 4;
            let b = live[off];
            let g = live[off + 1];
            let r = live[off + 2];
            let a = live[off + 3];
            let is_red_or_orange = a >= 155 && r >= 190 && r >= g.saturating_add(70) && r >= b.saturating_add(65);
            let is_bitrix_pink = a >= 155 && r >= 210 && g <= 105 && (90..=170).contains(&b);
            if is_red_or_orange || is_bitrix_pink {
                badge_px += 1;
            }
        }
    }
    badge_px >= 12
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

/// Compact 12×12 vector mouse icon for peripheral battery badge.
pub fn draw_mouse_icon(target: &ID2D1HwndRenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
    unsafe {
        target.DrawRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: cx - 3.8, top: cy - 5.6, right: cx + 3.8, bottom: cy + 5.6 },
                radiusX: 3.6,
                radiusY: 3.6,
            },
            brush,
            1.25,
            None,
        );
        target.DrawLine(
            D2D_POINT_2F { x: cx, y: cy - 3.6 },
            D2D_POINT_2F { x: cx, y: cy - 1.2 },
            brush,
            1.4,
            None,
        );
    }
}

/// Compact 14×10 vector keyboard icon for peripheral battery badge.
pub fn draw_keyboard_icon(target: &ID2D1HwndRenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
    unsafe {
        target.DrawRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: cx - 6.2, top: cy - 4.0, right: cx + 6.2, bottom: cy + 4.0 },
                radiusX: 1.6,
                radiusY: 1.6,
            },
            brush,
            1.2,
            None,
        );
        // Top key dots
        for dx in [-3.4f32, -1.1, 1.2, 3.5] {
            target.FillRectangle(
                &D2D_RECT_F { left: cx + dx - 0.7, top: cy - 1.8, right: cx + dx + 0.7, bottom: cy - 0.4 },
                brush,
            );
        }
        // Spacebar line
        target.DrawLine(
            D2D_POINT_2F { x: cx - 3.0, y: cy + 1.8 },
            D2D_POINT_2F { x: cx + 3.0, y: cy + 1.8 },
            brush,
            1.25,
            None,
        );
    }
}

/// Compact 14×10 vector gamepad icon for peripheral battery badge.
pub fn draw_gamepad_icon(target: &ID2D1HwndRenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
    unsafe {
        target.DrawRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: cx - 6.0, top: cy - 3.8, right: cx + 6.0, bottom: cy + 3.8 },
                radiusX: 3.4,
                radiusY: 3.4,
            },
            brush,
            1.2,
            None,
        );
        // D-pad on left
        target.DrawLine(D2D_POINT_2F { x: cx - 4.1, y: cy }, D2D_POINT_2F { x: cx - 1.7, y: cy }, brush, 1.15, None);
        target.DrawLine(D2D_POINT_2F { x: cx - 2.9, y: cy - 1.2 }, D2D_POINT_2F { x: cx - 2.9, y: cy + 1.2 }, brush, 1.15, None);
        // ABXY dots on right
        target.FillEllipse(
            &D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx + 2.2, y: cy - 0.9 }, radiusX: 0.9, radiusY: 0.9 },
            brush,
        );
        target.FillEllipse(
            &D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx + 3.8, y: cy + 0.9 }, radiusX: 0.9, radiusY: 0.9 },
            brush,
        );
    }
}

/// Compact 13×12 vector headset icon for peripheral battery badge.
pub fn draw_headset_icon(target: &ID2D1HwndRenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
    unsafe {
        // Headband arch
        target.DrawLine(D2D_POINT_2F { x: cx - 5.2, y: cy + 0.5 }, D2D_POINT_2F { x: cx - 4.5, y: cy - 3.6 }, brush, 1.3, None);
        target.DrawLine(D2D_POINT_2F { x: cx - 4.5, y: cy - 3.6 }, D2D_POINT_2F { x: cx, y: cy - 5.2 }, brush, 1.3, None);
        target.DrawLine(D2D_POINT_2F { x: cx, y: cy - 5.2 }, D2D_POINT_2F { x: cx + 4.5, y: cy - 3.6 }, brush, 1.3, None);
        target.DrawLine(D2D_POINT_2F { x: cx + 4.5, y: cy - 3.6 }, D2D_POINT_2F { x: cx + 5.2, y: cy + 0.5 }, brush, 1.3, None);
        // Left & right earcups
        target.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: cx - 6.0, top: cy - 0.6, right: cx - 3.3, bottom: cy + 4.6 },
                radiusX: 1.2,
                radiusY: 1.2,
            },
            brush,
        );
        target.FillRoundedRectangle(
            &D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: cx + 3.3, top: cy - 0.6, right: cx + 6.0, bottom: cy + 4.6 },
                radiusX: 1.2,
                radiusY: 1.2,
            },
            brush,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_bitrix_base() -> IconBgra32 {
        let mut buf = [0u8; 32 * 32 * 4];
        // Bitrix24 cyan rounded square (x: 4..28, y: 4..28) #2FC6F6 + white "24" center
        for y in 4..28usize {
            for x in 4..28usize {
                let off = (y * 32 + x) * 4;
                let center = (11..21).contains(&x) && (12..20).contains(&y);
                if center {
                    buf[off] = 255;
                    buf[off + 1] = 255;
                    buf[off + 2] = 255;
                    buf[off + 3] = 255;
                } else {
                    buf[off] = 0xF6; // B
                    buf[off + 1] = 0xC6; // G
                    buf[off + 2] = 0x2F; // R
                    buf[off + 3] = 255;
                }
            }
        }
        buf
    }

    fn paint_circle(buf: &mut IconBgra32, cx: i32, cy: i32, rad: i32, r: u8, g: u8, b: u8) {
        for y in 0..32i32 {
            for x in 0..32i32 {
                let dx = x - cx;
                let dy = y - cy;
                if dx * dx + dy * dy <= rad * rad {
                    let off = ((y as usize) * 32 + (x as usize)) * 4;
                    buf[off] = b;
                    buf[off + 1] = g;
                    buf[off + 2] = r;
                    buf[off + 3] = 255;
                }
            }
        }
    }

    #[test]
    fn detects_pink_cyan_gray_and_red_badges_without_false_positives() {
        let base = synthetic_bitrix_base();
        assert!(!detect_bgra32_badge_vs_bases(&base, &[&base]));

        // 1. Bitrix24 pink/magenta badge (#F5487F)
        let mut pink = base;
        paint_circle(&mut pink, 25, 25, 4, 0xF5, 0x48, 0x7F);
        assert!(detect_bgra32_badge_vs_bases(&pink, &[&base]));
        assert!(detect_bgra32_badge_vs_bases(&pink, &[]));
        assert_ne!(hash_bgra32(&base), hash_bgra32(&pink));

        // 2. Bitrix24 muted channel gray counter (#8E959E)
        let mut gray = base;
        paint_circle(&mut gray, 24, 24, 4, 0x8E, 0x95, 0x9E);
        assert!(detect_bgra32_badge_vs_bases(&gray, &[&base]));

        // 3. Bitrix24 cyan channel badge (#2FC6F6) extending into bottom-right corner + white digit
        let mut cyan = base;
        paint_circle(&mut cyan, 27, 27, 4, 0x2F, 0xC6, 0xF6);
        paint_circle(&mut cyan, 27, 27, 2, 0xFF, 0xFF, 0xFF);
        assert!(detect_bgra32_badge_vs_bases(&cyan, &[&base]));

        // 4. Classic red badge (#FF3B30)
        let mut red = base;
        paint_circle(&mut red, 25, 7, 4, 0xFF, 0x3B, 0x30);
        assert!(detect_bgra32_badge_vs_bases(&red, &[&base]));

        // 5. Bitrix24 green "Online" and yellow "Away" tray status dots must NOT false-trigger unread alert!
        let mut online_green = base;
        paint_circle(&mut online_green, 25, 25, 4, 0x34, 0xC7, 0x59);
        assert!(!detect_bgra32_badge_vs_bases(&online_green, &[&base]));

        let mut away_yellow = base;
        paint_circle(&mut away_yellow, 25, 25, 4, 0xF5, 0xC4, 0x28);
        assert!(!detect_bgra32_badge_vs_bases(&away_yellow, &[&base]));
    }
}
