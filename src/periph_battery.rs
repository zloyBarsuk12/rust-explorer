use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid, HidD_GetPreparsedData,
    HidP_GetCaps, HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PeriphKind {
    Mouse,
    Keyboard,
    Gamepad,
    Headset,
}

#[derive(Clone, Debug)]
pub struct PeriphBattery {
    pub kind: PeriphKind,
    pub name: &'static str,
    /// `Some(0..=100)` when a live or recently cached reading is available; `None` if dongle is plugged in but device is sleeping/off.
    pub percent: Option<u8>,
    pub charging: bool,
    pub sleeping: bool,
}

#[derive(Clone, Debug, Default)]
pub struct PeriphBatterySnapshot {
    pub devices: Vec<PeriphBattery>,
}

struct CachedReading {
    percent: u8,
    charging: bool,
    updated_at: Instant,
}

struct SharedState {
    snapshot: Mutex<PeriphBatterySnapshot>,
    wake_lock: Mutex<u64>,
    wake_cv: Condvar,
}

static STATE: OnceLock<Arc<SharedState>> = OnceLock::new();

fn state() -> &'static Arc<SharedState> {
    STATE.get_or_init(|| {
        let shared = Arc::new(SharedState {
            snapshot: Mutex::new(PeriphBatterySnapshot::default()),
            wake_lock: Mutex::new(0),
            wake_cv: Condvar::new(),
        });
        let bg = Arc::clone(&shared);
        let _ = std::thread::Builder::new()
            .name("periph-battery".into())
            .spawn(move || poll_loop(bg));
        shared
    })
}

/// Ensures the background poller is running and returns the latest peripheral battery snapshot.
pub fn get_periph_snapshot() -> PeriphBatterySnapshot {
    let s = state();
    s.snapshot
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

/// Triggers an immediate out-of-band HID battery poll on the background thread.
pub fn trigger_periph_refresh() {
    let s = state();
    if let Ok(mut seq) = s.wake_lock.lock() {
        *seq = seq.wrapping_add(1);
        s.wake_cv.notify_all();
    }
}

fn poll_loop(shared: Arc<SharedState>) {
    let mut cache: [Option<CachedReading>; 4] = [None, None, None, None];
    let mut razer_seq: u8 = 0;

    // Slight startup delay so initial window/taskbar creation stays instantaneous.
    std::thread::sleep(Duration::from_millis(900));

    let mut last_wake = 0u64;
    loop {
        let snap = poll_all_devices(&mut cache, &mut razer_seq);
        if let Ok(mut guard) = shared.snapshot.lock() {
            *guard = snap;
        }

        if let Ok(mut w) = shared.wake_lock.lock() {
            if *w == last_wake {
                let (guard, _) = shared
                    .wake_cv
                    .wait_timeout(w, Duration::from_secs(30))
                    .unwrap_or_else(|e| e.into_inner());
                w = guard;
            }
            last_wake = *w;
        }
    }
}

fn kind_slot(kind: PeriphKind) -> usize {
    match kind {
        PeriphKind::Mouse => 0,
        PeriphKind::Keyboard => 1,
        PeriphKind::Gamepad => 2,
        PeriphKind::Headset => 3,
    }
}

fn update_cache_and_push(
    out: &mut Vec<PeriphBattery>,
    cache: &mut [Option<CachedReading>; 4],
    kind: PeriphKind,
    name: &'static str,
    dongle_present: bool,
    live: Option<(u8, bool)>,
    keep_when_sleeping: bool,
) {
    let slot = kind_slot(kind);
    if !dongle_present {
        cache[slot] = None;
        return;
    }
    if let Some((pct, chg)) = live {
        let pct = pct.min(100);
        cache[slot] = Some(CachedReading {
            percent: pct,
            charging: chg,
            updated_at: Instant::now(),
        });
        out.push(PeriphBattery {
            kind,
            name,
            percent: Some(pct),
            charging: chg,
            sleeping: false,
        });
    } else if let Some(c) = &cache[slot] {
        // Keep last reading for up to 15 minutes while wireless device is in idle sleep
        if c.updated_at.elapsed() < Duration::from_secs(15 * 60) {
            out.push(PeriphBattery {
                kind,
                name,
                percent: Some(c.percent),
                charging: c.charging,
                sleeping: true,
            });
        } else if keep_when_sleeping {
            out.push(PeriphBattery {
                kind,
                name,
                percent: None,
                charging: false,
                sleeping: true,
            });
        }
    } else if keep_when_sleeping {
        out.push(PeriphBattery {
            kind,
            name,
            percent: None,
            charging: false,
            sleeping: true,
        });
    }
}

pub fn poll_all_devices_once() -> PeriphBatterySnapshot {
    let mut cache: [Option<CachedReading>; 4] = [None, None, None, None];
    let mut seq = 0u8;
    poll_all_devices(&mut cache, &mut seq)
}

fn poll_all_devices(
    cache: &mut [Option<CachedReading>; 4],
    razer_seq: &mut u8,
) -> PeriphBatterySnapshot {
    let hid_list = enumerate_hid_interfaces();
    let mut devices = Vec::with_capacity(4);

    // 1. Logitech G Pro X Superlight (and other Lightspeed HID++ 2.0 receivers)
    let logi_if = hid_list.iter().find(|d| {
        d.vid == 0x046D
            && matches!(d.pid, 0xC54D | 0xC547 | 0xC539 | 0xC548 | 0xC52B)
            && d.usage_page == 0xFF00
            && d.usage == 0x0002
            && d.in_len >= 20
            && d.out_len >= 20
    });
    let logi_live = logi_if.and_then(|d| query_logitech_hidpp(&d.path));
    update_cache_and_push(
        &mut devices,
        cache,
        PeriphKind::Mouse,
        "Logitech Superlight",
        logi_if.is_some(),
        logi_live,
        true,
    );

    // 2. Ajazz AK832 Pro (2.4 GHz dongle 05AC:024F, FF60:0061, 33-byte report)
    let ajazz_if = hid_list.iter().find(|d| {
        d.vid == 0x05AC
            && d.pid == 0x024F
            && d.usage_page == 0xFF60
            && d.usage == 0x0061
            && d.in_len == 33
            && d.out_len == 33
    });
    let ajazz_live = ajazz_if.and_then(|d| query_ajazz_dongle(&d.path));
    update_cache_and_push(
        &mut devices,
        cache,
        PeriphKind::Keyboard,
        "Ajazz AK832",
        ajazz_if.is_some(),
        ajazz_live,
        false, // Hide if 2.4G dongle firmware does not report battery
    );

    // 3. Flydigi Apex 5 (2.4 GHz dongle 37D7:2501, FFA0:0001, 32-byte report)
    let fly_if = hid_list.iter().find(|d| {
        d.vid == 0x37D7
            && d.pid == 0x2501
            && d.usage_page == 0xFFA0
            && d.usage == 0x0001
            && d.in_len >= 32
            && d.out_len >= 32
    });
    let fly_live = fly_if.and_then(|d| query_flydigi_apex(&d.path));
    update_cache_and_push(
        &mut devices,
        cache,
        PeriphKind::Gamepad,
        "Flydigi Apex 5",
        fly_if.is_some(),
        fly_live,
        false, // Only show gamepad if awake or recently reported
    );

    // 4. Razer BlackShark V2 HyperSpeed (USB-C cable 1532:056E first, then 2.4 GHz dongle 1532:0565)
    let razer_cable = hid_list.iter().find(|d| {
        d.vid == 0x1532
            && d.pid == 0x056E
            && d.usage_page == 0xFF14
            && d.in_len >= 64
            && d.out_len >= 64
    });
    let razer_dongle = hid_list.iter().find(|d| {
        d.vid == 0x1532
            && d.pid == 0x0565
            && d.usage_page == 0xFF14
            && d.in_len >= 64
            && d.out_len >= 64
    });
    let (razer_present, razer_live) = if let Some(d) = razer_cable {
        (true, query_razer_blackshark(&d.path, 0x00, razer_seq))
    } else if let Some(d) = razer_dongle {
        (true, query_razer_blackshark(&d.path, 0x80, razer_seq))
    } else {
        (false, None)
    };
    update_cache_and_push(
        &mut devices,
        cache,
        PeriphKind::Headset,
        "Razer BlackShark V2",
        razer_present,
        razer_live,
        false, // Hide headset when powered off
    );

    PeriphBatterySnapshot { devices }
}

// ---------------------------------------------------------------------------
// Low-level Win32 HID enumeration & overlapped I/O
// ---------------------------------------------------------------------------

struct HidInterfaceInfo {
    path: Vec<u16>, // NUL-terminated UTF-16 device path
    vid: u16,
    pid: u16,
    usage_page: u16,
    usage: u16,
    in_len: u16,
    out_len: u16,
}

fn enumerate_hid_interfaces() -> Vec<HidInterfaceInfo> {
    let mut out = Vec::new();
    unsafe {
        let hid_guid: GUID = HidD_GetHidGuid();
        let Ok(dev_info) = SetupDiGetClassDevsW(
            Some(&hid_guid),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        ) else {
            return out;
        };

        let mut idx = 0u32;
        loop {
            let mut if_data = SP_DEVICE_INTERFACE_DATA {
                cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInterfaces(dev_info, None, &hid_guid, idx, &mut if_data).is_err() {
                break;
            }
            idx += 1;

            let mut req_size = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &if_data,
                None,
                0,
                Some(&mut req_size),
                None,
            );
            if req_size < 8 || req_size > 8192 {
                continue;
            }

            let mut buf = vec![0u8; req_size as usize];
            let detail_ptr = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail_ptr).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;

            if SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &if_data,
                Some(detail_ptr),
                req_size,
                None,
                None,
            )
            .is_err()
            {
                continue;
            }

            // Extract NUL-terminated UTF-16 DevicePath
            let path_ptr = &(*detail_ptr).DevicePath as *const u16;
            let max_u16 = (req_size as usize - 4) / 2;
            let slice = std::slice::from_raw_parts(path_ptr, max_u16);
            let len = slice.iter().position(|&c| c == 0).unwrap_or(max_u16);
            let mut path_w = Vec::with_capacity(len + 1);
            path_w.extend_from_slice(&slice[..len]);
            path_w.push(0);

            // Open with 0 access (metadata-only, works even for exclusively opened keyboards/mice)
            let Ok(h) = CreateFileW(
                PCWSTR(path_w.as_ptr()),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            ) else {
                continue;
            };
            if h == INVALID_HANDLE_VALUE {
                continue;
            }

            let mut attr = HIDD_ATTRIBUTES {
                Size: std::mem::size_of::<HIDD_ATTRIBUTES>() as u32,
                ..Default::default()
            };
            if HidD_GetAttributes(h, &mut attr).as_bool() {
                // Only inspect caps for VIDs we care about
                if matches!(attr.VendorID, 0x046D | 0x05AC | 0x37D7 | 0x1532) {
                    let mut pp = PHIDP_PREPARSED_DATA::default();
                    if HidD_GetPreparsedData(h, &mut pp).as_bool() {
                        let mut caps = HIDP_CAPS::default();
                        if HidP_GetCaps(pp, &mut caps) == HIDP_STATUS_SUCCESS {
                            out.push(HidInterfaceInfo {
                                path: path_w,
                                vid: attr.VendorID,
                                pid: attr.ProductID,
                                usage_page: caps.UsagePage,
                                usage: caps.Usage,
                                in_len: caps.InputReportByteLength,
                                out_len: caps.OutputReportByteLength,
                            });
                        }
                        let _ = HidD_FreePreparsedData(pp);
                    }
                }
            }
            let _ = CloseHandle(h);
        }

        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }
    out
}

struct HidHandle(HANDLE);

impl HidHandle {
    fn open_rw(path_w: &[u16]) -> Option<Self> {
        unsafe {
            let h = CreateFileW(
                PCWSTR(path_w.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
            .ok()?;
            if h == INVALID_HANDLE_VALUE || h.is_invalid() {
                return None;
            }
            Some(Self(h))
        }
    }

    fn send_recv<F>(&self, tx: &[u8], rx_len: usize, timeout_ms: u32, matcher: F) -> Option<Vec<u8>>
    where
        F: Fn(&[u8]) -> bool,
    {
        unsafe {
            let ev_w = CreateEventW(None, true, false, PCWSTR::null()).ok()?;
            let ev_r = CreateEventW(None, true, false, PCWSTR::null()).ok()?;

            // Queue first ReadFile BEFORE WriteFile so fast HID replies are never missed.
            let mut rx = vec![0u8; rx_len];
            let mut ov_r = OVERLAPPED {
                hEvent: ev_r,
                ..Default::default()
            };
            let mut rd = 0u32;
            let mut read_done = ReadFile(self.0, Some(&mut rx), Some(&mut rd), Some(&mut ov_r)).is_ok();
            let mut read_pending = !read_done && GetLastError() == ERROR_IO_PENDING;

            // Write request
            let mut ov_w = OVERLAPPED {
                hEvent: ev_w,
                ..Default::default()
            };
            let mut wr = 0u32;
            let write_ok = match WriteFile(self.0, Some(tx), Some(&mut wr), Some(&mut ov_w)) {
                Ok(()) => true,
                Err(_) if GetLastError() == ERROR_IO_PENDING => {
                    if WaitForSingleObject(ev_w, timeout_ms.min(500)) == WAIT_OBJECT_0 {
                        GetOverlappedResult(self.0, &ov_w, &mut wr, false).is_ok()
                    } else {
                        let _ = CancelIoEx(self.0, Some(&ov_w));
                        false
                    }
                }
                Err(_) => false,
            };

            let mut result: Option<Vec<u8>> = None;
            if write_ok {
                let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
                loop {
                    if !read_done {
                        if !read_pending {
                            break;
                        }
                        let rem = deadline
                            .saturating_duration_since(Instant::now())
                            .as_millis()
                            .min(u32::MAX as u128) as u32;
                        if rem == 0 {
                            let _ = CancelIoEx(self.0, Some(&ov_r));
                            break;
                        }
                        if WaitForSingleObject(ev_r, rem) == WAIT_OBJECT_0 {
                            if GetOverlappedResult(self.0, &ov_r, &mut rd, false).is_ok() {
                                read_done = true;
                            } else {
                                break;
                            }
                        } else {
                            let _ = CancelIoEx(self.0, Some(&ov_r));
                            break;
                        }
                    }

                    if read_done && (rd as usize) > 0 && matcher(&rx[..rd as usize]) {
                        rx.truncate(rd as usize);
                        result = Some(rx);
                        break;
                    }

                    if Instant::now() >= deadline {
                        break;
                    }

                    // Start next read in case an unrelated HID report arrived first
                    rx.fill(0);
                    ov_r = OVERLAPPED {
                        hEvent: ev_r,
                        ..Default::default()
                    };
                    rd = 0;
                    read_done = ReadFile(self.0, Some(&mut rx), Some(&mut rd), Some(&mut ov_r)).is_ok();
                    read_pending = !read_done && GetLastError() == ERROR_IO_PENDING;
                }
            } else if read_pending {
                let _ = CancelIoEx(self.0, Some(&ov_r));
            }

            let _ = CloseHandle(ev_w);
            let _ = CloseHandle(ev_r);
            result
        }
    }
}

impl Drop for HidHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// ---------------------------------------------------------------------------
// 1. Logitech HID++ 2.0 (Unified Battery 0x1004 / Status 0x1000 / Voltage 0x1001)
// ---------------------------------------------------------------------------

fn logi_query(h: &HidHandle, dev_idx: u8, feat: u8, func: u8, sw: u8, p0: u8, p1: u8) -> Option<Vec<u8>> {
    let mut tx = [0u8; 20];
    tx[0] = 0x11;
    tx[1] = dev_idx;
    tx[2] = feat;
    tx[3] = ((func & 0x0F) << 4) | (sw & 0x0F);
    tx[4] = p0;
    tx[5] = p1;
    h.send_recv(&tx, 20, 900, |rx| {
        rx.len() >= 7
            && rx[0] == 0x11
            && rx[1] == dev_idx
            && rx[2] == feat
            && (rx[3] & 0x0F) == (sw & 0x0F)
    })
}

fn query_logitech_hidpp(path_w: &[u16]) -> Option<(u8, bool)> {
    let h = HidHandle::open_rw(path_w)?;
    for &dev_idx in &[0x01u8, 0xFF] {
        // Unified Battery (0x1004) — used by G Pro X Superlight / Superlight 2
        if let Some(r) = logi_query(&h, dev_idx, 0x00, 0x00, 0x0A, 0x10, 0x04) {
            if r[4] != 0 {
                let feat_idx = r[4];
                if let Some(st) = logi_query(&h, dev_idx, feat_idx, 0x01, 0x0B, 0, 0) {
                    let pct = st[4];
                    if pct <= 100 {
                        // HID++ 0x1004 charging_status: 0=discharging, 1=recharging, 2=almost full, 3=full
                        let charging = matches!(st[6], 1 | 2 | 3);
                        return Some((pct, charging));
                    }
                }
            }
        }
        // Fallback: Battery Status (0x1000)
        if let Some(r) = logi_query(&h, dev_idx, 0x00, 0x00, 0x0C, 0x10, 0x00) {
            if r[4] != 0 {
                let feat_idx = r[4];
                if let Some(st) = logi_query(&h, dev_idx, feat_idx, 0x00, 0x0D, 0, 0) {
                    let pct = st[4];
                    if pct <= 100 {
                        let charging = matches!(st[6], 1 | 2 | 3);
                        return Some((pct, charging));
                    }
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 2. Ajazz AK832 Pro (2.4 GHz dongle 05AC:024F, Usage Page 0xFF60, 33 bytes)
// ---------------------------------------------------------------------------

fn query_ajazz_dongle(path_w: &[u16]) -> Option<(u8, bool)> {
    let h = HidHandle::open_rw(path_w)?;
    let mut tx = [0u8; 33];
    tx[0] = 0x00; // Report ID
    tx[1] = 0x20; // Battery query opcode
    tx[2] = 0x01;
    tx[32] = 0x21; // 8-bit additive checksum of payload bytes 0..30
    let rx = h.send_recv(&tx, 33, 500, |r| {
        r.len() >= 5 && r[1] == 0x20 && r[2] == 0x01
    })?;
    let pct = rx[4];
    if pct > 0 && pct <= 100 {
        Some((pct, false))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// 3. Flydigi Apex 5 (2.4 GHz dongle 37D7:2501, Usage Page 0xFFA0, 32 bytes)
// ---------------------------------------------------------------------------

fn query_flydigi_apex(path_w: &[u16]) -> Option<(u8, bool)> {
    let h = HidHandle::open_rw(path_w)?;
    let mut tx = [0u8; 32];
    tx[0] = 0x03;
    tx[1] = 0x5A;
    tx[2] = 0xA5;
    tx[3] = 0x01;
    tx[4] = 0x02; // GET_INFO
    let rx = h.send_recv(&tx, 32, 500, |r| {
        r.len() >= 13 && r[1] == 0x5A && r[2] == 0xA5 && r[3] == 0x01
    })?;
    let raw = rx[12]; // payload[11] after report ID byte 0x04
    let chg_state = (raw >> 4) & 0x0F;
    let level = raw & 0x0F;
    if level == 0 && chg_state == 0 {
        return None;
    }
    let charging = chg_state == 1 || chg_state == 2;
    let pct = if chg_state == 2 {
        100
    } else {
        (level.min(5)) * 20
    };
    Some((pct, charging))
}

// ---------------------------------------------------------------------------
// 4. Razer BlackShark V2 HyperSpeed (1532:056E cable / 1532:0565 2.4G dongle)
// ---------------------------------------------------------------------------

fn razer_cmd(h: &HidHandle, domain: u8, cmd: u8, seq_counter: &mut u8) -> Option<u8> {
    let seq = 0x60 | (*seq_counter & 0x1F);
    *seq_counter = seq_counter.wrapping_add(1);

    let mut tx = [0u8; 64];
    tx[0] = 0x02; // Report ID
    tx[2] = seq;
    tx[6] = 0x04; // Query length
    tx[9] = domain;
    tx[10] = cmd;
    let mut xor_sum = 0u8;
    for &b in &tx[..62] {
        xor_sum ^= b;
    }
    tx[62] = xor_sum;

    let rx = h.send_recv(&tx, 64, 450, |r| {
        r.len() >= 14
            && r[0] == 0x02
            && r[2] == seq
            && r[10] == cmd
            && r[11] == 0x01
            && r[12] >= 1
    })?;
    Some(rx[13])
}

fn query_razer_blackshark(path_w: &[u16], domain: u8, seq_counter: &mut u8) -> Option<(u8, bool)> {
    let h = HidHandle::open_rw(path_w)?;
    let pct = razer_cmd(&h, domain, 0x21, seq_counter)?;
    if pct > 100 {
        return None;
    }
    let charging = razer_cmd(&h, domain, 0x2A, seq_counter).is_some_and(|v| v > 0);
    Some((pct, charging))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_live_peripherals() {
        let snap = poll_all_devices_once();
        for d in &snap.devices {
            println!(
                "PERIPH {:?} ({}): percent={:?}, charging={}, sleeping={}",
                d.kind, d.name, d.percent, d.charging, d.sleeping
            );
        }
    }
}
