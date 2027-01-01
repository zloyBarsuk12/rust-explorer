use super::*;
use ftp::{add, text};
const PROFILE: i32 = 110;
const KIND: i32 = 111;
const NAME: i32 = 112;
const LETTER: i32 = 113;
const AUTO: i32 = 114;
const READONLY: i32 = 115;
const CACHE: i32 = 116;
const UP: i32 = 117;
const DOWN: i32 = 118;
const HELP: i32 = 119;
const STATUS: i32 = 120;
const REMOVE: i32 = 121;
const FORGET: i32 = 122;
const ADV: i32 = 123;
const SAVE: i32 = 124;
struct Form {
    saved: Vec<(PathBuf, Profile)>,
    index: usize,
    value: Option<Profile>,
    advanced: bool,
}
fn template() -> Vec<u32> {
    let mut w = vec![0x08c0u16, 0x80c8, 0, 0, 0, 0, 0, 358, 308, 0, 0];
    w.extend(
        "Rust Cloud   ·   Rust Explorer"
            .encode_utf16()
            .chain([0, 10]),
    );
    w.extend("Segoe UI".encode_utf16().chain([0]));
    let mut item =
        |cls: u16, id: i32, title: &str, style: u32, x: u16, y: u16, width: u16, height: u16| {
            if w.len() % 2 == 1 {
                w.push(0)
            }
            w[4] += 1;
            let s = 0x50000000 | style;
            w.extend([
                s as u16,
                (s >> 16) as u16,
                0,
                0,
                x,
                y,
                width,
                height,
                id as u16,
                0xffff,
                cls,
            ]);
            w.extend(title.encode_utf16().chain([0, 0]));
        };
    let (label, edit, button, combo) = (0x82, 0x81, 0x80, 0x85);
    let (input, list, check) = (0x00810080, 0x00210003, 0x10003);
    item(
        label,
        -1,
        t("Облачные диски", "Cloud drives"),
        0,
        12,
        10,
        218,
        12,
    );
    item(combo, PROFILE, "", list, 12, 24, 237, 135);
    item(
        button,
        STATUS,
        t("Состояние", "Status"),
        0x10000,
        256,
        23,
        90,
        18,
    );
    item(
        label,
        -1,
        t("Облачный сервис", "Cloud provider"),
        0,
        12,
        51,
        140,
        11,
    );
    item(
        label,
        -1,
        t("Название диска", "Drive name"),
        0,
        158,
        51,
        120,
        11,
    );
    item(label, -1, t("Буква", "Letter"), 0, 293, 51, 50, 11);
    item(combo, KIND, "", list, 12, 65, 138, 178);
    item(edit, NAME, "", input, 158, 65, 127, 16);
    item(combo, LETTER, "", list, 293, 65, 53, 140);
    item(label, HELP, "", 0, 12, 90, 334, 30);
    item(
        button,
        ADV,
        t("Расширенная настройка в rclone", "Advanced setup in rclone"),
        check,
        12,
        121,
        334,
        14,
    );
    item(
        button,
        AUTO,
        t(
            "Подключать при запуске Rust Explorer",
            "Connect when Rust Explorer starts",
        ),
        check,
        12,
        139,
        334,
        14,
    );
    item(
        button,
        READONLY,
        t("Только чтение", "Read only"),
        check,
        12,
        157,
        334,
        14,
    );
    item(label, -1, t("Кеш, МиБ", "Cache, MiB"), 0, 12, 182, 97, 11);
    item(
        label,
        -1,
        t("Приём, МиБ/с", "Download, MiB/s"),
        0,
        121,
        182,
        110,
        11,
    );
    item(
        label,
        -1,
        t("Отдача, МиБ/с", "Upload, MiB/s"),
        0,
        240,
        182,
        105,
        11,
    );
    for (id, x) in [(CACHE, 12), (DOWN, 121), (UP, 240)] {
        item(edit, id, "", input | 0x2000, x, 196, 98, 16);
    }
    item(
        label,
        -1,
        t(
            "0 — без ограничения скорости. Кеш на диске используется для записи.",
            "0 means unlimited bandwidth. Disk cache is used for writes.",
        ),
        0,
        12,
        217,
        334,
        24,
    );
    item(
        button,
        REMOVE,
        t("Отключить", "Disconnect"),
        0x10000,
        12,
        244,
        98,
        20,
    );
    item(
        button,
        FORGET,
        t("Забыть профиль", "Forget profile"),
        0x10000,
        121,
        244,
        111,
        20,
    );
    item(
        button,
        SAVE,
        t("Сохранить", "Save"),
        0x10000,
        240,
        244,
        106,
        20,
    );
    item(
        button,
        1,
        t("Подключить", "Connect"),
        0x10001,
        121,
        276,
        111,
        21,
    );
    item(button, 2, t("Закрыть", "Close"), 0x10000, 240, 276, 106, 21);
    if w.len() % 2 == 1 {
        w.push(0)
    }
    w.chunks_exact(2)
        .map(|p| p[0] as u32 | ((p[1] as u32) << 16))
        .collect()
}
unsafe fn msg(h: HWND, s: &str) {
    MessageBoxW(
        h,
        &HSTRING::from(s),
        windows::core::w!("Rust Cloud"),
        MB_OK | MB_ICONINFORMATION,
    );
}
unsafe fn set(h: HWND, id: i32, s: &str) {
    let _ = SetDlgItemTextW(h, id, &HSTRING::from(s));
}
unsafe fn enable(h: HWND, id: i32, yes: bool) {
    if let Ok(ctrl) = GetDlgItem(h, id) {
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(ctrl, yes);
    }
}
unsafe fn sel(h: HWND, id: i32) -> usize {
    SendDlgItemMessageW(h, id, CB_GETCURSEL, WPARAM(0), LPARAM(0)).0 as usize
}
unsafe fn select(h: HWND, id: i32, n: usize) {
    SendDlgItemMessageW(h, id, CB_SETCURSEL, WPARAM(n), LPARAM(0));
}
unsafe fn check(h: HWND, id: i32, v: bool) {
    SendDlgItemMessageW(h, id, BM_SETCHECK, WPARAM(v as usize), LPARAM(0));
}
unsafe fn checked(h: HWND, id: i32) -> bool {
    SendDlgItemMessageW(h, id, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == 1
}
unsafe fn fill(h: HWND, f: &Form) {
    let saved = f.index.checked_sub(1).and_then(|i| f.saved.get(i));
    let p = saved.map(|x| &x.1);
    let live = saved.is_some_and(|(d, p)| current(p.letter).is_some_and(|m| m.dir == *d));
    let k = p
        .and_then(|p| SERVICES.iter().position(|v| v.1 == p.kind))
        .unwrap_or_else(|| sel(h, KIND).min(SERVICES.len() - 1));
    select(h, KIND, k);
    set(h, NAME, p.map_or(SERVICES[k].0, |p| &p.name));
    for (id, v) in [
        (CACHE, p.map_or(1024, |p| p.cache)),
        (DOWN, p.map_or(0, |p| p.down)),
        (UP, p.map_or(0, |p| p.up)),
    ] {
        set(h, id, &v.to_string());
    }
    SendDlgItemMessageW(h, LETTER, CB_RESETCONTENT, WPARAM(0), LPARAM(0));
    let mut n = 0;
    let mut pick = 0;
    for l in ('D'..='Z').rev() {
        if p.is_some_and(|p| p.letter == l) {
            pick = n
        } else if !ftp::free(l) || f.saved.iter().any(|(_, p)| p.letter == l) {
            continue;
        }
        add(h, LETTER, &format!("{l}:"));
        n += 1;
    }
    select(h, LETTER, pick);
    check(h, AUTO, p.is_some_and(|p| p.auto));
    check(h, READONLY, p.is_some_and(|p| p.readonly));
    check(h, ADV, p.is_none() && k >= 6);
    enable(h, KIND, p.is_none());
    enable(h, ADV, p.is_none() && k < 6);
    for id in [NAME, LETTER, CACHE, DOWN, UP, READONLY] {
        enable(h, id, !live)
    }
    enable(h, SAVE, p.is_some());
    enable(h, REMOVE, live);
    enable(h, FORGET, p.is_some() && !live);
    enable(h, STATUS, live);
    set(
        h,
        1,
        if live {
            t("Открыть", "Open")
        } else {
            t("Подключить", "Connect")
        },
    );
    help(h, live, p.is_some());
}
unsafe fn help(h: HWND, live: bool, saved: bool) {
    set(
        h,
        HELP,
        if live {
            t(
                "Диск подключён. Для изменения параметров сначала отключите его.",
                "Connected. Disconnect before editing drive settings.",
            )
        } else if saved {
            t(
                "Сохранённый профиль. Учётные данные защищены Windows.",
                "Saved profile. Credentials protected by Windows.",
            )
        } else if checked(h, ADV) {
            t("В мастере rclone выберите n, имя cloud и указанный сервис. После настройки нажмите q.","In rclone choose n, enter cloud and select this provider. Finish with q.")
        } else {
            t("Вход в браузере после нажатия «Подключить». Для другого типа аккаунта используйте расширенную настройку.","Connect opens browser sign-in. Use advanced setup for other account types.")
        },
    );
}
unsafe extern "system" fn proc(h: HWND, wm: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if wm == WM_INITDIALOG {
        SetWindowLongPtrW(h, GWLP_USERDATA, lp.0);
        let f = &*(lp.0 as *const Form);
        add(
            h,
            PROFILE,
            t("+ Добавить облачный диск", "+ Add cloud drive"),
        );
        for (dir, p) in &f.saved {
            let status = if current(p.letter).is_some_and(|m| m.dir == *dir) {
                t("подключён", "online")
            } else {
                t("отключён", "offline")
            };
            add(
                h,
                PROFILE,
                &format!("{}:  {}   ·   {}", p.letter, p.name, status),
            );
        }
        for &(name, _) in SERVICES {
            add(h, KIND, name);
        }
        select(h, KIND, 0);
        select(h, PROFILE, f.index);
        SendDlgItemMessageW(h, NAME, 0xc5, WPARAM(32), LPARAM(0));
        fill(h, f);
        return 1;
    }
    if wm == WM_CLOSE {
        let _ = EndDialog(h, 0);
        return 1;
    }
    if wm != WM_COMMAND {
        return 0;
    }
    let id = wp.0 as u16 as i32;
    if id == 2 {
        let _ = EndDialog(h, 0);
        return 1;
    }
    if !matches!(
        id,
        PROFILE | KIND | ADV | STATUS | REMOVE | FORGET | SAVE | 1
    ) {
        return 0;
    }
    let ptr = GetWindowLongPtrW(h, GWLP_USERDATA) as *mut Form;
    if ptr.is_null() {
        return 0;
    }
    if matches!(id, PROFILE | KIND) {
        if wp.0 >> 16 == CBN_SELCHANGE as usize {
            (*ptr).index = sel(h, PROFILE);
            fill(h, &*ptr);
        }
        return 1;
    }
    if id == ADV {
        help(h, false, false);
        return 1;
    }
    if id == 1 || id == SAVE {
        let Some(&(_, kind)) = SERVICES.get(sel(h, KIND)) else {
            return 1;
        };
        let remote = (*ptr)
            .index
            .checked_sub(1)
            .and_then(|i| (&(*ptr).saved).get(i))
            .map(|(_, p)| p.remote.clone())
            .unwrap_or("cloud".into());
        let p = Profile {
            letter: text(h, LETTER).chars().next().unwrap_or('?'),
            name: text(h, NAME).trim().to_owned(),
            kind: kind.into(),
            remote,
            auto: checked(h, AUTO),
            readonly: checked(h, READONLY),
            up: text(h, UP).parse().unwrap_or(u32::MAX),
            down: text(h, DOWN).parse().unwrap_or(u32::MAX),
            cache: text(h, CACHE).parse().unwrap_or_default(),
        };
        if let Err(e) = p.validate() {
            msg(h, &e);
            return 1;
        }
        (*ptr).value = Some(p);
        (*ptr).advanced = checked(h, ADV);
    }
    let _ = EndDialog(h, id as isize);
    1
}
fn status(m: &Mounted) -> Result<String> {
    m.s.check()?;
    let v = m.s.rc("vfs/stats")?;
    let core = m.s.rc("core/stats")?;
    let d = &v["diskCache"];
    Ok(format!("{} ({})\n\n{}  {}     ·     {}  {}\n{}  {}     ·     {}  {}\n{}  {:.1} MiB\n{}  {:.1} MiB/s",
        m.p.name,m.p.letter,t("В очереди","Queued"),d["uploadsQueued"],t("Загрузка","Uploading"),d["uploadsInProgress"],
        t("Ошибки","Errors"),d["erroredFiles"],t("Передачи","Transfers"),core["transferring"].as_array().map_or(0,Vec::len),
        t("Кеш","Cache"),d["bytesUsed"].as_u64().unwrap_or(0) as f64/1048576.,
        t("Скорость","Speed"),core["speed"].as_f64().unwrap_or(0.)/1048576.))
}
fn manage(h: HWND) -> Result<Reply> {
    let base = base()?;
    ftp::tool()?;
    driver()?;
    fs::create_dir_all(&base).map_err(err)?;
    let mut f = Form {
        saved: profiles(&base),
        index: 0,
        value: None,
        advanced: false,
    };
    if !f.saved.is_empty() {
        f.index = 1
    }
    let tpl = template();
    loop {
        let id = unsafe {
            DialogBoxIndirectParamW(
                None,
                tpl.as_ptr().cast(),
                h,
                Some(proc),
                LPARAM(std::ptr::addr_of_mut!(f) as isize),
            )
        };
        if id <= 0 || id == 2 {
            return Ok(Reply::Cancel);
        }
        let _lock = BUSY.lock().map_err(err)?;
        let saved = f.index.checked_sub(1).and_then(|i| f.saved.get(i));
        if let Some((dir, p)) = saved {
            if let Some(m) = current(p.letter).filter(|m| m.dir == *dir) {
                match id as i32 {
                    REMOVE => return Ok(Reply::CloudDetach(p.letter)),
                    STATUS => {
                        unsafe { msg(h, &status(&m)?) }
                        continue;
                    }
                    SAVE => {
                        let mut p = p.clone();
                        p.auto = f.value.as_ref().is_some_and(|v| v.auto);
                        p.save(dir)?;
                        return Ok(Reply::Cancel);
                    }
                    _ => {
                        m.s.check()?;
                        return Ok(Reply::Open(root(p.letter)));
                    }
                }
            }
            if id == FORGET as isize {
                if !clean_cache(dir) {
                    return Err(t(
                        "В кеше остались несохранённые данные",
                        "Pending data in cache",
                    )
                    .into());
                }
                if unsafe {
                    MessageBoxW(
                        h,
                        &HSTRING::from(format!(
                            "{} «{}»?",
                            t(
                                "Удалить локальный профиль и его ключ",
                                "Remove local profile and key"
                            ),
                            p.name
                        )),
                        windows::core::w!("Rust Cloud"),
                        MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
                    )
                } == IDYES
                {
                    fs::remove_file(dir.join("key.bin")).map_err(err)?;
                    for name in ["drive.json", "cloud.conf", "cloud.conf.old", "session.bin"] {
                        let _ = fs::remove_file(dir.join(name));
                    }
                }
                return Ok(Reply::Cancel);
            }
        }
        let Some(mut p) = f.value.take() else {
            return Ok(Reply::Cancel);
        };
        if !ftp::free(p.letter)
            || f.saved
                .iter()
                .any(|(d, old)| old.letter == p.letter && saved.is_none_or(|(dir, _)| d != dir))
        {
            unsafe {
                msg(
                    h,
                    t(
                        "Выберите свободную букву, не занятую другим профилем.",
                        "Choose an unused drive letter not assigned to another profile.",
                    ),
                )
            }
            continue;
        }
        let dir = if let Some((dir, _)) = saved {
            dir.clone()
        } else {
            if f.advanced {
                let instructions = format!(
                    "{}\n\n1. n  →  cloud\n2. {}  ({})\n3. {}\n4. q",
                    t(
                        "В отдельном окне rclone создайте одно подключение",
                        "In rclone create one remote"
                    ),
                    t("Выберите сервис", "Choose service"),
                    p.kind,
                    t(
                        "Авторизуйтесь и подтвердите настройки",
                        "Sign in and confirm settings"
                    )
                );
                if unsafe {
                    MessageBoxW(
                        h,
                        &HSTRING::from(instructions),
                        windows::core::w!("Rust Cloud"),
                        MB_OKCANCEL | MB_ICONINFORMATION,
                    )
                } != IDOK
                {
                    return Ok(Reply::Cancel);
                }
            }
            let dir = base.join(secret()?);
            init(&dir)?;
            if let Err(e) = authorize(&dir, &mut p, f.advanced) {
                for file in ["key.bin", "cloud.conf", "cloud.conf.old"] {
                    let _ = fs::remove_file(dir.join(file));
                }
                let _ = fs::remove_dir(&dir);
                return Err(e);
            }
            dir
        };
        p.save(&dir)?;
        if id == SAVE as isize {
            return Ok(Reply::Cancel);
        }
        return mount(&dir, &p).map(Reply::Mounted);
    }
}
#[test]
#[ignore = "native Windows dialog"]
fn cloud_controls() {
    unsafe {
        let mut f = Form {
            index: 0,
            saved: Vec::new(),
            value: None,
            advanced: false,
        };
        let tpl = template();
        let h = CreateDialogIndirectParamW(
            None,
            tpl.as_ptr().cast(),
            None,
            Some(proc),
            LPARAM(std::ptr::addr_of_mut!(f) as isize),
        )
        .unwrap();
        assert_eq!(text(h, NAME), "Google Drive");
        assert_eq!(text(h, CACHE), "1024");
        assert_eq!(text(h, LETTER).len(), 2);
        for (i, (name, _)) in SERVICES.iter().enumerate() {
            select(h, KIND, i);
            SendMessageW(
                h,
                WM_COMMAND,
                WPARAM(KIND as usize | ((CBN_SELCHANGE as usize) << 16)),
                LPARAM(0),
            );
            assert_eq!(text(h, NAME), *name);
            assert_eq!(checked(h, ADV), i >= 6);
        }
        let _ = DestroyWindow(h);
    }
}
pub(in crate::window::network) fn dialog(h: HWND) -> Reply {
    manage(h).unwrap_or_else(|e| {
        unsafe { msg(h, &e) }
        Reply::Cancel
    })
}
