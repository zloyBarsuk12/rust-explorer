use super::*;
fn fixture(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rust-explorer-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&dir).unwrap();
    dir
}

#[test]
fn same_name_batch_keeps_both_and_reports_missing() {
    for mv in [true, false] {
        let base = fixture("same");
        for name in ["a", "b", "out"] {
            std::fs::create_dir(base.join(name)).unwrap();
        }
        let paths = ["a", "b"].map(|s| {
            let p = base.join(s).join("same.txt");
            std::fs::write(&p, s).unwrap();
            p
        });
        let dest = base.join("out");
        let r = copy_or_move_paths_with_progress(&paths, &dest, mv, None);
        assert_eq!(
            (r.completed, r.partial_errors),
            (2, 0),
            "{:?}",
            r.first_error
        );
        assert_eq!(std::fs::read(dest.join("same.txt")).unwrap(), b"a");
        assert_eq!(std::fs::read(dest.join("same - копия.txt")).unwrap(), b"b");
        assert!(paths.iter().all(|p| p.exists() != mv));
        let r = copy_or_move_paths_with_progress(
            &[base.join("missing"), dest.join("same.txt")],
            &base,
            mv,
            None,
        );
        assert_eq!((r.completed, r.partial_errors), (1, 1));
        std::fs::remove_dir_all(base).unwrap();
    }
}

#[test]
fn never_replace_racing_destination() {
    let base = fixture("race");
    let src = base.join("a");
    let dst = base.join("b");
    std::fs::write(&src, "1").unwrap();
    std::fs::write(&dst, "2").unwrap();
    assert!(!transfer::rename_exclusive(&src, &dst));
    assert!(transfer::copy(&src, &dst, None, &mut transfer::Journal::default()).is_err());
    assert_eq!(std::fs::read(&dst).unwrap(), b"2");
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn cross_volume_cleanup_never_walks_new_or_changed_files() {
    for mode in ["new", "changed", "dest", "normal"] {
        let base = fixture(mode);
        let s = base.join("src");
        let d = base.join("out");
        std::fs::create_dir(&s).unwrap();
        std::fs::write(s.join("first"), "1").unwrap();
        let mut journal = transfer::Journal::default();
        journal.moving = true;
        let mut errors = 0;
        copy_tree_streaming(&s, &d, 0, None, &mut journal, &mut errors, &mut None).unwrap();
        assert_eq!(errors, 0);
        match mode {
            "new" => std::fs::write(s.join("later"), "2").unwrap(),
            "changed" => std::fs::write(s.join("first"), "new data").unwrap(),
            "dest" => std::fs::write(d.join("first"), "new data").unwrap(),
            _ => {}
        }
        let result = journal.finish(None);
        assert_eq!(result.is_ok(), mode == "normal", "{mode} {result:?}");
        match mode {
            "new" => assert!(s.join("later").exists()),
            "normal" => assert!(!s.exists()),
            _ => assert!(s.join("first").exists()),
        }
        std::fs::remove_dir_all(base).unwrap();
    }
}

#[test]
fn win32_copy_errors_keep_network_codes_and_paths() {
    for code in [5, 53, 64, 67, 112, 121, 1219, 1326] {
        let direct = explain_io_error_ru(&std::io::Error::from_raw_os_error(code));
        let hr = explain_io_error_ru(&std::io::Error::from_raw_os_error(0x80070000u32 as i32 | code));
        assert_eq!(direct, hr);
        assert!(hr.contains(&format!("Windows {code}")));
    }
    let base = fixture("no-dest");
    let source = base.join("фильм.mkv");
    std::fs::write(&source, b"movie").unwrap();
    let dest = base.join("unavailable");
    let rep = copy_or_move_paths_with_progress(std::slice::from_ref(&source), &dest, true, None);
    let error = rep.first_error.unwrap();
    assert!(error.contains("фильм.mkv") && error.contains("unavailable") && error.contains("Windows 3"), "{error}");
    assert_eq!(std::fs::read(&source).unwrap(), b"movie");
    std::fs::remove_dir_all(base).unwrap();
}
