//! Read the compact sensor via WDDM without loading the NVIDIA user-mode stack.
use std::ffi::c_void;

// Windows SDK d3dkmthk.h. D3DKMT handles are 32-bit even on x64.
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Adapter {
    handle: u32,
    luid: [u32; 2],
    sources: u32,
    precise: i32,
}
#[repr(C)]
struct Adapters {
    count: u32,
    entries: *mut Adapter,
}
#[repr(C)]
struct Query {
    handle: u32,
    kind: u32,
    data: *mut c_void,
    size: u32,
}
#[repr(C)]
#[derive(Default)]
struct Performance {
    index: u32,
    reserved: u32,
    clocks_and_bandwidth: [u64; 5],
    rpm: u32,
    power: u32,
    deci_c: u32,
    power_state: u8,
    padding: [u8; 3],
}

#[link(name = "gdi32")]
extern "system" {
    fn D3DKMTEnumAdapters2(list: *mut Adapters) -> i32;
    fn D3DKMTQueryAdapterInfo(query: *mut Query) -> i32;
    fn D3DKMTCloseAdapter(handle: *const u32) -> i32;
}

fn query<T>(handle: u32, kind: u32, data: &mut T) -> bool {
    let mut request = Query {
        handle,
        kind,
        data: std::ptr::from_mut(data).cast(),
        size: std::mem::size_of::<T>() as u32,
    };
    unsafe { D3DKMTQueryAdapterInfo(&mut request) == 0 }
}

pub fn nvidia_sensor() -> Option<(f32, u32)> {
    let mut entries = [Adapter::default(); 16];
    let mut list = Adapters {
        count: entries.len() as u32,
        entries: entries.as_mut_ptr(),
    };
    if unsafe { D3DKMTEnumAdapters2(&mut list) } != 0 {
        return None;
    }
    let mut result = None;
    for adapter in entries.iter().take(list.count as usize) {
        let handle = adapter.handle;
        // Physical adapter index followed by D3DKMT_DEVICE_IDS.
        let mut ids = [0u32; 7];
        if result.is_none() && query(handle, 31, &mut ids) && ids[1] == 0x10de {
            let mut perf = Performance::default();
            if query(handle, 62, &mut perf) && (1..=1500).contains(&perf.deci_c) && perf.rpm < 10000
            {
                result = Some((perf.deci_c as f32 / 10.0, perf.rpm));
            }
        }
        // Enumeration opens every returned adapter, including software devices.
        unsafe { D3DKMTCloseAdapter(&handle) };
    }
    result
}

#[test]
fn sdk_layouts() {
    assert_eq!(std::mem::size_of::<Adapter>(), 20);
    assert_eq!(std::mem::size_of::<Performance>(), 64);
    assert_eq!(std::mem::offset_of!(Performance, rpm), 48);
}
