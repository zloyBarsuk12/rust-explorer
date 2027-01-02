use std::collections::HashMap;
use std::ffi::c_void;
use std::fmt::Write;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW,
    FindNextFileW, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    QueryDosDeviceW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM,
    FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, FIND_FIRST_EX_LARGE_FETCH,
    OPEN_EXISTING, WIN32_FIND_DATAW,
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

#[derive(Clone,Copy,Debug,Eq,PartialEq)]
pub enum Detach { Network, Cloud, Ftp, Optical, Virtual, Usb }
impl Detach {
    pub fn label(self)->&'static str {
        use crate::lang::t;
        match self {
            Self::Network=>t("Отключить сетевой диск","Disconnect network drive"),
            Self::Cloud=>t("Отключить облачный диск","Disconnect cloud drive"),
            Self::Ftp=>t("Отключить FTP-диск","Disconnect FTP drive"),
            Self::Optical=>t("Извлечь DVD / ISO","Eject DVD / ISO"),
            Self::Virtual=>t("Отключить VHD / VHDX","Detach VHD / VHDX"),
            Self::Usb=>t("Безопасно извлечь USB","Safely eject USB"),
        }
    }
    pub fn letter(l:char)->&'static str{
        static NAMES:[&str;26]=["A:","B:","C:","D:","E:","F:","G:","H:","I:","J:","K:","L:","M:","N:","O:","P:","Q:","R:","S:","T:","U:","V:","W:","X:","Y:","Z:"];
        if l.is_ascii_uppercase(){NAMES[l as usize-'A' as usize]}else{""}
    }
}
pub fn clear_drive_cache(){
    if let Ok(mut c)=last_drive_cache().lock(){c.clear()}
    if let Ok(mut c)=drive_hw_cache().lock(){c.clear()}
    if let Ok(mut c)=drive_phys_num_cache().lock(){c.clear()}
}
fn detachable(dtype:u32,bus:u32,ftp:bool)->Option<Detach>{
    match (dtype,bus) {
        (DRIVE_REMOTE_U32,_)=>Some(if ftp{Detach::Ftp}else{Detach::Network}),
        (DRIVE_CDROM_U32,_)=>Some(Detach::Optical),
        (DRIVE_FIXED_U32,15)=>Some(Detach::Virtual),
        (DRIVE_FIXED_U32,7)|(DRIVE_REMOVABLE_U32,7|0)=>Some(Detach::Usb),
        _=>None,
    }
}
#[test]
fn drive_commands_exclude_internal_disks(){
    for bus in [0,1,3,8,10,11,14,16,17]{assert_eq!(detachable(3,bus,false),None)}
    assert_eq!(detachable(3,7,false),Some(Detach::Usb));
    assert_eq!(detachable(2,7,false),Some(Detach::Usb));
    assert_eq!(detachable(3,15,false),Some(Detach::Virtual));
    assert_eq!(detachable(5,0,false),Some(Detach::Optical));
    assert_eq!(detachable(4,0,false),Some(Detach::Network));
    assert_eq!(detachable(4,0,true),Some(Detach::Ftp));
}

#[derive(Clone)]
pub struct DriveInfo {
    pub detach: Option<Detach>,
    pub alias_key: Option<String>,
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
    pub label: String,
    pub path: PathBuf,
}

pub struct DirListing {
    pub archive: bool,
    pub archive_root: bool,
    pub current_path: PathBuf,
    names_arena: String,
    pub entries: Vec<FileEntry>,
    pub read_error: Option<String>,
}

impl DirListing {
    pub fn new_empty(path: PathBuf) -> Self {
        Self {
            current_path: path,
            archive: false,
            archive_root: false,
            read_error: None,
            names_arena: String::new(),
            entries: Vec::new(),
        }
    }

    /// Ultra-fast single-pass Win32 `FindFirstFileExW` directory reader:
    /// - Reads attributes, sizes, and timestamps directly from `WIN32_FIND_DATAW` (`$I30` index).
    /// - NEVER opens individual files (`pagefile.sys`, `hiberfil.sys`) and NEVER follows NTFS junctions
    ///   or `IO_REPARSE_TAG_SYMLINK` targets onto sleeping HDDs or offline VPN/SMB network shares!
    pub fn load_dir(path: &Path) -> Self {
        if let Some(a) = crate::archive::root(path) { return crate::archive::list(path,a); }
        let mut listing = Self::new_empty(path.to_path_buf());
        if is_this_pc_path(path) {
            return listing;
        }

        let mut pattern = crate::ops::to_long_win_path(path).to_string_lossy().into_owned();
        if pattern.is_empty() {
            return listing;
        }
        // Normalize bare drive prefix `"C:"` -> `"C:\*"`
        if pattern.len() == 2 && pattern.as_bytes()[1] == b':' {
            pattern.push('\\');
        }
        if !pattern.ends_with('\\') && !pattern.ends_with('/') {
            pattern.push('\\');
        }
        pattern.push('*');

        let wide: Vec<u16> = pattern.encode_utf16().chain(std::iter::once(0)).collect();
        let mut fd = WIN32_FIND_DATAW::default();
        let h_find = unsafe {
            FindFirstFileExW(
                PCWSTR(wide.as_ptr()),
                FindExInfoBasic,
                &mut fd as *mut _ as *mut c_void,
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        };
        // Some redirectors reject LARGE_FETCH or FindExInfoBasic.
        let h_find = match h_find {
            Err(e) if matches!(e.code().0 as u32, 0x80070001 | 0x80070032 | 0x80070057) => unsafe {
                FindFirstFileExW(
                    PCWSTR(wide.as_ptr()),
                    windows::Win32::Storage::FileSystem::FindExInfoStandard,
                    &mut fd as *mut _ as *mut c_void,
                    FindExSearchNameMatch, None, Default::default(),
                )
            },
            other => other,
        };
        let h = match h_find {
            Ok(h) => h,
            Err(e) => {
                if !matches!(e.code().0 as u32, 0x80070002 | 0x80070012) {
                    listing.read_error = Some(crate::ops::explain_io_error_ru(&e.into()));
                }
                return listing;
            }
        };
        if h.is_invalid() {
            return listing;
        }

        if let Some(ch) = extract_drive_letter(path) {
            mark_drive_awake(ch);
        }

        listing.entries.reserve(128);
        listing.names_arena.reserve(2048);

        loop {
            let nlen = fd
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(fd.cFileName.len());
            let is_dot = (nlen == 1 && fd.cFileName[0] == b'.' as u16)
                || (nlen == 2 && fd.cFileName[0] == b'.' as u16 && fd.cFileName[1] == b'.' as u16);
            if nlen > 0 && !is_dot {
                let name_str = String::from_utf16_lossy(&fd.cFileName[..nlen]);
                let attrs = fd.dwFileAttributes;
                let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                let is_hidden = (attrs & FILE_ATTRIBUTE_HIDDEN.0) != 0
                    || (attrs & FILE_ATTRIBUTE_SYSTEM.0) != 0;
                let size = if is_dir {
                    0
                } else {
                    ((fd.nFileSizeHigh as u64) << 32) | (fd.nFileSizeLow as u64)
                };
                let ft_ticks = ((fd.ftLastWriteTime.dwHighDateTime as u64) << 32)
                    | (fd.ftLastWriteTime.dwLowDateTime as u64);
                let modified_secs = if ft_ticks > 116_444_736_000_000_000 {
                    (ft_ticks / 10_000_000) - 11_644_473_600
                } else {
                    0
                };
                listing.push_entry(&name_str, size, is_dir, is_hidden, modified_secs);
            }

            if let Err(e) = unsafe { FindNextFileW(h, &mut fd) } {
                if e.code().0 as u32 != 0x80070012 {
                    listing.read_error = Some(crate::ops::explain_io_error_ru(&e.into()));
                }
                break;
            }
        }

        unsafe {
            let _ = FindClose(h);
        }

        // The listing is immutable in size after enumeration. Reclaim growth
        // slack on the loader, before it becomes a long-lived tab.
        listing.trim_slack();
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

    pub(crate) fn push_entry(&mut self, name: &str, size: u64, is_dir: bool, is_hidden: bool, modified_secs: u64) {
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

    pub(crate) fn compact_idle(&mut self) {
        self.entries.shrink_to_fit();
        self.names_arena.shrink_to_fit();
    }

    fn trim_slack(&mut self) {
        if (self.entries.capacity() - self.entries.len()) * std::mem::size_of::<FileEntry>() >= 32768 {
            self.entries.shrink_to_fit();
        }
        if self.names_arena.capacity() - self.names_arena.len() >= 32768 {
            self.names_arena.shrink_to_fit();
        }
    }

    pub fn arena_bytes(&self) -> usize {
        self.names_arena.capacity() + self.entries.capacity() * std::mem::size_of::<FileEntry>()
    }

    pub fn sort_by(&mut self, col: SortColumn, asc: bool) {
        self.sort_view(col,asc,None)
    }
    pub fn sort_view(&mut self,col:SortColumn,asc:bool,view:Option<crate::views::View>){
        let arena = &self.names_arena;
        let name=|a:&FileEntry| &arena[a.name_offset as usize..(a.name_offset + a.name_len) as usize];
        self.entries.sort_unstable_by(|a, b| {
            b.is_dir.cmp(&a.is_dir).then_with(|| {
                if view.is_some_and(|v|v.groups){
                    let order=crate::views::group(a,name(a)).cmp(&crate::views::group(b,name(b)));
                    if !order.is_eq(){return order}
                }
                let compare=|col| match col {
                    SortColumn::Name => {
                        let na = &arena[a.name_offset as usize..(a.name_offset + a.name_len) as usize];
                        let nb = &arena[b.name_offset as usize..(b.name_offset + b.name_len) as usize];
                        cmp_name_case_insensitive(na, nb)
                    }
                    SortColumn::Date => a.modified_secs.cmp(&b.modified_secs),
                    SortColumn::Size => a.size.cmp(&b.size),
                };
                let ord=compare(col);
                let mut ord=if asc { ord } else { ord.reverse() };
                if ord.is_eq(){
                    if let Some(v)=view{
                        if let Some(secondary)=v.secondary{
                            ord=compare(secondary);
                            if v.descending{ord=ord.reverse();}
                        }
                    }
                }
                ord.then_with(||cmp_name_case_insensitive(name(a),name(b)))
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

static DRIVE_HW_CACHE: OnceLock<Mutex<HashMap<char, (String,u32)>>> = OnceLock::new();
static LAST_DRIVE_CACHE: OnceLock<Mutex<HashMap<char, DriveInfo>>> = OnceLock::new();
static DRIVE_PHYS_NUM_CACHE: OnceLock<Mutex<HashMap<char, Option<u32>>>> = OnceLock::new();

/// Lock-free bitmasks (`1 << (letter - 'A')`) updated ONLY by the background drive scanner:
/// any UI, icon, or taskbar thread can check standby/HDD state in 1 CPU instruction with zero syscalls!
static SLEEPING_DRIVES_MASK: AtomicU32 = AtomicU32::new(0);
static HDD_DRIVES_MASK: AtomicU32 = AtomicU32::new(0);

#[inline]
pub fn extract_drive_letter(path: &Path) -> Option<char> {
    let s = path.as_os_str().to_string_lossy();
    let b = s.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        Some((b[0] as char).to_ascii_uppercase())
    } else {
        None
    }
}

#[inline]
fn drive_bit(letter: char) -> u32 {
    let up = letter.to_ascii_uppercase();
    if up.is_ascii_uppercase() {
        1u32 << ((up as u8) - b'A')
    } else {
        0
    }
}

#[inline]
pub fn is_drive_known_sleeping(letter: char) -> bool {
    if letter.eq_ignore_ascii_case(&'C') {
        return false;
    }
    (SLEEPING_DRIVES_MASK.load(Ordering::Relaxed) & drive_bit(letter)) != 0
}

#[inline]
pub fn is_drive_known_hdd(letter: char) -> bool {
    (HDD_DRIVES_MASK.load(Ordering::Relaxed) & drive_bit(letter)) != 0
}

#[inline]
pub fn mark_drive_awake(letter: char) {
    let bit = drive_bit(letter);
    if bit != 0 {
        SLEEPING_DRIVES_MASK.fetch_and(!bit, Ordering::Relaxed);
    }
}

fn set_drive_sleeping_bit(letter: char, sleeping: bool) {
    let bit = drive_bit(letter);
    if bit == 0 || letter.eq_ignore_ascii_case(&'C') {
        return;
    }
    if sleeping {
        SLEEPING_DRIVES_MASK.fetch_or(bit, Ordering::Relaxed);
    } else {
        SLEEPING_DRIVES_MASK.fetch_and(!bit, Ordering::Relaxed);
    }
}

fn set_drive_hdd_bit(letter: char, is_hdd: bool) {
    let bit = drive_bit(letter);
    if bit == 0 {
        return;
    }
    if is_hdd {
        HDD_DRIVES_MASK.fetch_or(bit, Ordering::Relaxed);
    } else {
        HDD_DRIVES_MASK.fetch_and(!bit, Ordering::Relaxed);
    }
}

/// Instant (<0.2ms) startup drive enumeration that NEVER touches volume filesystems or block devices.
pub fn scan_drives_fast() -> Vec<DriveInfo> {
    scan_drives_impl(false, false).0
}

/// Fast local-only background scan (<5ms): resolves local SSD/HDD capacities and models immediately
/// without waiting on mapped SMB network drives (`DRIVE_REMOTE`). Returns `(drives, has_remote)`.
pub fn scan_local_drives() -> (Vec<DriveInfo>, bool) {
    scan_drives_impl(true, false)
}

/// Full background scan including timeout-guarded mapped SMB network drives (`1.5s` cap per share).
pub fn scan_drives() -> Vec<DriveInfo> {
    scan_drives_impl(true, true).0
}

fn drive_hw_cache() -> &'static Mutex<HashMap<char, (String,u32)>> {
    DRIVE_HW_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn last_drive_cache() -> &'static Mutex<HashMap<char, DriveInfo>> {
    LAST_DRIVE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn drive_phys_num_cache() -> &'static Mutex<HashMap<char, Option<u32>>> {
    DRIVE_PHYS_NUM_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Verifies via `QueryDosDeviceW` that `X:` is a genuine Windows partition manager volume
/// (`\Device\HarddiskVolume<N>`), NOT a user-mode virtual/cloud/encrypted mount (`Subst`, `Dokan`,
/// `WinFsp`, `Yandex.Disk`, `Bitrix24 Disk`, `VeraCrypt`, `WebDAV`) where raw volume IOCTLs can hang.
fn is_real_harddisk_volume(letter: char) -> bool {
    let up = letter.to_ascii_uppercase();
    if !up.is_ascii_uppercase() {
        return false;
    }
    let dev = [up as u16, b':' as u16, 0];
    let mut buf = [0u16; 260];
    let len = unsafe { QueryDosDeviceW(PCWSTR(dev.as_ptr()), Some(&mut buf)) } as usize;
    if len == 0 {
        return false;
    }
    let capped = len.min(buf.len());
    let end = buf[..capped].iter().position(|&c| c == 0).unwrap_or(capped);
    let target = String::from_utf16_lossy(&buf[..end]);
    target.starts_with(r"\Device\HarddiskVolume")
}

/// Checks whether a physical disk (`\\.\PhysicalDrive<N>` or `\\.\X:`) is spun down in standby
/// WITHOUT waking the platters (`dwDesiredAccess = 0` + `GetDevicePowerState`).
/// Called ONLY from the background drive-scanner thread on verified `\Device\HarddiskVolume` drives.
fn probe_volume_sleeping_bg(letter: char) -> bool {
    if letter.eq_ignore_ascii_case(&'C') || !is_real_harddisk_volume(letter) {
        set_drive_sleeping_bit(letter, false);
        return false;
    }
    let phys_num = get_cached_volume_disk_number(letter);
    let dev = match phys_num {
        Some(n) => format!(r"\\.\PhysicalDrive{}", n),
        None => format!(r"\\.\{}:", letter),
    };
    let wide: Vec<u16> = dev.encode_utf16().chain(std::iter::once(0)).collect();
    let sleeping = unsafe {
        match CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        ) {
            Ok(h) if !h.is_invalid() => {
                let mut is_on = BOOL(1);
                let ok = GetDevicePowerState(h, &mut is_on).as_bool();
                let _ = CloseHandle(h);
                ok && !is_on.as_bool()
            }
            _ => false,
        }
    };
    set_drive_sleeping_bit(letter, sleeping);
    sleeping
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
fn query_device_storage_desc(dev_path: &str) -> Option<(String, String, bool, u32)> {
    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
    let wide: Vec<u16> = dev_path.encode_utf16().chain(std::iter::once(0)).collect();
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

        let bus_type = if ok && (ret as usize) >= 32 {
            u32::from_le_bytes([buf[28], buf[29], buf[30], buf[31]])
        } else {
            0
        };

        // 2. StorageDeviceSeekPenaltyProperty (PropertyId = 7) — skip on NVMe (0x11) which is always SSD!
        let seek_penalty: Option<bool> = if bus_type == 0x11 {
            Some(false)
        } else {
            let q_seek = StoragePropertyQuery {
                property_id: 7,
                query_type: 0,
                additional_parameters: [0; 4],
            };
            let mut seek_buf = [0u8; 32];
            let mut seek_ret = 0u32;
            if DeviceIoControl(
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
            }
        };

        let _ = CloseHandle(h);

        if !ok || (ret as usize) < 32 {
            return None;
        }
        let slice = &buf[..ret as usize];
        let vendor_off = u32::from_le_bytes([slice[12], slice[13], slice[14], slice[15]]);
        let product_off = u32::from_le_bytes([slice[16], slice[17], slice[18], slice[19]]);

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
            0x07 => match seek_penalty {
                Some(true) => "USB HDD",
                Some(false) => "USB SSD",
                None => "USB",
            },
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

        let is_hdd = seek_penalty == Some(true) || bus_label.contains("HDD");
        if model.is_empty() && bus_label.is_empty() {
            None
        } else {
            Some((model, bus_label.to_string(), is_hdd, bus_type))
        }
    }
}

fn get_cached_volume_disk_number(letter: char) -> Option<u32> {
    if let Ok(c) = drive_phys_num_cache().lock() {
        if let Some(&cached) = c.get(&letter) {
            return cached;
        }
    }
    if !is_real_harddisk_volume(letter) {
        if let Ok(mut c) = drive_phys_num_cache().lock() {
            c.insert(letter, None);
        }
        return None;
    }
    const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
    let vol = format!(r"\\.\{}:", letter);
    let wide: Vec<u16> = vol.encode_utf16().chain(std::iter::once(0)).collect();
    let res = unsafe {
        match CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        ) {
            Ok(h) if !h.is_invalid() => {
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
                        Some(u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            _ => None,
        }
    };
    if let Ok(mut c) = drive_phys_num_cache().lock() {
        c.insert(letter, res);
    }
    res
}

fn resolve_drive_hw_summary(letter: char, dtype: u32, fs_name: &str, allow_ioctl: bool) -> (String,u32) {
    if let Ok(cache) = drive_hw_cache().lock() {
        if let Some(existing) = cache.get(&letter) {
            if fs_name.is_empty() || existing.0.contains(fs_name) {
                return existing.clone();
            }
        }
    }
    if dtype == DRIVE_REMOTE_U32 {
        return (if fs_name.is_empty() {
            "Сетевой том SMB".to_string()
        } else {
            format!("Сетевой том · {}", fs_name)
        },0);
    }
    if dtype == DRIVE_RAMDISK_U32 {
        return (if fs_name.is_empty() {
            "RAM-диск".to_string()
        } else {
            format!("RAM-диск · {}", fs_name)
        },0);
    }
    if !allow_ioctl || !is_real_harddisk_volume(letter) {
        return (if fs_name.is_empty() {
            "Виртуальный / облачный том".to_string()
        } else {
            fs_name.to_string()
        },0);
    }

    let hw_opt = get_cached_volume_disk_number(letter)
        .and_then(|n| query_device_storage_desc(&format!(r"\\.\PhysicalDrive{}", n)))
        .or_else(|| query_device_storage_desc(&format!(r"\\.\{}:", letter)));

    let mut parts: Vec<String> = Vec::with_capacity(3);
    let bus_id=hw_opt.as_ref().map_or(0,|v|v.3);
    if let Some((model, bus, is_hdd,_)) = hw_opt {
        set_drive_hdd_bit(letter, is_hdd);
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
            cache.insert(letter, (summary.clone(),bus_id));
        }
    }
    (summary,bus_id)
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

/// Timeout-protected `GetDiskFreeSpaceExW` for `DRIVE_REMOTE` mapped SMB shares (1.5s cap)
/// so disconnected office shares when running at home without VPN never stall for 60–180s!
fn query_remote_space_with_timeout(root_str: String,letter:char,ftp:bool) -> (Option<(u64,u64)>,Option<String>) {
    let (key_tx,key_rx)=std::sync::mpsc::sync_channel(1);
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _=key_tx.send(crate::window::remote_key(letter,ftp));
        let wide: Vec<u16> = root_str.encode_utf16().chain(std::iter::once(0)).collect();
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
        let res = if ok.is_ok() && total > 0 {
            Some((total, total_free))
        } else {
            None
        };
        let _ = tx.send(res);
    });
    let space=rx.recv_timeout(Duration::from_millis(1500)).ok().flatten();
    (space,key_rx.try_recv().ok().flatten())
}

fn scan_drives_impl(include_local_io: bool, include_remote_io: bool) -> (Vec<DriveInfo>, bool) {
    let mut out = Vec::new();
    let mut has_remote = false;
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
            let ftp=dtype==DRIVE_REMOTE_U32 && crate::window::ftp_drive(Path::new(&root_str));
            let cloud=if dtype==DRIVE_REMOTE_U32{crate::window::cloud_label(letter)}else{None};
            let bus = 0;
            if dtype == DRIVE_REMOTE_U32 {
                has_remote = true;
            }

            // Fast UI-thread startup mode (or deferred remote SMB pass): zero filesystem/device I/O!
            if !include_local_io || (dtype == DRIVE_REMOTE_U32 && !include_remote_io) {
                if let Ok(cache) = last_drive_cache().lock() {
                    if let Some(cached) = cache.get(&letter) {
                        let mut drive=cached.clone();
                        if dtype==DRIVE_REMOTE_U32 {
                            drive.detach=if let Some(name)=cloud{
                                drive.volume_name=name;
                                drive.alias_key=None;
                                drive.hw_info="Rust Cloud".into();
                                Some(Detach::Cloud)
                            }else{detachable(dtype,0,ftp)};
                        }
                        out.push(drive);
                        continue;
                    }
                }
                let def_vname = if let Some(name)=cloud.as_deref(){name}else{match dtype {
                    DRIVE_REMOTE_U32 => "Сетевой диск",
                    DRIVE_REMOVABLE_U32 => "Съёмный диск",
                    DRIVE_CDROM_U32 => "Оптический привод",
                    _ => "Локальный диск",
                }};
                out.push(DriveInfo {
                    alias_key: None,
                    detach: if cloud.is_some(){Some(Detach::Cloud)}else{detachable(dtype,bus,ftp)},
                    label: format!("{}:", letter),
                    volume_name: def_vname.to_string(),
                    stats: if dtype == DRIVE_REMOTE_U32 {
                        "Сетевой том".to_string()
                    } else {
                        "…".to_string()
                    },
                    free_line: if dtype == DRIVE_REMOTE_U32 {
                        "Проверка сетевого диска…".to_string()
                    } else {
                        "Обновление данных…".to_string()
                    },
                    hw_info: if dtype == DRIVE_REMOTE_U32 {
                        "Сетевой том SMB".to_string()
                    } else {
                        String::new()
                    },
                    is_sleeping: is_drive_known_sleeping(letter),
                    path: PathBuf::from(root_str),
                    used_ratio: 0.05,
                });
                continue;
            }

            // Remote SMB share with strict 1.5s timeout guard
            if dtype == DRIVE_REMOTE_U32 {
                let (space,alias_key)=query_remote_space_with_timeout(root_str.clone(),letter,ftp);
                let mut info = if let Some((total, total_free)) = space
                {
                    let used = total.saturating_sub(total_free);
                    let total_gb = total as f64 / (1024.0 * 1024.0 * 1024.0);
                    let used_gb = used as f64 / (1024.0 * 1024.0 * 1024.0);
                    let free_gb = total_free as f64 / (1024.0 * 1024.0 * 1024.0);
                    let ratio = ((used as f64 / total as f64) as f32).clamp(0.02, 1.0);
                    DriveInfo {
                        alias_key: None,
                    detach: detachable(dtype,bus,ftp),
                    label: format!("{}:", letter),
                        volume_name: "Сетевой диск".to_string(),
                        stats: format!("{:.0} / {:.0} ГБ", used_gb, total_gb),
                        free_line: format!("Свободно {:.0} ГБ из {:.0} ГБ", free_gb, total_gb),
                        hw_info: "Сетевой том SMB".to_string(),
                        is_sleeping: false,
                        path: PathBuf::from(root_str),
                        used_ratio: ratio,
                    }
                } else {
                    DriveInfo {
                        alias_key: None,
                    detach: detachable(dtype,bus,ftp),
                    label: format!("{}:", letter),
                        volume_name: "Сетевой диск".to_string(),
                        stats: "Сеть (нет связи)".to_string(),
                        free_line: "Сетевой ресурс недоступен".to_string(),
                        hw_info: "Сетевой том SMB".to_string(),
                        is_sleeping: false,
                        path: PathBuf::from(root_str),
                        used_ratio: 0.05,
                    }
                };
                info.alias_key=alias_key;
                if let Some(name)=cloud {
                    info.detach=Some(Detach::Cloud);
                    info.alias_key=None;
                    info.volume_name=name;
                    info.hw_info="Rust Cloud".into();
                }
                if ftp {info.volume_name="FTP".into();info.hw_info="FTP / FTPS".into();}
                if let Ok(mut cache) = last_drive_cache().lock() {
                    cache.insert(letter, info.clone());
                }
                out.push(info);
                continue;
            }

            // Background local scan: check if a real physical HDD is spun down BEFORE calling GetVolumeInformationW / GetDiskFreeSpaceExW!
            if dtype == DRIVE_FIXED_U32 && probe_volume_sleeping_bg(letter) {
                let (hw_only,bus) = resolve_drive_hw_summary(letter, dtype, "", true);
                set_drive_hdd_bit(letter, true);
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
                    alias_key: None,
                    detach: detachable(dtype,bus,ftp),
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
            let (hw_info,bus) = resolve_drive_hw_summary(letter, dtype, &fs_name, true);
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
                    alias_key: None,
                    detach: detachable(dtype,bus,ftp),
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
            } else if dtype == DRIVE_FIXED_U32 || dtype == DRIVE_RAMDISK_U32 {
                out.push(DriveInfo {
                    alias_key: None,
                    detach: detachable(dtype,bus,ftp),
                    label: format!("{}:", letter),
                    volume_name,
                    stats: "—".to_string(),
                    free_line: "—".to_string(),
                    hw_info,
                    is_sleeping: false,
                    path: PathBuf::from(root_str),
                    used_ratio: 0.05,
                });
            }
        }
    }
    (out, has_remote)
}

pub fn downloads_folder() -> Option<PathBuf> {
    crate::known_folder::path(&windows::Win32::UI::Shell::FOLDERID_Downloads)
}

pub fn default_favorites() -> Vec<FavoriteItem> {
    use crate::known_folder::{desktop, path};
    use windows::Win32::UI::Shell::{FOLDERID_Documents, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Videos};

    let mut favs = Vec::with_capacity(7);
    for (label, folder) in [
        ("Профиль", std::env::var_os("USERPROFILE").map(PathBuf::from)),
        ("Рабочий стол", desktop()),
        ("Документы", path(&FOLDERID_Documents)),
        ("Загрузки", downloads_folder()),
        ("Изображения", path(&FOLDERID_Pictures)),
        ("Музыка", path(&FOLDERID_Music)),
        ("Видео", path(&FOLDERID_Videos)),
    ] {
        if let Some(path) = folder {
            favs.push(FavoriteItem { label: label.into(), path });
        }
    }
    favs
}

#[test]
fn favorites_match_windows_known_folders() {
    use windows::Win32::UI::Shell::*;
    let favorites = default_favorites();
    for (label, key, id) in [
        ("Рабочий стол", "DESKTOP", FOLDERID_Desktop),
        ("Документы", "DOCUMENTS", FOLDERID_Documents),
        ("Загрузки", "DOWNLOADS", FOLDERID_Downloads),
        ("Изображения", "PICTURES", FOLDERID_Pictures),
        ("Музыка", "MUSIC", FOLDERID_Music),
        ("Видео", "VIDEOS", FOLDERID_Videos),
    ] {
        let path = crate::known_folder::path(&id).expect("Windows known folder");
        if let Some(expected) = std::env::var_os(format!("RUST_EXPLORER_EXPECT_{key}")) {
            assert_eq!(path, PathBuf::from(expected), "{key}");
        }
        let mut matching = favorites.iter().filter(|f| f.label == label);
        assert_eq!(matching.next().map(|f| &f.path), Some(&path), "{key}");
        assert!(matching.next().is_none());
        if id == FOLDERID_Pictures {
            assert_eq!(crate::shot::capture::shot_library_root(), path.join("RustShot"));
        }
    }
}

pub fn load_quick_preview(path: &Path, is_dir: bool, size: u64) -> String {
    let raw_s = path.as_os_str().to_string_lossy();
    if raw_s.starts_with(r"\\") {
        return "Сетевой ресурс — откройте двойным кликом или Enter.".to_string();
    }
    if let Some(ch) = extract_drive_letter(path) {
        if is_drive_known_sleeping(ch) {
            return "Диск в спящем режиме — откройте двойным кликом для пробуждения.".to_string();
        }
    }

    if is_dir {
        let mut pattern = raw_s.into_owned();
        if pattern.len() == 2 && pattern.as_bytes()[1] == b':' {
            pattern.push('\\');
        }
        if !pattern.ends_with('\\') && !pattern.ends_with('/') {
            pattern.push('\\');
        }
        pattern.push('*');
        let wide: Vec<u16> = pattern.encode_utf16().chain(std::iter::once(0)).collect();
        let mut fd = WIN32_FIND_DATAW::default();
        let h_find = unsafe {
            FindFirstFileExW(
                PCWSTR(wide.as_ptr()),
                FindExInfoBasic,
                &mut fd as *mut _ as *mut c_void,
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        };
        let Ok(h) = h_find else {
            return "Папка недоступна или нет прав чтения.".to_string();
        };
        if h.is_invalid() {
            return "Папка недоступна или нет прав чтения.".to_string();
        }
        let mut dirs = 0usize;
        let mut files = 0usize;
        let mut total_seen = 0usize;
        loop {
            let nlen = fd
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(fd.cFileName.len());
            let is_dot = (nlen == 1 && fd.cFileName[0] == b'.' as u16)
                || (nlen == 2 && fd.cFileName[0] == b'.' as u16 && fd.cFileName[1] == b'.' as u16);
            if nlen > 0 && !is_dot {
                if (fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
                    dirs += 1;
                } else {
                    files += 1;
                }
                total_seen += 1;
                if total_seen >= 500 {
                    break;
                }
            }
            if unsafe { FindNextFileW(h, &mut fd) }.is_err() {
                break;
            }
        }
        unsafe {
            let _ = FindClose(h);
        }
        let suffix = if total_seen >= 500 { "+" } else { "" };
        return format!(
            "Папок: {}{}\nФайлов: {}{}\n\nДвойной клик или Enter для открытия.",
            dirs, suffix, files, suffix
        );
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
        assert!(!is_drive_known_sleeping('C'));
        assert!(is_real_harddisk_volume('C'));
        let fast = scan_drives_fast();
        assert!(!fast.is_empty());

        let (local, _) = scan_local_drives();
        assert!(!local.is_empty());
        let c_drv = local.iter().find(|d| d.label.eq_ignore_ascii_case("C:")).unwrap_or(&local[0]);
        assert!(!c_drv.hw_info.is_empty(), "Expected non-empty hw_info for {}", c_drv.label);

        let c_root = DirListing::load_dir(Path::new("C:\\"));
        assert!(!c_root.entries.is_empty(), "FindFirstFileExW on C:\\ must return entries");
    }
}

#[test]
fn secondary_and_group_sort(){
    let mut list=DirListing::new_empty(PathBuf::from("C:\\test"));
    for (name,size,date) in [("a.txt",3,1),("b.txt",5,1),("c.png",1,2),("d.txt",8,3)]{
        list.push_entry(name,size,false,false,date);
    }
    let mut opts=crate::views::View::new(crate::settings::ViewMode::List,SortColumn::Date,true);
    opts.secondary=Some(SortColumn::Size);opts.descending=true;opts.groups=true;
    list.sort_view(opts.sort,opts.asc,Some(opts));
    let names=list.entries.iter().map(|e|list.name_of(e)).collect::<Vec<_>>();
    assert_eq!(names,["c.png","b.txt","a.txt","d.txt"]);
}

#[test]
fn compact_listing_keeps_name_offsets() {
    let mut listing = DirListing::new_empty(PathBuf::from("sample"));
    listing.entries.reserve(8192);
    listing.names_arena.reserve(65536);
    listing.push_entry("One.txt", 1, false, false, 0);
    listing.push_entry("Два.md", 2, false, false, 0);
    let initial = listing.arena_bytes();
    listing.trim_slack();
    assert!(listing.arena_bytes() < initial);
    assert_eq!(listing.name_of(&listing.entries[0]), "One.txt");
    assert_eq!(listing.name_of(&listing.entries[1]), "Два.md");
}

#[test]
fn empty_and_unavailable_folders_are_distinct() {
    let dir = std::env::temp_dir().join(format!("listing-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let empty = DirListing::load_dir(&dir);
    assert!(empty.read_error.is_none() && empty.entries.is_empty());
    let missing = DirListing::load_dir(&dir.join("absent"));
    assert!(missing.read_error.unwrap().contains("Windows 3"));
    std::fs::remove_dir(dir).unwrap();
}
