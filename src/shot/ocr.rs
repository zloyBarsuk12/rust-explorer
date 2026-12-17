use std::os::windows::process::CommandExt;
use std::path::Path;
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

use crate::shot::capture::CapturedImage;

const CF_UNICODETEXT: u32 = 13;

pub struct OcrResult {
    pub text: String,
    pub sensitive_warning: Option<String>,
}

/// Runs Windows 10/11 built-in `Windows.Media.Ocr.OcrEngine` on the captured image (zero external models!)
/// and scans the extracted text for potential passwords, tokens, or card numbers.
pub fn recognize_text_windows_ocr(img: &CapturedImage) -> Result<OcrResult, String> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = std::env::temp_dir().join(format!(
        "rust_shot_ocr_{}_{}.png",
        std::process::id(),
        stamp
    ));
    img.save_png(&tmp_path)
        .map_err(|_| "Не удалось подготовить PNG для OCR".to_string())?;

    let ocr_res = run_winrt_ocr_ps(&tmp_path);
    let _ = std::fs::remove_file(&tmp_path);
    let text = ocr_res?;

    let sensitive_warning = detect_sensitive_data(&text);
    if !text.is_empty() {
        copy_text_to_clipboard(&text);
    }
    Ok(OcrResult { text, sensitive_warning })
}

fn run_winrt_ocr_ps(png_path: &Path) -> Result<String, String> {
    let escaped = png_path.to_string_lossy().replace('\'', "''");
    let script = format!(
        "$ErrorActionPreference = 'Stop'; \
        [Console]::OutputEncoding = [System.Text.Encoding]::UTF8; \
        Add-Type -AssemblyName System.Runtime.WindowsRuntime; \
        $asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {{ $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' }})[0]; \
        function Await($op, $t) {{ $m = $asTaskGeneric.MakeGenericMethod($t); $task = $m.Invoke($null, @($op)); $task.Wait(); $task.Result }}; \
        [Windows.Storage.StorageFile,Windows.Storage,ContentType=WindowsRuntime] | Out-Null; \
        [Windows.Graphics.Imaging.BitmapDecoder,Windows.Graphics.Imaging,ContentType=WindowsRuntime] | Out-Null; \
        [Windows.Media.Ocr.OcrEngine,Windows.Media.Ocr,ContentType=WindowsRuntime] | Out-Null; \
        $file = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync('{}')) ([Windows.Storage.StorageFile]); \
        $stream = Await ($file.OpenAsync([Windows.Storage.FileAccessMode]::Read)) ([Windows.Storage.Streams.IRandomAccessStream]); \
        try {{ \
            $dec = Await ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($stream)) ([Windows.Graphics.Imaging.BitmapDecoder]); \
            $bmp = Await ($dec.GetSoftwareBitmapAsync()) ([Windows.Graphics.Imaging.SoftwareBitmap]); \
        }} finally {{ \
            if ($null -ne $stream) {{ $stream.Dispose() }} \
        }}; \
        $ocr = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages(); \
        if ($null -eq $ocr) {{ \
            $lang = [Windows.Media.Ocr.OcrEngine]::AvailableRecognizerLanguages | Select-Object -First 1; \
            if ($null -ne $lang) {{ $ocr = [Windows.Media.Ocr.OcrEngine]::TryCreateFromLanguage($lang) }} \
        }}; \
        if ($null -eq $ocr) {{ throw 'В системе не установлен языковой пакет Windows OCR' }}; \
        $res = Await ($ocr.RecognizeAsync($bmp)) ([Windows.Media.Ocr.OcrResult]); \
        Write-Output $res.Text",
        escaped
    );

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Ошибка запуска Windows OCR: {e}"))?;

    if !out.status.success() {
        return Err("Windows OCR не смог распознать изображение".to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Scans recognized OCR text for likely passwords, API keys, bank cards, or tokens.
fn detect_sensitive_data(text: &str) -> Option<String> {
    let low = text.to_lowercase();
    let mut hits = Vec::new();
    if low.contains("password") || low.contains("пароль") || low.contains("passwd") || low.contains("secret") {
        hits.push("пароль/секрет");
    }
    if low.contains("ghp_") || low.contains("sk-") || low.contains("bearer ") || low.contains("api_key") || low.contains("token") {
        hits.push("API-токен");
    }
    // Check for 16-digit card number pattern
    let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 16 && text.split_whitespace().any(|w| w.len() == 4 && w.chars().all(|c| c.is_ascii_digit())) {
        hits.push("номер карты");
    }
    if hits.is_empty() {
        None
    } else {
        Some(format!("⚠ На снимке найдены чувствительные данные: {} — используйте инструмент Блюр (B)!", hits.join(", ")))
    }
}

fn copy_text_to_clipboard(text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * 2;
    unsafe {
        if OpenClipboard(None).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) {
            let dst = GlobalLock(hmem) as *mut u16;
            if !dst.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                let _ = GlobalUnlock(hmem);
                if SetClipboardData(CF_UNICODETEXT, HANDLE(hmem.0)).is_err() {
                    let _ = GlobalFree(hmem);
                }
            } else {
                let _ = GlobalFree(hmem);
            }
        }
        let _ = CloseClipboard();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_passwords_tokens_and_cards() {
        assert!(detect_sensitive_data("Hello world").is_none());
        assert!(detect_sensitive_data("Ваш пароль: qwerty").unwrap().contains("пароль"));
        assert!(detect_sensitive_data("Token ghp_1234567890abcdef").unwrap().contains("API-токен"));
        assert!(detect_sensitive_data("Карта 4276 1234 5678 9012").unwrap().contains("номер карты"));
    }
}
