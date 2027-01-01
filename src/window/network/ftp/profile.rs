use super::super::cloud::protect;
use super::*;
use std::path::Path;
use windows::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Profile {
    pub settings: Settings,
    pub auto: bool,
}

fn path(letter: char) -> Result<PathBuf> {
    if !('D'..='Z').contains(&letter) {
        return Err("Invalid FTP drive".into());
    }
    #[cfg(test)]
    let base = std::env::temp_dir().join(format!("rx-test-{}", std::process::id()));
    #[cfg(not(test))]
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA")?);
    Ok(base
        .join("rust-explorer")
        .join("ftp-profiles")
        .join(format!("{letter}.dpapi")))
}
pub(super) fn exists(letter: char) -> bool {
    path(letter).is_ok_and(|p| p.is_file())
}
fn encode(profile: &Profile) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(profile).map_err(|_| "FTP profile")?;
    let result = protect(&bytes, true);
    bytes.fill(0);
    let encrypted = result?;
    // Detect accidental corruption of the entire stored file, including its header.
    let mut out = crate::ops::sha256_bytes_hex(&encrypted).into_bytes();
    out.extend(encrypted);
    Ok(out)
}
fn decode(bytes: &[u8], letter: char) -> Result<Profile> {
    let Some((check, bytes)) = bytes.split_at_checked(64) else {
        return Err("Incomplete FTP profile".into());
    };
    if check != crate::ops::sha256_bytes_hex(bytes).as_bytes() {
        return Err("Damaged FTP profile".into());
    }
    let mut plain = protect(bytes, false)?;
    let result = serde_json::from_slice::<Profile>(&plain);
    plain.fill(0);
    let p = result.map_err(|_| "FTP profile")?;
    if p.settings.letter != letter || p.settings.mode > 2 {
        return Err("FTP profile mismatch".into());
    }
    Ok(p)
}
pub(super) fn load(letter: char) -> Result<Profile> {
    let p = path(letter)?;
    if std::fs::metadata(&p).map_err(err)?.len() > 128 * 1024 {
        return Err("FTP profile too large".into());
    }
    decode(&std::fs::read(p).map_err(err)?, letter)
}
fn write(p: &Path, profile: &Profile) -> Result<()> {
    let bytes = encode(profile)?;
    std::fs::create_dir_all(p.parent().ok_or("FTP path")?).map_err(err)?;
    let tmp = p.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = std::fs::File::create_new(&tmp).map_err(err)?;
    let result = (|| {
        file.write_all(&bytes).map_err(err)?;
        file.sync_all().map_err(err)?;
        drop(file);
        unsafe {
            MoveFileExW(
                &HSTRING::from(tmp.as_os_str()),
                &HSTRING::from(p.as_os_str()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        }
        .map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}
pub(super) fn save(p: &Profile) -> Result<()> {
    write(&path(p.settings.letter)?, p)
}
pub(super) fn forget(letter: char) -> Result<()> {
    std::fs::remove_file(path(letter)?).map_err(err)
}
pub(super) fn disable(letter: char, key: &str) -> Result<()> {
    if exists(letter) {
        let mut p = load(letter)?;
        if p.auto && p.settings.alias_key() == key {
            p.auto = false;
            save(&p)?;
        }
    }
    Ok(())
}
pub(super) fn same_target(a: &Settings, b: &Settings) -> bool {
    a.host.eq_ignore_ascii_case(&b.host)
        && a.port == b.port
        && a.user == b.user
        && a.mode == b.mode
        && a.ca == b.ca
}
pub(crate) fn startup(hwnd: HWND) {
    if !('D'..='Z').any(exists) {
        return;
    }
    let raw = hwnd.0 as isize;
    std::thread::spawn(move || {
        let mut pending: Vec<char> = ('D'..='Z').filter(|&l| exists(l)).collect();
        // A previous rclone process may still be releasing the drive during an
        // update. Windows networking can also come up after shell startup.
        for delay in [0, 5, 25, 60] {
            if pending.is_empty() {
                break;
            }
            sleep(Duration::from_secs(delay));
            for l in std::mem::take(&mut pending) {
                if CLOSING.load(std::sync::atomic::Ordering::Acquire) {
                    return;
                }
                if alias_key(l).is_some() || !exists(l) {
                    continue;
                }
                let Ok(p) = load(l) else {
                    pending.push(l);
                    continue;
                };
                if !p.auto {
                    continue;
                }
                if !free(l) {
                    pending.push(l);
                    continue;
                }
                if connect(p.settings).is_ok() {
                    unsafe {
                        let _ = PostMessageW(
                            HWND(raw as _),
                            WM_DEVICECHANGE,
                            WPARAM(0x8000),
                            LPARAM(0),
                        );
                    }
                } else {
                    pending.push(l);
                }
            }
        }
        for letter in pending {
            if !CLOSING.load(std::sync::atomic::Ordering::Acquire)
                && exists(letter)
                && alias_key(letter).is_none()
            {
                crate::log_fault("FTP_RESTORE", &format!("Could not restore {letter}:"));
                if raw != 0 {
                    unsafe {
                        let _ = PostMessageW(
                            HWND(raw as _),
                            super::super::super::WM_FTP_RESTORE_FAILED,
                            WPARAM(letter as usize),
                            LPARAM(0),
                        );
                    }
                }
            }
        }
    });
}
#[test]
fn encrypted_profile_roundtrip() {
    let mut p = Profile {
        auto: true,
        settings: Settings {
            host: "test.invalid".into(),
            port: 2121,
            user: "test".into(),
            password: "unit-test-secret".into(),
            mode: 0,
            letter: 'W',
            pasv: true,
            readonly: true,
            ca: String::new(),
        },
    };
    let path = std::env::temp_dir().join(format!("rx-profile-{}.bin", std::process::id()));
    write(&path, &p).unwrap();
    let mut data = std::fs::read(&path).unwrap();
    assert!(!data.windows(16).any(|w| w == b"unit-test-secret"));
    assert!(decode(&data, 'Y').is_err());
    let saved = decode(&data, 'W').unwrap();
    assert!(saved.auto && saved.settings.pasv && saved.settings.readonly);
    assert_eq!(saved.settings.password, p.settings.password);
    assert!(same_target(&p.settings, &saved.settings));
    p.settings.mode = 2;
    assert!(!same_target(&p.settings, &saved.settings));
    p.settings.mode = 0;
    p.settings.host = "another.invalid".into();
    assert!(!same_target(&p.settings, &saved.settings));
    data[72] ^= 1;
    assert!(decode(&data, 'W').is_err());
    p.auto = false;
    write(&path, &p).unwrap();
    assert!(!decode(&std::fs::read(&path).unwrap(), 'W').unwrap().auto);
    std::fs::remove_file(path).unwrap();
}
