use super::*;
fn profile() -> Profile {
    Profile {
        letter: 'X',
        kind: "memory".into(),
        remote: "cloud".into(),
        name: "Rust Cloud Test".into(),
        auto: false,
        readonly: false,
        cache: 256,
        up: 0,
        down: 0,
    }
}
#[test]
fn validate_and_block_busy() {
    let mut p = profile();
    assert!(p.validate().is_ok());
    p.letter = 'C';
    assert!(p.validate().is_err());
    p.letter = 'X';
    p.remote = "--config".into();
    assert!(p.validate().is_err());
    let mut v = serde_json::json!({"inUse":0,"diskCache":{"uploadsInProgress":0,"uploadsQueued":0,"erroredFiles":0}});
    assert!(idle(&v));
    v["diskCache"]["uploadsQueued"] = 1.into();
    assert!(!idle(&v));
    assert!(!idle(&serde_json::json!({})));
}
#[test]
#[ignore = "local WinFsp and rclone"]
fn cloud_smoke() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("rx-cloud-test-{}", secret()?));
    let mut p = profile();
    p.letter = ('D'..='Z')
        .rev()
        .find(|l| ftp::free(*l))
        .ok_or("no letter")?;
    init(&dir)?;
    authorize(&dir, &mut p, false)?;
    p.save(&dir)?;
    let root = mount(&dir, &p)?;
    let m = current(p.letter).ok_or("not mounted")?;
    struct Guard(Session);
    impl Drop for Guard {
        fn drop(&mut self) {
            if self.0.check().is_ok() {
                let _ = self.0.rc("core/quit");
            }
        }
    }
    let _g = Guard(m.s.clone());
    println!("Mounted {:?} PID {}", root, m.s.pid);
    let drives = crate::listing::scan_drives();
    let listed = drives
        .iter()
        .find(|d| d.path == root)
        .ok_or("cloud drive not listed")?;
    assert_eq!(listed.detach, Some(crate::listing::Detach::Cloud));
    assert_eq!(listed.volume_name, p.name);
    let mut unauth = tool()?;
    unauth.args(["--config=", "rc", "--rc-addr", &m.s.address(), "core/pid"]);
    assert!(run(&mut unauth, 5).is_err());
    let path = root.join("Проверка Rust Cloud.txt");
    let bytes = secret()?;
    let mut f = fs::File::create(&path).map_err(err)?;
    f.write_all(bytes.as_bytes()).map_err(err)?;
    f.flush().map_err(err)?;
    assert!(!clean_cache(&dir));
    assert!(disconnect(p.letter).is_err());
    drop(f);
    let stats = m.s.rc("vfs/stats")?;
    println!("pending {}", stats["diskCache"]["uploadsQueued"]);
    assert!(!idle(&stats));
    sleep(Duration::from_secs(5));
    assert_eq!(fs::read_to_string(&path).map_err(err)?, bytes);
    LIVE.lock().unwrap().clear();
    restore(&dir, &p)?;
    println!(
        "idle {} clean {}",
        idle(&m.s.rc("vfs/stats")?),
        clean_cache(&dir)
    );
    unsafe {
        use windows::Win32::System::{ProcessStatus::*, Threading::*};
        let h = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, m.s.pid)
            .map_err(err)?;
        let mut mem = PROCESS_MEMORY_COUNTERS_EX2::default();
        GetProcessMemoryInfo(
            h,
            (&mut mem as *mut PROCESS_MEMORY_COUNTERS_EX2).cast(),
            std::mem::size_of_val(&mem) as u32,
        )
        .map_err(err)?;
        println!(
            "WS {} private WS {}",
            mem.WorkingSetSize, mem.PrivateWorkingSetSize
        );
        let _ = CloseHandle(h);
    }
    let src = dir.join("Тест-перенос.txt");
    fs::write(&src, &bytes).map_err(err)?;
    let report =
        crate::ops::copy_or_move_paths_with_progress(std::slice::from_ref(&src), &root, true, None);
    println!("move {} {:?}", report.completed, report.first_error);
    assert_eq!(report.completed, 1);
    assert!(!src.exists());
    assert_eq!(
        fs::read_to_string(root.join("Тест-перенос.txt")).map_err(err)?,
        bytes
    );
    disconnect(p.letter)?;
    assert!(ftp::free(p.letter));
    p.readonly = true;
    p.auto = true;
    restore(&dir, &p)?;
    let ro = current(p.letter).ok_or("restore")?;
    let _guard = Guard(ro.s);
    assert!(fs::write(root.join("readonly.txt"), "test").is_err());
    disconnect(p.letter)?;
    fs::remove_dir_all(dir).map_err(err)?;
    Ok(())
}
