use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, GetKeyboardState, SendInput, ToUnicodeEx, INPUT, INPUT_0,
    INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, VIRTUAL_KEY, VK_BACK,
    VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_LWIN, VK_MENU,
    VK_RETURN, VK_RIGHT, VK_RWIN, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId,
    PostMessageW, PostThreadMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx,
    HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, WH_KEYBOARD_LL, WM_APP, WM_KEYDOWN, WM_KEYUP,
    WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::sys_controls::send_win_space;

pub const WM_APP_TRIGGER_SHOT: u32 = WM_APP + 15;

const CF_UNICODETEXT: u32 = 13;

static PUNTO_AUTO_ENABLED: AtomicBool = AtomicBool::new(true);
static PUNTO_BUSY: AtomicBool = AtomicBool::new(false);
static PUNTO_RECORDING: AtomicBool = AtomicBool::new(false);
static PUNTO_HOOK: AtomicIsize = AtomicIsize::new(0);
static HOOK_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static HOOK_MOD_BITS: AtomicU32 = AtomicU32::new(0);
static HOOK_MOD_TIME: AtomicU64 = AtomicU64::new(0);
static SWALLOW_UP_VK: AtomicU32 = AtomicU32::new(0);
const WM_HOOK_REFRESH: u32 = WM_APP + 99;
static LAYOUT_HK_MODS: AtomicU32 = AtomicU32::new(0);
static LAYOUT_HK_VK: AtomicU32 = AtomicU32::new(0);
static PUNTO_HK_MODS: AtomicU32 = AtomicU32::new(0);
static PUNTO_HK_VK: AtomicU32 = AtomicU32::new(0x13); // VK_PAUSE
static PUNTO_HK_NATIVE: AtomicBool = AtomicBool::new(false);
static SHOT_HK_MODS: AtomicU32 = AtomicU32::new(0);
static SHOT_HK_VK: AtomicU32 = AtomicU32::new(0x2C); // VK_SNAPSHOT (PrintScreen)
static SHOT_HK_NATIVE: AtomicBool = AtomicBool::new(false);
static SHOT_TARGET_HWND: AtomicIsize = AtomicIsize::new(0);

pub fn set_custom_hotkeys(
    main_hwnd: HWND,
    layout_mods: u32,
    layout_vk: u32,
    punto_mods: u32,
    punto_vk: u32,
    punto_native: bool,
    shot_mods: u32,
    shot_vk: u32,
    shot_native: bool,
) {
    SHOT_TARGET_HWND.store(main_hwnd.0 as isize, Ordering::Relaxed);
    LAYOUT_HK_MODS.store(layout_mods, Ordering::Relaxed);
    LAYOUT_HK_VK.store(layout_vk, Ordering::Relaxed);
    PUNTO_HK_MODS.store(punto_mods, Ordering::Relaxed);
    PUNTO_HK_VK.store(punto_vk, Ordering::Relaxed);
    PUNTO_HK_NATIVE.store(punto_native, Ordering::Relaxed);
    SHOT_HK_MODS.store(shot_mods, Ordering::Relaxed);
    SHOT_HK_VK.store(shot_vk, Ordering::Relaxed);
    SHOT_HK_NATIVE.store(shot_native, Ordering::Relaxed);
}

pub fn set_hotkey_recording(recording: bool) {
    PUNTO_RECORDING.store(recording, Ordering::Relaxed);
}

struct HookWordBuf {
    fg_hwnd: isize,
    chars: Vec<char>,
}

static WORD_BUF: Mutex<HookWordBuf> = Mutex::new(HookWordBuf {
    fg_hwnd: 0,
    chars: Vec::new(),
});

pub fn set_punto_auto_enabled(enabled: bool) {
    PUNTO_AUTO_ENABLED.store(enabled, Ordering::Relaxed);
    if !enabled {
        if let Ok(mut buf) = WORD_BUF.lock() {
            buf.chars.clear();
        }
    }
}

/// Installs `WH_KEYBOARD_LL` on a dedicated zero-work message-pump thread so main-window I/O,
/// GDI capture, or disk queries can NEVER trigger Windows' 300ms `LowLevelHooksTimeout` unhook!
pub fn install_punto_hook() {
    if HOOK_THREAD_ID.load(Ordering::SeqCst) != 0 {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("rust-shell-kbd-hook".to_string())
        .spawn(|| unsafe {
            let tid = GetCurrentThreadId();
            HOOK_THREAD_ID.store(tid, Ordering::SeqCst);
            let mut hhook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(punto_ll_proc), None, 0)
                .unwrap_or_default();
            PUNTO_HOOK.store(hhook.0 as isize, Ordering::SeqCst);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).into() {
                if msg.message == WM_HOOK_REFRESH {
                    if !hhook.0.is_null() {
                        let _ = UnhookWindowsHookEx(hhook);
                    }
                    hhook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(punto_ll_proc), None, 0)
                        .unwrap_or_default();
                    PUNTO_HOOK.store(hhook.0 as isize, Ordering::SeqCst);
                    continue;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            if !hhook.0.is_null() {
                let _ = UnhookWindowsHookEx(hhook);
            }
            PUNTO_HOOK.store(0, Ordering::SeqCst);
            HOOK_THREAD_ID.store(0, Ordering::SeqCst);
        });
}

/// Refreshes the low-level keyboard hook on its dedicated thread (recovers cleanly after UAC
/// secure-desktop transitions, Win+L lock screen, or RDP session reconnects).
pub fn ensure_punto_hook_alive() {
    let tid = HOOK_THREAD_ID.load(Ordering::SeqCst);
    if tid == 0 {
        install_punto_hook();
    } else if PUNTO_HOOK.load(Ordering::SeqCst) == 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_HOOK_REFRESH, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn refresh_punto_hook() {
    let tid = HOOK_THREAD_ID.load(Ordering::SeqCst);
    if tid == 0 {
        install_punto_hook();
    } else {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_HOOK_REFRESH, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn uninstall_punto_hook() {
    let tid = HOOK_THREAD_ID.swap(0, Ordering::SeqCst);
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        std::thread::sleep(Duration::from_millis(15));
    } else {
        let raw = PUNTO_HOOK.swap(0, Ordering::SeqCst);
        if raw != 0 {
            unsafe {
                let _ = UnhookWindowsHookEx(HHOOK(raw as *mut c_void));
            }
        }
    }
}

// ---------------- RU <-> EN QWERTY / ЙЦУКЕН CONVERSION ----------------

const EN_CHARS: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,./`QWERTYUIOP{}ASDFGHJKL:\"ZXCVBNM<>?~";
const RU_CHARS: &str = "йцукенгшщзхъфывапролджэячсмитьбю.ёЙЦУКЕНГШЩЗХЪФЫВАПРОЛДЖЭЯЧСМИТЬБЮ,Ё";

fn map_char(c: char, from: &str, to: &str) -> char {
    if let Some(idx) = from.chars().position(|fc| fc == c) {
        to.chars().nth(idx).unwrap_or(c)
    } else {
        c
    }
}

pub fn en_to_ru(s: &str) -> String {
    s.chars().map(|c| map_char(c, EN_CHARS, RU_CHARS)).collect()
}

pub fn ru_to_en(s: &str) -> String {
    s.chars().map(|c| map_char(c, RU_CHARS, EN_CHARS)).collect()
}

/// Automatically detects direction (Cyrillic -> Latin or Latin -> Cyrillic) and converts text.
pub fn convert_layout_smart(s: &str) -> String {
    let mut ru_cnt = 0usize;
    let mut en_cnt = 0usize;
    for c in s.chars() {
        if ('а'..='я').contains(&c) || ('А'..='Я').contains(&c) || c == 'ё' || c == 'Ё' {
            ru_cnt += 1;
        } else if c.is_ascii_alphabetic() {
            en_cnt += 1;
        }
    }
    if ru_cnt > en_cnt {
        ru_to_en(s)
    } else {
        en_to_ru(s)
    }
}

fn has_ru_vowel(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c.to_lowercase().next().unwrap_or(c),
            'а' | 'е' | 'ё' | 'и' | 'о' | 'у' | 'ы' | 'э' | 'ю' | 'я'
        )
    })
}

fn has_en_vowel(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c.to_ascii_lowercase(),
            'a' | 'e' | 'i' | 'o' | 'u' | 'y'
        )
    })
}

/// High-precision heuristic detector to prevent false positives on real English/Russian words.
pub fn should_auto_switch(word: &str) -> Option<String> {
    let char_count = word.chars().count();
    if !(3..=28).contains(&char_count) {
        return None;
    }
    // Skip URLs, paths, emails, numbers, snake_case identifiers
    if word.chars().any(|c| {
        c.is_ascii_digit() || matches!(c, '/' | '\\' | '@' | '_' | ':' | '=' | '+' | '*' | '#')
    }) {
        return None;
    }

    let mut ru_cnt = 0usize;
    let mut en_cnt = 0usize;
    for c in word.chars() {
        if ('а'..='я').contains(&c) || ('А'..='Я').contains(&c) || c == 'ё' || c == 'Ё' {
            ru_cnt += 1;
        } else if c.is_ascii_alphabetic() {
            en_cnt += 1;
        }
    }

    // Case 1: Typed Russian in English layout (EN -> RU)
    if en_cnt >= 2 && ru_cnt == 0 {
        let low = word.to_ascii_lowercase();
        let ru_candidate = en_to_ru(word);
        if !has_ru_vowel(&ru_candidate) {
            return None;
        }

        // 1a. Punctuation keys `[ ] ; ' , . \`` that map to Russian letters (х ъ ж э б ю ё)
        // embedded inside or starting a word are dead giveaways of Russian typed in EN layout.
        let has_embedded_ru_punct = low.chars().enumerate().any(|(i, c)| match c {
            '[' | ']' | ';' | '`' => true,
            ',' | '.' => i + 1 < low.len(), // comma/dot NOT at the very end
            '\'' => i == 0 || i + 1 == low.len(),
            _ => false,
        });

        // 1b. Impossible English letter combinations that are super common in Russian-in-EN
        const EN_TO_RU_EXACT: &[&str] = &[
            "xnj", "rfr", "ult", "rnj", "djn", "nfr", "nfv", "nen", "dct", "bkb", "tot", "ytn",
            "tcnm", "tckb", "yj", "dcz", "rjv", "lfq", "pyf", "cgb", "rjl", "ltym", "yflj",
            "vj;yj", "yjdfz", "ghbdtn", "gjrf", "cgfcb,j", "gj;fkeqcnf", "rjytxyj", "xnj,s",
            "rjulf", "njulf", "njkmrj", "crjkmrj", "gjxtve", "gjnjve", "yfghbvth", "ghjcnj",
            "ctqxfc", "pltcm", "nfgj", "ghjuhfvvf", "rjvgm.nth", "hf,jnf", "dhtvz", "xedcndj",
        ];

        const EN_TO_RU_NGRAMS: &[&str] = &[
            "ghb", "ghj", "ghf", "ght", "rfr", "xnj", "plh", "tck", "djn", "njk", "crj", "yfg",
            "rjv", "cgb", "pyf", "gjx", "gjc", "gjl", "gjn", "gjk", "gjv", "gjy", "gjh", "gjd",
            "yfl", "yfh", "yfc", "yfn", "yfr", "yfv", "yfp", "rfh", "rfp", "rfy", "rfk", "rfn",
            "rfl", "rfv", "rfg", "rfx", "lth", "ltk", "ltv", "ltn", "ltc", "ltp", "ltq", "cnh",
            "cnj", "cnf", "cnb", "cne", "cnt", "cny", "cnk", "cnv", "djt", "djg", "djl", "djq",
            "djp", "djc", "djk", "djm", "djy", "djh", "djv", "bpl", "bpv", "bpc", "bpg", "bpr",
            "bpn", "bph", "zdk", "zdy", "zdp", "zdc", "zdn", "zdr", "xfc", "xfn", "xfh", "xfk",
            "xfp", "xfv", "xfy", "xfg", "xfq", "tuj", "nfr", "nfv", "nfk", "nfp", "nfc", "nfn",
            "nfh", "nfg", "nfd", "ytd", "ytp", "ytc", "ytn", "ytk", "ytv", "ytg", "ytr", "yth",
            "dct", "dcg", "dcr", "dcn", "dcl", "dcv", "dcy", "dch", "jly", "jlb", "jlk", "jlv",
            "jlp", "jlc", "jln", "jlr", "jlg", "jld", "rnj", "ult", "rjl", "rjh", "rjc", "rjn",
            "rjg", "bkb", "drk", "dsr", "dsg", "dsc", "dsn", "dsh", "dsk", "dsv", "dsy", "cgf",
            "gfh", "gfk", "gfn", "gfc", "gfl", "gfv", "gfy", "gfg", "dfi", "yfi", "dcv", "gjz",
            "ctq", "plt", "hf,", "rjv", "dht", "xtd", "xedc", "jndt", "dghj", "cj,c", "gjlv",
        ];

        if has_embedded_ru_punct
            || EN_TO_RU_EXACT.contains(&low.as_str())
            || EN_TO_RU_NGRAMS.iter().any(|ng| low.contains(ng))
        {
            return Some(ru_candidate);
        }
    }

    // Case 2: Typed English in Russian layout (RU -> EN)
    if ru_cnt >= 3 && en_cnt == 0 {
        let low = word.to_lowercase();
        let en_candidate = ru_to_en(word);
        if !has_en_vowel(&en_candidate) {
            return None;
        }

        const RU_TO_EN_EXACT: &[&str] = &[
            "руддщ", "цщкдв", "пше", "пшерг,", "кгье", "сфкпщ", "ыуеештпы", "цштвщцы", "зкште",
            "сщтыщду", "штыефдд", "гзвфеу", "вудуеу", "учше", "рудз", "ашду", "ащдвук", "щзут",
            "сдщыу", "ыфму", "сщзн", "зфыеу", "еуые", "ьфшт", "агтс", "куегкт", "екуу", "сщву",
            "знерщт", "тщву", "тзь", "зтзь", "вщслук", "дштгч", "сркщьу", "увпу", "нщгегиу",
            "пщщпду", "еудупкфь", "вшысщкв",
        ];

        const RU_TO_EN_NGRAMS: &[&str] = &[
            "цщк", "рудд", "зкше", "сщты", "штые", "пше", "сфкп", "кгье", "ыуее", "цштв", "ашду",
            "ащдв", "ьлвш", "тзь", "зтзь", "вщцт", "гзвф", "зкщп", "сркщ", "нщге", "пщщп", "еудуп",
            "вшыс", "ьфшд", "сщву", "агтс", "куег", "ыфму", "щзут", "сдщы", "зфые", "сщзн", "еуые",
            "ццц", "реез", "дщсфд", "щкп", "фвьшт", "гыук", "зфыы", "дщпшт", "ыефке", "ыещз",
            "кгт", "игшдв", "вщсл", "знер",
        ];

        if RU_TO_EN_EXACT.contains(&low.as_str())
            || RU_TO_EN_NGRAMS.iter().any(|ng| low.contains(ng))
        {
            return Some(en_candidate);
        }
    }

    None
}

// ---------------- WIN32 KEY INJECTION & CLIPBOARD ----------------

unsafe fn send_vk(vk: VIRTUAL_KEY, up: bool) {
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { Default::default() },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
}

unsafe fn send_combo(mods: &[VIRTUAL_KEY], key: VIRTUAL_KEY) {
    let mut inputs = Vec::with_capacity(mods.len() * 2 + 2);
    for &m in mods {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: m,
                    wScan: 0,
                    dwFlags: Default::default(),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    inputs.push(INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                wScan: 0,
                dwFlags: Default::default(),
                time: 0,
                dwExtraInfo: 0,
            },
        },
    });
    inputs.push(INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                wScan: 0,
                dwFlags: KEYEVENTF_KEYUP,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    });
    for &m in mods.iter().rev() {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: m,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
}

unsafe fn send_backspaces_and_unicode(backspaces: usize, text: &str) {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let mut inputs = Vec::with_capacity(backspaces * 2 + utf16.len() * 2);
    for _ in 0..backspaces {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_BACK,
                    wScan: 0,
                    dwFlags: Default::default(),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_BACK,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    for &code in &utf16 {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: code,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: code,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
}

unsafe fn open_clipboard_retry() -> bool {
    for _ in 0..8 {
        if OpenClipboard(None).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(12));
    }
    false
}

fn get_clipboard_text() -> Option<String> {
    unsafe {
        if !open_clipboard_retry() {
            return None;
        }
        let res = (|| {
            let h = GetClipboardData(CF_UNICODETEXT).ok()?;
            let ptr = GlobalLock(HGLOBAL(h.0 as *mut c_void)) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while *ptr.add(len) != 0 && len < 65536 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            let _ = GlobalUnlock(HGLOBAL(h.0 as *mut c_void));
            Some(s)
        })();
        let _ = CloseClipboard();
        res
    }
}

pub fn copy_text_to_clipboard(text: &str) {
    set_clipboard_text(text);
}

fn set_clipboard_text(text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * 2;
    unsafe {
        if !open_clipboard_retry() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) {
            let dst = GlobalLock(hmem) as *mut u16;
            if !dst.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                let _ = GlobalUnlock(hmem);
                let _ = SetClipboardData(CF_UNICODETEXT, HANDLE(hmem.0));
            }
        }
        let _ = CloseClipboard();
    }
}

fn clear_clipboard() {
    unsafe {
        if open_clipboard_retry() {
            let _ = EmptyClipboard();
            let _ = CloseClipboard();
        }
    }
}

/// Converts currently selected text (or the last word if nothing is selected)
/// between RU and EN keyboard layouts and switches the active Windows keyboard layout.
pub fn trigger_convert_selection_or_word() {
    if PUNTO_BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        // Release any held modifier keys briefly so Ctrl+C / Ctrl+V fire cleanly
        std::thread::sleep(Duration::from_millis(60));
        let prev_clip = get_clipboard_text();
        clear_clipboard();

        unsafe {
            send_vk(VK_MENU, true);
            send_vk(VK_SHIFT, true);
            send_vk(VK_CONTROL, true);
            send_combo(&[VK_CONTROL], VIRTUAL_KEY(b'C' as u16));
        }
        std::thread::sleep(Duration::from_millis(55));

        let mut grabbed = get_clipboard_text().unwrap_or_default();
        if grabbed.is_empty() {
            // Nothing selected -> select last word with Ctrl+Shift+Left and copy
            unsafe {
                send_combo(&[VK_CONTROL, VK_SHIFT], VK_LEFT);
            }
            std::thread::sleep(Duration::from_millis(35));
            unsafe {
                send_combo(&[VK_CONTROL], VIRTUAL_KEY(b'C' as u16));
            }
            std::thread::sleep(Duration::from_millis(55));
            grabbed = get_clipboard_text().unwrap_or_default();
        }

        if !grabbed.is_empty() {
            let converted = convert_layout_smart(&grabbed);
            if converted != grabbed {
                set_clipboard_text(&converted);
                std::thread::sleep(Duration::from_millis(20));
                unsafe {
                    send_combo(&[VK_CONTROL], VIRTUAL_KEY(b'V' as u16));
                }
                std::thread::sleep(Duration::from_millis(45));
                unsafe {
                    send_win_space();
                }
            }
        }

        if let Some(old) = prev_clip {
            std::thread::sleep(Duration::from_millis(120));
            set_clipboard_text(&old);
        }

        if let Ok(mut buf) = WORD_BUF.lock() {
            buf.chars.clear();
        }
        PUNTO_BUSY.store(false, Ordering::SeqCst);
    });
}

// ---------------- LOW-LEVEL KEYBOARD HOOK ----------------

fn modifier_bit_for_vk(vk: u32) -> u32 {
    match vk {
        0x11 | 0xA2 => 1 << 0, // VK_CONTROL / VK_LCONTROL
        0xA3 => 1 << 1,        // VK_RCONTROL
        0x12 | 0xA4 => 1 << 2, // VK_MENU / VK_LMENU
        0xA5 => 1 << 3,        // VK_RMENU
        0x10 | 0xA0 => 1 << 4, // VK_SHIFT / VK_LSHIFT
        0xA1 => 1 << 5,        // VK_RSHIFT
        _ => 0,
    }
}

/// Taps unassigned virtual key `0xE8` so Windows sees a non-menu key between Alt/Win down and up,
/// preventing foreground menu-bar focus or Start Menu popup when swallowing modified chords.
unsafe fn tap_mask_menu() {
    send_vk(VIRTUAL_KEY(0xE8), false);
    send_vk(VIRTUAL_KEY(0xE8), true);
}

unsafe extern "system" fn punto_ll_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let msg = wparam.0 as u32;
        let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        if (kb.flags.0 & LLKHF_INJECTED.0) == 0 {
            let mod_bit = modifier_bit_for_vk(kb.vkCode);
            if mod_bit != 0 {
                if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                    HOOK_MOD_BITS.fetch_or(mod_bit, Ordering::Relaxed);
                    HOOK_MOD_TIME.store(kb.time as u64, Ordering::Relaxed);
                } else if msg == WM_KEYUP || msg == WM_SYSKEYUP {
                    HOOK_MOD_BITS.fetch_and(!mod_bit, Ordering::Relaxed);
                }
            }

            let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
            if is_up && kb.vkCode != 0 {
                // Swallow matching key-up of a captured hotkey so Windows Snipping Tool (PrintScreen up)
                // or app accelerators never fire on release!
                if SWALLOW_UP_VK
                    .compare_exchange(kb.vkCode, 0, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
                {
                    return LRESULT(1);
                }
            }

            let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            if is_down && !PUNTO_RECORDING.load(Ordering::Relaxed) {
                let vk = VIRTUAL_KEY(kb.vkCode as u16);
                let async_ctrl = (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                let async_alt = (GetAsyncKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                let async_shift = (GetAsyncKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
                let win = (GetAsyncKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0
                    || (GetAsyncKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0;

                // Combine GetAsyncKeyState with recent hook-stream modifier tracking (< 2.5s)
                // so fast Ctrl+Q taps and RDP input bursts never miss modifier state!
                let recent_hook =
                    (kb.time as u64).wrapping_sub(HOOK_MOD_TIME.load(Ordering::Relaxed)) < 2500;
                let hbits = if recent_hook {
                    HOOK_MOD_BITS.load(Ordering::Relaxed)
                } else {
                    HOOK_MOD_BITS.store(0, Ordering::Relaxed);
                    0
                };
                let ctrl = async_ctrl || (hbits & 0b00_0011) != 0;
                let alt = async_alt || (hbits & 0b00_1100) != 0;
                let shift = async_shift || (hbits & 0b11_0000) != 0;

                let cur_mods: u32 = (if ctrl { 1 } else { 0 })
                    | (if alt { 2 } else { 0 })
                    | (if shift { 4 } else { 0 });

                // 1. Screenshot region hotkey runs FIRST (never blocked by PUNTO_BUSY!)
                if !SHOT_HK_NATIVE.load(Ordering::Relaxed) {
                    let s_vk = SHOT_HK_VK.load(Ordering::Relaxed);
                    if s_vk != 0 && !win && kb.vkCode == s_vk && cur_mods == SHOT_HK_MODS.load(Ordering::Relaxed) {
                        SWALLOW_UP_VK.store(kb.vkCode, Ordering::Relaxed);
                        if alt {
                            tap_mask_menu();
                        }
                        let target = SHOT_TARGET_HWND.load(Ordering::Relaxed);
                        if target != 0 {
                            let _ = PostMessageW(
                                HWND(target as *mut c_void),
                                WM_APP_TRIGGER_SHOT,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                        return LRESULT(1);
                    }
                }

                if !PUNTO_BUSY.load(Ordering::Relaxed) {
                    // 2. User-configured custom layout switch hotkey (e.g. CapsLock, F8, Ctrl+Space)
                    let l_vk = LAYOUT_HK_VK.load(Ordering::Relaxed);
                    if l_vk != 0 && !win && kb.vkCode == l_vk && cur_mods == LAYOUT_HK_MODS.load(Ordering::Relaxed) {
                        SWALLOW_UP_VK.store(kb.vkCode, Ordering::Relaxed);
                        if alt {
                            tap_mask_menu();
                        }
                        if !PUNTO_BUSY.swap(true, Ordering::SeqCst) {
                            std::thread::spawn(|| {
                                std::thread::sleep(Duration::from_millis(15));
                                unsafe {
                                    send_win_space();
                                }
                                std::thread::sleep(Duration::from_millis(40));
                                PUNTO_BUSY.store(false, Ordering::SeqCst);
                            });
                        }
                        return LRESULT(1);
                    }

                    // 3. User-configured Punto conversion hotkey (fallback if not registered via RegisterHotKey)
                    if !PUNTO_HK_NATIVE.load(Ordering::Relaxed) {
                        let p_vk = PUNTO_HK_VK.load(Ordering::Relaxed);
                        if p_vk != 0 && !win && kb.vkCode == p_vk && cur_mods == PUNTO_HK_MODS.load(Ordering::Relaxed) {
                            SWALLOW_UP_VK.store(kb.vkCode, Ordering::Relaxed);
                            if alt {
                                tap_mask_menu();
                            }
                            trigger_convert_selection_or_word();
                            return LRESULT(1);
                        }
                    }

                    if !PUNTO_AUTO_ENABLED.load(Ordering::Relaxed) {
                        return CallNextHookEx(None, code, wparam, lparam);
                    }

                    let fg = GetForegroundWindow().0 as isize;
                    if let Ok(mut buf) = WORD_BUF.try_lock() {
                        if buf.fg_hwnd != fg {
                            buf.fg_hwnd = fg;
                            buf.chars.clear();
                        }

                        if ctrl || alt || win {
                            buf.chars.clear();
                        } else if vk == VK_BACK {
                            buf.chars.pop();
                        } else if vk == VK_SPACE {
                            if !buf.chars.is_empty() {
                                let word: String = buf.chars.iter().collect();
                                buf.chars.clear();
                                if let Some(converted) = should_auto_switch(&word) {
                                    let del_count = word.chars().count() + 1;
                                    if !PUNTO_BUSY.swap(true, Ordering::SeqCst) {
                                        std::thread::spawn(move || {
                                            std::thread::sleep(Duration::from_millis(20));
                                            let with_space = format!("{} ", converted);
                                            unsafe {
                                                send_backspaces_and_unicode(del_count, &with_space);
                                                std::thread::sleep(Duration::from_millis(20));
                                                send_win_space();
                                            }
                                            std::thread::sleep(Duration::from_millis(35));
                                            PUNTO_BUSY.store(false, Ordering::SeqCst);
                                        });
                                    }
                                }
                            }
                        } else if matches!(
                            vk,
                            VK_RETURN
                                | VK_TAB
                                | VK_ESCAPE
                                | VK_LEFT
                                | VK_RIGHT
                                | VK_UP
                                | VK_DOWN
                                | VK_HOME
                                | VK_END
                                | VK_DELETE
                        ) {
                            buf.chars.clear();
                        } else {
                            let mut ks = [0u8; 256];
                            if GetKeyboardState(&mut ks).is_ok() {
                                if shift {
                                    ks[VK_SHIFT.0 as usize] = 0x80;
                                }
                                let tid = GetWindowThreadProcessId(GetForegroundWindow(), None);
                                let hkl = GetKeyboardLayout(tid);
                                let mut out = [0u16; 4];
                                let n = ToUnicodeEx(kb.vkCode, kb.scanCode, &ks, &mut out, 0, hkl);
                                if n == 1 {
                                    if let Some(ch) = char::from_u32(out[0] as u32) {
                                        if !ch.is_control() && buf.chars.len() < 32 {
                                            buf.chars.push(ch);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_en_to_ru_and_back() {
        assert_eq!(en_to_ru("ghbdtn"), "привет");
        assert_eq!(ru_to_en("привет"), "ghbdtn");
        assert_eq!(en_to_ru("Ghbdtn"), "Привет");
        assert_eq!(ru_to_en("руддщ"), "hello");
    }
}
