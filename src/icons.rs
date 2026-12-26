use std::collections::{HashSet, VecDeque};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{GENERIC_READ, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetObjectW, SelectObject, BITMAP,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    SHGetFileInfoW, SHGetStockIconInfo, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
    SHGFI_USEFILEATTRIBUTES, SHGSI_ICON, SHSTOCKICONID, SHSTOCKICONINFO, SIID_DESKTOPPC,
    SIID_DOCNOASSOC, SIID_DRIVEFIXED, SIID_DRIVENET, SIID_FOLDER,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, DrawIconEx, GetIconInfo, IsWindow, PostMessageW, DI_NORMAL, HICON, ICONINFO,
    WM_APP,
};

pub const WM_APP_THUMB_READY: u32 = WM_APP + 19;

/// Converts an `ITaskbarList3::SetOverlayIcon` `HICON` at its true native pixel resolution
/// (typically 16×16, 20×20, 24×24, or 32×32) so small rendered numbers ("1", "3", "15", "99+")
/// never suffer blurry GDI double-resampling before Direct2D draws them!
pub unsafe fn hicon_overlay_to_d2d_bitmap(
    target: &ID2D1RenderTarget,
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
    target: &ID2D1RenderTarget,
    hicon_val: isize,
) -> Option<ID2D1Bitmap> {
    hicon_to_d2d_bitmap_sized(target, hicon_val, 48)
}

/// Converts any Win32 HICON cleanly to a `size x size` premultiplied Direct2D bitmap for crisp Hi-DPI rendering.
pub unsafe fn hicon_to_d2d_bitmap_sized(
    target: &ID2D1RenderTarget,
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
    target: &ID2D1RenderTarget,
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
    target: &ID2D1RenderTarget,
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

pub fn draw_gear_icon(target: &ID2D1RenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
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

pub fn draw_search_icon(target: &ID2D1RenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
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

pub fn draw_view_list_icon(target: &ID2D1RenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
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

pub fn draw_view_tiles_icon(target: &ID2D1RenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
    unsafe {
        for dy in [-3.4_f32, 3.0] {
            target.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: cx - 6.0, top: cy + dy - 2.0, right: cx - 1.6, bottom: cy + dy + 2.2 },
                    radiusX: 0.9,
                    radiusY: 0.9,
                },
                brush,
                1.25,
                None,
            );
            target.DrawLine(D2D_POINT_2F { x: cx + 0.4, y: cy + dy - 1.1 }, D2D_POINT_2F { x: cx + 6.2, y: cy + dy - 1.1 }, brush, 1.3, None);
            target.DrawLine(D2D_POINT_2F { x: cx + 0.4, y: cy + dy + 1.4 }, D2D_POINT_2F { x: cx + 4.4, y: cy + dy + 1.4 }, brush, 1.15, None);
        }
    }
}

pub fn draw_view_grid_icon(target: &ID2D1RenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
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

pub fn draw_view_dual_icon(target: &ID2D1RenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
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

pub fn draw_wifi_icon(target: &ID2D1RenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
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

pub fn draw_speaker_icon(target: &ID2D1RenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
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
pub fn draw_mouse_icon(target: &ID2D1RenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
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
pub fn draw_keyboard_icon(target: &ID2D1RenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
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
pub fn draw_gamepad_icon(target: &ID2D1RenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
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
pub fn draw_headset_icon(target: &ID2D1RenderTarget, cx: f32, cy: f32, brush: &ID2D1SolidColorBrush) {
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

// ============================================================================
// WINDOWS 11 NATIVE SHELL ICONS (`SHGetFileInfoW`) & ASYNC WIC THUMBNAILS
// ============================================================================

pub struct RawPremulBitmap {
    pub width: u32,
    pub height: u32,
    pub pbgra: Vec<u8>,
}

/// Renders an `HICON` into a `size × size` premultiplied BGRA byte buffer without needing a D2D target,
/// so background worker threads can decode icons safely off the UI thread.
pub unsafe fn hicon_to_raw_premul(hicon_val: isize, size: i32) -> Option<RawPremulBitmap> {
    if hicon_val == 0 || size <= 0 {
        return None;
    }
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

    if drawn.is_err() {
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(hdc);
        return None;
    }

    let mut pbgra = vec![0u8; byte_len];
    std::ptr::copy_nonoverlapping(bits_ptr as *const u8, pbgra.as_mut_ptr(), byte_len);
    let _ = DeleteObject(hbmp);
    let _ = DeleteDC(hdc);

    let has_alpha = pbgra.chunks_exact(4).any(|px| px[3] != 0);
    for px in pbgra.chunks_exact_mut(4) {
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

    Some(RawPremulBitmap {
        width: size as u32,
        height: size as u32,
        pbgra,
    })
}

pub fn raw_premul_to_d2d(
    target: &ID2D1RenderTarget,
    raw: &RawPremulBitmap,
) -> Option<ID2D1Bitmap> {
    if raw.width == 0 || raw.height == 0 {
        return None;
    }
    let expected = (raw.width as usize)
        .saturating_mul(raw.height as usize)
        .saturating_mul(4);
    if raw.pbgra.len() < expected {
        return None;
    }
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    unsafe {
        target.cast::<ID2D1RenderTarget>().ok().and_then(|rt| {
            rt.CreateBitmap(
                D2D_SIZE_U {
                    width: raw.width,
                    height: raw.height,
                },
                Some(raw.pbgra.as_ptr() as *const c_void),
                raw.width * 4,
                &props,
            )
            .ok()
        })
    }
}

/// Fast zero-disk-I/O Windows 11 shell icon lookup by file extension or generic directory attribute.
pub fn load_shell_icon_by_ext(ext_lower: &str, is_dir: bool) -> Option<RawPremulBitmap> {
    let dummy = if is_dir {
        "folder".to_string()
    } else if ext_lower.is_empty() {
        "file".to_string()
    } else {
        format!("file.{}", ext_lower)
    };
    let wide: Vec<u16> = dummy.encode_utf16().chain(std::iter::once(0)).collect();
    let attrs = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    let mut shfi = SHFILEINFOW::default();
    unsafe {
        let res = SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            attrs,
            Some(&mut shfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES,
        );
        if res == 0 || shfi.hIcon.is_invalid() {
            return None;
        }
        let bmp = hicon_to_raw_premul(shfi.hIcon.0 as isize, 48);
        let _ = DestroyIcon(shfi.hIcon);
        bmp
    }
}

// Recognize only the standard Windows resource form. Leave custom icon
// handlers, overlays, redirected folders and relative paths to the shell.
fn system_folder_icon(value: &str) -> Option<i32> {
    let (module, index) = value.trim().rsplit_once(',')?;
    if !module.eq_ignore_ascii_case(r"%SystemRoot%\system32\imageres.dll") {
        return None;
    }
    index
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|n| (-65535..0).contains(n))
}

fn profile_folder_bitmap(path: &Path) -> Option<RawPremulBitmap> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::MetadataExt;
    use windows::core::w;
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
    };
    if !is_special_shell_folder_path(path) {
        return None;
    }
    let profile = PathBuf::from(std::env::var_os("USERPROFILE")?);
    if !profile.is_absolute() || path.parent()? != profile {
        return None;
    }
    let metadata = std::fs::symlink_metadata(path).ok()?;
    let attrs = metadata.file_attributes();
    let skip = FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_OFFLINE.0;
    if !metadata.is_dir()
        || attrs & skip != 0
        || attrs & (FILE_ATTRIBUTE_READONLY.0 | FILE_ATTRIBUTE_SYSTEM.0) == 0
    {
        return None;
    }
    let ini = path.join("desktop.ini");
    match std::fs::symlink_metadata(&ini) {
        Ok(info) if info.is_file() && info.file_attributes() & skip == 0 => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return load_stock_folder_icon(),
        _ => return None,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetPrivateProfileStringW(
            section: PCWSTR,
            key: PCWSTR,
            default: PCWSTR,
            out: *mut u16,
            len: u32,
            file: PCWSTR,
        ) -> u32;
    }
    let filename: Vec<u16> = ini.as_os_str().encode_wide().chain([0]).collect();
    let mut value = [0u16; 260];
    let len = unsafe {
        GetPrivateProfileStringW(
            w!(".ShellClassInfo"),
            w!("IconResource"),
            w!(""),
            value.as_mut_ptr(),
            value.len() as u32,
            PCWSTR(filename.as_ptr()),
        )
    } as usize;
    if len == 0 || len >= value.len() - 1 {
        return None;
    }
    let index = system_folder_icon(&String::from_utf16(&value[..len]).ok()?)?;
    // Obtain the system module from Windows, never from folder-supplied text.
    let mut info = SHSTOCKICONINFO {
        cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        SHGetStockIconInfo(
            SIID_FOLDER,
            windows::Win32::UI::Shell::SHGSI_ICONLOCATION,
            &mut info,
        )
        .ok()?;
    }
    let resource = info.szPath;
    let end = resource.iter().position(|&c| c == 0)?;
    let module = String::from_utf16(&resource[..end]).ok()?;
    if !module.to_ascii_lowercase().ends_with(r"\imageres.dll") {
        return None;
    }
    resource_bitmap(&resource, index)
}

#[test]
fn only_standard_folder_resources_take_the_fast_path() {
    assert_eq!(
        system_folder_icon(r"%SystemRoot%\system32\imageres.dll,-112"),
        Some(-112)
    );
    assert_eq!(
        system_folder_icon(r"%SYSTEMROOT%\System32\IMAGERES.DLL, -183"),
        Some(-183)
    );
    for custom in [
        r"..\imageres.dll,-112",
        r"\\server\icons.dll,-3",
        r"%SystemRoot%\system32\imageres.dll,2",
        r"%SystemRoot%\system32\imageres.dll,-99999999",
        "",
    ] {
        assert_eq!(system_folder_icon(custom), None);
    }
}

// Ask Windows for the resource location directly. Creating
// the system image lists pins a set of GDI bitmaps for the process lifetime.
fn resource_bitmap(path: &[u16; 260], index: i32) -> Option<RawPremulBitmap> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, PrivateExtractIconsW, SM_CXICON, SM_CYICON,
    };
    let end = path.iter().position(|&c| c == 0)?;
    if end < 3 || path[1] != b':' as u16 || path[2] != b'\\' as u16 {
        return None;
    }
    let mut icons = [HICON::default()];
    unsafe {
        let count = PrivateExtractIconsW(
            path,
            index,
            GetSystemMetrics(SM_CXICON),
            GetSystemMetrics(SM_CYICON),
            Some(&mut icons),
            None,
            0,
        );
        let icon = icons[0];
        if icon.is_invalid() {
            return None;
        }
        let bmp = if count == 1 {
            hicon_to_raw_premul(icon.0 as isize, 48)
        } else {
            None
        };
        let _ = DestroyIcon(icon);
        bmp
    }
}

#[test]
fn invalid_resource_locations_fall_back_to_the_shell() {
    assert!(resource_bitmap(&[0; 260], 0).is_none());
    assert!(resource_bitmap(&[65; 260], 0).is_none());
    let mut relative = [0; 260];
    relative[..3].copy_from_slice(&[46, 92, 97]);
    assert!(resource_bitmap(&relative, 0).is_none());
}

fn load_stock_icon_by_id(id: SHSTOCKICONID) -> Option<RawPremulBitmap> {
    let mut sii = SHSTOCKICONINFO {
        cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        if SHGetStockIconInfo(id, windows::Win32::UI::Shell::SHGSI_ICONLOCATION, &mut sii).is_ok() {
            let resource = sii.szPath;
            if let Some(bitmap) = resource_bitmap(&resource, sii.iIcon) {
                return Some(bitmap);
            }
        }
        if SHGetStockIconInfo(id, SHGSI_ICON, &mut sii).is_err() || sii.hIcon.is_invalid() {
            return None;
        }
        let bmp = hicon_to_raw_premul(sii.hIcon.0 as isize, 48);
        let _ = DestroyIcon(sii.hIcon);
        bmp
    }
}

/// Loads the native Windows 11 "This PC" (`Этот компьютер`) icon directly from `imageres.dll`
/// via `SHGetStockIconInfo(SIID_DESKTOPPC)` — zero COM namespace enumeration, safe on UI thread!
pub fn load_this_pc_shell_icon() -> Option<RawPremulBitmap> {
    load_stock_icon_by_id(SIID_DESKTOPPC)
}

pub fn load_stock_folder_icon() -> Option<RawPremulBitmap> {
    load_stock_icon_by_id(SIID_FOLDER)
}

pub fn load_stock_fixed_drive_icon() -> Option<RawPremulBitmap> {
    load_stock_icon_by_id(SIID_DRIVEFIXED)
}

pub fn load_stock_generic_file_icon() -> Option<RawPremulBitmap> {
    load_stock_icon_by_id(SIID_DOCNOASSOC)
}

/// Returns `true` ONLY for special pinned user profile folders (`Desktop`, `Documents`, `Downloads`,
/// `Pictures`, `Music`, `Videos`) that have distinct Windows 11 colorful `desktop.ini` icons.
/// Regular folders (`C:\Windows`, `Program Files`, project dirs) use `SIID_FOLDER` directly with zero disk/COM overhead!
pub fn is_special_shell_folder_path(path: &Path) -> bool {
    let s = path.as_os_str().to_string_lossy();
    if s.len() <= 3 && s.as_bytes().get(1) == Some(&b':') {
        return true;
    }
    let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    matches!(
        fname.to_ascii_lowercase().as_str(),
        "desktop" | "documents" | "downloads" | "pictures" | "music" | "videos"
    )
}

fn load_real_path_shell_icon(path: &Path) -> Option<RawPremulBitmap> {
    let s = path.to_string_lossy();
    if s.starts_with(r"\\") {
        return load_stock_icon_by_id(SIID_DRIVENET);
    }
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        let letter = (bytes[0] as char).to_ascii_uppercase();
        let is_drive_root = s.len() <= 3;
        if is_drive_root {
            // Instant stock Windows 11 3D drive icon from imageres.dll — zero disk or shell lock!
            return load_stock_fixed_drive_icon();
        }
        if crate::listing::is_drive_known_sleeping(letter) {
            return None;
        }
    }

    // Fast PE resource icon extraction for `.exe` and `.ico` via `PrivateExtractIconsW`
    // (bypasses `shell32.dll` `g_csIconCache` and third-party COM icon overlay extensions completely!)
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if matches!(ext.to_ascii_lowercase().as_str(), "exe" | "ico" | "scr") {
            let hi = crate::sys_controls::extract_hires_exe_hicon(path, 48);
            if hi != 0 {
                let bmp = unsafe { hicon_to_raw_premul(hi, 48) };
                unsafe {
                    let _ = DestroyIcon(HICON(hi as *mut c_void));
                }
                if bmp.is_some() {
                    return bmp;
                }
            }
        }
    }

    let wide: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    let mut shfi = SHFILEINFOW::default();
    unsafe {
        if let Some(bitmap) = profile_folder_bitmap(path) {
            return Some(bitmap);
        }
        let res = SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut shfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if res == 0 || shfi.hIcon.is_invalid() {
            return None;
        }
        let bmp = hicon_to_raw_premul(shfi.hIcon.0 as isize, 48);
        let _ = DestroyIcon(shfi.hIcon);
        bmp
    }
}

pub fn is_thumbnail_image_ext(ext_lower: &str) -> bool {
    matches!(
        ext_lower,
        "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif" | "ico" | "tif" | "tiff"
    )
}

pub fn needs_per_file_shell_icon(ext_lower: &str) -> bool {
    matches!(ext_lower, "exe" | "lnk" | "ico" | "url" | "msi" | "scr")
}

pub(crate) fn decode_wic_thumbnail(path: &Path, max_side: u32) -> Option<RawPremulBitmap> {
    if path.as_os_str().to_string_lossy().starts_with(r"\\") {
        return None;
    }
    if let Some(ch) = crate::listing::extract_drive_letter(path) {
        if crate::listing::is_drive_known_sleeping(ch) {
            return None;
        }
    }
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() == 0 || meta.len() > 45 * 1024 * 1024 {
        return None;
    }
    decode_picture(path,max_side,false).map(|p|p.0)
}

// Preserve the cheap thumbnail policy above. An explicit open also works on UNC paths.
fn picture_limit(w: u32, h: u32, requested: u32) -> u32 {
    let edge = (3_000_000.0 * w.max(h) as f64 / w.min(h) as f64).sqrt() as u32;
    requested.min(edge.max(1)).min(4096)
}

#[test]
fn picture_memory_budget() {
    for (w, h) in [(4000, 3000), (5000, 8000), (40000, 100), (8000, 8000)] {
        let side = picture_limit(w, h, 4096);
        let short = (u64::from(side) * u64::from(w.min(h)) / u64::from(w.max(h))).max(1);
        assert!(side <= 4096 && u64::from(side) * short <= 3_000_000);
    }
}

pub(crate) fn decode_picture(
    path: &Path,
    max_side: u32,
    viewer: bool,
) -> Option<(RawPremulBitmap, u32, u32)> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Graphics::Imaging::{IWICBitmapSource, WICBitmapTransformOptions};
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let mut w = 0u32;
        let mut h = 0u32;
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }
        let max_side = max_side.clamp(1, 4096);
        if u64::from(w) * u64::from(h) > 200_000_000 {
            return None;
        }
        let orientation = if viewer {
            frame
                .GetMetadataQueryReader()
                .ok()
                .and_then(|reader| {
                    for tag in [
                        windows::core::w!("/app1/ifd/{ushort=274}"),
                        windows::core::w!("/ifd/{ushort=274}"),
                    ] {
                        let mut v = windows::core::PROPVARIANT::default();
                        if reader.GetMetadataByName(tag, &mut v).is_ok() {
                            return u16::try_from(&v).ok();
                        }
                    }
                    None
                })
                .unwrap_or(1)
        } else {
            1
        };
        // At most three megapixels of BGRA stay resident in the viewer.
        let max_side = if viewer {
            picture_limit(w, h, max_side)
        } else {
            max_side
        };
        let (tw, th) = if w <= max_side && h <= max_side {
            (w, h)
        } else if w >= h {
            let nh = ((h as u64 * max_side as u64) / (w as u64)).max(1) as u32;
            (max_side, nh)
        } else {
            let nw = ((w as u64 * max_side as u64) / (h as u64)).max(1) as u32;
            (nw, max_side)
        };

        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(&frame, tw, th, WICBitmapInterpolationModeFant)
            .ok()?;

        let flags = match orientation {
            2 => 8,
            3 => 2,
            4 => 16,
            5 => 1 | 8,
            6 => 1,
            7 => 3 | 8,
            8 => 3,
            _ => 0,
        };
        let source: IWICBitmapSource = if flags != 0 {
            let rotate = factory.CreateBitmapFlipRotator().ok()?;
            rotate
                .Initialize(&scaler, WICBitmapTransformOptions(flags))
                .ok()?;
            rotate.cast().ok()?
        } else {
            scaler.cast().ok()?
        };
        let (tw, th, w, h) = if (5..=8).contains(&orientation) {
            (th, tw, h, w)
        } else {
            (tw, th, w, h)
        };
        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &source,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;

        let stride = tw * 4;
        let mut pbgra = vec![0u8; (stride * th) as usize];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut pbgra)
            .ok()?;

        Some((
            RawPremulBitmap {
                width: tw,
                height: th,
                pbgra,
            },
            w,
            h,
        ))
    }
}

enum MediaJobKind {
    RealShellIcon(PathBuf),
    ExtShellIcon(String),
    ImageThumb(PathBuf),
}

struct MediaJob {
    generation: u64,
    key: String,
    kind: MediaJobKind,
    notify_hwnd: isize,
}

#[derive(Default)]
struct AsyncMediaStore {
    workers: usize,
    suspended: bool,
    generation: u64,
    ready: crate::memory::Cache<Option<Arc<RawPremulBitmap>>>,
    in_flight: HashSet<String>,
    queue: VecDeque<MediaJob>,
}

/// Dedicated single-STA thread for `SHGetFileInfoW` so multiple threads NEVER contend on
/// `shell32.dll`'s global icon cache (`g_csIconCache`) or COM Shell Icon Overlay handlers!
static SHELL_ICON_WORKER: OnceLock<Arc<(Mutex<AsyncMediaStore>, Condvar)>> = OnceLock::new();
/// Separate 2-thread WIC image thumbnail decoder pool (pure WIC decoding, zero `shell32.dll` calls).
static WIC_THUMB_WORKER: OnceLock<Arc<(Mutex<AsyncMediaStore>, Condvar)>> = OnceLock::new();

const MEDIA_IDLE: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_millis(100)
} else {
    std::time::Duration::from_secs(5)
};

fn wake_worker(pair: &Arc<(Mutex<AsyncMediaStore>, Condvar)>, store: &mut AsyncMediaStore, limit: usize) {
    // Update the worker count and the queue under the same lock, including
    // idle shutdown, so a concurrent enqueue cannot strand a request.
    store.suspended = false;
    if store.workers >= limit {
        pair.1.notify_one();
        return;
    }
    store.workers += 1;
    let pair_bg = Arc::clone(pair);
    let started = std::thread::Builder::new()
        .name("shell-media".into())
        .spawn(move || {
            let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
            let (lock, cvar) = &*pair_bg;
            loop {
                let job = {
                    let mut guard = match lock.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    while guard.queue.is_empty() {
                        if !guard.suspended {
                            let (next, timeout) = cvar
                                .wait_timeout(guard, MEDIA_IDLE)
                                .unwrap_or_else(|e| e.into_inner());
                            guard = next;
                            if !timeout.timed_out() && !guard.suspended {
                                continue;
                            }
                        }
                        if guard.queue.is_empty() {
                            guard.workers -= 1;
                            drop(guard);
                            if com {
                                unsafe {
                                    windows::Win32::System::Com::CoUninitialize();
                                }
                            }
                            return;
                        }
                    }
                    guard.queue.pop_back()
                };

                let Some(job) = job else {
                    continue;
                };

                let decoded = match &job.kind {
                    MediaJobKind::ImageThumb(p) => decode_wic_thumbnail(p, 168).map(Arc::new),
                    MediaJobKind::RealShellIcon(p) => load_real_path_shell_icon(p).map(Arc::new),
                    MediaJobKind::ExtShellIcon(ext) => load_shell_icon_by_ext(ext, false).map(Arc::new),
                };

                let should_notify = decoded.is_some();
                {
                    let mut guard = match lock.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    if guard.generation != job.generation {
                        continue;
                    }
                    guard.in_flight.remove(&job.key);
                    let size = decoded.as_ref().map_or(0, |b| b.pbgra.capacity());
                    guard.ready.put(job.key, decoded, size);
                }

                if should_notify && job.notify_hwnd != 0 {
                    let h = HWND(job.notify_hwnd as *mut c_void);
                    unsafe {
                        if IsWindow(h).as_bool() {
                            let _ = PostMessageW(h, WM_APP_THUMB_READY, WPARAM(0), LPARAM(0));
                        }
                    }
                }
            }
        });
    if started.is_err() {
        store.workers -= 1;
        if store.workers == 0 {
            store.queue.clear();
            store.in_flight.clear();
        } else {
            pair.1.notify_one();
        }
    }
}

fn shell_icon_worker() -> &'static Arc<(Mutex<AsyncMediaStore>, Condvar)> {
    SHELL_ICON_WORKER.get_or_init(Default::default)
}

fn wic_thumb_worker() -> &'static Arc<(Mutex<AsyncMediaStore>, Condvar)> {
    WIC_THUMB_WORKER.get_or_init(Default::default)
}

/// Non-blocking extension icon lookup/enqueue off the UI thread so `WM_PAINT` NEVER calls `SHGetFileInfoW`!
pub fn query_or_enqueue_ext_shell_icon(ext_low: &str, notify_hwnd: HWND) -> Option<Arc<RawPremulBitmap>> {
    let key = format!("ext:{}", ext_low);
    let pool = shell_icon_worker();
    let (lock, _) = &**pool;
    let mut guard = lock.lock().ok()?;
    if let Some(cached) = guard.ready.get(&key) {
        return cached.clone();
    }
    if !guard.in_flight.contains(&key) {
        if guard.queue.len() >= 192 {
            if let Some(dropped) = guard.queue.pop_front() {
                guard.in_flight.remove(&dropped.key);
            }
        }
        guard.in_flight.insert(key.clone());
        let generation = guard.generation;
        guard.queue.push_back(MediaJob {
            generation,
            key,
            kind: MediaJobKind::ExtShellIcon(ext_low.to_string()),
            notify_hwnd: notify_hwnd.0 as isize,
        });
        wake_worker(pool, &mut guard, 1);
    }
    None
}

/// Non-blocking lookup/enqueue for a real-path Windows 11 shell icon (known profile folders, `.exe`/`.lnk`)
/// or a live WIC image thumbnail (`want_image_thumb == true`).
pub fn query_or_enqueue_async_media(
    path: &Path,
    want_image_thumb: bool,
    notify_hwnd: HWND,
) -> Option<Arc<RawPremulBitmap>> {
    let prefix = if want_image_thumb { "thumb:" } else { "icon:" };
    let key = format!("{}{}", prefix, path.to_string_lossy().to_lowercase());
    let pool = if want_image_thumb {
        wic_thumb_worker()
    } else {
        shell_icon_worker()
    };
    let (lock, _) = &**pool;
    let mut guard = lock.lock().ok()?;
    if let Some(cached) = guard.ready.get(&key) {
        return cached.clone();
    }
    if !guard.in_flight.contains(&key) {
        if guard.queue.len() >= 240 {
            if let Some(dropped) = guard.queue.pop_front() {
                guard.in_flight.remove(&dropped.key);
            }
        }
        guard.in_flight.insert(key.clone());
        let generation = guard.generation;
        guard.queue.push_back(MediaJob {
            generation,
            key,
            kind: if want_image_thumb {
                MediaJobKind::ImageThumb(path.to_path_buf())
            } else {
                MediaJobKind::RealShellIcon(path.to_path_buf())
            },
            notify_hwnd: notify_hwnd.0 as isize,
        });
        wake_worker(pool, &mut guard, if want_image_thumb { 2 } else { 1 });
    }
    None
}

pub fn media_usage()->usize{
 [SHELL_ICON_WORKER.get(),WIC_THUMB_WORKER.get()].into_iter().flatten().filter_map(|p|p.0.try_lock().ok().map(|g|g.ready.bytes())).sum()
}
fn discard_media(pair: &(Mutex<AsyncMediaStore>, Condvar), suspend: bool) {
    let mut store = pair.0.lock().unwrap_or_else(|e| e.into_inner());
    // Drop the collections as well as their entries. A decoder finishing
    // an older generation cannot repopulate the cache after a close.
    store.generation = store.generation.wrapping_add(1);
    store.ready.clear();
    store.queue = VecDeque::new();
    store.in_flight = HashSet::new();
    if suspend {
        store.suspended = true;
        pair.1.notify_all();
    }
}

pub fn clear_async_media_cache(suspend: bool) {
    for pool in [SHELL_ICON_WORKER.get(), WIC_THUMB_WORKER.get()]
        .into_iter()
        .flatten()
    {
        discard_media(pool, suspend);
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

    #[test]
    fn shell_icons_and_thumbnail_extensions_resolve_cleanly() {
        assert!(is_thumbnail_image_ext("png"));
        assert!(is_thumbnail_image_ext("jpg"));
        assert!(!is_thumbnail_image_ext("pdf"));
        assert!(needs_per_file_shell_icon("exe"));
        assert!(!needs_per_file_shell_icon("txt"));

        let folder_raw = load_shell_icon_by_ext("", true).expect("folder shell icon");
        assert_eq!((folder_raw.width, folder_raw.height), (48, 48));
        assert_eq!(folder_raw.pbgra.len(), 48 * 48 * 4);

        let stock_drv = load_stock_fixed_drive_icon().expect("stock fixed drive icon");
        assert_eq!((stock_drv.width, stock_drv.height), (48, 48));
    }
}

#[test]
fn media_pool_restarts_after_idle_and_delivers_both_requests() {
    let pair: Arc<(Mutex<AsyncMediaStore>, Condvar)> = Default::default();
    for n in 0..2 {
        let key = format!("missing-{n}");
        {
            let mut store = pair.0.lock().unwrap();
            store.in_flight.insert(key.clone());
            store.queue.push_back(MediaJob {
                generation: 0,
                key: key.clone(),
                kind: MediaJobKind::ImageThumb(PathBuf::new()),
                notify_hwnd: 0,
            });
            wake_worker(&pair, &mut store, 2);
            assert_eq!(store.workers, 1);
        }
        let start = std::time::Instant::now();
        loop {
            let mut store = pair.0.lock().unwrap();
            if store.workers == 0 {
                assert!(store.in_flight.is_empty());
                assert!(store.queue.is_empty());
                assert!(store.ready.get(&key).is_some());
                break;
            }
            drop(store);
            assert!(start.elapsed().as_secs() < 5);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

#[test]
fn suspend_then_reopen_discards_stale_media_and_delivers_new_request() {
    let pair: Arc<(Mutex<AsyncMediaStore>, Condvar)> = Default::default();
    let enqueue = |key: &str| {
        let mut store = pair.0.lock().unwrap();
        let generation = store.generation;
        store.in_flight.insert(key.to_owned());
        store.queue.push_back(MediaJob {
            generation,
            key: key.to_owned(),
            kind: MediaJobKind::ImageThumb(PathBuf::new()),
            notify_hwnd: 0,
        });
        wake_worker(&pair, &mut store, 1);
    };
    enqueue("old");
    discard_media(&pair, true);
    enqueue("new");
    let start = std::time::Instant::now();
    loop {
        let mut store = pair.0.lock().unwrap();
        assert!(store.ready.get("old").is_none());
        assert!(!store.suspended);
        if store.ready.get("new").is_some() {
            assert!(store.in_flight.is_empty());
            break;
        }
        drop(store);
        assert!(start.elapsed().as_secs() < 5);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
