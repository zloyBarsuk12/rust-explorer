use super::{cloud,ftp, t, Reply};
use crate::listing::Detach;
use std::{os::windows::process::CommandExt, path::PathBuf, process::Command};
use windows::{
    core::{HSTRING, PWSTR},
    Win32::{
        Devices::DeviceAndDriverInstallation::*,
        Foundation::*,
        NetworkManagement::WNet::*,
        Storage::FileSystem::*,
        System::{Threading::CREATE_NO_WINDOW, IO::DeviceIoControl},
        UI::WindowsAndMessaging::*,
    },
};
type Result<T> = std::result::Result<T, String>;
fn changed() -> String {
    t(
        "Диск недоступен или подключение изменилось. Обновите список дисков",
        "Drive changed or unavailable. Refresh drives",
    )
    .to_owned()
}
fn busy() -> String {
    t(
        "Закройте открытые файлы и повторите. Windows может потребовать права администратора",
        "Close files and retry. Windows may require administrator rights",
    )
    .to_owned()
}
fn root(l: char) -> PathBuf {
    PathBuf::from(format!("{l}:\\"))
}
fn win(e: WIN32_ERROR) -> String {
    crate::ops::explain_io_error_ru(&std::io::Error::from_raw_os_error(e.0 as i32))
}
pub(super) fn mapping(l: char) -> Result<String> {
    let mut buf = vec![0u16; 32768];
    let mut n = buf.len() as u32;
    let rc = unsafe {
        WNetGetConnectionW(
            &HSTRING::from(format!("{l}:")),
            PWSTR(buf.as_mut_ptr()),
            &mut n,
        )
    };
    if rc != ERROR_SUCCESS && rc != ERROR_CONNECTION_UNAVAIL {
        return Err(win(rc));
    }
    let name = String::from_utf16_lossy(&buf[..buf.iter().position(|v| *v == 0).unwrap_or(0)]);
    if name.is_empty() {
        return Err(changed());
    }
    Ok(name)
}
fn optical(l: char) -> Result<String> {
    let mut buf = [0u16; 512];
    if unsafe { QueryDosDeviceW(&HSTRING::from(format!("{l}:")), Some(&mut buf)) } == 0 {
        return Err(changed());
    }
    let s = String::from_utf16_lossy(&buf[..buf.iter().position(|v| *v == 0).unwrap_or(0)]);
    let id = s
        .to_ascii_lowercase()
        .strip_prefix(r"\device\cdrom")
        .and_then(|v| v.parse::<u32>().ok())
        .ok_or_else(changed)?;
    Ok(format!(r"\\.\CDROM{id}"))
}
#[derive(Debug, PartialEq)]
struct Target {
    id: String,
    letters: String,
}
fn inspect_local(l: char, kind: Detach, detach: Option<&Target>) -> Result<Target> {
    let k = match kind {
        Detach::Usb => "usb",
        Detach::Optical => "iso",
        Detach::Virtual => "vhd",
        _ => return Err(changed()),
    };
    let ps = PathBuf::from(std::env::var_os("SystemRoot").ok_or_else(changed)?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut cmd = Command::new(ps);
    cmd.creation_flags(CREATE_NO_WINDOW.0)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("drive.ps1"),
        ])
        .env("RX_DRIVE", l.to_string())
        .env("RX_KIND", k)
        .env("RX_OPERATION", "inspect");
    if kind == Detach::Optical {
        cmd.env("RX_DEVICE", optical(l)?);
    }
    if let Some(target) = detach {
        if kind == Detach::Usb {
            return Err(changed());
        }
        cmd.env("RX_OPERATION", "detach")
            .env("RX_ID", &target.id)
            .env("RX_VOLUMES", &target.letters);
    }
    let out = cmd.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(if detach.is_some() {
            busy()
        } else {
            t(
                "Windows не подтвердила тип диска или доступ к нему. Отключение отменено",
                "Cannot verify device or access. Not disconnected",
            )
            .into()
        });
    }
    if let Some(d) = detach {
        return Ok(Target {
            id: d.id.clone(),
            letters: d.letters.clone(),
        });
    }
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).map_err(|_| changed())?;
    let id = value["id"].as_str().ok_or_else(changed)?;
    let letters = value["letters"].as_str().ok_or_else(changed)?;
    if id.is_empty() || !letters.contains(l) || !letters.chars().all(|c| c.is_ascii_uppercase()) {
        return Err(changed());
    }
    Ok(Target {
        id: id.to_owned(),
        letters: letters.to_owned(),
    })
}
fn inspect(l: char, k: Detach) -> Result<Target> {
    if !l.is_ascii_uppercase() {
        return Err(changed());
    }
    let cloud_name=cloud::label(l);
    if cloud_name.is_some()!=(k==Detach::Cloud){return Err(changed())}
    let is_ftp = ftp::managed(&root(l));
    if is_ftp != (k == Detach::Ftp) {
        return Err(changed());
    }
    let id = match k {
        Detach::Cloud => cloud_name.ok_or_else(changed)?,
        Detach::Ftp => "FTP / FTPS".to_owned(),
        Detach::Network => mapping(l)?,
        _ => return inspect_local(l, k, None),
    };
    Ok(Target {
        id,
        letters: l.to_string(),
    })
}
fn eject_usb(id: &str) -> Result<()> {
    // Ask Plug and Play to eject only the verified USB disk, never a hub or controller.
    unsafe {
        let mut node = 0;
        if CM_Locate_DevNodeW(&mut node, &HSTRING::from(id), CM_LOCATE_DEVNODE_NORMAL) != CR_SUCCESS
        {
            return Err(changed());
        }
        let mut veto = PNP_VETO_TYPE::default();
        let mut name = [0u16; 512];
        let rc = CM_Request_Device_EjectW(node, Some(&mut veto), Some(&mut name), 0);
        if rc != CR_SUCCESS {
            return Err(format!("{} (PnP {}, veto {})", busy(), rc.0, veto.0));
        }
    }
    Ok(())
}
fn check_volume(l: char) -> Result<()> {
    // Do not force a dismount if Windows cannot acquire exclusive access.
    unsafe {
        let h = CreateFileW(
            &HSTRING::from(format!(r"\\.\{l}:")),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
        .map_err(|_| busy())?;
        let mut bytes = 0;
        const FSCTL_LOCK_VOLUME: u32 = 0x90018;
        let ok = DeviceIoControl(
            h,
            FSCTL_LOCK_VOLUME,
            None,
            0,
            None,
            0,
            Some(&mut bytes),
            None,
        );
        let _ = CloseHandle(h);
        ok.map_err(|_| busy())
    }
}
fn run(hwnd: HWND, l: char, k: Detach) -> Result<Reply> {
    let target = inspect(l, k)?;
    let volumes = target
        .letters
        .chars()
        .map(Detach::letter)
        .collect::<Vec<_>>()
        .join(", ");
    let detail = match k {
        Detach::Usb => t(
            "Будут извлечены все разделы устройства.",
            "All partitions on this device will be ejected.",
        ),
        Detach::Network => t(
            "Подключение не будет восстановлено при входе.",
            "This mapping will not reconnect at sign-in.",
        ),
        Detach::Ftp | Detach::Cloud => t(
            "Сначала дождитесь окончания передачи.",
            "Wait for all transfers to finish first.",
        ),
        _ => t(
            "Файл образа останется на диске.",
            "The image file will remain on disk.",
        ),
    };
    let id = if k == Detach::Usb {
        ""
    } else {
        target.id.as_str()
    };
    let msg = format!("{}  {}?\n{}\n\n{}", k.label(), volumes, id, detail);
    if unsafe {
        MessageBoxW(
            hwnd,
            &HSTRING::from(msg),
            windows::core::w!("Rust Explorer"),
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
        )
    } != IDYES
    {
        return Ok(Reply::Cancel);
    }
    if matches!(k, Detach::Optical | Detach::Virtual) {
        if k == Detach::Virtual {
            for c in target.letters.chars() {
                check_volume(c)?
            }
        }
        inspect_local(l, k, Some(&target))?;
    } else {
        if inspect(l, k)? != target {
            return Err(changed());
        }
        match k {
            Detach::Cloud => cloud::disconnect(l)?,
            Detach::Ftp => ftp::disconnect(l)?,
            Detach::Usb => eject_usb(&target.id)?,
            Detach::Network => {
                let rc = unsafe {
                    WNetCancelConnection2W(
                        &HSTRING::from(format!("{l}:")),
                        CONNECT_UPDATE_PROFILE,
                        false,
                    )
                };
                if rc != ERROR_SUCCESS {
                    return Err(win(rc));
                }
            }
            _ => return Err(changed()),
        }
    }
    // Never report safe removal while a drive letter is still present.
    let mask = target
        .letters
        .bytes()
        .fold(0u32, |mask, c| mask | (1u32 << (c - b'A')));
    for _ in 0..30 {
        let present = unsafe { GetLogicalDrives() };
        if present != 0 && present & mask == 0 {
            return Ok(Reply::Detached(target.letters));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    Err(t(
        "Windows не подтвердила отключение. Проверьте диск перед извлечением",
        "Windows did not confirm removal. Check the drive before unplugging",
    )
    .into())
}
pub(super) fn dialog(h: HWND, l: char, k: Detach) -> Reply {
    run(h, l, k).unwrap_or_else(Reply::Error)
}
#[test]
fn rejects_invalid_drive() {
    assert!(inspect('?', Detach::Network).is_err());
    assert!(inspect('8', Detach::Virtual).is_err());
}
#[test]
#[ignore = "Read-only check of a mounted image and mapping selected by the tester"]
fn live_inspect() {
    for (name, k) in [
        ("CHECK_ISO", Detach::Optical),
        ("CHECK_SMB", Detach::Network),
    ] {
        if let Ok(letter) = std::env::var(name) {
            let t = inspect(letter.chars().next().unwrap(), k).unwrap();
            assert_eq!(t.letters, letter);
            assert!(!t.id.is_empty());
            println!("{k:?} {letter}: verified");
        }
    }
}
