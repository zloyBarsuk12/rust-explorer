use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, GetKeyboardState, SendInput, ToUnicodeEx, INPUT, INPUT_0,
    INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, VIRTUAL_KEY, VK_BACK,
    VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LCONTROL, VK_LEFT, VK_LMENU,
    VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN,
    VK_SHIFT, VK_SNAPSHOT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId,
    PostMessageW, PostThreadMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx,
    HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, WH_KEYBOARD_LL, WM_APP, WM_KEYDOWN, WM_KEYUP,
    WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::sys_controls::send_win_space;

pub const WM_APP_TRIGGER_SHOT: u32 = WM_APP + 15;
pub const WM_APP_TRIGGER_FULL_SHOT: u32 = WM_APP + 16;

const CF_UNICODETEXT: u32 = 13;
const HOOK_BURST_GRACE_MS: u64 = 90;
const RECORDING_AUTO_EXPIRE_MS: u64 = 15_000;

static PUNTO_AUTO_ENABLED: AtomicBool = AtomicBool::new(true);
static PUNTO_BUSY: AtomicBool = AtomicBool::new(false);
static PUNTO_RECORDING: AtomicBool = AtomicBool::new(false);
static PUNTO_RECORDING_SINCE_MS: AtomicU64 = AtomicU64::new(0);
static PUNTO_HOOK: AtomicIsize = AtomicIsize::new(0);
static HOOK_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static HOOK_HEARTBEAT_MS: AtomicU64 = AtomicU64::new(0);
static HOOK_PING_SENT_MS: AtomicU64 = AtomicU64::new(0);
static HOOK_LAST_FG: AtomicIsize = AtomicIsize::new(0);
static HOOK_CTRL_DOWN_MS: AtomicU64 = AtomicU64::new(0);
static HOOK_ALT_DOWN_MS: AtomicU64 = AtomicU64::new(0);
static HOOK_SHIFT_DOWN_MS: AtomicU64 = AtomicU64::new(0);
static LAST_SHOT_HOOK_MS: AtomicU64 = AtomicU64::new(0);
static SWALLOW_UP_VK: AtomicU32 = AtomicU32::new(0);
const WM_HOOK_PING: u32 = WM_APP + 98;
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
    if recording {
        let now = unsafe { GetTickCount64() };
        PUNTO_RECORDING_SINCE_MS.store(now.max(1), Ordering::Relaxed);
        PUNTO_RECORDING.store(true, Ordering::Relaxed);
    } else {
        PUNTO_RECORDING.store(false, Ordering::Relaxed);
        PUNTO_RECORDING_SINCE_MS.store(0, Ordering::Relaxed);
    }
}

/// Returns `true` if `WH_KEYBOARD_LL` already intercepted and dispatched a screenshot hotkey
/// within the last `280ms`, allowing `WM_HOTKEY` to stay active as a UIPI/unhook fallback
/// without ever double-triggering on the same keypress.
pub fn shot_hook_fired_recently() -> bool {
    let last = LAST_SHOT_HOOK_MS.load(Ordering::Relaxed);
    if last == 0 {
        return false;
    }
    let now = unsafe { GetTickCount64() };
    now.saturating_sub(last) < 280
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
            let now = GetTickCount64();
            HOOK_HEARTBEAT_MS.store(now, Ordering::Relaxed);
            HOOK_PING_SENT_MS.store(0, Ordering::Relaxed);
            let mut hhook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(punto_ll_proc), None, 0)
                .unwrap_or_default();
            PUNTO_HOOK.store(hhook.0 as isize, Ordering::SeqCst);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).into() {
                HOOK_HEARTBEAT_MS.store(GetTickCount64(), Ordering::Relaxed);
                HOOK_PING_SENT_MS.store(0, Ordering::Relaxed);
                if msg.message == WM_HOOK_PING {
                    if hhook.0.is_null() {
                        hhook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(punto_ll_proc), None, 0)
                            .unwrap_or_default();
                        PUNTO_HOOK.store(hhook.0 as isize, Ordering::SeqCst);
                    }
                    continue;
                }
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
        return;
    }
    let now = unsafe { GetTickCount64() };
    let ping_sent = HOOK_PING_SENT_MS.load(Ordering::Relaxed);
    let last_hb = HOOK_HEARTBEAT_MS.load(Ordering::Relaxed);
    // If a previous ping went unanswered for > 4s, the hook thread died or stalled — respawn cleanly!
    if ping_sent != 0 && last_hb < ping_sent && now.saturating_sub(ping_sent) > 4000 {
        HOOK_THREAD_ID.store(0, Ordering::SeqCst);
        PUNTO_HOOK.store(0, Ordering::SeqCst);
        HOOK_PING_SENT_MS.store(0, Ordering::Relaxed);
        install_punto_hook();
        return;
    }
    unsafe {
        let msg = if PUNTO_HOOK.load(Ordering::SeqCst) == 0 {
            WM_HOOK_REFRESH
        } else {
            WM_HOOK_PING
        };
        HOOK_PING_SENT_MS.store(now, Ordering::Relaxed);
        if PostThreadMessageW(tid, msg, WPARAM(0), LPARAM(0)).is_err() {
            HOOK_THREAD_ID.store(0, Ordering::SeqCst);
            PUNTO_HOOK.store(0, Ordering::SeqCst);
            HOOK_PING_SENT_MS.store(0, Ordering::Relaxed);
            install_punto_hook();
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

fn clear_all_hook_mod_timestamps() {
    HOOK_CTRL_DOWN_MS.store(0, Ordering::Relaxed);
    HOOK_ALT_DOWN_MS.store(0, Ordering::Relaxed);
    HOOK_SHIFT_DOWN_MS.store(0, Ordering::Relaxed);
}

fn update_hook_modifier_timestamp(vk: u32, is_down: bool, is_up: bool, ev_ms: u64) {
    let ts = if is_down { ev_ms.max(1) } else { 0 };
    if !is_down && !is_up {
        return;
    }
    match vk {
        0x11 | 0xA2 | 0xA3 => HOOK_CTRL_DOWN_MS.store(ts, Ordering::Relaxed),
        0x12 | 0xA4 | 0xA5 => HOOK_ALT_DOWN_MS.store(ts, Ordering::Relaxed),
        0x10 | 0xA0 | 0xA1 => HOOK_SHIFT_DOWN_MS.store(ts, Ordering::Relaxed),
        _ => {}
    }
}

/// Resolves live `(mods_bitmask, ctrl, alt, shift)` by combining physical `GetAsyncKeyState`
/// with independent per-modifier micro-burst timestamps (`<= 90ms`).
/// Prevents lost `WM_KEYUP`s (from `Alt+Tab`, `Alt+Shift`, UAC, or Admin/RDP windows) from ever
/// poisoning subsequent `Ctrl+Q` / `PrtSc` screenshot hotkeys!
fn resolve_live_modifiers(
    async_ctrl: bool,
    async_alt: bool,
    async_shift: bool,
    ev_ms: u64,
    ctrl_down_ms: u64,
    alt_down_ms: u64,
    shift_down_ms: u64,
) -> (u32, bool, bool, bool) {
    let burst_ok = |down_ms: u64| -> bool {
        down_ms != 0 && ev_ms.wrapping_sub(down_ms) <= HOOK_BURST_GRACE_MS
    };
    let ctrl = async_ctrl || burst_ok(ctrl_down_ms);
    let alt = async_alt || burst_ok(alt_down_ms);
    let shift = async_shift || burst_ok(shift_down_ms);
    let mods = (if ctrl { 1 } else { 0 })
        | (if alt { 2 } else { 0 })
        | (if shift { 4 } else { 0 });
    (mods, ctrl, alt, shift)
}

fn is_recording_active() -> bool {
    if !PUNTO_RECORDING.load(Ordering::Relaxed) {
        return false;
    }
    let since = PUNTO_RECORDING_SINCE_MS.load(Ordering::Relaxed);
    if since != 0 {
        let now = unsafe { GetTickCount64() };
        if now.saturating_sub(since) > RECORDING_AUTO_EXPIRE_MS {
            PUNTO_RECORDING.store(false, Ordering::Relaxed);
            PUNTO_RECORDING_SINCE_MS.store(0, Ordering::Relaxed);
            return false;
        }
    }
    true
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
            let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
            let ev_ms = (kb.time as u64).max(1);

            update_hook_modifier_timestamp(kb.vkCode, is_down, is_up, ev_ms);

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

            if is_down && !is_recording_active() {
                // ZERO-SYSCALL FAST PATH FOR GAMES & NORMAL TYPING:
                // Check atomic hotkey virtual keys & Punto auto-switch flag BEFORE calling
                // GetForegroundWindow() or 11x GetAsyncKeyState() on every WASD keypress!
                let vk_u32 = kb.vkCode;
                let s_vk = SHOT_HK_VK.load(Ordering::Relaxed);
                let l_vk = LAYOUT_HK_VK.load(Ordering::Relaxed);
                let p_vk = if PUNTO_HK_NATIVE.load(Ordering::Relaxed) {
                    0
                } else {
                    PUNTO_HK_VK.load(Ordering::Relaxed)
                };
                let is_hotkey_candidate = vk_u32 == VK_SNAPSHOT.0 as u32
                    || (s_vk != 0 && vk_u32 == s_vk)
                    || (l_vk != 0 && vk_u32 == l_vk)
                    || (p_vk != 0 && vk_u32 == p_vk);
                let auto_typing_active = PUNTO_AUTO_ENABLED.load(Ordering::Relaxed)
                    && !crate::sys_controls::is_fullscreen_game_active();

                if !is_hotkey_candidate && !auto_typing_active {
                    return CallNextHookEx(None, code, wparam, lparam);
                }

                let fg_now = GetForegroundWindow().0 as isize;
                let prev_fg = HOOK_LAST_FG.swap(fg_now, Ordering::Relaxed);
                if prev_fg != 0 && prev_fg != fg_now {
                    // Foreground window changed (Alt+Tab, UAC, RDP switch) -> drop any cached hook down-times!
                    clear_all_hook_mod_timestamps();
                    update_hook_modifier_timestamp(kb.vkCode, true, false, ev_ms);
                }

                let vk = VIRTUAL_KEY(kb.vkCode as u16);
                let key_down = |k: VIRTUAL_KEY| (GetAsyncKeyState(k.0 as i32) as u16 & 0x8000) != 0;
                let async_ctrl =
                    key_down(VK_CONTROL) || key_down(VK_LCONTROL) || key_down(VK_RCONTROL);
                let async_alt = key_down(VK_MENU) || key_down(VK_LMENU) || key_down(VK_RMENU);
                let async_shift =
                    key_down(VK_SHIFT) || key_down(VK_LSHIFT) || key_down(VK_RSHIFT);
                let win = key_down(VK_LWIN) || key_down(VK_RWIN);

                let c_ms = HOOK_CTRL_DOWN_MS.load(Ordering::Relaxed);
                let a_ms = HOOK_ALT_DOWN_MS.load(Ordering::Relaxed);
                let s_ms = HOOK_SHIFT_DOWN_MS.load(Ordering::Relaxed);
                if !async_ctrl && c_ms != 0 && ev_ms.wrapping_sub(c_ms) > HOOK_BURST_GRACE_MS {
                    HOOK_CTRL_DOWN_MS.store(0, Ordering::Relaxed);
                }
                if !async_alt && a_ms != 0 && ev_ms.wrapping_sub(a_ms) > HOOK_BURST_GRACE_MS {
                    HOOK_ALT_DOWN_MS.store(0, Ordering::Relaxed);
                }
                if !async_shift && s_ms != 0 && ev_ms.wrapping_sub(s_ms) > HOOK_BURST_GRACE_MS {
                    HOOK_SHIFT_DOWN_MS.store(0, Ordering::Relaxed);
                }

                let (cur_mods, ctrl, alt, shift) = resolve_live_modifiers(
                    async_ctrl,
                    async_alt,
                    async_shift,
                    ev_ms,
                    HOOK_CTRL_DOWN_MS.load(Ordering::Relaxed),
                    HOOK_ALT_DOWN_MS.load(Ordering::Relaxed),
                    HOOK_SHIFT_DOWN_MS.load(Ordering::Relaxed),
                );

                // 1. Screenshot hotkeys ALWAYS run in WH_KEYBOARD_LL (even if RegisterHotKey also succeeded!)
                //    so Windows 11 Snipping Tool / OneDrive / Yandex Disk / games / browser grabs can NEVER
                //    steal PrintScreen or custom chords like Ctrl+Q!
                if !win {
                    let s_mods = SHOT_HK_MODS.load(Ordering::Relaxed);
                    let custom_match = s_vk != 0 && kb.vkCode == s_vk && cur_mods == s_mods;
                    let prtsc_region = kb.vkCode == VK_SNAPSHOT.0 as u32 && cur_mods == 0;
                    let prtsc_full = kb.vkCode == VK_SNAPSHOT.0 as u32 && cur_mods == 1 && !custom_match;

                    if custom_match || prtsc_region || prtsc_full {
                        let target = SHOT_TARGET_HWND.load(Ordering::Relaxed);
                        if target != 0 {
                            SWALLOW_UP_VK.store(kb.vkCode, Ordering::Relaxed);
                            if alt {
                                tap_mask_menu();
                            }
                            LAST_SHOT_HOOK_MS.store(GetTickCount64().max(1), Ordering::Relaxed);
                            let trigger_msg = if prtsc_full {
                                WM_APP_TRIGGER_FULL_SHOT
                            } else {
                                WM_APP_TRIGGER_SHOT
                            };
                            let _ = PostMessageW(
                                HWND(target as *mut c_void),
                                trigger_msg,
                                WPARAM(0),
                                LPARAM(0),
                            );
                            return LRESULT(1);
                        }
                    }
                }

                if !PUNTO_BUSY.load(Ordering::Relaxed) {
                    // 2. User-configured custom layout switch hotkey (e.g. CapsLock, F8, Ctrl+Space)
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
                    if p_vk != 0 && !win && kb.vkCode == p_vk && cur_mods == PUNTO_HK_MODS.load(Ordering::Relaxed) {
                        SWALLOW_UP_VK.store(kb.vkCode, Ordering::Relaxed);
                        if alt {
                            tap_mask_menu();
                        }
                        trigger_convert_selection_or_word();
                        return LRESULT(1);
                    }

                    if !auto_typing_active {
                        return CallNextHookEx(None, code, wparam, lparam);
                    }

                    let fg = fg_now;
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

    #[test]
    fn stale_alt_tab_or_shift_never_poisons_ctrl_q_or_prtsc_hotkeys() {
        // User pressed Alt+Tab at t=1000ms (Alt key-up eaten by Windows switcher),
        // then pressed Ctrl+Q at t=1400ms: stale Alt (>90ms) MUST be ignored -> mods == 1 (Ctrl only)!
        let (mods_ctrl_q, ctrl, alt, shift) =
            resolve_live_modifiers(true, false, false, 1400, 1390, 1000, 950);
        assert_eq!(mods_ctrl_q, 1);
        assert!(ctrl && !alt && !shift);

        // User pressed Alt+Shift layout switch at t=2000ms, then bare PrtSc at t=2200ms -> mods == 0!
        let (mods_prtsc, _, _, _) =
            resolve_live_modifiers(false, false, false, 2200, 0, 2000, 2005);
        assert_eq!(mods_prtsc, 0);

        // Ultra-fast 35ms synthetic RDP burst (Ctrl down at t=3000ms, Q down at t=3035ms before GetAsyncKeyState latches) -> mods == 1!
        let (mods_rdp_burst, _, _, _) =
            resolve_live_modifiers(false, false, false, 3035, 3000, 0, 0);
        assert_eq!(mods_rdp_burst, 1);
    }
}
