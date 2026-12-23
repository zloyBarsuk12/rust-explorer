use std::ffi::c_void;
use windows::core::*;
use windows::Win32::Networking::WinHttp::*;

use crate::ops::sha256_bytes_hex;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const GITHUB_REPO: &str = "zloyBarsuk12/rust-explorer";

#[derive(Clone, Debug)]
pub struct ReleaseInfo {
    pub version: String,
    pub download_url: String,
    pub checksums_url: Option<String>,
    pub is_installer: bool,
}

pub fn previous(shell:bool)->std::result::Result<(std::path::PathBuf,Vec<String>),String>{
 let exe=std::env::current_exe().map_err(|e|e.to_string())?;
 let old=exe.with_extension("exe.old");
 let tmp=exe.with_extension("exe.new");
 if !old.symlink_metadata().is_ok_and(|m|m.is_file()&&m.len()<64*1024*1024){return Err(crate::lang::t("Нет сохранённой сборки","No backup available").into())}
 let mut src=std::fs::File::open(old).map_err(|e|e.to_string())?;
 let mut out=std::fs::File::create_new(&tmp).map_err(|e|e.to_string())?;
 let result=std::io::copy(&mut src,&mut out);
 drop(out);
 let digest= result.and_then(|_|crate::ops::compute_sha256_hex_with_progress(&tmp,None));
 if !digest.is_ok_and(|d|known_release(&d)){
 let _=std::fs::remove_file(tmp);
 return Err(crate::lang::t("Неизвестная сборка. Откат отменён","Unrecognized build. Rollback cancelled").into())
 }
 let mut args=vec!["--background".into()];if shell{args.push("--shell-mode".into())}
 Ok((tmp,args))
}
fn known_release(hash:&str)->bool{
 include_str!("previous.sha256").lines().any(|line|line.split_ascii_whitespace().next()==Some(hash))
}
#[test]
fn rejects_unknown_backups(){
 assert!(!known_release(""));assert!(!known_release(&"0".repeat(64)));
 assert!(known_release("dce243b96e8a96bd4ce6fddd8321a7f58d091227853f499620e2eef5d80c11c8"));
}

/// Keep one backup for a verified manual rollback.
pub fn cleanup_old_binary() {
    if let Ok(exe) = std::env::current_exe() {
        {
            let p = exe.with_extension("exe.new");
            if p.exists() {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

/// Checks `https://api.github.com/repos/zloyBarsuk12/rust-explorer/releases/latest` via WinHTTP.
pub fn check_latest_release() -> std::result::Result<Option<ReleaseInfo>, String> {
    let api_path = format!("/repos/{}/releases/latest", GITHUB_REPO);
    let body_bytes = https_get_bytes("api.github.com", &api_path)?;
    let json = String::from_utf8_lossy(&body_bytes);

    let Some(tag) = extract_json_str(&json, "tag_name") else {
        return Ok(None);
    };
    let clean_ver = tag.trim_start_matches('v').trim().to_string();
    if !is_newer_version(&clean_ver, CURRENT_VERSION) {
        return Ok(None);
    }

    // Prefer direct rust-explorer.exe asset for instant atomic swap, fallback to rust-explorer-setup.exe
    let urls = extract_all_download_urls(&json);
    let mut chosen: Option<(String, bool)> = None;
    let mut checksums_url: Option<String> = None;
    for u in &urls {
        if u.ends_with("/SHA256SUMS.txt") {
            checksums_url = Some(u.clone());
        } else if u.ends_with("/rust-explorer.exe") && chosen.is_none() {
            chosen = Some((u.clone(), false));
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
        checksums_url,
        is_installer,
    }))
}

/// Downloads the release binary over HTTPS, verifies optional SHA-256 checksum,
/// stages atomic self-replacement (or setup binary), and returns `(exe_path, args)` so the UI
/// thread can release global hotkeys & hooks BEFORE spawning the new process!
pub fn download_and_stage_update(
    info: &ReleaseInfo,
    shell_mode: bool,
) -> std::result::Result<(std::path::PathBuf, Vec<String>), String> {
    let (host, path) = split_https_url(&info.download_url)
        .ok_or_else(|| "Некорректный URL релиза".to_string())?;
    let bytes = https_get_bytes(&host, &path)?;

    // Sanity check PE header ("MZ") and minimum size (> 100 KB)
    if bytes.len() < 100_000 || &bytes[0..2] != b"MZ" {
        return Err("Скачанный файл повреждён или не является исполняемым PE".to_string());
    }

    if info.checksums_url.is_none(){return Err("Missing SHA256SUMS.txt".into())}
    if let Some(ref sums_url) = info.checksums_url {
        let (s_host, s_path) = split_https_url(sums_url)
            .ok_or_else(|| "Некорректный URL контрольных сумм SHA256SUMS.txt".to_string())?;
        let sums_bytes = https_get_bytes(&s_host, &s_path)
            .map_err(|e| format!("Не удалось загрузить SHA256SUMS.txt: {e}"))?;
        let sums_txt = String::from_utf8_lossy(&sums_bytes);
        let target_name = if info.is_installer {
            "rust-explorer-setup.exe"
        } else {
            "rust-explorer.exe"
        };
        let expected = find_expected_sha256(&sums_txt, target_name).ok_or_else(|| {
            format!("Контрольная сумма для {target_name} не найдена в SHA256SUMS.txt")
        })?;
        let actual = sha256_bytes_hex(&bytes);
        if !actual.eq_ignore_ascii_case(&expected) {
            return Err("Ошибка проверки SHA-256 контрольной суммы обновления".to_string());
        }
    }

    if info.is_installer {
        let tmp = std::env::temp_dir().join("rust-explorer-setup-update.exe");
        std::fs::write(&tmp, &bytes).map_err(|e| format!("Ошибка записи: {e}"))?;
        let mut args = vec!["--silent-update".to_string()];
        if shell_mode {
            args.push("--replace-explorer".to_string());
        }
        return Ok((tmp, args));
    }

    // Atomic self-replacement of running rust-explorer.exe
    let cur_exe = std::env::current_exe().map_err(|e| format!("Путь exe: {e}"))?;
    let new_exe = cur_exe.with_extension("exe.new");
    std::fs::write(&new_exe, &bytes).map_err(|e| format!("Ошибка записи .new: {e}"))?;

    let mut args = Vec::new();
    if shell_mode {
        args.push("--shell-mode".to_string());
    }
    args.push("--background".to_string());
    Ok((new_exe, args))
}

pub fn spawn_staged_update(exe: &std::path::Path, args: &[String]) -> std::result::Result<(), String> {
    let launch = |p: &std::path::Path| std::process::Command::new(p).args(args).spawn().map(|_| ());
    if exe.extension() != Some(std::ffi::OsStr::new("new")) {
        return launch(exe).map_err(|e| format!("Ошибка перезапуска: {e}"));
    }
    let current = exe.with_extension("");
    replace_and_start(&current, exe, launch)
}

fn replace_and_start(
    current: &std::path::Path,
    staged: &std::path::Path,
    launch: impl FnOnce(&std::path::Path) -> std::io::Result<()>,
) -> std::result::Result<(), String> {
    let backup = current.with_extension("exe.old");
    std::fs::rename(current, &backup).map_err(|e| format!("Ошибка сохранения предыдущей версии: {e}"))?;
    if let Err(e) = std::fs::rename(staged, current).and_then(|_| launch(current)) {
        std::fs::rename(&backup, current).map_err(|rollback| {
            format!(
                "Ошибка запуска: {e}. Не удалось восстановить {}: {rollback}",
                backup.display()
            )
        })?;
        return Err(format!("Обновление отменено: {e}"));
    }
    Ok(())
}

#[test]
fn rolls_back_failed_start() {
    let root = std::env::temp_dir().join(format!("re-update-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let current = root.join("app.exe");
    let staged = root.join("app.exe.new");
    std::fs::write(&current, b"old").unwrap();
    std::fs::write(&staged, b"new").unwrap();
    assert!(replace_and_start(&current, &staged, |_| Err(std::io::Error::other("test"))).is_err());
    assert_eq!(std::fs::read(current).unwrap(), b"old");
    std::fs::remove_dir_all(root).unwrap();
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
            w!("RustExplorer-Updater/0.3 (zloyBarsuk12)"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if hsession.is_null() {
            return Err("WinHttpOpen не удался".to_string());
        }
        let _ = WinHttpSetTimeouts(hsession, 8000, 8000, 15000, 30000);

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

        let mut status: u32 = 0;
        let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
        if WinHttpQueryHeaders(
            hreq,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut _ as *mut c_void),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .is_err()
            || !(200..300).contains(&status)
        {
            let _ = WinHttpCloseHandle(hreq);
            let _ = WinHttpCloseHandle(hconnect);
            let _ = WinHttpCloseHandle(hsession);
            return Err(format!("GitHub вернул HTTP {status}"));
        }

        let mut cl_buf = [0u16; 32];
        let mut cl_bytes = (cl_buf.len() * 2) as u32;
        let expected_len: Option<usize> = if WinHttpQueryHeaders(
            hreq,
            WINHTTP_QUERY_CONTENT_LENGTH,
            PCWSTR::null(),
            Some(cl_buf.as_mut_ptr() as *mut c_void),
            &mut cl_bytes,
            std::ptr::null_mut(),
        )
        .is_ok()
        {
            let u16_len = (cl_bytes as usize / 2).min(cl_buf.len());
            let end = cl_buf[..u16_len]
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(u16_len);
            String::from_utf16_lossy(&cl_buf[..end]).trim().parse().ok()
        } else {
            None
        };

        const MAX_DOWNLOAD_BYTES: usize = 25 * 1024 * 1024;
        if let Some(exp) = expected_len {
            if exp > MAX_DOWNLOAD_BYTES {
                let _ = WinHttpCloseHandle(hreq);
                let _ = WinHttpCloseHandle(hconnect);
                let _ = WinHttpCloseHandle(hsession);
                return Err("Размер обновления превышает лимит 25 МБ".to_string());
            }
        }

        let mut out = Vec::with_capacity(expected_len.unwrap_or(16384).min(1024 * 1024));
        let mut stream_err: Option<String> = None;
        loop {
            let mut avail: u32 = 0;
            if WinHttpQueryDataAvailable(hreq, &mut avail).is_err() {
                stream_err = Some("Обрыв HTTPS-соединения при загрузке".to_string());
                break;
            }
            if avail == 0 {
                break;
            }
            let chunk_len = (avail as usize).min(65536);
            if out.len().saturating_add(chunk_len) > MAX_DOWNLOAD_BYTES {
                stream_err = Some("Размер обновления превышает лимит 25 МБ".to_string());
                break;
            }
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
                stream_err = Some("Ошибка чтения HTTPS-потока при загрузке".to_string());
                break;
            }
            out.truncate(start + read_bytes as usize);
            if read_bytes == 0 {
                break;
            }
        }

        let _ = WinHttpCloseHandle(hreq);
        let _ = WinHttpCloseHandle(hconnect);
        let _ = WinHttpCloseHandle(hsession);

        if let Some(err) = stream_err {
            return Err(err);
        }
        if let Some(exp) = expected_len {
            if out.len() != exp {
                return Err(format!(
                    "Файл загружен не полностью ({} из {} байт)",
                    out.len(),
                    exp
                ));
            }
        }
        Ok(out)
    }
}

fn split_https_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("https://")?;
    let slash = rest.find('/')?;
    let host = rest[..slash].to_string();
    let path = rest[slash..].to_string();
    if host.is_empty() || path.is_empty() {
        return None;
    }
    Some((host, path))
}

/// Parses a JSON string starting right after the opening `"`, handling common escape sequences.
fn parse_json_quoted(s: &str) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut chars = s.char_indices();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '"' => return Some((out, idx + 1)),
            '\\' => {
                let (_, esc) = chars.next()?;
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => out.push(other),
                }
            }
            other => out.push(other),
        }
    }
    None
}

/// Finds a JSON `"key": "value"` pair while skipping over unrelated string values properly.
fn extract_json_str(json: &str, key_name: &str) -> Option<String> {
    let mut rest = json;
    while let Some(q) = rest.find('"') {
        let after_q = &rest[q + 1..];
        let (tok, consumed) = parse_json_quoted(after_q)?;
        let after_tok = &after_q[consumed..];
        let trimmed = after_tok.trim_start();
        if let Some(after_colon) = trimmed.strip_prefix(':') {
            let val_area = after_colon.trim_start();
            if tok == key_name {
                if let Some(after_val_q) = val_area.strip_prefix('"') {
                    let (val, _) = parse_json_quoted(after_val_q)?;
                    return Some(val);
                }
            }
        }
        rest = after_tok;
    }
    None
}

fn extract_all_download_urls(json: &str) -> Vec<String> {
    let mut res = Vec::new();
    let mut rest = json;
    while let Some(q) = rest.find('"') {
        let after_q = &rest[q + 1..];
        let Some((tok, consumed)) = parse_json_quoted(after_q) else {
            break;
        };
        let after_tok = &after_q[consumed..];
        let trimmed = after_tok.trim_start();
        if tok == "browser_download_url" {
            if let Some(after_colon) = trimmed.strip_prefix(':') {
                if let Some(after_val_q) = after_colon.trim_start().strip_prefix('"') {
                    if let Some((val, val_consumed)) = parse_json_quoted(after_val_q) {
                        res.push(val);
                        rest = &after_val_q[val_consumed..];
                        continue;
                    }
                }
            }
        }
        rest = after_tok;
    }
    res
}

fn find_expected_sha256(sums_txt: &str, filename: &str) -> Option<String> {
    for line in sums_txt.lines() {
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let Some(name) = parts.next() else { continue };
        let clean_name = name.trim_start_matches('*');
        if hash.len() == 64
            && hash.chars().all(|c| c.is_ascii_hexdigit())
            && clean_name.eq_ignore_ascii_case(filename)
        {
            return Some(hash.to_lowercase());
        }
    }
    None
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_works() {
        assert!(is_newer_version("0.3.7", "0.3.6"));
        assert!(is_newer_version("1.0.0", "0.9.9"));
        assert!(!is_newer_version("0.3.6", "0.3.6"));
        assert!(!is_newer_version("0.3.5", "0.3.6"));
        assert!(!is_newer_version("0.3.6-rc1", "0.3.6"));
    }

    #[test]
    fn splits_https_urls_safely() {
        assert_eq!(
            split_https_url("https://github.com/zloyBarsuk12/rust-explorer/releases/download/v0.3.7/rust-explorer.exe"),
            Some((
                "github.com".to_string(),
                "/zloyBarsuk12/rust-explorer/releases/download/v0.3.7/rust-explorer.exe".to_string()
            ))
        );
        assert_eq!(split_https_url("http://insecure.example/a"), None);
        assert_eq!(split_https_url("https://github.com"), None);
    }

    #[test]
    fn extracts_json_fields_even_with_escapes_and_mentions() {
        let sample = r#"{"body":"Mentioned \"tag_name\": \"v9.9.9\" in notes","tag_name":"v0.3.7","assets":[{"browser_download_url":"https://github.com/a/b/rust-explorer.exe"},{"browser_download_url":"https://github.com/a/b/SHA256SUMS.txt"}]}"#;
        assert_eq!(extract_json_str(sample, "tag_name").as_deref(), Some("v0.3.7"));
        let urls = extract_all_download_urls(sample);
        assert_eq!(urls.len(), 2);
        assert!(urls[0].ends_with("/rust-explorer.exe"));
        assert!(urls[1].ends_with("/SHA256SUMS.txt"));
    }

    #[test]
    fn parses_sha256sums_file() {
        let txt = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  rust-explorer.exe\nfedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210 *rust-explorer-setup.exe\n";
        assert_eq!(
            find_expected_sha256(txt, "rust-explorer.exe").as_deref(),
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );
        assert_eq!(
            find_expected_sha256(txt, "rust-explorer-setup.exe").as_deref(),
            Some("fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210")
        );
        assert_eq!(find_expected_sha256(txt, "missing.exe"), None);
    }
}
