use std::collections::HashMap;
use std::ffi::c_void;
use std::fmt::Write;
use std::io::Read;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTimeAsFileTime};

#[link(name = "kernel32")]
extern "system" {
    fn GetDevicePowerState(hdevice: HANDLE, pfon: *mut BOOL) -> BOOL;
}

pub const THIS_PC_SENTINEL: &str = "this-pc://";

pub fn is_this_pc_path(path: &Path) -> bool {
    path.as_os_str() == THIS_PC_SENTINEL
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortColumn {
    Name,
    Date,
    Size,
}

#[derive(Clone, Copy, Debug)]
pub struct FileEntry {
    pub name_offset: u32,
    pub name_len: u32,
    pub size: u64,
    pub is_dir: bool,
    pub is_hidden: bool,
    pub modified_secs: u64,
}

#[derive(Clone)]
pub struct DriveInfo {
    pub label: String,
    pub volume_name: String,
    pub stats: String,
    pub free_line: String,
    pub hw_info: String,
    pub is_sleeping: bool,
    pub path: PathBuf,
    pub used_ratio: f32,
}

#[derive(Clone)]
pub struct FavoriteItem {
    pub label: &'static str,
    pub path: PathBuf,
}

pub struct DirListing {
    pub current_path: PathBuf,
    names_arena: String,
    pub entries: Vec<FileEntry>,
}

impl DirListing {
    pub fn new_empty(path: PathBuf) -> Self {
        Self {
            current_path: path,
            names_arena: String::new(),
            entries: Vec::new(),
        }
    }

    pub fn load_dir(path: &Path) -> Self {
        let mut listing = Self::new_empty(path.to_path_buf());
        if is_this_pc_path(path) {
            return listing;
        }
        let Ok(read_dir) = std::fs::read_dir(path) else {
            return listing;
        };

        listing.entries.reserve(128);
        listing.names_arena.reserve(2048);

        for item in read_dir.flatten() {
            let file_name = item.file_name();
            let name_str = file_name.to_string_lossy();
            let meta = item.metadata().ok();
            let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
            let attrs = meta.as_ref().map(|m| m.file_attributes()).unwrap_or(0);
            let is_hidden = (attrs & 0x2) != 0 || (attrs & 0x4) != 0;
            let size = if is_dir {
                0
            } else {
                meta.as_ref().map(|m| m.len()).unwrap_or(0)
            };
            let modified_secs = meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);

            listing.push_entry(&name_str, size, is_dir, is_hidden, modified_secs);
        }

        listing.sort_by(SortColumn::Name, true);
        listing
    }

    pub fn load_benchmark(count: usize) -> Self {
        let mut listing = Self::new_empty(PathBuf::from("benchmark://50k-virtual-entries"));
        listing.entries.reserve(count);
        listing.names_arena.reserve(count * 24);

        let mut tmp = String::with_capacity(32);
        for i in 0..count {
            tmp.clear();
            let is_dir = i % 7 == 0;
            if is_dir {
                let _ = write!(tmp, "folder_{:05}", i);
            } else {
                let _ = write!(tmp, "module_{:05}.rs", i);
            }
            let size = if is_dir { 0 } else { ((i as u64) * 137) % 10_485_760 };
            listing.push_entry(&tmp, size, is_dir, false, 1_733_600_000 + (i as u64) * 60);
        }
        listing
    }

    fn push_entry(&mut self, name: &str, size: u64, is_dir: bool, is_hidden: bool, modified_secs: u64) {
        let offset = self.names_arena.len() as u32;
        self.names_arena.push_str(name);
        let len = (self.names_arena.len() as u32) - offset;
        self.entries.push(FileEntry {
            name_offset: offset,
            name_len: len,
            size,
            is_dir,
            is_hidden,
            modified_secs,
        });
    }

    pub fn name_of(&self, entry: &FileEntry) -> &str {
        let start = entry.name_offset as usize;
        let end = start + entry.name_len as usize;
        &self.names_arena[start..end]
    }

    pub fn arena_bytes(&self) -> usize {
        self.names_arena.capacity() + self.entries.capacity() * std::mem::size_of::<FileEntry>()
    }

    pub fn sort_by(&mut self, col: SortColumn, asc: bool) {
        let arena = &self.names_arena;
        self.entries.sort_unstable_by(|a, b| {
            b.is_dir.cmp(&a.is_dir).then_with(|| {
                let ord = match col {
                    SortColumn::Name => {
                        let na = &arena[a.name_offset as usize..(a.name_offset + a.name_len) as usize];
                        let nb = &arena[b.name_offset as usize..(b.name_offset + b.name_len) as usize];
                        cmp_name_case_insensitive(na, nb)
                    }
                    SortColumn::Date => a.modified_secs.cmp(&b.modified_secs),
                    SortColumn::Size => a.size.cmp(&b.size),
                };
                if asc { ord } else { ord.reverse() }
            })
        });
    }
}

/// Zero-allocation Unicode case-insensitive comparator with Russian Cyrillic `Е`/`Ё` collation.
pub(crate) fn cmp_name_case_insensitive(a: &str, b: &str) -> std::cmp::Ordering {
    #[inline]
    fn char_rank(c: char) -> (u32, u8) {
        let low = c.to_lowercase().next().unwrap_or(c);
        if low == 'ё' {
            ('е' as u32, 1)
        } else {
            (low as u32, 0)
        }
    }
    a.chars()
        .map(char_rank)
        .cmp(b.chars().map(char_rank))
        .then_with(|| a.cmp(b))
}

const DRIVE_REMOVABLE_U32: u32 = 2;
const DRIVE_FIXED_U32: u32 = 3;
const DRIVE_REMOTE_U32: u32 = 4;
const DRIVE_CDROM_U32: u32 = 5;
const DRIVE_RAMDISK_U32: u32 = 6;

/// Instant (<1ms) startup drive enumeration that NEVER calls blocking `GetDiskFreeSpaceExW`
/// on offline mapped SMB network shares (`DRIVE_REMOTE`), unspun optical drives (`DRIVE_CDROM`),
/// or legacy floppy letters (`A:`/`B:`), preventing 30–60s Windows logon hangs!
pub fn scan_drives_fast() -> Vec<DriveInfo> {
    scan_drives_impl(false)
}

pub fn scan_drives() -> Vec<DriveInfo> {
    scan_drives_impl(true)
}

static DRIVE_HW_CACHE: OnceLock<Mutex<HashMap<char, String>>> = OnceLock::new();
static LAST_DRIVE_CACHE: OnceLock<Mutex<HashMap<char, DriveInfo>>> = OnceLock::new();

fn drive_hw_cache() -> &'static Mutex<HashMap<char, String>> {
    DRIVE_HW_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn last_drive_cache() -> &'static Mutex<HashMap<char, DriveInfo>> {
    LAST_DRIVE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Checks whether a local block volume (`\\.\X:`) is currently spun down in power-saving standby
/// WITHOUT waking up the mechanical HDD (`dwDesiredAccess = 0` + `GetDevicePowerState`).
pub fn is_volume_sleeping(letter: char) -> bool {
    if letter.eq_ignore_ascii_case(&'C') {
        return false;
    }
    let dev = format!(r"\\.\{}:", letter);
    let wide: Vec<u16> = dev.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let Ok(h) = CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        ) else {
            return false;
        };
        if h.is_invalid() {
            return false;
        }
        let mut is_on = BOOL(1);
        let ok = GetDevicePowerState(h, &mut is_on).as_bool();
        let _ = CloseHandle(h);
        ok && !is_on.as_bool()
    }
}

#[repr(C)]
struct StoragePropertyQuery {
    property_id: u32,
    query_type: u32,
    additional_parameters: [u8; 4],
}

fn read_cstr_at(buf: &[u8], offset: u32) -> String {
    let off = offset as usize;
    if off == 0 || off >= buf.len() {
        return String::new();
    }
    let slice = &buf[off..];
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    let raw = String::from_utf8_lossy(&slice[..end]);
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Queries physical storage model + bus type (`NVMe SSD`, `SATA SSD`, `SATA HDD`, `USB`, `RAID`)
/// using zero-admin (`dwDesiredAccess = 0`) `IOCTL_STORAGE_QUERY_PROPERTY`.
fn query_device_storage_desc(dev_path: &str) -> Option<(String, String)> {
    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
    let wide: Vec<u16> = dev_path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let h = CreateFileW(
            PCWSTR(wide.as_ptr()),
            0, // Metadata-only access — succeeds without Administrator elevation!
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .ok()?;
        if h.is_invalid() {
            return None;
        }

        // 1. StorageDeviceProperty (PropertyId = 0)
        let q_dev = StoragePropertyQuery {
            property_id: 0,
            query_type: 0,
            additional_parameters: [0; 4],
        };
        let mut buf = [0u8; 512];
        let mut ret = 0u32;
        let ok = DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&q_dev as *const _ as *const c_void),
            std::mem::size_of::<StoragePropertyQuery>() as u32,
            Some(buf.as_mut_ptr() as *mut c_void),
            buf.len() as u32,
            Some(&mut ret),
            None,
        )
        .is_ok();

        // 2. StorageDeviceSeekPenaltyProperty (PropertyId = 7) to distinguish SATA SSD vs HDD
        let q_seek = StoragePropertyQuery {
            property_id: 7,
            query_type: 0,
            additional_parameters: [0; 4],
        };
        let mut seek_buf = [0u8; 32];
        let mut seek_ret = 0u32;
        let seek_penalty: Option<bool> = if DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&q_seek as *const _ as *const c_void),
            std::mem::size_of::<StoragePropertyQuery>() as u32,
            Some(seek_buf.as_mut_ptr() as *mut c_void),
            seek_buf.len() as u32,
            Some(&mut seek_ret),
            None,
        )
        .is_ok()
            && seek_ret >= 9
        {
            Some(seek_buf[8] != 0)
        } else {
            None
        };

        let _ = CloseHandle(h);

        if !ok || (ret as usize) < 32 {
            return None;
        }
        let slice = &buf[..ret as usize];
        let vendor_off = u32::from_le_bytes([slice[12], slice[13], slice[14], slice[15]]);
        let product_off = u32::from_le_bytes([slice[16], slice[17], slice[18], slice[19]]);
        let bus_type = u32::from_le_bytes([slice[28], slice[29], slice[30], slice[31]]);

        let vendor = read_cstr_at(slice, vendor_off);
        let product = read_cstr_at(slice, product_off);

        let model = if !vendor.is_empty()
            && !vendor.eq_ignore_ascii_case("ATA")
            && !vendor.eq_ignore_ascii_case("NVMe")
            && !vendor.eq_ignore_ascii_case("MSFT")
            && !product
                .to_ascii_lowercase()
                .starts_with(&vendor.to_ascii_lowercase())
        {
            if product.is_empty() {
                vendor
            } else {
                format!("{} {}", vendor, product)
            }
        } else {
            product
        };

        let bus_label = match bus_type {
            0x11 => "NVMe SSD",
            0x0B | 0x03 => match seek_penalty {
                Some(false) => "SATA SSD",
                Some(true) => "SATA HDD",
                None => "SATA",
            },
            0x07 => "USB",
            0x08 => "RAID",
            0x09 => "iSCSI",
            0x0A => "SAS",
            0x0C | 0x0D => "SD/MMC",
            0x0E | 0x0F => "Вирт. диск",
            0x10 => "Storage Spaces",
            0x01 => match seek_penalty {
                Some(false) => "SSD",
                Some(true) => "HDD",
                None => "SCSI",
            },
            _ => match seek_penalty {
                Some(false) => "SSD",
                Some(true) => "HDD",
                None => "",
            },
        };

        if model.is_empty() && bus_label.is_empty() {
            None
        } else {
            Some((model, bus_label.to_string()))
        }
    }
}

fn query_volume_first_disk_number(letter: char) -> Option<u32> {
    const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
    let vol = format!(r"\\.\{}:", letter);
    let wide: Vec<u16> = vol.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let h = CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .ok()?;
        if h.is_invalid() {
            return None;
        }
        let mut buf = [0u8; 256];
        let mut ret = 0u32;
        let ok = DeviceIoControl(
            h,
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            None,
            0,
            Some(buf.as_mut_ptr() as *mut c_void),
            buf.len() as u32,
            Some(&mut ret),
            None,
        )
        .is_ok();
        let _ = CloseHandle(h);
        if ok && ret >= 12 {
            let count = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
            if count >= 1 {
                return Some(u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]));
            }
        }
        None
    }
}

fn resolve_drive_hw_summary(letter: char, dtype: u32, fs_name: &str, allow_ioctl: bool) -> String {
    if let Ok(cache) = drive_hw_cache().lock() {
        if let Some(existing) = cache.get(&letter) {
            return existing.clone();
        }
    }
    if dtype == DRIVE_REMOTE_U32 {
        return if fs_name.is_empty() {
            "Сетевой том SMB".to_string()
        } else {
            format!("Сетевой том · {}", fs_name)
        };
    }
    if dtype == DRIVE_RAMDISK_U32 {
        return if fs_name.is_empty() {
            "RAM-диск".to_string()
        } else {
            format!("RAM-диск · {}", fs_name)
        };
    }
    if !allow_ioctl {
        return fs_name.to_string();
    }

    let vol_dev = format!(r"\\.\{}:", letter);
    let hw_opt = query_device_storage_desc(&vol_dev).or_else(|| {
        query_volume_first_disk_number(letter)
            .and_then(|n| query_device_storage_desc(&format!(r"\\.\PhysicalDrive{}", n)))
    });

    let mut parts: Vec<String> = Vec::with_capacity(3);
    if let Some((model, bus)) = hw_opt {
        if !model.is_empty() {
            parts.push(model);
        }
        if !bus.is_empty() {
            parts.push(bus);
        }
    }
    if !fs_name.is_empty() {
        parts.push(fs_name.to_string());
    }
    let summary = parts.join(" · ");
    if !summary.is_empty() {
        if let Ok(mut cache) = drive_hw_cache().lock() {
            cache.insert(letter, summary.clone());
        }
    }
    summary
}

fn query_fast_volume_meta(wide_root: &[u16], dtype: u32) -> (String, String) {
    let default_lbl = match dtype {
        DRIVE_REMOTE_U32 => "Сетевой диск",
        DRIVE_REMOVABLE_U32 => "Съёмный диск",
        DRIVE_CDROM_U32 => "Оптический привод",
        _ => "Локальный диск",
    };
    if dtype == DRIVE_REMOTE_U32 || dtype == DRIVE_CDROM_U32 {
        return (default_lbl.to_string(), String::new());
    }
    let mut vbuf = [0u16; 128];
    let mut fsbuf = [0u16; 64];
    let ok = unsafe {
        GetVolumeInformationW(
            PCWSTR(wide_root.as_ptr()),
            Some(&mut vbuf),
            None,
            None,
            None,
            Some(&mut fsbuf),
        )
    };
    if ok.is_ok() {
        let vend = vbuf.iter().position(|&c| c == 0).unwrap_or(vbuf.len());
        let fsend = fsbuf.iter().position(|&c| c == 0).unwrap_or(fsbuf.len());
        let vname = String::from_utf16_lossy(&vbuf[..vend]).trim().to_string();
        let fsname = String::from_utf16_lossy(&fsbuf[..fsend]).trim().to_string();
        let final_v = if vname.is_empty() {
            default_lbl.to_string()
        } else {
            vname
        };
        return (final_v, fsname);
    }
    (default_lbl.to_string(), String::new())
}

fn scan_drives_impl(include_slow_volumes: bool) -> Vec<DriveInfo> {
    let mut out = Vec::new();
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u32 {
        if (mask & (1 << i)) != 0 {
            let letter = (b'A' + i as u8) as char;
            let root_str = format!("{}:\\", letter);
            let wide: Vec<u16> = root_str.encode_utf16().chain(std::iter::once(0)).collect();
            let dtype = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
            if dtype <= 1 {
                continue;
            }
            let is_floppy = matches!(letter, 'A' | 'B') && dtype == DRIVE_REMOVABLE_U32;
            if is_floppy {
                continue;
            }

            // Fast UI-thread startup mode: NEVER touch volume filesystems (prevents waking or waiting on sleeping HDDs / SMB)!
            if !include_slow_volumes {
                if let Ok(cache) = last_drive_cache().lock() {
                    if let Some(cached) = cache.get(&letter) {
                        out.push(cached.clone());
                        continue;
                    }
                }
                let def_vname = match dtype {
                    DRIVE_REMOTE_U32 => "Сетевой диск",
                    DRIVE_REMOVABLE_U32 => "Съёмный диск",
                    DRIVE_CDROM_U32 => "Оптический привод",
                    _ => "Локальный диск",
                };
                out.push(DriveInfo {
                    label: format!("{}:", letter),
                    volume_name: def_vname.to_string(),
                    stats: "…".to_string(),
                    free_line: "Обновление данных…".to_string(),
                    hw_info: String::new(),
                    is_sleeping: false,
                    path: PathBuf::from(root_str),
                    used_ratio: 0.05,
                });
                continue;
            }

            // Background scan: check if a mechanical HDD is currently spun down BEFORE calling GetVolumeInformationW / GetDiskFreeSpaceExW!
            if dtype == DRIVE_FIXED_U32 && is_volume_sleeping(letter) {
                let hw_only = resolve_drive_hw_summary(letter, dtype, "", true);
                if let Ok(cache) = last_drive_cache().lock() {
                    if let Some(prev) = cache.get(&letter) {
                        let mut d = prev.clone();
                        d.is_sleeping = true;
                        if d.hw_info.is_empty() && !hw_only.is_empty() {
                            d.hw_info = hw_only;
                        }
                        out.push(d);
                        continue;
                    }
                }
                out.push(DriveInfo {
                    label: format!("{}:", letter),
                    volume_name: "Локальный диск".to_string(),
                    stats: "Спящий режим".to_string(),
                    free_line: "Диск в режиме сна (откройте для пробуждения)".to_string(),
                    hw_info: if hw_only.is_empty() {
                        "Жёсткий диск (спящий режим)".to_string()
                    } else {
                        hw_only
                    },
                    is_sleeping: true,
                    path: PathBuf::from(root_str),
                    used_ratio: 0.05,
                });
                continue;
            }

            let (volume_name, fs_name) = query_fast_volume_meta(&wide, dtype);
            let hw_info = resolve_drive_hw_summary(letter, dtype, &fs_name, true);
            let mut free_avail = 0u64;
            let mut total = 0u64;
            let mut total_free = 0u64;
            let ok = unsafe {
                GetDiskFreeSpaceExW(
                    PCWSTR(wide.as_ptr()),
                    Some(&mut free_avail),
                    Some(&mut total),
                    Some(&mut total_free),
                )
            };
            if ok.is_ok() && total > 0 {
                let used = total.saturating_sub(total_free);
                let total_gb = total as f64 / (1024.0 * 1024.0 * 1024.0);
                let used_gb = used as f64 / (1024.0 * 1024.0 * 1024.0);
                let free_gb = total_free as f64 / (1024.0 * 1024.0 * 1024.0);
                let ratio = ((used as f64 / total as f64) as f32).clamp(0.02, 1.0);
                let info = DriveInfo {
                    label: format!("{}:", letter),
                    volume_name,
                    stats: format!("{:.0} / {:.0} ГБ", used_gb, total_gb),
                    free_line: format!("Свободно {:.0} ГБ из {:.0} ГБ", free_gb, total_gb),
                    hw_info,
                    is_sleeping: false,
                    path: PathBuf::from(root_str),
                    used_ratio: ratio,
                };
                if let Ok(mut cache) = last_drive_cache().lock() {
                    cache.insert(letter, info.clone());
                }
                out.push(info);
            } else if dtype == DRIVE_REMOTE_U32
                || dtype == DRIVE_FIXED_U32
                || dtype == DRIVE_RAMDISK_U32
            {
                let offline_txt = if dtype == DRIVE_REMOTE_U32 {
                    "Сеть (нет связи)"
                } else {
                    "—"
                };
                out.push(DriveInfo {
                    label: format!("{}:", letter),
                    volume_name,
                    stats: offline_txt.to_string(),
                    free_line: offline_txt.to_string(),
                    hw_info,
                    is_sleeping: false,
                    path: PathBuf::from(root_str),
                    used_ratio: 0.05,
                });
            }
        }
    }
    out
}

/// Refreshes capacity & volume metadata for a single drive right after a background directory load wakes it up.
pub fn refresh_single_drive_awake(path: &Path) -> Option<DriveInfo> {
    let s = path.to_string_lossy();
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes[1] != b':' || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let letter = (bytes[0] as char).to_ascii_uppercase();
    let root_str = format!("{}:\\", letter);
    let wide: Vec<u16> = root_str.encode_utf16().chain(std::iter::once(0)).collect();
    let dtype = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
    if dtype <= 1 {
        return None;
    }
    let (volume_name, fs_name) = query_fast_volume_meta(&wide, dtype);
    if !fs_name.is_empty() {
        // Re-enrich cached hw_info with filesystem name if it was previously queried while sleeping
        if let Ok(mut hw_c) = drive_hw_cache().lock() {
            if let Some(prev_hw) = hw_c.get(&letter).cloned() {
                if !prev_hw.contains(&fs_name) {
                    let merged = if prev_hw.is_empty() {
                        fs_name.clone()
                    } else {
                        format!("{} · {}", prev_hw, fs_name)
                    };
                    hw_c.insert(letter, merged);
                }
            }
        }
    }
    let hw_info = resolve_drive_hw_summary(letter, dtype, &fs_name, true);
    let mut free_avail = 0u64;
    let mut total = 0u64;
    let mut total_free = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut free_avail),
            Some(&mut total),
            Some(&mut total_free),
        )
    };
    if ok.is_ok() && total > 0 {
        let used = total.saturating_sub(total_free);
        let total_gb = total as f64 / (1024.0 * 1024.0 * 1024.0);
        let used_gb = used as f64 / (1024.0 * 1024.0 * 1024.0);
        let free_gb = total_free as f64 / (1024.0 * 1024.0 * 1024.0);
        let ratio = ((used as f64 / total as f64) as f32).clamp(0.02, 1.0);
        let info = DriveInfo {
            label: format!("{}:", letter),
            volume_name,
            stats: format!("{:.0} / {:.0} ГБ", used_gb, total_gb),
            free_line: format!("Свободно {:.0} ГБ из {:.0} ГБ", free_gb, total_gb),
            hw_info,
            is_sleeping: false,
            path: PathBuf::from(root_str),
            used_ratio: ratio,
        };
        if let Ok(mut cache) = last_drive_cache().lock() {
            cache.insert(letter, info.clone());
        }
        return Some(info);
    }
    None
}

pub fn default_favorites() -> Vec<FavoriteItem> {
    let mut favs = Vec::new();
    if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
        favs.push(FavoriteItem { label: "Профиль", path: home.clone() });
        let candidates = [
            ("Рабочий стол", "Desktop"),
            ("Документы", "Documents"),
            ("Загрузки", "Downloads"),
            ("Изображения", "Pictures"),
            ("Музыка", "Music"),
        ];
        for (lbl, sub) in candidates {
            let p = home.join(sub);
            // Only call `exists()` on non-sleeping local paths during startup
            let on_sleeping = p
                .to_string_lossy()
                .as_bytes()
                .first()
                .map(|&b| (b as char).to_ascii_uppercase())
                .is_some_and(is_volume_sleeping);
            if on_sleeping || p.exists() {
                favs.push(FavoriteItem { label: lbl, path: p });
            }
        }
    }
    favs
}

pub fn load_quick_preview(path: &Path, is_dir: bool, size: u64) -> String {
    if is_dir {
        match std::fs::read_dir(path) {
            Ok(rd) => {
                let mut dirs = 0usize;
                let mut files = 0usize;
                for item in rd.take(500).flatten() {
                    if item.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                        dirs += 1;
                    } else {
                        files += 1;
                    }
                }
                return format!("Папок: {}\nФайлов: {}\n\nДвойной клик или Enter для открытия.", dirs, files);
            }
            Err(_) => return "Папка недоступна или нет прав чтения.".to_string(),
        }
    }

    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();

    let is_text = matches!(
        ext.as_str(),
        "rs" | "toml" | "txt" | "md" | "json" | "ini" | "cfg" | "yaml" | "yml"
            | "log" | "bat" | "cmd" | "ps1" | "py" | "js" | "ts" | "html" | "css" | "xml" | "csv" | "gitignore"
    );

    if is_text && size <= 5 * 1024 * 1024 {
        if let Ok(mut f) = std::fs::File::open(path) {
            let mut buf = [0u8; 380];
            if let Ok(n) = f.read(&mut buf) {
                let s = String::from_utf8_lossy(&buf[..n]);
                let cleaned: String = s.lines().take(9).collect::<Vec<_>>().join("\n");
                if !cleaned.trim().is_empty() {
                    return cleaned;
                }
            }
        }
    }

    if ext.is_empty() {
        "Бинарный или системный файл".to_string()
    } else {
        format!("Тип файла: .{}\nБыстрый предпросмотр без запуска внешних программ.", ext.to_uppercase())
    }
}

pub fn format_size(bytes: u64, is_dir: bool, buf: &mut String) {
    buf.clear();
    if is_dir {
        buf.push_str("Папка");
        return;
    }
    if bytes < 1024 {
        let _ = write!(buf, "{} B", bytes);
    } else if bytes < 1024 * 1024 {
        let _ = write!(buf, "{:.1} KB", bytes as f64 / 1024.0);
    } else if bytes < 1024 * 1024 * 1024 {
        let _ = write!(buf, "{:.1} MB", bytes as f64 / (1024.0 * 1024.0));
    } else {
        let _ = write!(buf, "{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0));
    }
}

/// Classifies a file or directory name into `(badge_short, kind_label, is_dot_or_hidden, is_special_accent)`
/// for Fluent Glass Studio's Type column, dim `.dot` styling, and Rich Inspector tiles.
pub fn classify_entry(name: &str, is_dir: bool, is_hidden: bool) -> (&'static str, &'static str, bool, bool) {
    let is_dot = name.starts_with('.');
    let dimmed = is_hidden || is_dot;
    let low = name.to_ascii_lowercase();

    if is_dir {
        return match low.as_str() {
            ".ssh" => ("SSH", "Ключи и конфиг SSH", true, true),
            ".vscode" | ".vscode-insiders" | ".cursor" => ("IDE", "Настройки редактора", true, false),
            ".git" => ("GIT", "Репозиторий Git", true, false),
            ".cache" | "cache" => (".dot", "Кэш приложений", dimmed, false),
            ".cargo" | ".rustup" => ("RUST", "Инструменты Rust", true, true),
            "desktop" | "рабочий стол" => ("Стол", "Системная папка", dimmed, true),
            "documents" | "документы" => ("Док", "Системная папка", dimmed, true),
            "downloads" | "загрузки" => ("Загр", "Папка загрузок", dimmed, true),
            "pictures" | "изображения" => ("Фото", "Галерея снимков", dimmed, true),
            "music" | "музыка" => ("Аудио", "Медиатека", dimmed, true),
            "videos" | "видео" => ("Видео", "Видеозаписи", dimmed, true),
            "onedrive" => ("Sync", "Облачное хранилище", dimmed, true),
            _ if is_dot => (".dot", "Скрытая папка", true, false),
            _ => ("Папка", "Папка с файлами", dimmed, false),
        };
    }

    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e)
        .unwrap_or("")
        .to_ascii_lowercase();

    match ext.as_str() {
        "rs" => ("RS", "Исходный код Rust", dimmed, true),
        "toml" => ("TOML", "Конфигурация TOML", dimmed, true),
        "json" => ("JSON", "Данные JSON", dimmed, true),
        "yaml" | "yml" => ("YAML", "Конфигурация YAML", dimmed, false),
        "ps1" | "bat" | "cmd" | "sh" => ("SCRIPT", "Сценарий оболочки", dimmed, true),
        "py" | "js" | "ts" | "go" | "c" | "cpp" | "h" | "cs" => ("CODE", "Исходный код", dimmed, true),
        "html" | "css" | "xml" | "svg" => ("WEB", "Веб-документ", dimmed, false),
        "md" | "txt" | "log" | "ini" | "cfg" => ("TXT", "Текстовый документ", dimmed, false),
        "exe" | "msi" => ("EXE", "Приложение Windows", dimmed, true),
        "dll" | "sys" => ("DLL", "Системная библиотека", dimmed, false),
        "zip" | "7z" | "rar" | "tar" | "gz" | "xz" => ("ZIP", "Сжатый архив", dimmed, true),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" => ("IMG", "Изображение", dimmed, true),
        "mp3" | "flac" | "wav" | "ogg" | "m4a" => ("AUDIO", "Аудиофайл", dimmed, true),
        "mp4" | "mkv" | "webm" | "avi" | "mov" => ("VIDEO", "Видеофайл", dimmed, true),
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" => ("DOC", "Офисный документ", dimmed, false),
        "bin" | "dat" | "cer" | "crt" | "pem" | "key" => ("BIN", "Бинарные данные / Ключ", dimmed, false),
        _ if is_dot => ("CFG", "Скрытый конфиг", true, false),
        _ => ("ФАЙЛ", "Файл данных", dimmed, false),
    }
}

fn days_from_civil(y: i64, m: u64, d: u64) -> i64 {
    let y_adj = y - if m <= 2 { 1 } else { 0 };
    let era = if y_adj >= 0 { y_adj } else { y_adj - 399 } / 400;
    let yoe = (y_adj - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + (doe as i64) - 719468
}

fn local_utc_offset_secs(now: &windows::Win32::Foundation::SYSTEMTIME) -> i64 {
    let ft = unsafe { GetSystemTimeAsFileTime() };
    let ft_ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
    let utc_secs = (ft_ticks / 10_000_000).saturating_sub(11_644_473_600) as i64;
    let local_days = days_from_civil(now.wYear as i64, now.wMonth as u64, now.wDay as u64);
    let local_secs = local_days * 86400
        + (now.wHour as i64) * 3600
        + (now.wMinute as i64) * 60
        + (now.wSecond as i64);
    let raw_diff = (local_secs - utc_secs).clamp(-50_400, 50_400);
    // Snap to nearest minute so sub-second boundary drift never shifts minute display
    if raw_diff >= 0 {
        ((raw_diff + 30) / 60) * 60
    } else {
        ((raw_diff - 30) / 60) * 60
    }
}

pub fn format_date(unix_secs: u64, buf: &mut String) {
    buf.clear();
    if unix_secs == 0 {
        buf.push_str("—");
        return;
    }
    let now = unsafe { GetLocalTime() };
    let offset = local_utc_offset_secs(&now);
    let secs = (unix_secs as i64 + offset).max(0) as u64;
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;

    // Howard Hinnant's civil_from_days algorithm
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    if year == now.wYear as i64 && m == now.wMonth as u64 && d == now.wDay as u64 {
        let _ = write!(buf, "Сегодня, {:02}:{:02}", hour, min);
    } else {
        let _ = write!(buf, "{:02}.{:02}.{:04} {:02}:{:02}", d, m, year, hour, min);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_special_folders_dotfiles_and_code_types() {
        assert_eq!(classify_entry(".ssh", true, false), ("SSH", "Ключи и конфиг SSH", true, true));
        assert_eq!(classify_entry(".cache", true, false), (".dot", "Кэш приложений", true, false));
        assert_eq!(classify_entry("Desktop", true, false), ("Стол", "Системная папка", false, true));
        assert_eq!(classify_entry("main.rs", false, false), ("RS", "Исходный код Rust", false, true));
        assert_eq!(classify_entry("Cert_Info.bin", false, false), ("BIN", "Бинарные данные / Ключ", false, false));
    }

    #[test]
    fn sorts_unicode_and_russian_yo_case_insensitively() {
        let mut names = vec!["Яблоко", "абрикос", "Жук", "ёжик", "Ель", "белка"];
        names.sort_by(|a, b| cmp_name_case_insensitive(a, b));
        assert_eq!(names, vec!["абрикос", "белка", "Ель", "ёжик", "Жук", "Яблоко"]);
    }

    #[test]
    fn this_pc_virtual_path_returns_empty_listing_cleanly() {
        let p = Path::new(THIS_PC_SENTINEL);
        assert!(is_this_pc_path(p));
        assert!(!is_this_pc_path(Path::new("C:\\")));
        let listing = DirListing::load_dir(p);
        assert!(listing.entries.is_empty());
    }

    #[test]
    fn queries_local_drive_hardware_model_and_filesystem_without_admin() {
        assert!(!is_volume_sleeping('C'));
        let fast = scan_drives_fast();
        assert!(!fast.is_empty());

        let drives = scan_drives();
        assert!(!drives.is_empty());
        let c_drv = drives.iter().find(|d| d.label.eq_ignore_ascii_case("C:")).unwrap_or(&drives[0]);
        assert!(!c_drv.hw_info.is_empty(), "Expected non-empty hw_info for {}", c_drv.label);
    }
}
