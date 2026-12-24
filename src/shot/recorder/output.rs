use crate::settings::RecordingFormat;
use std::io::{self, Read};
use std::path::Path;
use windows::core::HSTRING;
use windows::Win32::Storage::FileSystem::MoveFileW;

// Publish completed files only. MoveFileW never replaces an existing recording.
fn publish(src: &Path, dst: &Path) -> io::Result<()> {
    unsafe {
        MoveFileW(
            &HSTRING::from(src.as_os_str()),
            &HSTRING::from(dst.as_os_str()),
        )
    }
    .map_err(|e| io::Error::other(e.to_string()))
}

pub(super) fn save(
    temp: &Path,
    gif: &Path,
    mode: RecordingFormat,
    encode: impl FnOnce(&Path, &Path) -> bool,
) -> io::Result<RecordingFormat> {
    use RecordingFormat::*;
    if mode == Gif {
        publish(temp, gif)?;
        return Ok(Gif);
    }
    let mp4 = gif.with_extension("mp4");
    let staging = gif.with_extension(format!("{}.partial.mp4", std::process::id()));
    let mut converted = false;
    if !mp4.exists() && !staging.exists() {
        let mut header = [0; 8];
        converted = encode(temp, &staging)
            && std::fs::File::open(&staging)
                .and_then(|mut f| f.read_exact(&mut header))
                .is_ok()
            && &header[4..] == b"ftyp"
            && publish(&staging, &mp4).is_ok();
        if !converted {
            let _ = std::fs::remove_file(&staging);
        }
    }
    if converted && mode == Mp4 {
        std::fs::remove_file(temp)?;
        return Ok(Mp4);
    }
    publish(temp, gif)?;
    Ok(if converted { Both } else { Gif })
}

#[cfg(test)]
mod tests {
    use super::*;
    use RecordingFormat::*;
    #[test]
    fn formats_and_failed_conversions() {
        let dir = std::env::temp_dir().join(format!(
            "shot-formats-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let temp = dir.join("input.gif.partial");
        let gif = dir.join("input.gif");
        let mp4 = dir.join("input.mp4");
        for (requested, succeeds, expected) in [
            (Gif, false, Gif),
            (Mp4, true, Mp4),
            (Both, true, Both),
            (Mp4, false, Gif),
            (Both, false, Gif),
        ] {
            std::fs::write(&temp, b"source").unwrap();
            let result = save(&temp, &gif, requested, |_, out| {
                assert_ne!(requested, Gif);
                std::fs::write(out, b"0000ftyp").unwrap();
                succeeds
            })
            .unwrap();
            assert_eq!(result, expected);
            assert!(!temp.exists());
            assert_eq!(gif.exists(), expected != Mp4);
            assert_eq!(mp4.exists(), expected != Gif);
            if gif.exists() {
                std::fs::remove_file(&gif).unwrap();
            }
            if mp4.exists() {
                std::fs::remove_file(&mp4).unwrap();
            }
        }
        std::fs::write(&temp, b"save me").unwrap();
        std::fs::write(&mp4, b"existing").unwrap();
        assert_eq!(save(&temp, &gif, Mp4, |_, _| panic!()).unwrap(), Gif);
        assert_eq!(std::fs::read(&mp4).unwrap(), b"existing");
        assert_eq!(std::fs::read(&gif).unwrap(), b"save me");
        std::fs::remove_file(gif).unwrap();
        std::fs::remove_file(mp4).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
