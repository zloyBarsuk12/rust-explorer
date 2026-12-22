use std::collections::HashMap;
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, InvalidateRect, MonitorFromPoint, ValidateRect, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LoadLibraryW,
};
use windows::Win32::System::Memory::{
    MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, VirtualQuery, FILE_MAP_READ,
    MEMORY_BASIC_INFORMATION,
};
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::ops::hmac_sha256_hex;
use crate::settings::{AppSettings, ThemeId};
use crate::sys_controls::{get_cpu_usage_pct, get_process_exe_path, get_system_ram_info};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug)]
pub struct FanProfile {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug)]
pub struct FanChannel {
    pub name: String,
    pub rpm: Option<u32>,
    pub pct: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub struct ThermalSnapshot {
    pub cpu_pct: u32,
    pub cpu_temp_c: Option<f32>,
    pub gpu_pct: Option<u32>,
    pub gpu_temp_c: Option<f32>,
    pub gpu_fan_pct: Option<u32>,
    pub gpu_fan_rpm: Option<u32>,
    pub ram_used_gb: f64,
    pub ram_total_gb: f64,
    pub ram_pct: u32,
    pub fans: Vec<FanChannel>,
    pub fancontrol_exe: Option<PathBuf>,
    pub fancontrol_running: bool,
    pub profiles: Vec<FanProfile>,
    pub active_profile: String,
    pub dataserver_connected: bool,
    pub hwinfo_connected: bool,
    pub plugin_status: String,
}

impl ThermalSnapshot {
    pub fn primary_temp_c(&self) -> Option<f32> {
        self.cpu_temp_c.or(self.gpu_temp_c)
    }

    /// Returns the first non-zero RPM (or first RPM if all are 0).
    pub fn primary_rpm(&self) -> Option<u32> {
        self.fans
            .iter()
            .filter_map(|f| f.rpm)
            .find(|&r| r > 0)
            .or_else(|| self.gpu_fan_rpm.filter(|&r| r > 0))
            .or_else(|| self.fans.iter().find_map(|f| f.rpm))
            .or(self.gpu_fan_rpm)
    }

    pub fn primary_fan_pct(&self) -> Option<u32> {
        self.fans
            .iter()
            .filter_map(|f| f.pct)
            .find(|&p| p > 0)
            .or_else(|| self.gpu_fan_pct.filter(|&p| p > 0))
            .or_else(|| self.fans.iter().find_map(|f| f.pct))
            .or(self.gpu_fan_pct)
    }

    /// Concise badge text for the taskbar thermal capsule.
    pub fn taskbar_badge(&self) -> String {
        if let (Some(ct), Some(rpm)) = (self.cpu_temp_c, self.primary_rpm().filter(|&r| r > 0)) {
            return format!("{:.0}°C · {}", ct, rpm);
        }
        if let (Some(ct), Some(pct)) = (self.cpu_temp_c, self.primary_fan_pct()) {
            return format!("{:.0}°C · {}%", ct, pct);
        }
        if let (Some(ct), Some(gt)) = (self.cpu_temp_c, self.gpu_temp_c) {
            return format!("C {:.0}° · G {:.0}°", ct, gt);
        }
        if let Some(gt) = self.gpu_temp_c {
            if let Some(rpm) = self.primary_rpm().filter(|&r| r > 0) {
                return format!("GPU {:.0}° · {}", gt, rpm);
            }
            if let Some(pct) = self.primary_fan_pct() {
                return format!("GPU {:.0}° · {}%", gt, pct);
            }
            return format!("GPU {:.0}°C", gt);
        }
        if let Some(rpm) = self.primary_rpm() {
            return format!("{} RPM", rpm);
        }
        if !self.active_profile.is_empty() {
            return format!("Fan: {}", self.active_profile.chars().take(8).collect::<String>());
        }
        format!("CPU {}%", self.cpu_pct)
    }
}

#[derive(Default)]
struct DataServerProfileCache {
    profile_id: i64,
    profile_name: String,
    sensor_meta: HashMap<String, (String, String)>,  // id -> (name, dataSource)
    control_meta: HashMap<String, (String, String)>, // id -> (name, dataSource)
}

static SNAPSHOT: OnceLock<Mutex<ThermalSnapshot>> = OnceLock::new();
static DS_CACHE: OnceLock<Mutex<DataServerProfileCache>> = OnceLock::new();
static POLLER_STARTED: AtomicBool = AtomicBool::new(false);
static FAN_TELEMETRY_NEEDED: AtomicBool = AtomicBool::new(true);
static HW_WIDGET: AtomicBool = AtomicBool::new(false);
static FAN_PANEL: AtomicBool = AtomicBool::new(false);
static SETTINGS_PANEL: AtomicBool = AtomicBool::new(false);

pub fn set_settings_panel(visible: bool) {
    SETTINGS_PANEL.store(visible, Ordering::Relaxed);
    if visible {
        trigger_immediate_rescan();
    }
}

fn details_needed() -> bool {
    HW_WIDGET.load(Ordering::Relaxed)
        || FAN_PANEL.load(Ordering::Relaxed)
        || SETTINGS_PANEL.load(Ordering::Relaxed)
}
static CACHED_FANCONTROL_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static DATASERVER_PORT: AtomicU16 = AtomicU16::new(8765);
static CONFIGURED_EXE: OnceLock<Mutex<String>> = OnceLock::new();
static ACTIVE_PROFILE_STORE: OnceLock<Mutex<String>> = OnceLock::new();
static PLUGIN_STATUS_STORE: OnceLock<Mutex<String>> = OnceLock::new();

fn snapshot_lock() -> &'static Mutex<ThermalSnapshot> {
    SNAPSHOT.get_or_init(|| Mutex::new(ThermalSnapshot::default()))
}

fn ds_cache_lock() -> &'static Mutex<DataServerProfileCache> {
    DS_CACHE.get_or_init(|| Mutex::new(DataServerProfileCache::default()))
}

fn configured_exe_lock() -> &'static Mutex<String> {
    CONFIGURED_EXE.get_or_init(|| Mutex::new(String::new()))
}

fn active_profile_lock() -> &'static Mutex<String> {
    ACTIVE_PROFILE_STORE.get_or_init(|| Mutex::new(String::new()))
}

fn plugin_status_lock() -> &'static Mutex<String> {
    PLUGIN_STATUS_STORE.get_or_init(|| Mutex::new(String::new()))
}

pub fn get_snapshot() -> ThermalSnapshot {
    snapshot_lock()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn configure_fan_control(exe_path: &str, active_profile: &str, port: u16) {
    if let Ok(mut g) = configured_exe_lock().lock() {
        *g = exe_path.to_string();
    }
    if !active_profile.is_empty() {
        if let Ok(mut g) = active_profile_lock().lock() {
            *g = active_profile.to_string();
        }
    }
    if port > 0 {
        DATASERVER_PORT.store(port, Ordering::Relaxed);
    }
}

pub fn set_fan_telemetry_needed(settings: &AppSettings) {
    HW_WIDGET.store(settings.desk_widget_hw, Ordering::Relaxed);
    FAN_TELEMETRY_NEEDED.store(settings.widget_thermal, Ordering::Relaxed);
}

pub fn start_telemetry_poller(settings: &AppSettings) {
    set_fan_telemetry_needed(settings);
    configure_fan_control(
        &settings.fan_control_path,
        &settings.fan_active_profile,
        settings.fan_dataserver_port,
    );
    if POLLER_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        let mut tick: u32 = 0;
        loop {
            if !crate::sys_controls::is_fullscreen_game_active()
                && (FAN_TELEMETRY_NEEDED.load(Ordering::Relaxed) || details_needed())
            {
                refresh_snapshot_now(tick % 10 == 0);
                tick = tick.wrapping_add(1);
            }
            std::thread::sleep(Duration::from_millis(3000));
        }
    });
}

pub fn trigger_immediate_rescan() {
    std::thread::spawn(|| {
        refresh_snapshot_now(true);
    });
}

/// Downloads the official MIT-licensed `FanControl.DataServer.dll` into FanControl's `Plugins` folder.
pub fn trigger_install_dataserver_plugin() {
    if let Ok(mut g) = plugin_status_lock().lock() {
        *g = "Скачивание FanControl.DataServer.dll...".to_string();
    }
    if let Ok(mut s) = snapshot_lock().lock() {
        s.plugin_status = "Скачивание FanControl.DataServer.dll...".to_string();
    }
    std::thread::spawn(|| {
        let res = install_dataserver_plugin_blocking();
        let msg = match res {
            Ok(path) => format!("✓ Установлен ({}) — перезапустите Fan Control", path),
            Err(e) => format!("Ошибка: {}", e),
        };
        if let Ok(mut g) = plugin_status_lock().lock() {
            *g = msg.clone();
        }
        if let Ok(mut s) = snapshot_lock().lock() {
            s.plugin_status = msg;
        }
        refresh_snapshot_now(true);
    });
}

fn install_dataserver_plugin_blocking() -> std::result::Result<String, String> {
    let (exe_opt, _) = locate_fancontrol_exe();
    let Some(fc_exe) = exe_opt else {
        return Err("Сначала запустите FanControl.exe".to_string());
    };
    let Some(fc_dir) = fc_exe.parent() else {
        return Err("Не удалось определить папку FanControl".to_string());
    };
    let plugins_dir = fc_dir.join("Plugins");
    let _ = std::fs::create_dir_all(&plugins_dir);
    let dll_path = plugins_dir.join("FanControl.DataServer.dll");

    let bytes = https_download_small(
        "github.com",
        "/JesusRomero77/FanControl.DataServer/releases/latest/download/FanControl.DataServer.dll",
    )?;
    if bytes.len() < 4096 || &bytes[0..2] != b"MZ" {
        return Err("Скачанный файл не является DLL".to_string());
    }
    let tmp_path = plugins_dir.join("FanControl.DataServer.dll.tmp");
    std::fs::write(&tmp_path, &bytes).map_err(|_| {
        "Нет прав записи в Plugins — запустите Rust Shell от Админа (UAC)".to_string()
    })?;
    if let Err(_) = std::fs::rename(&tmp_path, &dll_path) {
        let copy_res = std::fs::write(&dll_path, &bytes);
        let _ = std::fs::remove_file(&tmp_path);
        copy_res.map_err(|_| {
            "Не удалось обновить DLL (возможно, FanControl держит файл открытым)".to_string()
        })?;
    }
    Ok(plugins_dir.to_string_lossy().to_string())
}

fn https_download_small(host: &str, path: &str) -> std::result::Result<Vec<u8>, String> {
    let host_w: Vec<u16> = host.encode_utf16().chain(std::iter::once(0)).collect();
    let path_w: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let hsession = WinHttpOpen(
            w!("RustExplorer-PluginInstaller/0.5"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if hsession.is_null() {
            return Err("WinHttpOpen не удался".to_string());
        }
        let _ = WinHttpSetTimeouts(hsession, 6000, 6000, 12000, 20000);
        let hconnect = WinHttpConnect(hsession, PCWSTR(host_w.as_ptr()), 443, 0);
        if hconnect.is_null() {
            let _ = WinHttpCloseHandle(hsession);
            return Err("Нет соединения с GitHub".to_string());
        }
        let hreq = WinHttpOpenRequest(
            hconnect,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if hreq.is_null() {
            let _ = WinHttpCloseHandle(hconnect);
            let _ = WinHttpCloseHandle(hsession);
            return Err("WinHttpOpenRequest не удался".to_string());
        }
        let mut out = Vec::with_capacity(65536);
        let mut status: u32 = 0;
        let mut stream_err: Option<String> = None;
        let ok = WinHttpSendRequest(hreq, None, None, 0, 0, 0).is_ok()
            && WinHttpReceiveResponse(hreq, std::ptr::null_mut()).is_ok();
        if ok {
            let mut slen = std::mem::size_of::<u32>() as u32;
            let status_ok = WinHttpQueryHeaders(
                hreq,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut status as *mut _ as *mut c_void),
                &mut slen,
                std::ptr::null_mut(),
            )
            .is_ok()
                && (200..300).contains(&status);
            if status_ok {
                let mut buf = [0u8; 8192];
                loop {
                    let mut read = 0u32;
                    if WinHttpReadData(
                        hreq,
                        buf.as_mut_ptr() as *mut _,
                        buf.len() as u32,
                        &mut read,
                    )
                    .is_err()
                    {
                        stream_err = Some("Ошибка чтения DLL с GitHub".to_string());
                        break;
                    }
                    if read == 0 {
                        break;
                    }
                    if out.len().saturating_add(read as usize) > 5 * 1024 * 1024 {
                        stream_err = Some("Размер DLL превышает лимит 5 МБ".to_string());
                        break;
                    }
                    out.extend_from_slice(&buf[..read as usize]);
                }
            } else {
                stream_err = Some(format!("GitHub вернул HTTP {}", status));
            }
        } else {
            stream_err = Some("Ошибка HTTPS-запроса к GitHub".to_string());
        }
        let _ = WinHttpCloseHandle(hreq);
        let _ = WinHttpCloseHandle(hconnect);
        let _ = WinHttpCloseHandle(hsession);
        if let Some(err) = stream_err {
            Err(err)
        } else if out.is_empty() {
            Err("Не удалось скачать DLL с GitHub".to_string())
        } else {
            Ok(out)
        }
    }
}

// ---------------- DYNAMIC NVIDIA NVML (nvml.dll — multi-fan v2) ----------------

#[repr(C)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

#[repr(C)]
struct NvmlFanSpeedInfoV1 {
    version: u32,
    fan: u32,
    speed: u32,
}

type FnNvmlInit = unsafe extern "C" fn() -> i32;
type FnNvmlGetHandle = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
type FnNvmlGetTemp = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;
type FnNvmlGetUtil = unsafe extern "C" fn(*mut c_void, *mut NvmlUtilization) -> i32;
type FnNvmlGetNumFans = unsafe extern "C" fn(*mut c_void, *mut u32) -> i32;
type FnNvmlGetFanPct = unsafe extern "C" fn(*mut c_void, *mut u32) -> i32;
type FnNvmlGetFanPctV2 = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;
type FnNvmlGetFanRpm = unsafe extern "C" fn(*mut c_void, *mut NvmlFanSpeedInfoV1) -> i32;

// The driver may map tens of MiB of private image pages for a single poll.
// Keep function pointers and device handles inside a single, serialized session.
struct NvmlLibrary {
    module: HMODULE,
    shutdown: Option<FnNvmlInit>,
}

impl Drop for NvmlLibrary {
    fn drop(&mut self) {
        unsafe {
            if let Some(shutdown) = self.shutdown {
                if shutdown() != 0 {
                    // A failed shutdown can leave driver code active. Retain one
                    // reference, not one reference per poll, in that case.
                    static RETAINED: AtomicBool = AtomicBool::new(false);
                    if !RETAINED.swap(true, Ordering::Relaxed) {
                        return;
                    }
                }
            }
            let _ = FreeLibrary(self.module);
        }
    }
}

struct NvmlApi {
    _library: NvmlLibrary,
    device: *mut c_void,
    get_temp: Option<FnNvmlGetTemp>,
    get_util: Option<FnNvmlGetUtil>,
    get_num_fans: Option<FnNvmlGetNumFans>,
    get_fan_pct: Option<FnNvmlGetFanPct>,
    get_fan_pct_v2: Option<FnNvmlGetFanPctV2>,
    get_fan_rpm: Option<FnNvmlGetFanRpm>,
}

// Don't retry a missing or unavailable driver on every telemetry tick.
static NVML_RETRY: Mutex<Option<std::time::Instant>> = Mutex::new(None);

// On DCH installations System32\nvml.dll is a forwarding DLL. It can keep
// the real driver mapped for the lifetime of the process even after shutdown.
// Only accept a sibling of the NVIDIA display driver in the system DriverStore.
fn driver_nvml() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::Graphics::Gdi::{EnumDisplayDevicesW, DISPLAY_DEVICEW};
    use windows::Win32::System::Registry::*;
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;

    let mut system = [0u16; 512];
    let len = unsafe { GetSystemDirectoryW(Some(&mut system)) } as usize;
    if len == 0 || len >= system.len() {
        return None;
    }
    let store = PathBuf::from(std::ffi::OsString::from_wide(&system[..len]))
        .join(r"DriverStore\FileRepository")
        .canonicalize()
        .ok()?;
    for index in 0..64 {
        let mut adapter = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        if !unsafe { EnumDisplayDevicesW(None, index, &mut adapter, 0) }.as_bool() {
            break;
        }
        let text = |s: &[u16]| String::from_utf16_lossy(s.split(|c| *c == 0).next().unwrap_or_default());
        if !text(&adapter.DeviceID)
            .to_ascii_uppercase()
            .starts_with(r"PCI\VEN_10DE&")
        {
            continue;
        }
        let key = text(&adapter.DeviceKey).to_ascii_lowercase();
        let Some(subkey) = key.strip_prefix(r"\registry\machine\") else {
            continue;
        };
        let mut names = [0u16; 4096];
        let mut size = std::mem::size_of_val(&names) as u32;
        let result = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                &HSTRING::from(subkey),
                w!("UserModeDriverName"),
                RRF_RT_REG_MULTI_SZ | RRF_RT_REG_SZ,
                None,
                Some(names.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        if result.is_err() {
            continue;
        }
        for name in names.split(|c| *c == 0).take_while(|s| !s.is_empty()) {
            let driver = PathBuf::from(std::ffi::OsString::from_wide(name));
            if !driver.is_absolute() || !driver.ends_with("nvldumdx.dll") {
                continue;
            }
            if let Ok(path) = driver.with_file_name("nvml.dll").canonicalize() {
                if path.starts_with(&store) && path.ends_with("nvml.dll") {
                    return Some(path);
                }
            }
        }
    }
    None
}

fn init_nvml() -> Option<NvmlApi> {
    use windows::Win32::System::LibraryLoader::{
        LoadLibraryExW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };
    static DRIVER: OnceLock<Option<PathBuf>> = OnceLock::new();
    if let Some(path) = DRIVER.get_or_init(driver_nvml) {
        if let Ok(module) = unsafe {
            LoadLibraryExW(
                &HSTRING::from(path.as_os_str()),
                None,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        } {
            if let Some(api) = bind_nvml(module) {
                return Some(api);
            }
        }
    }
    // Older drivers may only expose the normal NVML entry point.
    let module = unsafe {
        LoadLibraryExW(w!("nvml.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
            .or_else(|_| LoadLibraryW(w!("C:\\Program Files\\NVIDIA Corporation\\NVSMI\\nvml.dll")))
            .ok()?
    };
    bind_nvml(module)
}

fn bind_nvml(hmod: HMODULE) -> Option<NvmlApi> {
    unsafe {
        if hmod.is_invalid() {
            return None;
        }
        let mut library = NvmlLibrary {
            module: hmod,
            shutdown: None,
        };
        let shutdown = GetProcAddress(hmod, s!("nvmlShutdown"))?;
        let init_ptr =
            GetProcAddress(hmod, s!("nvmlInit_v2")).or_else(|| GetProcAddress(hmod, s!("nvmlInit")))?;
        let init_fn: FnNvmlInit = std::mem::transmute(init_ptr);
        if init_fn() != 0 {
            return None;
        }
        library.shutdown = Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, FnNvmlInit>(shutdown));
        let handle_ptr = GetProcAddress(hmod, s!("nvmlDeviceGetHandleByIndex_v2"))
            .or_else(|| GetProcAddress(hmod, s!("nvmlDeviceGetHandleByIndex")))?;
        let handle_fn: FnNvmlGetHandle = std::mem::transmute(handle_ptr);
        let mut dev: *mut c_void = std::ptr::null_mut();
        if handle_fn(0, &mut dev) != 0 || dev.is_null() {
            return None;
        }
        let get_temp = GetProcAddress(hmod, s!("nvmlDeviceGetTemperature"))
            .map(|p| std::mem::transmute::<_, FnNvmlGetTemp>(p));
        let get_util = GetProcAddress(hmod, s!("nvmlDeviceGetUtilizationRates"))
            .map(|p| std::mem::transmute::<_, FnNvmlGetUtil>(p));
        let get_num_fans = GetProcAddress(hmod, s!("nvmlDeviceGetNumFans"))
            .map(|p| std::mem::transmute::<_, FnNvmlGetNumFans>(p));
        let get_fan_pct = GetProcAddress(hmod, s!("nvmlDeviceGetFanSpeed"))
            .map(|p| std::mem::transmute::<_, FnNvmlGetFanPct>(p));
        let get_fan_pct_v2 = GetProcAddress(hmod, s!("nvmlDeviceGetFanSpeed_v2"))
            .map(|p| std::mem::transmute::<_, FnNvmlGetFanPctV2>(p));
        let get_fan_rpm = GetProcAddress(hmod, s!("nvmlDeviceGetFanSpeedRPM"))
            .map(|p| std::mem::transmute::<_, FnNvmlGetFanRpm>(p));

        Some(NvmlApi {
            _library: library,
            device: dev,
            get_temp,
            get_util,
            get_num_fans,
            get_fan_pct,
            get_fan_pct_v2,
            get_fan_rpm,
        })
    }
}

struct NvmlReading {
    temp_c: Option<f32>,
    util_pct: Option<u32>,
    fan_pct: Option<u32>,
    fan_rpm: Option<u32>,
    fans: Vec<FanChannel>,
}

fn read_nvml() -> NvmlReading {
    let mut retry = NVML_RETRY.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    if retry.is_some_and(|deadline| now > deadline) {
        *retry = None;
    }
    let Some(api) = retry.is_none().then(init_nvml).flatten() else {
        retry.get_or_insert(now + Duration::from_secs(60));
        return NvmlReading {
            temp_c: None,
            util_pct: None,
            fan_pct: None,
            fan_rpm: None,
            fans: Vec::new(),
        };
    };
    unsafe {
        let temp_c = api.get_temp.and_then(|f| {
            let mut t = 0u32;
            if f(api.device, 0, &mut t) == 0 && t < 130 {
                Some(t as f32)
            } else {
                None
            }
        });
        let util_pct = api.get_util.and_then(|f| {
            let mut u = NvmlUtilization { gpu: 0, memory: 0 };
            if f(api.device, &mut u) == 0 {
                Some(u.gpu.min(100))
            } else {
                None
            }
        });

        let num_fans = api
            .get_num_fans
            .and_then(|f| {
                let mut n = 0u32;
                if f(api.device, &mut n) == 0 && n > 0 {
                    Some(n.min(4))
                } else {
                    None
                }
            })
            .unwrap_or(1);

        let mut fans = Vec::new();
        for idx in 0..num_fans {
            let pct = api
                .get_fan_pct_v2
                .and_then(|f| {
                    let mut p = 0u32;
                    if f(api.device, idx, &mut p) == 0 && p <= 100 {
                        Some(p)
                    } else {
                        None
                    }
                })
                .or_else(|| {
                    if idx == 0 {
                        api.get_fan_pct.and_then(|f| {
                            let mut p = 0u32;
                            if f(api.device, &mut p) == 0 && p <= 100 {
                                Some(p)
                            } else {
                                None
                            }
                        })
                    } else {
                        None
                    }
                });

            let rpm = api.get_fan_rpm.and_then(|f| {
                let mut info = NvmlFanSpeedInfoV1 {
                    version: (std::mem::size_of::<NvmlFanSpeedInfoV1>() as u32) | (1 << 24),
                    fan: idx,
                    speed: 0,
                };
                if f(api.device, &mut info) == 0 && info.speed < 10_000 {
                    Some(info.speed)
                } else {
                    None
                }
            });

            if pct.is_some() || rpm.is_some() {
                let name = if num_fans > 1 {
                    format!("GPU Fan {}", idx + 1)
                } else {
                    "GPU Вентилятор".to_string()
                };
                fans.push(FanChannel { name, rpm, pct });
            }
        }

        let fan_pct = fans.iter().filter_map(|f| f.pct).max();
        let fan_rpm = fans.iter().filter_map(|f| f.rpm).max();

        NvmlReading {
            temp_c,
            util_pct,
            fan_pct,
            fan_rpm,
            fans,
        }
    }
}

// ---------------- HWINFO64 SHARED MEMORY (Global\HWiNFO_SENS_SM2) ----------------

#[repr(C, packed)]
struct HwInfoHeader {
    signature: u32, // 0x53695748 ("HWiS")
    version: u32,
    revision: u32,
    poll_time: i64,
    offset_sensor_section: u32,
    size_sensor_element: u32,
    num_sensor_elements: u32,
    offset_reading_section: u32,
    size_reading_element: u32,
    num_reading_elements: u32,
}

#[repr(C, packed)]
struct HwInfoReading {
    reading_type: u32, // 1 = Temp, 3 = Fan RPM
    sensor_index: u32,
    reading_id: u32,
    label_orig: [u8; 128],
    label_user: [u8; 128],
    unit: [u8; 16],
    value: f64,
    value_min: f64,
    value_max: f64,
    value_avg: f64,
}

fn cstr_from_bytes(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim().to_string()
}

fn read_hwinfo_shared_memory() -> Option<(Option<f32>, Option<f32>, Vec<FanChannel>)> {
    unsafe {
        let hmap = OpenFileMappingW(FILE_MAP_READ.0, false, w!("Global\\HWiNFO_SENS_SM2")).ok()?;
        if hmap.is_invalid() {
            return None;
        }
        let view = MapViewOfFile(hmap, FILE_MAP_READ, 0, 0, 0);
        if view.Value.is_null() {
            let _ = CloseHandle(hmap);
            return None;
        }

        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        let queried = VirtualQuery(
            Some(view.Value),
            &mut mbi,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        );
        let region_size = if queried > 0 { mbi.RegionSize } else { 0 };
        if region_size < std::mem::size_of::<HwInfoHeader>() {
            let _ = UnmapViewOfFile(view);
            let _ = CloseHandle(hmap);
            return None;
        }

        let base = view.Value as *const u8;
        let hdr = std::ptr::read_unaligned(base as *const HwInfoHeader);
        let sig = hdr.signature;
        let read_off = hdr.offset_reading_section as usize;
        let read_sz = hdr.size_reading_element as usize;
        let read_cnt = (hdr.num_reading_elements as usize).min(1024);

        let mut cpu_temp: Option<f32> = None;
        let mut gpu_temp: Option<f32> = None;
        let mut fans: Vec<FanChannel> = Vec::new();

        if sig == 0x5369_5748 && read_sz >= std::mem::size_of::<HwInfoReading>() {
            for i in 0..read_cnt {
                let Some(elem_off) = i
                    .checked_mul(read_sz)
                    .and_then(|o| read_off.checked_add(o))
                else {
                    break;
                };
                let Some(end_off) = elem_off.checked_add(std::mem::size_of::<HwInfoReading>())
                else {
                    break;
                };
                if end_off > region_size {
                    break;
                }
                let elem_ptr = base.add(elem_off) as *const HwInfoReading;
                let elem = std::ptr::read_unaligned(elem_ptr);
                let rtype = elem.reading_type;
                let val = elem.value as f32;
                if !val.is_finite() {
                    continue;
                }
                let lbl = {
                    let u = cstr_from_bytes(&elem.label_user);
                    if u.is_empty() { cstr_from_bytes(&elem.label_orig) } else { u }
                };
                let low = lbl.to_lowercase();

                if rtype == 1 && val > 15.0 && val < 125.0 {
                    if (low.contains("cpu (tctl") || low.contains("cpu package") || low == "cpu" || low.contains("tctl/tdie"))
                        && cpu_temp.is_none()
                    {
                        cpu_temp = Some(val);
                    } else if (low == "gpu temperature" || low.contains("gpu core")) && gpu_temp.is_none() {
                        gpu_temp = Some(val);
                    }
                } else if rtype == 3 && val >= 0.0 && val < 10_000.0 && fans.len() < 6 {
                    fans.push(FanChannel {
                        name: lbl.chars().take(20).collect(),
                        rpm: Some(val.round() as u32),
                        pct: None,
                    });
                }
            }
        }

        let _ = UnmapViewOfFile(view);
        let _ = CloseHandle(hmap);

        if cpu_temp.is_some() || gpu_temp.is_some() || !fans.is_empty() {
            Some((cpu_temp, gpu_temp, fans))
        } else {
            None
        }
    }
}

// ---------------- FANCONTROL.EXE DISCOVERY & PROFILES ----------------

fn find_running_fancontrol() -> Option<PathBuf> {
    let cached_pid = CACHED_FANCONTROL_PID.load(Ordering::Relaxed);
    if cached_pid != 0 {
        if let Some(p) = get_process_exe_path(cached_pid) {
            if p.file_name()
                .and_then(|s| s.to_str())
                .map(|n| n.eq_ignore_ascii_case("FanControl.exe"))
                .unwrap_or(false)
            {
                return Some(p);
            }
        }
        CACHED_FANCONTROL_PID.store(0, Ordering::Relaxed);
    }

    let mut pids = vec![0u32; 2048];
    let mut bytes_ret = 0u32;
    unsafe {
        if EnumProcesses(
            pids.as_mut_ptr(),
            (pids.len() * std::mem::size_of::<u32>()) as u32,
            &mut bytes_ret,
        )
        .is_err()
        {
            return None;
        }
    }
    let cnt = (bytes_ret as usize) / std::mem::size_of::<u32>();
    for &pid in &pids[..cnt.min(pids.len())] {
        if pid == 0 {
            continue;
        }
        if let Some(p) = get_process_exe_path(pid) {
            if p.file_name()
                .and_then(|s| s.to_str())
                .map(|n| n.eq_ignore_ascii_case("FanControl.exe"))
                .unwrap_or(false)
            {
                CACHED_FANCONTROL_PID.store(pid, Ordering::Relaxed);
                return Some(p);
            }
        }
    }
    None
}

fn locate_fancontrol_exe() -> (Option<PathBuf>, bool) {
    if let Some(running) = find_running_fancontrol() {
        return (Some(running), true);
    }
    if let Ok(cfg) = configured_exe_lock().lock() {
        if !cfg.is_empty() {
            let p = PathBuf::from(cfg.as_str());
            if p.is_file() {
                return (Some(p), false);
            }
        }
    }
    let mut candidates = vec![
        PathBuf::from("C:\\Program Files\\FanControl\\FanControl.exe"),
        PathBuf::from("C:\\Program Files (x86)\\FanControl\\FanControl.exe"),
        PathBuf::from("C:\\FanControl\\FanControl.exe"),
        PathBuf::from("C:\\Tools\\FanControl\\FanControl.exe"),
    ];
    if let Some(lad) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(&lad).join("FanControl\\FanControl.exe"));
        candidates.push(PathBuf::from(&lad).join("Programs\\FanControl\\FanControl.exe"));
    }
    if let Some(up) = std::env::var_os("USERPROFILE") {
        candidates.push(PathBuf::from(&up).join("FanControl\\FanControl.exe"));
        candidates.push(PathBuf::from(&up).join("Desktop\\FanControl\\FanControl.exe"));
    }
    for c in candidates {
        if c.is_file() {
            return (Some(c), false);
        }
    }
    (None, false)
}

pub fn scan_fancontrol_profiles(exe: &Path) -> Vec<FanProfile> {
    let Some(dir) = exe.parent() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for sub in [dir.join("Configurations"), dir.to_path_buf()] {
        let Ok(rd) = std::fs::read_dir(&sub) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("json"))
                    .unwrap_or(false)
            {
                let stem = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                let low = stem.to_lowercase();
                if low == "usersettings" || low == "cache" || low.ends_with(".deps") || low.ends_with(".runtimeconfig") {
                    continue;
                }
                if !out.iter().any(|p: &FanProfile| p.name.eq_ignore_ascii_case(&stem)) {
                    out.push(FanProfile { name: stem, path });
                }
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

/// Switches Fan Control configuration profile on the fly using official `-c` CLI flag.
pub fn apply_fan_profile(exe: &Path, profile: &FanProfile) -> bool {
    let ok = std::process::Command::new(exe)
        .args(["-c", &profile.path.to_string_lossy()])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .is_ok();
    if ok {
        if let Ok(mut g) = active_profile_lock().lock() {
            *g = profile.name.clone();
        }
        if let Ok(mut s) = snapshot_lock().lock() {
            s.active_profile = profile.name.clone();
        }
    }
    ok
}

pub fn open_fan_control_ui(exe: &Path) {
    let _ = std::process::Command::new(exe)
        .arg("-w")
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

// ---------------- FANCONTROL.DATASERVER v2.0.1 + LHM HTTP ----------------

fn read_dataserver_xml_config(default_port: u16) -> (u16, String) {
    // Official FanControl.DataServer v2.0.1 defaults to port 8765 when <Port/> is empty
    let mut port = if default_port > 0 && default_port != 5555 {
        default_port
    } else {
        8765
    };
    let mut password = "Password1234".to_string();
    if let Some(lad) = std::env::var_os("LOCALAPPDATA") {
        let cfg = PathBuf::from(lad).join("FanControl\\DataServerConfig.xml");
        if let Ok(xml) = std::fs::read_to_string(cfg) {
            if let Some(p_str) = extract_xml_tag(&xml, "Port") {
                if let Ok(p) = p_str.trim().parse::<u16>() {
                    if p > 0 {
                        port = p;
                    }
                } else {
                    port = 8765;
                }
            }
            if let Some(pw) = extract_xml_tag(&xml, "Password") {
                if !pw.trim().is_empty() {
                    password = pw.trim().to_string();
                }
            }
        }
    }
    (port, password)
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{}>", tag);
    let close = format!("</{}>", tag);
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].to_string())
}

fn fetch_local_http_json(port: u16, path: &str, auth_header: Option<&str>) -> Option<String> {
    let path_w: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let auth_w: Option<Vec<u16>> = auth_header.map(|h| {
        format!("Authorization: {}\r\n", h)
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect()
    });
    unsafe {
        // Keep one process-wide session for local sensors. Each request still
        // owns and closes its connection and request handles.
        static LOCAL_SESSION: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let hsession = if let Some(&raw) = LOCAL_SESSION.get() {
            raw as *mut std::ffi::c_void
        } else {
            let session = WinHttpOpen(
                w!("RustExplorer-Thermal/0.5"),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            );
            if session.is_null() {
                return None;
            }
            let _ = WinHttpSetTimeouts(session, 160, 160, 200, 280);
            let shared = *LOCAL_SESSION.get_or_init(|| session as usize);
            if shared != session as usize {
                let _ = WinHttpCloseHandle(session);
            }
            shared as *mut std::ffi::c_void
        };
        let hconnect = WinHttpConnect(hsession, w!("127.0.0.1"), port, 0);
        if hconnect.is_null() {
            return None;
        }
        let hreq = WinHttpOpenRequest(
            hconnect,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_OPEN_REQUEST_FLAGS(0),
        );
        if hreq.is_null() {
            let _ = WinHttpCloseHandle(hconnect);
            return None;
        }
        let hdr_slice = auth_w.as_ref().map(|v| &v[..v.len() - 1]);
        let mut body = Vec::new();
        if WinHttpSendRequest(hreq, hdr_slice, None, 0, 0, 0).is_ok()
            && WinHttpReceiveResponse(hreq, std::ptr::null_mut()).is_ok()
        {
            let mut status: u32 = 0;
            let mut slen = std::mem::size_of::<u32>() as u32;
            let status_ok = WinHttpQueryHeaders(
                hreq,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut status as *mut _ as *mut c_void),
                &mut slen,
                std::ptr::null_mut(),
            )
            .is_err()
                || (200..300).contains(&status);
            if status_ok {
                let mut buf = [0u8; 4096];
                let mut read = 0u32;
                while WinHttpReadData(hreq, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut read).is_ok()
                    && read > 0
                {
                    body.extend_from_slice(&buf[..read as usize]);
                    if body.len() > 256 * 1024 {
                        break;
                    }
                }
            }
        }
        let _ = WinHttpCloseHandle(hreq);
        let _ = WinHttpCloseHandle(hconnect);
        if body.is_empty() {
            None
        } else {
            Some(String::from_utf8_lossy(&body).to_string())
        }
    }
}

fn fetch_dataserver_v2_authed(port: u16, password: &str, endpoint: &str) -> Option<String> {
    let ch_json = fetch_local_http_json(port, "/challenge", None)?;
    let nonce = extract_str_field_ci(&ch_json, "nonce")?;
    let sig = hmac_sha256_hex(password.as_bytes(), nonce.as_bytes());
    let auth = format!("HMAC {}:{}", nonce, sig);
    fetch_local_http_json(port, endpoint, Some(&auth))
}

fn poll_fancontrol_dataserver_v2(
    port: u16,
    password: &str,
) -> Option<(Option<f32>, Option<f32>, Vec<FanChannel>, Option<String>)> {
    let readings_json = fetch_dataserver_v2_authed(port, password, "/readings")?;
    let pid = extract_num_field_ci(&readings_json, "profileId")
        .map(|v| v.round() as i64)
        .unwrap_or(-1);

    let need_profile = ds_cache_lock()
        .lock()
        .map(|c| c.profile_id != pid || (c.sensor_meta.is_empty() && c.control_meta.is_empty()))
        .unwrap_or(true);

    if need_profile {
        if let Some(prof_json) = fetch_dataserver_v2_authed(port, password, "/profile") {
            let pname = extract_str_field_ci(&prof_json, "profileName").unwrap_or_default();
            let s_map = parse_ds_element_meta(&prof_json, "sensors");
            let c_map = parse_ds_element_meta(&prof_json, "controls");
            if let Ok(mut c) = ds_cache_lock().lock() {
                c.profile_id = pid;
                c.profile_name = pname;
                c.sensor_meta = s_map;
                c.control_meta = c_map;
            }
        }
    }

    let (pname, s_meta, c_meta) = ds_cache_lock()
        .lock()
        .map(|c| (c.profile_name.clone(), c.sensor_meta.clone(), c.control_meta.clone()))
        .unwrap_or_default();

    let s_vals = parse_ds_reading_values(&readings_json, "sensors");
    let c_vals = parse_ds_reading_values(&readings_json, "controls");

    let (cpu_temp, gpu_temp, fans) = map_ds_v2_readings(&s_meta, &c_meta, &s_vals, &c_vals);
    let opt_name = if pname.is_empty() { None } else { Some(pname) };
    Some((cpu_temp, gpu_temp, fans, opt_name))
}

fn map_ds_v2_readings(
    s_meta: &HashMap<String, (String, String)>,
    c_meta: &HashMap<String, (String, String)>,
    s_vals: &[(String, f32)],
    c_vals: &[(String, f32)],
) -> (Option<f32>, Option<f32>, Vec<FanChannel>) {
    let mut cpu_temp: Option<f32> = None;
    let mut gpu_temp: Option<f32> = None;
    let mut fallback_temp: Option<f32> = None;
    let mut fans: Vec<FanChannel> = Vec::new();

    for (id, val) in s_vals {
        let (name, src) = s_meta
            .get(id)
            .cloned()
            .unwrap_or_else(|| (id.clone(), String::new()));
        let combined = format!("{} {} {}", name, src, id).to_lowercase();
        if *val > 15.0 && *val < 125.0 {
            if (combined.contains("cpu")
                || combined.contains("amdcpu")
                || combined.contains("intelcpu")
                || combined.contains("tctl")
                || combined.contains("tdie")
                || combined.contains("package")
                || combined.contains("core"))
                && cpu_temp.is_none()
            {
                cpu_temp = Some(*val);
            } else if (combined.contains("gpu") || combined.contains("nvidia") || combined.contains("amdgpu"))
                && gpu_temp.is_none()
            {
                gpu_temp = Some(*val);
            } else if fallback_temp.is_none() {
                fallback_temp = Some(*val);
            }
        }
    }
    if cpu_temp.is_none() {
        cpu_temp = fallback_temp;
    }

    for (id, val) in c_vals {
        let (name, src) = c_meta
            .get(id)
            .cloned()
            .unwrap_or_else(|| (id.clone(), String::new()));
        let label = if !src.is_empty() && !src.starts_with('/') && !src.eq_ignore_ascii_case(&name) {
            format!("{} · {}", name, src)
        } else {
            name
        };
        if *val >= 0.0 && *val <= 100.0 && fans.len() < 6 {
            fans.push(FanChannel {
                name: label.chars().take(22).collect(),
                rpm: None,
                pct: Some(val.round() as u32),
            });
        }
    }

    (cpu_temp, gpu_temp, fans)
}

fn extract_json_array_slice<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let low = json.to_ascii_lowercase();
    let needle = format!("\"{}\"", key.to_ascii_lowercase());
    let pos = low.find(&needle)?;
    let rest = &json[pos + needle.len()..];
    let lb = rest.find('[')?;
    let after = &rest[lb + 1..];
    let mut depth = 1i32;
    let mut in_str = false;
    let mut esc = false;
    for (i, ch) in after.char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&after[..i]);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_ds_element_meta(json: &str, array_key: &str) -> HashMap<String, (String, String)> {
    let mut map = HashMap::new();
    let Some(arr) = extract_json_array_slice(json, array_key) else {
        return map;
    };
    for chunk in arr.split('{').skip(1) {
        let seg = chunk.split('}').next().unwrap_or(chunk);
        if let (Some(id), Some(name)) = (
            extract_str_field_ci(seg, "identifier"),
            extract_str_field_ci(seg, "name"),
        ) {
            let src = extract_str_field_ci(seg, "dataSource").unwrap_or_default();
            map.insert(id, (name, src));
        }
    }
    map
}

fn parse_ds_reading_values(json: &str, array_key: &str) -> Vec<(String, f32)> {
    let mut out = Vec::new();
    let Some(arr) = extract_json_array_slice(json, array_key) else {
        return out;
    };
    for chunk in arr.split('{').skip(1) {
        let seg = chunk.split('}').next().unwrap_or(chunk);
        if let (Some(id), Some(val)) = (
            extract_str_field_ci(seg, "identifier"),
            extract_num_field_ci(seg, "value"),
        ) {
            out.push((id, val));
        }
    }
    out
}

/// Parses lightweight JSON sensor pairs (`"Name"/"Text"`, `"Value"`) from LibreHardwareMonitor HTTP (`:8085/data.json`).
pub(crate) fn parse_dataserver_sensors(json: &str) -> (Option<f32>, Option<f32>, Vec<FanChannel>) {
    let mut cpu_temp: Option<f32> = None;
    let mut gpu_temp: Option<f32> = None;
    let mut fans: Vec<FanChannel> = Vec::new();

    for chunk in json.split('{').skip(1) {
        let seg = chunk.split('}').next().unwrap_or(chunk);
        let Some(name) = extract_str_field_ci(seg, "name").or_else(|| extract_str_field_ci(seg, "text")) else {
            continue;
        };
        let Some(val) = extract_num_field_ci(seg, "value") else {
            continue;
        };
        let val_str_low = extract_str_field_ci(seg, "value").unwrap_or_default().to_lowercase();
        let low = name.to_lowercase();
        let unit_low = extract_str_field_ci(seg, "unit")
            .or_else(|| extract_str_field_ci(seg, "type"))
            .unwrap_or_default()
            .to_lowercase();

        let looks_temp = unit_low.contains("temp")
            || unit_low.contains("°c")
            || val_str_low.contains("°c")
            || low.contains("temp")
            || low.contains("package")
            || low.contains("tctl")
            || low.contains("tdie");
        let looks_rpm = unit_low.contains("rpm")
            || val_str_low.contains("rpm")
            || unit_low.contains("fan")
            || low.contains("fan")
            || low.contains("pump");

        if looks_temp && val > 15.0 && val < 125.0 {
            if (low.contains("cpu") || low.contains("tctl") || low.contains("tdie") || low.contains("package"))
                && cpu_temp.is_none()
            {
                cpu_temp = Some(val);
            } else if low.contains("gpu") && gpu_temp.is_none() {
                gpu_temp = Some(val);
            }
        } else if looks_rpm && val >= 100.0 && val < 8000.0 && fans.len() < 6 {
            fans.push(FanChannel {
                name: name.chars().take(22).collect(),
                rpm: Some(val.round() as u32),
                pct: None,
            });
        }
    }

    (cpu_temp, gpu_temp, fans)
}

fn extract_str_field_ci(seg: &str, key: &str) -> Option<String> {
    let low = seg.to_ascii_lowercase();
    let needle = format!("\"{}\"", key.to_ascii_lowercase());
    let pos = low.find(&needle)?;
    let rest = &seg[pos + needle.len()..];
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start();
    let inner = after.strip_prefix('"')?;
    let end = inner.find('"')?;
    Some(inner[..end].to_string())
}

fn extract_num_field_ci(seg: &str, key: &str) -> Option<f32> {
    let low = seg.to_ascii_lowercase();
    let needle = format!("\"{}\"", key.to_ascii_lowercase());
    let pos = low.find(&needle)?;
    let rest = &seg[pos + needle.len()..];
    let colon = rest.find(':')?;
    let after = rest[colon + 1..].trim_start().trim_start_matches('"');
    let num_str: String = after
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ',' || *c == '-')
        .map(|c| if c == ',' { '.' } else { c })
        .collect();
    num_str.parse::<f32>().ok()
}

fn refresh_snapshot_now(rescan_exe: bool) {
    static POLL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = POLL.lock().unwrap_or_else(|e| e.into_inner());
    let cpu_pct = get_cpu_usage_pct();
    let (ram_used_gb, ram_total_gb, ram_pct) = get_system_ram_info();

    let mut cpu_temp: Option<f32> = None;
    let mut gpu_temp: Option<f32> = None;
    let mut fans: Vec<FanChannel> = Vec::new();
    let mut ds_ok = false;
    let mut hwinfo_ok = false;
    let mut ds_profile_name: Option<String> = None;

    // 1. Try FanControl.DataServer v2.0.1 (auto-reads port/password from %LocalAppData%\FanControl\DataServerConfig.xml)
    let cfg_port = DATASERVER_PORT.load(Ordering::Relaxed);
    let (ds_port, ds_pass) = read_dataserver_xml_config(cfg_port);
    if let Some((ct, gt, dfans, pname)) = poll_fancontrol_dataserver_v2(ds_port, &ds_pass) {
        ds_ok = true;
        cpu_temp = cpu_temp.or(ct);
        gpu_temp = gpu_temp.or(gt);
        fans.extend(dfans);
        ds_profile_name = pname;
    }

    // 2. Try HWiNFO64 Shared Memory (Global\HWiNFO_SENS_SM2 — <0.1ms, zero admin needed)
    if let Some((ct, gt, hfans)) = read_hwinfo_shared_memory() {
        hwinfo_ok = true;
        cpu_temp = cpu_temp.or(ct);
        gpu_temp = gpu_temp.or(gt);
        if fans.is_empty() {
            fans.extend(hfans);
        }
    }

    // 3. Try LibreHardwareMonitor Remote Web Server (:8085/data.json)
    if !ds_ok && !hwinfo_ok {
        if let Some(json) = fetch_local_http_json(8085, "/data.json", None) {
            let (ct, gt, lfans) = parse_dataserver_sensors(&json);
            if ct.is_some() || !lfans.is_empty() {
                ds_ok = true;
                cpu_temp = cpu_temp.or(ct);
                gpu_temp = gpu_temp.or(gt);
                fans.extend(lfans);
            }
        }
    }

    // The compact CPU + fan badge needs neither GPU load nor per-fan details.
    let nv = if !details_needed()
        && cpu_temp.is_some()
        && fans
            .iter()
            .any(|f| f.pct.unwrap_or(0) > 0 || f.rpm.unwrap_or(0) > 0)
    {
        crate::gpu_sensor::nvidia_sensor().map(|(temp, rpm)| NvmlReading {
            temp_c: Some(temp),
            fan_rpm: Some(rpm),
            fan_pct: None,
            util_pct: None,
            fans: Vec::new(),
        })
    } else {
        None
    }
    .unwrap_or_else(read_nvml);
    gpu_temp = nv.temp_c.or(gpu_temp);
    if fans.is_empty() {
        fans.extend(nv.fans);
    } else if !nv.fans.is_empty() && !fans.iter().any(|f| f.name.to_lowercase().contains("gpu")) {
        for nf in nv.fans {
            if fans.len() < 6 {
                fans.push(nf);
            }
        }
    }

    let (fc_exe, fc_running, profiles) = if rescan_exe {
        let (exe, running) = locate_fancontrol_exe();
        let profs = exe
            .as_deref()
            .map(scan_fancontrol_profiles)
            .unwrap_or_default();
        (Some(exe), Some(running), Some(profs))
    } else {
        (None, None, None)
    };

    let active_prof = ds_profile_name.unwrap_or_else(|| {
        active_profile_lock()
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    });
    let plugin_st = plugin_status_lock()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    if let Ok(mut s) = snapshot_lock().lock() {
        s.cpu_pct = cpu_pct;
        s.ram_used_gb = ram_used_gb;
        s.ram_total_gb = ram_total_gb;
        s.ram_pct = ram_pct;
        s.cpu_temp_c = cpu_temp;
        s.gpu_temp_c = gpu_temp;
        s.gpu_pct = nv.util_pct;
        s.gpu_fan_pct = nv.fan_pct;
        s.gpu_fan_rpm = nv.fan_rpm;
        s.dataserver_connected = ds_ok;
        s.hwinfo_connected = hwinfo_ok;
        s.active_profile = active_prof;
        s.fans = fans;
        s.plugin_status = plugin_st;

        if let Some(e) = fc_exe {
            s.fancontrol_exe = e;
        }
        if let Some(r) = fc_running {
            s.fancontrol_running = r;
        }
        if let Some(p) = profiles {
            s.profiles = p;
        }
    }
}

// ---------------- COSMIC GLASS FAN CONTROL POPOVER ----------------

const FP_W: i32 = 340;

#[derive(Clone)]
enum FanPopAction {
    Close,
    ApplyProfile(FanProfile),
    OpenFanControl,
    InstallDataServer,
    Rescan,
    OpenSettings,
}

struct FanPopHit {
    l: f32,
    t: f32,
    r: f32,
    b: f32,
    act: FanPopAction,
}

struct FanPopState {
    hwnd: HWND,
    main_hwnd: HWND,
    tb_hwnd: HWND,
    factory: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    dpi: f32,
    loaded_theme: Option<ThemeId>,
    title_fmt: IDWriteTextFormat,
    small_fmt: IDWriteTextFormat,
    center_fmt: IDWriteTextFormat,
    mono_fmt: IDWriteTextFormat,
    b_card: Option<ID2D1SolidColorBrush>,
    b_pill: Option<ID2D1SolidColorBrush>,
    b_soft: Option<ID2D1SolidColorBrush>,
    b_border: Option<ID2D1SolidColorBrush>,
    b_text: Option<ID2D1SolidColorBrush>,
    b_muted: Option<ID2D1SolidColorBrush>,
    b_accent: Option<ID2D1SolidColorBrush>,
    b_success: Option<ID2D1SolidColorBrush>,
    settings: AppSettings,
    hits: Vec<FanPopHit>,
    hover_idx: Option<usize>,
    width: u32,
    height: u32,
    utf16_buf: Vec<u16>,
}

pub fn create_fan_popover(main_hwnd: HWND, tb_hwnd: HWND, settings: &AppSettings) -> Result<HWND> {
    let instance = unsafe { GetModuleHandleW(None)? };
    let cls = w!("RustShellFanPopoverClass");
    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(fp_proc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: cls,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }

    let factory: ID2D1Factory =
        unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
    let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };

    let mk = |font: PCWSTR, size: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT| -> Result<IDWriteTextFormat> {
        let f = unsafe {
            dwrite.CreateTextFormat(
                font,
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("ru-ru"),
            )?
        };
        unsafe {
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            f.SetTextAlignment(align)?;
        }
        Ok(f)
    };

    let init_dpi = unsafe {
        let d = GetDpiForWindow(tb_hwnd);
        if d > 0 { d as f32 } else { 96.0 }
    };

    let scale = (init_dpi / 96.0).max(1.0);
    let init_w = ((FP_W as f32) * scale).round().max(1.0) as i32;
    let init_h = (320.0 * scale).round().max(1.0) as i32;

    let state = Box::new(FanPopState {
        hwnd: HWND::default(),
        main_hwnd,
        tb_hwnd,
        factory,
        target: None,
        dpi: init_dpi,
        loaded_theme: None,
        title_fmt: mk(w!("Segoe UI Variable Text"), 13.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        small_fmt: mk(w!("Segoe UI Variable Text"), 12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        center_fmt: mk(w!("Segoe UI Variable Text"), 11.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER)?,
        mono_fmt: mk(w!("Consolas"), 12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
        b_card: None,
        b_pill: None,
        b_soft: None,
        b_border: None,
        b_text: None,
        b_muted: None,
        b_accent: None,
        b_success: None,
        settings: settings.clone(),
        hits: Vec::new(),
        hover_idx: None,
        width: init_w as u32,
        height: init_h as u32,
        utf16_buf: Vec::with_capacity(128),
    });
    let ptr = Box::into_raw(state);
    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cls,
            w!("Rust Shell Fan Control"),
            WS_POPUP,
            100,
            100,
            init_w,
            init_h,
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
        Err(e) => {
            unsafe {
                let _ = Box::from_raw(ptr);
            }
            return Err(e);
        }
    };
    apply_fp_backdrop(hwnd, settings);
    Ok(hwnd)
}

pub fn update_fan_popover_settings(fp_hwnd: HWND, settings: &AppSettings) {
    if fp_hwnd.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(fp_hwnd, GWLP_USERDATA) as *mut FanPopState;
        if !ptr.is_null() {
            (*ptr).settings = settings.clone();
            (*ptr).loaded_theme = None;
            apply_fp_backdrop(fp_hwnd, settings);
        }
    }
}

pub fn toggle_fan_popover(fp_hwnd: HWND, screen_x: i32, tb_top: i32) {
    if fp_hwnd.0.is_null() {
        return;
    }
    unsafe {
        if IsWindowVisible(fp_hwnd).as_bool() {
            let _ = KillTimer(fp_hwnd, 77);
            let _ = ShowWindow(fp_hwnd, SW_HIDE);
            return;
        }
        let ptr = GetWindowLongPtrW(fp_hwnd, GWLP_USERDATA) as *mut FanPopState;
        if ptr.is_null() {
            return;
        }
        let st = &mut *ptr;
        let d = GetDpiForWindow(st.tb_hwnd);
        if d > 0 {
            st.dpi = d as f32;
        }
        let scale = (st.dpi / 96.0).max(1.0);
        let snap = get_snapshot();
        let prof_rows = ((snap.profiles.len().min(6) + 1) / 2) as i32;
        let fan_rows = if snap.gpu_fan_rpm.is_some()
            && snap.gpu_pct.is_none()
            && !snap.fans.iter().any(|f| f.name.to_lowercase().contains("gpu"))
        {
            5
        } else {
            snap.fans.len().min(5) as i32
        };
        let need_bridge_btn =
            !snap.dataserver_connected && !snap.hwinfo_connected && snap.fancontrol_exe.is_some();
        let extra_h = if need_bridge_btn { 36 } else { 0 };
        let log_h = 200 + fan_rows * 24 + prof_rows.max(1) * 34 + extra_h;
        let phys_w = ((FP_W as f32) * scale).round() as i32;
        let phys_h = ((log_h as f32) * scale).round() as i32;
        st.width = phys_w.max(1) as u32;
        st.height = phys_h.max(1) as u32;
        if let Some(ref target) = st.target {
            target.SetDpi(st.dpi, st.dpi);
            let _ = target.Resize(&D2D_SIZE_U {
                width: st.width,
                height: st.height,
            });
        }
        let hmon = MonitorFromPoint(
            POINT {
                x: screen_x,
                y: tb_top,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: GetSystemMetrics(SM_CXSCREEN).max(800),
                bottom: GetSystemMetrics(SM_CYSCREEN).max(600),
            }
        };
        let min_x = work.left + 8;
        let max_x = (work.right - phys_w - 8).max(min_x);
        let x = (screen_x - phys_w / 2).clamp(min_x, max_x);
        let min_y = work.top + 8;
        let max_y = (work.bottom - phys_h - 8).max(min_y);
        let y = (tb_top - phys_h - 8).clamp(min_y, max_y);
        let _ = SetWindowPos(fp_hwnd, HWND_TOPMOST, x, y, phys_w, phys_h, SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(fp_hwnd);
        let _ = SetTimer(fp_hwnd, 77, 1500, None);
        let _ = InvalidateRect(fp_hwnd, None, false);
    }
}

fn apply_fp_backdrop(hwnd: HWND, settings: &AppSettings) {
    unsafe {
        let dark: BOOL = if settings.theme.is_light() { FALSE } else { TRUE };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const c_void,
            4,
        );
        let corner: u32 = 2;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const c_void,
            4,
        );
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        let val: u32 = settings.backdrop as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &val as *const _ as *const c_void,
            4,
        );
    }
}

impl FanPopState {
    fn ensure_target(&mut self) -> Result<()> {
        if self.target.is_none() {
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: self.dpi,
                dpiY: self.dpi,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd: self.hwnd,
                pixelSize: D2D_SIZE_U {
                    width: self.width.max(1),
                    height: self.height.max(1),
                },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            self.target = Some(crate::graphics::hwnd_target(
                &self.factory,
                &rt_props,
                &hwnd_props,
            )?);
            self.loaded_theme = None;
        }
        if self.loaded_theme != Some(self.settings.theme) {
            let rt: ID2D1RenderTarget = self.target.as_ref().unwrap().cast()?;
            let p = self.settings.theme.palette();
            let mk = |col: D2D1_COLOR_F| -> Result<ID2D1SolidColorBrush> {
                unsafe { rt.CreateSolidColorBrush(&col, None) }
            };
            let mut card = p.dock;
            card.a = (self.settings.taskbar_opacity + 0.25).clamp(0.42, 0.94);
            self.b_card = Some(mk(card)?);
            self.b_pill = Some(mk(p.pill)?);
            self.b_soft = Some(mk(p.accent_soft)?);
            self.b_border = Some(mk(p.border)?);
            self.b_text = Some(mk(p.text)?);
            self.b_muted = Some(mk(p.muted)?);
            self.b_accent = Some(mk(p.accent)?);
            self.b_success = Some(mk(p.success)?);
            self.loaded_theme = Some(self.settings.theme);
        }
        Ok(())
    }

    fn draw_str(&mut self, target: &ID2D1HwndRenderTarget, text: &str, fmt: &IDWriteTextFormat, rect: D2D_RECT_F, brush: &ID2D1SolidColorBrush) {
        self.utf16_buf.clear();
        self.utf16_buf.extend(text.encode_utf16());
        unsafe {
            target.DrawText(&self.utf16_buf, fmt, &rect, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    fn render(&mut self) -> Result<()> {
        self.hits.clear();
        self.ensure_target()?;
        let target = self.target.as_ref().unwrap().clone();
        let scale = (self.dpi / 96.0).max(1.0);
        let w = self.width as f32 / scale;
        let h = self.height as f32 / scale;

        let b_card = self.b_card.as_ref().unwrap().clone();
        let b_pill = self.b_pill.as_ref().unwrap().clone();
        let b_soft = self.b_soft.as_ref().unwrap().clone();
        let b_border = self.b_border.as_ref().unwrap().clone();
        let b_text = self.b_text.as_ref().unwrap().clone();
        let b_muted = self.b_muted.as_ref().unwrap().clone();
        let b_accent = self.b_accent.as_ref().unwrap().clone();
        let b_success = self.b_success.as_ref().unwrap().clone();

        let title_fmt = self.title_fmt.clone();
        let small_fmt = self.small_fmt.clone();
        let center_fmt = self.center_fmt.clone();
        let mono_fmt = self.mono_fmt.clone();

        let snap = get_snapshot();

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h }, &b_card);
            target.DrawRectangle(&D2D_RECT_F { left: 0.5, top: 0.5, right: w - 0.5, bottom: h - 0.5 }, &b_border, 1.0, None);
        }

        // Header
        self.draw_str(&target, "Fan Control · Охлаждение", &title_fmt, D2D_RECT_F { left: 14.0, top: 10.0, right: w - 42.0, bottom: 32.0 }, &b_text);
        let close_r = D2D_RECT_F { left: w - 34.0, top: 10.0, right: w - 12.0, bottom: 32.0 };
        let close_i = self.hits.len();
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: close_r, radiusX: 6.0, radiusY: 6.0 }, if self.hover_idx == Some(close_i) { &b_soft } else { &b_pill });
        }
        self.draw_str(&target, "✕", &center_fmt, close_r, &b_text);
        self.hits.push(FanPopHit { l: close_r.left, t: close_r.top, r: close_r.right, b: close_r.bottom, act: FanPopAction::Close });

        let status_txt = if snap.dataserver_connected {
            "● FanControl DataServer подключён"
        } else if snap.hwinfo_connected {
            "● HWiNFO датчики подключены"
        } else if snap.fancontrol_running {
            "● FanControl запущен (нужен DataServer для всех RPM)"
        } else if snap.fancontrol_exe.is_some() {
            "○ FanControl найден (профили доступны)"
        } else {
            "○ NVIDIA NVML / системные датчики"
        };
        self.draw_str(
            &target,
            status_txt,
            &small_fmt,
            D2D_RECT_F { left: 14.0, top: 32.0, right: w - 14.0, bottom: 50.0 },
            if snap.dataserver_connected || snap.hwinfo_connected { &b_success } else { &b_muted },
        );

        // Live Sensors Card
        let mut cy = 56.0;
        let sens_h = 68.0 + (snap.fans.len().min(5) as f32) * 24.0;
        let sens_r = D2D_RECT_F { left: 12.0, top: cy, right: w - 12.0, bottom: cy + sens_h };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: sens_r, radiusX: 10.0, radiusY: 10.0 }, &b_pill);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: sens_r, radiusX: 10.0, radiusY: 10.0 }, &b_border, 1.0, None);
        }

        let cpu_val = match snap.cpu_temp_c {
            Some(t) => format!("{}% · {:.0}°C", snap.cpu_pct, t),
            None => format!("{}%", snap.cpu_pct),
        };
        self.draw_str(&target, "Процессор (CPU)", &small_fmt, D2D_RECT_F { left: 22.0, top: cy + 6.0, right: w * 0.58, bottom: cy + 26.0 }, &b_text);
        self.draw_str(&target, &cpu_val, &mono_fmt, D2D_RECT_F { left: w * 0.5, top: cy + 6.0, right: w - 22.0, bottom: cy + 26.0 }, &b_accent);

        let gpu_val = match (snap.gpu_temp_c, snap.gpu_pct) {
            (Some(t), Some(u)) => format!("{}% · {:.0}°C", u, t),
            (Some(t), None) => format!("{:.0}°C", t),
            _ => "—".to_string(),
        };
        self.draw_str(&target, "Видеокарта (GPU)", &small_fmt, D2D_RECT_F { left: 22.0, top: cy + 28.0, right: w * 0.58, bottom: cy + 48.0 }, &b_text);
        self.draw_str(&target, &gpu_val, &mono_fmt, D2D_RECT_F { left: w * 0.5, top: cy + 28.0, right: w - 22.0, bottom: cy + 48.0 }, &b_success);

        let ram_val = format!("{:.1} / {:.0} ГБ", snap.ram_used_gb, snap.ram_total_gb);
        self.draw_str(&target, "Память (RAM)", &small_fmt, D2D_RECT_F { left: 22.0, top: cy + 50.0, right: w * 0.58, bottom: cy + 66.0 }, &b_muted);
        self.draw_str(&target, &ram_val, &mono_fmt, D2D_RECT_F { left: w * 0.5, top: cy + 50.0, right: w - 22.0, bottom: cy + 66.0 }, &b_muted);

        let mut fy = cy + 70.0;
        for f in snap.fans.iter().take(5) {
            let fval = match (f.rpm, f.pct) {
                (Some(0), Some(0)) => "0% (Стоп)".to_string(),
                (Some(r), Some(p)) => format!("{}% · {} RPM", p, r),
                (Some(0), None) => "0 RPM (Стоп)".to_string(),
                (Some(r), None) => format!("{} RPM", r),
                (None, Some(0)) => "0% (Стоп)".to_string(),
                (None, Some(p)) => format!("{}%", p),
                _ => "—".to_string(),
            };
            self.draw_str(&target, &f.name, &small_fmt, D2D_RECT_F { left: 22.0, top: fy, right: w * 0.58, bottom: fy + 20.0 }, &b_text);
            self.draw_str(&target, &fval, &mono_fmt, D2D_RECT_F { left: w * 0.48, top: fy, right: w - 22.0, bottom: fy + 20.0 }, &b_accent);
            fy += 24.0;
        }
        cy += sens_h + 10.0;

        // 1-click DataServer plugin install button when FanControl is found but DataServer isn't connected yet
        if !snap.dataserver_connected && !snap.hwinfo_connected && snap.fancontrol_exe.is_some() {
            let ds_r = D2D_RECT_F { left: 12.0, top: cy, right: w - 12.0, bottom: cy + 28.0 };
            let hi = self.hits.len();
            unsafe {
                target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: ds_r, radiusX: 8.0, radiusY: 8.0 },
                    if self.hover_idx == Some(hi) { &b_soft } else { &b_pill },
                );
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: ds_r, radiusX: 8.0, radiusY: 8.0 }, &b_accent, 1.0, None);
            }
            let lbl = if snap.plugin_status.is_empty() {
                "Установить плагин FanControl.DataServer (все RPM)"
            } else {
                &snap.plugin_status
            };
            self.draw_str(&target, lbl, &center_fmt, ds_r, &b_accent);
            self.hits.push(FanPopHit { l: ds_r.left, t: ds_r.top, r: ds_r.right, b: ds_r.bottom, act: FanPopAction::InstallDataServer });
            cy += 36.0;
        }

        // Profiles Grid
        self.draw_str(&target, "Профили Fan Control (1 клик):", &small_fmt, D2D_RECT_F { left: 14.0, top: cy, right: w - 14.0, bottom: cy + 18.0 }, &b_muted);
        cy += 22.0;

        if snap.profiles.is_empty() {
            self.draw_str(&target, "Профили .json не найдены (откройте Fan Control)", &small_fmt, D2D_RECT_F { left: 14.0, top: cy, right: w - 14.0, bottom: cy + 28.0 }, &b_muted);
            cy += 34.0;
        } else {
            let col_w = (w - 30.0) * 0.5;
            for (idx, prof) in snap.profiles.iter().take(6).enumerate() {
                let col = (idx % 2) as f32;
                let row = (idx / 2) as f32;
                let rx = 12.0 + col * (col_w + 6.0);
                let ry = cy + row * 34.0;
                let pr = D2D_RECT_F { left: rx, top: ry, right: rx + col_w, bottom: ry + 28.0 };
                let hit_i = self.hits.len();
                let is_active = snap.active_profile.eq_ignore_ascii_case(&prof.name);
                unsafe {
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: pr, radiusX: 8.0, radiusY: 8.0 },
                        if is_active || self.hover_idx == Some(hit_i) { &b_soft } else { &b_pill },
                    );
                    target.DrawRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: pr, radiusX: 8.0, radiusY: 8.0 },
                        if is_active { &b_accent } else { &b_border },
                        1.0,
                        None,
                    );
                }
                let lbl: String = prof.name.chars().take(16).collect();
                self.draw_str(&target, &lbl, &center_fmt, pr, &b_text);
                self.hits.push(FanPopHit { l: pr.left, t: pr.top, r: pr.right, b: pr.bottom, act: FanPopAction::ApplyProfile(prof.clone()) });
            }
            let rows = ((snap.profiles.len().min(6) + 1) / 2) as f32;
            cy += rows * 34.0 + 4.0;
        }

        // Bottom Buttons
        let btn_y = (h - 38.0).max(cy);
        let b1 = D2D_RECT_F { left: 12.0, top: btn_y, right: 168.0, bottom: btn_y + 28.0 };
        let b2 = D2D_RECT_F { left: 174.0, top: btn_y, right: 248.0, bottom: btn_y + 28.0 };
        let b3 = D2D_RECT_F { left: 254.0, top: btn_y, right: w - 12.0, bottom: btn_y + 28.0 };
        for (rect, lbl, act) in [
            (b1, "Открыть Fan Control", FanPopAction::OpenFanControl),
            (b2, "Обнов.", FanPopAction::Rescan),
            (b3, "Настр.", FanPopAction::OpenSettings),
        ] {
            let hi = self.hits.len();
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: 7.0, radiusY: 7.0 }, if self.hover_idx == Some(hi) { &b_soft } else { &b_pill });
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: 7.0, radiusY: 7.0 }, &b_border, 1.0, None);
            }
            self.draw_str(&target, lbl, &center_fmt, rect, &b_text);
            self.hits.push(FanPopHit { l: rect.left, t: rect.top, r: rect.right, b: rect.bottom, act });
        }

        if unsafe { target.EndDraw(None, None) }.is_err() {
            self.target = None;
            self.loaded_theme = None;
        }
        Ok(())
    }
}

unsafe extern "system" fn fp_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FanPopState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;
    let scale = (st.dpi / 96.0).max(1.0);

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == 0 {
                let _ = KillTimer(hwnd, 77);
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == 77 && IsWindowVisible(hwnd).as_bool() {
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
            let mut hit = None;
            for (i, h) in st.hits.iter().enumerate() {
                if x >= h.l && x <= h.r && y >= h.t && y <= h.b {
                    hit = Some(i);
                    break;
                }
            }
            if hit != st.hover_idx {
                st.hover_idx = hit;
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
            let mut chosen = None;
            for h in &st.hits {
                if x >= h.l && x <= h.r && y >= h.t && y <= h.b {
                    chosen = Some(h.act.clone());
                    break;
                }
            }
            if let Some(act) = chosen {
                match act {
                    FanPopAction::Close => {
                        let _ = KillTimer(hwnd, 77);
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    FanPopAction::ApplyProfile(prof) => {
                        let snap = get_snapshot();
                        if let Some(exe) = snap.fancontrol_exe {
                            if apply_fan_profile(&exe, &prof) {
                                crate::window::set_active_fan_profile_from_ui(st.main_hwnd, prof.name);
                            }
                        }
                        let _ = InvalidateRect(hwnd, None, false);
                        let _ = InvalidateRect(st.tb_hwnd, None, false);
                    }
                    FanPopAction::OpenFanControl => {
                        let snap = get_snapshot();
                        if let Some(exe) = snap.fancontrol_exe {
                            let _ = AllowSetForegroundWindow(ASFW_ANY);
                            open_fan_control_ui(&exe);
                        }
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    FanPopAction::InstallDataServer => {
                        trigger_install_dataserver_plugin();
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                    FanPopAction::Rescan => {
                        trigger_immediate_rescan();
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                    FanPopAction::OpenSettings => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                        crate::window::open_settings_tab_from_taskbar(st.main_hwnd, 3);
                    }
                }
            }
            LRESULT(0)
        }
        WM_SHOWWINDOW if wparam.0 != 0 => {
            FAN_PANEL.store(true, Ordering::Relaxed);
            trigger_immediate_rescan();
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SHOWWINDOW if wparam.0 == 0 => {
            FAN_PANEL.store(false, Ordering::Relaxed);
            st.target = None;
            st.loaded_theme = None;
            st.b_card = None;
            st.b_pill = None;
            st.b_soft = None;
            st.b_border = None;
            st.b_text = None;
            st.b_muted = None;
            st.b_accent = None;
            st.b_success = None;
            LRESULT(0)
        }
        WM_PAINT => {
            if IsWindowVisible(hwnd).as_bool() {
                let _ = st.render();
            }
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, 77);
            let _ = Box::from_raw(ptr);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dataserver_json_sensors() {
        let sample = r#"[{"Name":"CPU Package","Unit":"°C","Value":52.4},{"Name":"GPU Core Temp","Unit":"°C","Value":46.0},{"Name":"CPU Fan","Unit":"RPM","Value":1180},{"Name":"Case Front Fan","Unit":"RPM","Value":910}]"#;
        let (ct, gt, fans) = parse_dataserver_sensors(sample);
        assert_eq!(ct, Some(52.4));
        assert_eq!(gt, Some(46.0));
        assert_eq!(fans.len(), 2);
        assert_eq!(fans[0].rpm, Some(1180));
        assert_eq!(fans[1].rpm, Some(910));
    }

    #[test]
    fn parses_dataserver_v2_profile_and_readings() {
        let prof = r#"{"profileId":1,"profileName":"userConfig","sensors":[{"identifier":"Time/Time Average","name":"Time Average","dataSource":"/amdcpu/0/temperature/2"}],"controls":[{"identifier":"/lpc/it8696e/control/0","name":"Fan #1","dataSource":"CPU тихо"}]}"#;
        let reads = r#"{"sequence":56,"profileId":1,"sensors":[{"identifier":"Time/Time Average","value":68.5}],"controls":[{"identifier":"/lpc/it8696e/control/0","value":55.0}]}"#;
        let s_meta = parse_ds_element_meta(prof, "sensors");
        let c_meta = parse_ds_element_meta(prof, "controls");
        let s_vals = parse_ds_reading_values(reads, "sensors");
        let c_vals = parse_ds_reading_values(reads, "controls");
        let (ct, gt, fans) = map_ds_v2_readings(&s_meta, &c_meta, &s_vals, &c_vals);
        assert_eq!(ct, Some(68.5));
        assert_eq!(gt, None);
        assert_eq!(fans.len(), 1);
        assert_eq!(fans[0].name, "Fan #1 · CPU тихо");
        assert_eq!(fans[0].pct, Some(55));
    }

    #[test]
    fn parses_dataserver_xml_tags() {
        let xml = "<ServerSettings><Port>8765</Port><Password>MySecret</Password></ServerSettings>";
        assert_eq!(extract_xml_tag(xml, "Port").as_deref(), Some("8765"));
        assert_eq!(extract_xml_tag(xml, "Password").as_deref(), Some("MySecret"));
    }

    #[test]
    fn formats_taskbar_thermal_badge() {
        let mut s = ThermalSnapshot::default();
        s.cpu_pct = 24;
        assert_eq!(s.taskbar_badge(), "CPU 24%");

        s.gpu_temp_c = Some(46.0);
        s.gpu_fan_pct = Some(40);
        assert_eq!(s.taskbar_badge(), "GPU 46° · 40%");

        s.cpu_temp_c = Some(51.2);
        s.fans.push(FanChannel { name: "CPU Fan".into(), rpm: Some(1180), pct: Some(45) });
        assert_eq!(s.taskbar_badge(), "51°C · 1180");
    }

    #[test]
    fn json_extractors_handle_unicode_length_changing_chars_without_panicking() {
        // 'K' (U+212A, 3 UTF-8 bytes) lowercases to 'k' (1 byte), and 'İ' (U+0130, 2 bytes) lowercases to "i\u{307}" (3 bytes).
        let tricky = r#"{"note":"Kelvin İndex","sensors":[{"identifier":"cpu/0","name":"CPU K Package","dataSource":"İntel"}],"controls":[]}"#;
        let meta = parse_ds_element_meta(tricky, "sensors");
        assert_eq!(
            meta.get("cpu/0").map(|(n, s)| (n.as_str(), s.as_str())),
            Some(("CPU K Package", "İntel"))
        );
        let lhm = r#"[{"Prefix":"Kİ","Name":"CPU Package","Unit":"K °C","Value":61.5}]"#;
        let (ct, _, _) = parse_dataserver_sensors(lhm);
        assert_eq!(ct, Some(61.5));
    }
}
