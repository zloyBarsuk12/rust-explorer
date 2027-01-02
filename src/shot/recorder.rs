mod output;
use crate::settings::RecordingFormat;
use std::ffi::c_void;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, ValidateRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::shot::capture::{capture_rect, next_shot_path, CapturedImage};

static RECORDING_ACTIVE: AtomicBool = AtomicBool::new(false);

struct RecordingActiveGuard;

impl Drop for RecordingActiveGuard {
    fn drop(&mut self) {
        RECORDING_ACTIVE.store(false, Ordering::SeqCst);
    }
}

struct RecPillState {
    hwnd: HWND,
    stop_flag: Arc<AtomicBool>,
    start_time: Instant,
    factory: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    fmt: IDWriteTextFormat,
    b_bg: Option<ID2D1SolidColorBrush>,
    b_red: Option<ID2D1SolidColorBrush>,
    b_text: Option<ID2D1SolidColorBrush>,
    utf16_buf: Vec<u16>,
}

const REC_W: i32 = 204;
const REC_H: i32 = 38;

/// Starts recording `rect` at ~10 FPS in the selected output format,
/// displaying a compact floating red `● REC 00:05  [■ Стоп]` pill outside the capture area.
pub fn start_screen_recording(rect: RECT, main_hwnd: HWND) {
    if RECORDING_ACTIVE.swap(true, Ordering::SeqCst) {
        return;
    }

    let format = crate::window::recording_format(main_hwnd);
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_worker = stop_flag.clone();

    // Position the floating REC pill inside the target monitor work area (above, below, or top-right)
    let work = unsafe {
        let hmon = MonitorFromPoint(
            POINT {
                x: (rect.left + rect.right) / 2,
                y: (rect.top + rect.bottom) / 2,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: GetSystemMetrics(SM_CXSCREEN).max(800),
                bottom: GetSystemMetrics(SM_CYSCREEN).max(600),
            }
        }
    };
    let min_x = work.left + 10;
    let max_x = (work.right - REC_W - 10).max(min_x);
    let px = ((rect.left + rect.right) / 2 - REC_W / 2).clamp(min_x, max_x);
    let py = if rect.top - REC_H - 10 >= work.top + 6 {
        rect.top - REC_H - 10
    } else if rect.bottom + REC_H + 10 <= work.bottom - 6 {
        rect.bottom + 10
    } else {
        // Fullscreen region: keep Stop pill clearly visible at top of monitor work area
        // (DWM WDA_EXCLUDEFROMCAPTURE hides it from BitBlt frames!)
        work.top + 14
    };

    let pill_raw = create_rec_pill(px, py, stop_flag)
        .map(|h| h.0 as isize)
        .unwrap_or(0);

    std::thread::spawn(move || {
        let _active_guard = RecordingActiveGuard;
        let rw = (rect.right - rect.left).max(16);
        let rh = (rect.bottom - rect.top).max(16);
        // Scale down large horizontal or tall vertical captures so GIF stays fast & bounded in RAM
        let scale_div = if rw > 960 || rh > 720 { 2 } else { 1 };
        let gif_path = next_shot_path("rec", "gif");
        let temp_path = gif_path.with_extension("gif.partial");
        let mut gif = None;
        let mut last_frame = None;
        let start = Instant::now();

        while !stop_worker.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(60) {
            let t0 = Instant::now();
            if let Some(frame) = capture_rect(rect.left, rect.top, rw, rh) {
                let f = if scale_div > 1 {
                    downsample_2x(&frame)
                } else {
                    frame
                };
                let writer = match gif.as_mut() {
                    Some(writer) => writer,
                    None => match GifWriter::new(&temp_path, &f) {
                        Ok(writer) => gif.insert(writer),
                        Err(_) => break,
                    },
                };
                let delay = last_frame.map_or(10, |t| {
                    (t0.duration_since(t).as_millis() / 10).clamp(1, 65535) as u16
                });
                if writer.push(&f, delay).is_err() {
                    gif = None;
                    break;
                }
                last_frame = Some(t0);
            }
            let elapsed = t0.elapsed();
            let target = Duration::from_millis(100); // 10 FPS
            if elapsed < target {
                std::thread::sleep(target - elapsed);
            }
        }

        if pill_raw != 0 {
            unsafe {
                let _ = PostMessageW(HWND(pill_raw as *mut c_void), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }

        if let Some(writer) = gif {
            let result = writer.finish().and_then(|_| {
                output::save(&temp_path, &gif_path, format, try_transcode_mp4)
            });
            let warning = match result {
                Ok(RecordingFormat::Gif) if format != RecordingFormat::Gif => Some(crate::lang::t(
                    "Не удалось создать MP4. Запись сохранена в GIF. Проверьте FFmpeg.",
                    "MP4 conversion failed. Saved as GIF. Check FFmpeg.",
                )),
                Err(_) => Some(crate::lang::t(
                    "Не удалось завершить сохранение. Проверьте папку записи и свободное место.",
                    "Could not finish saving. Check the recording folder and free space.",
                )),
                _ => None,
            };
            if let Some(dir) = gif_path.parent() {
                unsafe { crate::activate_existing_explorer_window(Some(dir),false); }
            }
            if let Some(message) = warning {
                unsafe {
                    MessageBoxW(None, &HSTRING::from(message), w!("RustShot"), MB_OK | MB_ICONWARNING);
                }
            }
        } else if last_frame.is_some() {
            let _ = std::fs::remove_file(temp_path);
        }
    });
}

fn try_transcode_mp4(gif_path: &Path, mp4_path: &Path) -> bool {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let executable = std::env::current_exe().ok().map(|p| p.with_file_name("ffmpeg.exe"))
        .filter(|p| p.is_file()).unwrap_or_else(|| "ffmpeg.exe".into());
    std::process::Command::new(executable)
        .args(["-nostdin", "-v", "error", "-n", "-xerror", "-f", "gif", "-i"])
        .arg(gif_path)
        .args(["-movflags", "faststart", "-pix_fmt", "yuv420p",
               "-vf", "scale=trunc(iw/2)*2:trunc(ih/2)*2"])
        .arg(mp4_path)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn downsample_2x(img: &CapturedImage) -> CapturedImage {
    let nw = (img.width / 2).max(1);
    let nh = (img.height / 2).max(1);
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    for y in 0..nh {
        for x in 0..nw {
            let src = (((y * 2) * img.width + (x * 2)) * 4) as usize;
            let dst = ((y * nw + x) * 4) as usize;
            out[dst..dst + 4].copy_from_slice(&img.bgra[src..src + 4]);
        }
    }
    CapturedImage {
        width: nw,
        height: nh,
        bgra: out.into(),
    }
}

// ---------------- COMPACT PURE-RUST ANIMATED GIF89a ENCODER (6x6x6 + GRAY PALETTE) ----------------

struct GifWriter {
    file: BufWriter<File>,
    indexed: Vec<u8>,
    width: u16,
    height: u16,
}

impl GifWriter {
    fn new(path: &Path, frame: &CapturedImage) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let w = frame.width as u16;
        let h = frame.height as u16;
        let mut f = BufWriter::new(File::create_new(path)?);

        // Header + Logical Screen Descriptor (256-color Global Color Table)
        f.write_all(b"GIF89a")?;
        f.write_all(&w.to_le_bytes())?;
        f.write_all(&h.to_le_bytes())?;
        f.write_all(&[0xF7, 0x00, 0x00])?; // GCT flag=1, color res=7, size=7 (256 colors)

        // 256-color Global Palette: 216 (6x6x6) RGB cube + 40 grayscale shades
        for r in 0..6u8 {
            for g in 0..6u8 {
                for b in 0..6u8 {
                    f.write_all(&[r * 51, g * 51, b * 51])?;
                }
            }
        }
        for i in 0..40u8 {
            let v = ((i as u16 * 255) / 39) as u8;
            f.write_all(&[v, v, v])?;
        }

        // NETSCAPE2.0 Infinite Loop Application Extension
        f.write_all(&[
            0x21, 0xFF, 0x0B, b'N', b'E', b'T', b'S', b'C', b'A', b'P', b'E', b'2', b'.', b'0', 0x03, 0x01,
            0x00, 0x00, 0x00,
        ])?;

        Ok(Self {
            file: f,
            indexed: vec![0; w as usize * h as usize],
            width: w,
            height: h,
        })
    }

    fn push(&mut self, frame: &CapturedImage, delay_cs: u16) -> std::io::Result<()> {
        let (w, h) = (self.width, self.height);
        let f = &mut self.file;
        let indexed = &mut self.indexed;
        // Graphic Control Extension
        f.write_all(&[0x21, 0xF9, 0x04, 0x04])?;
        f.write_all(&delay_cs.to_le_bytes())?;
        f.write_all(&[0x00, 0x00])?;

        // Image Descriptor
        f.write_all(&[0x2C])?;
        f.write_all(&0u16.to_le_bytes())?;
        f.write_all(&0u16.to_le_bytes())?;
        f.write_all(&w.to_le_bytes())?;
        f.write_all(&h.to_le_bytes())?;
        f.write_all(&[0x00])?;

        // Quantize BGRA -> 6x6x6 cube index
        for (i, px) in frame.bgra.chunks_exact(4).take(indexed.len()).enumerate() {
            let b = ((px[0] as u16 * 5 + 127) / 255) as u8;
            let g = ((px[1] as u16 * 5 + 127) / 255) as u8;
            let r = ((px[2] as u16 * 5 + 127) / 255) as u8;
            indexed[i] = r * 36 + g * 6 + b;
        }

        lzw_encode_gif(indexed, f)
    }

    fn finish(mut self) -> std::io::Result<()> {
        let f = &mut self.file;
        f.write_all(&[0x3B])?; // GIF Trailer
        f.flush()
    }
}

#[test]
fn gif_reuses_one_index_buffer() {
    let path = std::env::temp_dir().join(format!("re-gif-{}.gif", std::process::id()));
    let frame = CapturedImage {
        width: 128,
        height: 72,
        bgra: vec![127; 128 * 72 * 4].into(),
    };
    let mut writer = GifWriter::new(&path, &frame).unwrap();
    let ptr = writer.indexed.as_ptr();
    for _ in 0..60 {
        writer.push(&frame, 10).unwrap();
    }
    assert_eq!(ptr, writer.indexed.as_ptr());
    writer.finish().unwrap();
    let data = std::fs::read(&path).unwrap();
    assert!(data.starts_with(b"GIF89a") && data.ends_with(&[0x3b]));
    std::fs::remove_file(path).unwrap();
}

fn lzw_encode_gif<W: Write>(pixels: &[u8], out: &mut W) -> std::io::Result<()> {
    let min_code_size = 8u8;
    out.write_all(&[min_code_size])?;

    let clear_code: u16 = 256;
    let eoi_code: u16 = 257;
    let mut next_code: u16 = 258;
    let mut code_size: u8 = 9;

    // Simple flat hash table for super-fast LZW (8192 slots)
    const TABLE_SZ: usize = 8192;
    let mut keys = vec![u32::MAX; TABLE_SZ];
    let mut vals = vec![0u16; TABLE_SZ];

    let mut bit_buf: u32 = 0;
    let mut bit_cnt: u8 = 0;
    let mut sub_block = [0u8; 255];
    let mut sub_len: usize = 0;

    let mut emit = |code: u16, csize: u8, out: &mut W| -> std::io::Result<()> {
        bit_buf |= (code as u32) << bit_cnt;
        bit_cnt += csize;
        while bit_cnt >= 8 {
            sub_block[sub_len] = (bit_buf & 0xFF) as u8;
            sub_len += 1;
            bit_buf >>= 8;
            bit_cnt -= 8;
            if sub_len == 255 {
                out.write_all(&[255])?;
                out.write_all(&sub_block)?;
                sub_len = 0;
            }
        }
        Ok(())
    };

    emit(clear_code, code_size, out)?;
    if !pixels.is_empty() {
        let mut prefix = pixels[0] as u16;
        for &k in &pixels[1..] {
            let key = ((prefix as u32) << 8) | (k as u32);
            let mut slot = ((key.wrapping_mul(2654435761)) >> 19) as usize & (TABLE_SZ - 1);
            let mut found = None;
            while keys[slot] != u32::MAX {
                if keys[slot] == key {
                    found = Some(vals[slot]);
                    break;
                }
                slot = (slot + 1) & (TABLE_SZ - 1);
            }
            if let Some(code) = found {
                prefix = code;
            } else {
                emit(prefix, code_size, out)?;
                if next_code < 4096 {
                    keys[slot] = key;
                    vals[slot] = next_code;
                    if next_code == (1u16 << code_size) && code_size < 12 {
                        code_size += 1;
                    }
                    next_code += 1;
                } else {
                    emit(clear_code, code_size, out)?;
                    keys.fill(u32::MAX);
                    next_code = 258;
                    code_size = 9;
                }
                prefix = k as u16;
            }
        }
        emit(prefix, code_size, out)?;
    }
    emit(eoi_code, code_size, out)?;

    if bit_cnt > 0 {
        sub_block[sub_len] = (bit_buf & 0xFF) as u8;
        sub_len += 1;
    }
    if sub_len > 0 {
        out.write_all(&[sub_len as u8])?;
        out.write_all(&sub_block[..sub_len])?;
    }
    out.write_all(&[0x00]) // Block terminator
}

// ---------------- FLOATING REC PILL WINDOW ----------------

fn create_rec_pill(x: i32, y: i32, stop_flag: Arc<AtomicBool>) -> Option<HWND> {
    let instance = unsafe { GetModuleHandleW(None).ok()? };
    let cls = w!("RustShotRecPillClass");
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(rec_pill_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
            lpszClassName: cls,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
    let factory: ID2D1Factory =
        unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()? };
    let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()? };
    let fmt = unsafe {
        let f = dwrite
            .CreateTextFormat(
                w!("Segoe UI Variable Text"),
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                12.5,
                w!("ru-ru"),
            )
            .ok()?;
        let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        let _ = f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
        f
    };

    let st = Box::new(RecPillState {
        hwnd: HWND::default(),
        stop_flag,
        start_time: Instant::now(),
        factory,
        target: None,
        fmt,
        b_bg: None,
        b_red: None,
        b_text: None,
        utf16_buf: Vec::with_capacity(64),
    });
    let ptr = Box::into_raw(st);
    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            cls,
            w!("Rust Shot REC"),
            WS_POPUP,
            x,
            y,
            REC_W,
            REC_H,
            None,
            None,
            instance,
            None,
        )
    } {
        Ok(h) => {
            unsafe {
                (*ptr).hwnd = h;
                SetWindowLongPtrW(h, GWLP_USERDATA, ptr as isize);
            }
            h
        }
        Err(_) => {
            unsafe {
                let _ = Box::from_raw(ptr);
            }
            return None;
        }
    };
    unsafe {
        let corner: u32 = 2;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const c_void,
            4,
        );
        // Exclude the floating Stop pill from screen capture on Win10 2004+ / Win11!
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetTimer(hwnd, 1, 500, None);
    }
    Some(hwnd)
}

unsafe extern "system" fn rec_pill_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RecPillState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER => {
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            st.stop_flag.store(true, Ordering::SeqCst);
            let _ = (st,);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_PAINT => {
            if st.target.is_none() {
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
                    hwnd,
                    pixelSize: D2D_SIZE_U { width: REC_W as u32, height: REC_H as u32 },
                    presentOptions: D2D1_PRESENT_OPTIONS_NONE,
                };
                if let Ok(rt) = crate::graphics::hwnd_target(&st.factory, &rt_props, &hwnd_props) {
                    if let Ok(base) = rt.cast::<ID2D1RenderTarget>() {
                        st.b_bg = base.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.11, g: 0.12, b: 0.16, a: 0.96 }, None).ok();
                        st.b_red = base.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.92, g: 0.24, b: 0.28, a: 1.0 }, None).ok();
                        st.b_text = base.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.96, g: 0.97, b: 1.0, a: 1.0 }, None).ok();
                    }
                    st.target = Some(rt);
                }
            }
            if let (Some(rt), Some(bg), Some(red), Some(txt)) =
                (st.target.as_ref(), st.b_bg.as_ref(), st.b_red.as_ref(), st.b_text.as_ref())
            {
                let secs = st.start_time.elapsed().as_secs();
                let label = format!("● REC {:02}:{:02}   ■ Стоп", secs / 60, secs % 60);
                st.utf16_buf.clear();
                st.utf16_buf.extend(label.encode_utf16());
                rt.BeginDraw();
                rt.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: REC_W as f32, bottom: REC_H as f32 }, bg);
                rt.DrawRectangle(&D2D_RECT_F { left: 1.0, top: 1.0, right: REC_W as f32 - 1.0, bottom: REC_H as f32 - 1.0 }, red, 1.5, None);
                rt.DrawText(&st.utf16_buf, &st.fmt, &D2D_RECT_F { left: 0.0, top: 0.0, right: REC_W as f32, bottom: REC_H as f32 }, txt, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                if rt.EndDraw(None, None).is_err() {
                    st.target = None;
                    st.b_bg = None;
                    st.b_red = None;
                    st.b_text = None;
                }
            }
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, 1);
            st.stop_flag.store(true, Ordering::SeqCst);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = Box::from_raw(ptr);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
pub fn is_recording() -> bool {
    RECORDING_ACTIVE.load(Ordering::SeqCst)
}
