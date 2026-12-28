//! Windows HDR desktops use linear scRGB. Convert before the 8-bit editor and PNG.
use windows::{
    core::Interface,
    Graphics::{
        Capture::*,
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::System::WinRT::{Direct3D11::*, Graphics::Capture::IGraphicsCaptureItemInterop},
    Win32::{
        Devices::Display::*,
        Foundation::{HMODULE, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
    },
};

unsafe fn displays() -> Option<Vec<([u16; 32], u32)>> {
    let (mut n, mut m) = (0, 0);
    GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n, &mut m)
        .ok()
        .ok()?;
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); m as usize];
    QueryDisplayConfig(
        QDC_ONLY_ACTIVE_PATHS,
        &mut n,
        paths.as_mut_ptr(),
        &mut m,
        modes.as_mut_ptr(),
        None,
    )
    .ok()
    .ok()?;
    let mut result = Vec::new();
    for path in paths.iter().take(n as usize) {
        let target = path.targetInfo;
        let source = path.sourceInfo;
        let mut state = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO::default();
        state.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
            size: std::mem::size_of_val(&state) as u32,
            adapterId: target.adapterId,
            id: target.id,
        };
        if DisplayConfigGetDeviceInfo(&mut state.header) != 0 || state.Anonymous.value & 2 == 0 {
            continue;
        }
        let mut level = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
        level.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
            size: std::mem::size_of_val(&level) as u32,
            ..state.header
        };
        let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        name.header = DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: std::mem::size_of_val(&name) as u32,
            adapterId: source.adapterId,
            id: source.id,
        };
        if DisplayConfigGetDeviceInfo(&mut name.header) == 0
            && DisplayConfigGetDeviceInfo(&mut level.header) == 0
            && level.SDRWhiteLevel >= 1000
        {
            result.push((name.viewGdiDeviceName, level.SDRWhiteLevel));
        }
    }
    Some(result)
}
fn channel_table(white: u32) -> Vec<u8> {
    // One conversion per possible positive binary16 value, not per pixel.
    let mut lut = vec![0; 65536];
    for bits in 1u32..0x7c00 {
        let e = bits >> 10;
        let linear = if e == 0 {
            bits as f32 / 16777216.
        } else {
            f32::from_bits(((e + 112) << 23) | ((bits & 1023) << 13))
        };
        let x = (linear * (1000. / white as f32)).min(1.);
        let srgb = if x <= 0.0031308 {
            12.92 * x
        } else {
            1.055 * x.powf(1. / 2.4) - 0.055
        };
        lut[bits as usize] = (srgb * 255.).round() as u8;
    }
    lut
}
struct Capture {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
}
impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
unsafe fn read_output(
    adapter: &IDXGIAdapter1,
    out: &IDXGIOutput6,
    monitor: RECT,
    area: RECT,
    dest: &mut [u8],
    white: u32,
) -> Option<()> {
    let x = area.left.max(monitor.left);
    let y = area.top.max(monitor.top);
    let width = area.right.min(monitor.right) - x;
    let height = area.bottom.min(monitor.bottom) - y;
    if width <= 0 || height <= 0 {
        return None;
    }
    let mut device = None;
    let mut context = None;
    let adapter: IDXGIAdapter = adapter.cast().ok()?;
    D3D11CreateDevice(
        &adapter,
        D3D_DRIVER_TYPE_UNKNOWN,
        HMODULE::default(),
        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        None,
        D3D11_SDK_VERSION,
        Some(&mut device),
        None,
        Some(&mut context),
    )
    .ok()?;
    let dev = device?;
    let ctx = context?;
    let iface: IDXGIDevice = dev.cast().ok()?;
    let device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&iface)
        .ok()?
        .cast()
        .ok()?;
    let factory =
        windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().ok()?;
    let item: GraphicsCaptureItem = factory
        .CreateForMonitor(out.GetDesc1().ok()?.Monitor)
        .ok()?;
    let size = item.Size().ok()?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &device,
        DirectXPixelFormat::R16G16B16A16Float,
        1,
        size,
    )
    .ok()?;
    let session = pool.CreateCaptureSession(&item).ok()?;
    let _ = session.SetIsCursorCaptureEnabled(false);
    let capture = Capture { session, pool };
    capture.session.StartCapture().ok()?;
    let start = std::time::Instant::now();
    let frame = loop {
        if let Ok(frame) = capture.pool.TryGetNextFrame() {
            break frame;
        }
        if start.elapsed() > std::time::Duration::from_millis(450) {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(3));
    };
    let surface: IDirect3DDxgiInterfaceAccess = frame.Surface().ok()?.cast().ok()?;
    let src: ID3D11Texture2D = surface.GetInterface().ok()?;
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    src.GetDesc(&mut desc);
    #[cfg(test)]
    println!(
        "DXGI format {} {}x{} white {}",
        desc.Format.0, desc.Width, desc.Height, white
    );
    if desc.Format != DXGI_FORMAT_R16G16B16A16_FLOAT
        || desc.Width != (monitor.right - monitor.left) as u32
        || desc.Height != (monitor.bottom - monitor.top) as u32
    {
        return None;
    }
    let mut staging = None;
    let (w, h) = (width as u32, height as u32);
    let band = h.min(128);
    dev.CreateTexture2D(
        &D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: band,
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            ..desc
        },
        None,
        Some(&mut staging),
    )
    .ok()?;
    let staging = staging?;
    let lut = channel_table(white);
    let left = (x - monitor.left) as u32;
    let top = (y - monitor.top) as u32;
    let stride = (area.right - area.left) as usize * 4;
    for row in (0..h).step_by(band as usize) {
        let rows = band.min(h - row);
        let rect = D3D11_BOX {
            left,
            top: top + row,
            front: 0,
            right: left + w,
            bottom: top + row + rows,
            back: 1,
        };
        ctx.CopySubresourceRegion(&staging, 0, 0, 0, 0, &src, 0, Some(&rect));
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut map))
            .ok()?;
        if map.pData.is_null() || map.RowPitch < w * 8 {
            ctx.Unmap(&staging, 0);
            return None;
        }
        for r in 0..rows {
            let src = std::slice::from_raw_parts(
                map.pData
                    .cast::<u8>()
                    .add(r as usize * map.RowPitch as usize)
                    .cast::<u16>(),
                w as usize * 4,
            );
            let off = ((y - area.top) as usize + (row + r) as usize) * stride
                + (x - area.left) as usize * 4;
            for (p, d) in src
                .chunks_exact(4)
                .zip(dest[off..off + w as usize * 4].chunks_exact_mut(4))
            {
                d.copy_from_slice(&[
                    lut[p[2] as usize],
                    lut[p[1] as usize],
                    lut[p[0] as usize],
                    255,
                ]);
            }
        }
        ctx.Unmap(&staging, 0);
    }
    Some(())
}
pub(super) fn correct(area: RECT, pixels: &mut [u8]) -> usize {
    unsafe {
        let Some(screens) = displays() else { return 0 };
        if screens.is_empty() {
            return 0;
        }
        let _apartment = super::ImagingApartment::enter();
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return 0;
        };
        let mut updated = 0;
        for i in 0..32 {
            let Ok(adapter) = factory.EnumAdapters1(i) else {
                break;
            };
            for j in 0..32 {
                let Ok(output) = adapter.EnumOutputs(j) else {
                    break;
                };
                let Ok(out) = output.cast::<IDXGIOutput6>() else {
                    continue;
                };
                let Ok(desc) = out.GetDesc1() else { continue };
                if !desc.AttachedToDesktop.as_bool()
                    || desc.ColorSpace != DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
                {
                    continue;
                }
                let Some((_, white)) = screens.iter().find(|(name, _)| name == &desc.DeviceName)
                else {
                    continue;
                };
                if read_output(
                    &adapter,
                    &out,
                    desc.DesktopCoordinates,
                    area,
                    pixels,
                    *white,
                )
                .is_some()
                {
                    updated += 1
                }
            }
        }
        updated
    }
}
#[test]
#[ignore = "interactive HDR desktop with synthetic test patches"]
fn fp16_hdr_probe() {
    use windows::{
        core::w,
        Win32::{Foundation::*, Graphics::Gdi::*, UI::WindowsAndMessaging::*},
    };
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
        let values = [0u32, 32, 64, 96, 128, 160, 192, 208, 224, 235, 245, 255];
        let win = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("STATIC"),
            None,
            WS_POPUP | WS_VISIBLE,
            240,
            230,
            480,
            60,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let _ = UpdateWindow(win);
        let factory = CreateDXGIFactory1::<IDXGIFactory2>().unwrap();
        let adapter: IDXGIAdapter = factory.EnumAdapters1(0).unwrap().cast().unwrap();
        let mut device = None;
        let mut context = None;
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .unwrap();
        let dev = device.unwrap();
        let ctx = context.unwrap();
        let swap: IDXGISwapChain3 = factory
            .CreateSwapChainForHwnd(
                &dev,
                win,
                &DXGI_SWAP_CHAIN_DESC1 {
                    Width: 480,
                    Height: 60,
                    Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                    ..Default::default()
                },
                None,
                None,
            )
            .unwrap()
            .cast()
            .unwrap();
        swap.SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709)
            .unwrap();
        let dest: ID3D11Texture2D = swap.GetBuffer(0).unwrap();
        let level = displays().unwrap()[0].1 as f32 / 1000.;
        let mut data = vec![0u16; 480 * 60 * 4];
        for (i, p) in data.chunks_exact_mut(4).enumerate() {
            let v = values[(i % 480) / 40] as f32 / 255.;
            let x = (if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055f32).powf(2.4)
            }) * level;
            let u = if v == 0. {
                0
            } else {
                ((x.to_bits() >> 13) - (112 << 10)) as u16
            };
            p.copy_from_slice(&[u, u, u, 0x3c00])
        }
        ctx.UpdateSubresource(&dest, 0, None, data.as_ptr().cast(), 480 * 8, 0);
        swap.Present(1, DXGI_PRESENT(0)).ok().unwrap();
        let _ = windows::Win32::Graphics::Dwm::DwmFlush();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let mut r = RECT::default();
        GetWindowRect(win, &mut r).unwrap();
        let mut p = super::capture::capture_rect(r.left, r.top, 480, 60)
            .unwrap()
            .bgra
            .to_vec();
        let samples = |a: &[u8]| {
            (0..12)
                .map(|i| a[(480 * 30 + i * 40 + 20) * 4 + 2])
                .collect::<Vec<_>>()
        };
        println!("old {:?}", samples(&p));
        let n = correct(r, &mut p);
        println!("HDR {n} {:?}", samples(&p));
        let start = std::time::Instant::now();
        let (vx, vy, img) = super::capture::capture_overlay().unwrap();
        let crop = img.crop((r.left - vx) as u32, (r.top - vy) as u32, 480, 60);
        println!("overlay {:?} {:?}", start.elapsed(), samples(&crop.bgra));
        drop(img);
        let (vx, vy, full) = super::capture::capture_virtual_screen().unwrap();
        let _ = DestroyWindow(win);
        assert_eq!(n, 1);
        for (i, &v) in values.iter().enumerate() {
            let (red, green, blue) = full.pixel_rgb(
                (r.left - vx) as u32 + i as u32 * 40 + 20,
                (r.top - vy) as u32 + 30,
            );
            for b in [red, green, blue, samples(&crop.bgra)[i], samples(&p)[i]] {
                assert!(b.abs_diff(v as u8) <= 1)
            }
        }
        // Never persist desktop content outside the synthetic chart.
        if crop.bgra.chunks_exact(4).enumerate().all(|(i, b)| {
            b[0].abs_diff(values[(i % 480) / 40] as u8) <= 1 && b[0] == b[1] && b[1] == b[2]
        }) {
            crop.save_png(&std::env::temp_dir().join("rustshot-test-ramp.png"))
                .unwrap();
        }
    }
}
#[test]
fn white_relative_srgb() {
    let normal = channel_table(1000);
    assert_eq!(normal[0], 0);
    assert_eq!(normal[0x3800], 188);
    assert_eq!(normal[0x3c00], 255);
    assert_eq!(normal[0xbc00], 0);
    let bright = channel_table(3000);
    assert_eq!(bright[0x4200], 255);
    assert_eq!(bright[0x3e00], 188);
    assert!(bright[..0x7c00].windows(2).all(|p| p[0] <= p[1]));
    assert_eq!(bright[0x7e00], 0);
}
