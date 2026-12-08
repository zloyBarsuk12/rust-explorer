use std::ffi::c_void;
use windows::core::*;
use windows::Win32::Networking::WinHttp::*;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GITHUB_REPO: &str = "zloyBarsuk12/rust-explorer";

#[derive(Clone, Debug)]
pub struct ReleaseInfo {
    pub version: String,
    pub download_url: String,
    pub is_installer: bool,
}

/// Deletes leftover `<exe>.old` created during a previous atomic self-update.
pub fn cleanup_old_binary() {
    if let Ok(exe) = std::env::current_exe() {
        let old = exe.with_extension("exe.old");
        if old.exists() {
            let _ = std::fs::remove_file(old);
        }
    }
}

/// Checks `https://api.github.com/repos/zloyBarsuk12/rust-explorer/releases/latest` via WinHTTP.
pub fn check_latest_release() -> std::result::Result<Option<ReleaseInfo>, String> {
    let api_path = format!("/repos/{}/releases/latest", GITHUB_REPO);
    let body_bytes = https_get_bytes("api.github.com", &api_path)?;
    let json = String::from_utf8_lossy(&body_bytes);

    let Some(tag) = extract_json_str(&json, "\"tag_name\"") else {
        return Ok(None);
    };
    let clean_ver = tag.trim_start_matches('v').trim().to_string();
    if !is_newer_version(&clean_ver, CURRENT_VERSION) {
        return Ok(None);
    }

    // Prefer direct rust-explorer.exe asset for instant atomic swap, fallback to rust-explorer-setup.exe
    let urls = extract_all_download_urls(&json);
    let mut chosen: Option<(String, bool)> = None;
    for u in &urls {
        if u.ends_with("/rust-explorer.exe") {
            chosen = Some((u.clone(), false));
            break;
        }
    }
    if chosen.is_none() {
        for u in &urls {
            if u.ends_with("/rust-explorer-setup.exe") {
                chosen = Some((u.clone(), true));
                break;
            }
        }
    }

    let Some((download_url, is_installer)) = chosen else {
        return Err("В релизе не найден бинарный файл обновления".to_string());
    };

    Ok(Some(ReleaseInfo {
        version: clean_ver,
        download_url,
        is_installer,
    }))
}

/// Downloads the release binary over HTTPS and performs atomic self-replacement or silent setup update.
pub fn download_and_apply_update(info: &ReleaseInfo, shell_mode: bool) -> std::result::Result<(), String> {
    let (host, path) = split_https_url(&info.download_url)
        .ok_or_else(|| "Некорректный URL релиза".to_string())?;
    let bytes = https_get_bytes(&host, &path)?;

    // Sanity check PE header ("MZ") and minimum size (> 100 KB)
    if bytes.len() < 100_000 || &bytes[0..2] != b"MZ" {
        return Err("Скачанный файл повреждён или не является исполняемым PE".to_string());
    }

    if info.is_installer {
        let tmp = std::env::temp_dir().join("rust-explorer-setup-update.exe");
        std::fs::write(&tmp, &bytes).map_err(|e| format!("Ошибка записи: {e}"))?;
        let mut cmd = std::process::Command::new(&tmp);
        cmd.arg("--silent-update");
        if shell_mode {
            cmd.arg("--replace-explorer");
        }
        cmd.spawn().map_err(|e| format!("Ошибка запуска обновления: {e}"))?;
        return Ok(());
    }

    // Atomic self-replacement of running rust-explorer.exe
    let cur_exe = std::env::current_exe().map_err(|e| format!("Путь exe: {e}"))?;
    let new_exe = cur_exe.with_extension("exe.new");
    let old_exe = cur_exe.with_extension("exe.old");

    let _ = std::fs::remove_file(&old_exe);
    std::fs::write(&new_exe, &bytes).map_err(|e| format!("Ошибка записи .new: {e}"))?;
    std::fs::rename(&cur_exe, &old_exe).map_err(|e| format!("Ошибка переименования .old: {e}"))?;
    if let Err(e) = std::fs::rename(&new_exe, &cur_exe) {
        let _ = std::fs::rename(&old_exe, &cur_exe);
        return Err(format!("Ошибка замены exe: {e}"));
    }

    let mut cmd = std::process::Command::new(&cur_exe);
    if shell_mode {
        cmd.arg("--shell-mode");
    }
    cmd.spawn().map_err(|e| format!("Ошибка перезапуска: {e}"))?;
    Ok(())
}

fn https_get_bytes(host: &str, path: &str) -> std::result::Result<Vec<u8>, String> {
    let host_w: Vec<u16> = host.encode_utf16().chain(std::iter::once(0)).collect();
    let path_w: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let headers_w: Vec<u16> = "Accept: application/vnd.github+json\r\n"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let hsession = WinHttpOpen(
            w!("RustExplorer-Updater/0.1 (zloyBarsuk12)"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if hsession.is_null() {
            return Err("WinHttpOpen не удался".to_string());
        }

        let hconnect = WinHttpConnect(hsession, PCWSTR(host_w.as_ptr()), 443, 0);
        if hconnect.is_null() {
            let _ = WinHttpCloseHandle(hsession);
            return Err("Нет соединения с сервером GitHub".to_string());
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

        let sent = WinHttpSendRequest(
            hreq,
            Some(&headers_w[..headers_w.len() - 1]),
            None,
            0,
            0,
            0,
        );
        if sent.is_err() || WinHttpReceiveResponse(hreq, std::ptr::null_mut()).is_err() {
            let _ = WinHttpCloseHandle(hreq);
            let _ = WinHttpCloseHandle(hconnect);
            let _ = WinHttpCloseHandle(hsession);
            return Err("Ошибка HTTPS-запроса к GitHub".to_string());
        }

        let mut out = Vec::with_capacity(16384);
        loop {
            let mut avail: u32 = 0;
            if WinHttpQueryDataAvailable(hreq, &mut avail).is_err() || avail == 0 {
                break;
            }
            let chunk_len = (avail as usize).min(65536);
            let start = out.len();
            out.resize(start + chunk_len, 0);
            let mut read_bytes: u32 = 0;
            if WinHttpReadData(
                hreq,
                out[start..].as_mut_ptr() as *mut c_void,
                chunk_len as u32,
                &mut read_bytes,
            )
            .is_err()
            {
                break;
            }
            out.truncate(start + read_bytes as usize);
            if read_bytes == 0 || out.len() > 25 * 1024 * 1024 {
                break;
            }
        }

        let _ = WinHttpCloseHandle(hreq);
        let _ = WinHttpCloseHandle(hconnect);
        let _ = WinHttpCloseHandle(hsession);
        Ok(out)
    }
}

fn split_https_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("https://")?;
    let slash = rest.find('/')?;
    let host = rest[..slash].to_string();
    let path = rest[slash..].to_string();
    Some((host, path))
}

fn extract_json_str(json: &str, key: &str) -> Option<String> {
    let pos = json.find(key)?;
    let after_key = &json[pos + key.len()..];
    let colon = after_key.find(':')?;
    let after_colon = after_key[colon + 1..].trim_start();
    if !after_colon.starts_with('"') {
        return None;
    }
    let inner = &after_colon[1..];
    let end_q = inner.find('"')?;
    Some(inner[..end_q].to_string())
}

fn extract_all_download_urls(json: &str) -> Vec<String> {
    let mut res = Vec::new();
    let needle = "\"browser_download_url\"";
    let mut rest = json;
    while let Some(pos) = rest.find(needle) {
        let sub = &rest[pos..];
        if let Some(val) = extract_json_str(sub, needle) {
            res.push(val);
        }
        rest = &rest[pos + needle.len()..];
    }
    res
}

fn parse_semver(v: &str) -> (u32, u32, u32) {
    let core = v.split('-').next().unwrap_or(v);
    let mut parts = core.split('.').map(|s| s.parse::<u32>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

fn is_newer_version(remote: &str, current: &str) -> bool {
    parse_semver(remote) > parse_semver(current)
}
