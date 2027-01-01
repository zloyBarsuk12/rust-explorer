use std::path::{Path, PathBuf};

pub(crate) fn save_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("ini.{}.{}.tmp", std::process::id(), id));
    let mut f = std::fs::File::create_new(&tmp)?;
    let result = f.write_all(contents.as_bytes()).and_then(|_| f.sync_all());
    drop(f);
    let result = result.and_then(|_| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

use crate::listing::SortColumn;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BackdropMode {
    Mica = 2,
    Acrylic = 3,
    MicaAlt = 4,
}

impl BackdropMode {
    pub fn next(self) -> Self {
        match self {
            Self::Mica => Self::Acrylic,
            Self::Acrylic => Self::MicaAlt,
            Self::MicaAlt => Self::Mica,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mica => "Mica",
            Self::Acrylic => "Acrylic",
            Self::MicaAlt => "Mica Alt",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mica => "mica",
            Self::Acrylic => "acrylic",
            Self::MicaAlt => "mica_alt",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "mica" => Self::Mica,
            "mica_alt" => Self::MicaAlt,
            _ => Self::Acrylic,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ThemeId {
    CosmicGlass,
    Win11Mica,
    NordFrost,
    ObsidianEmerald,
    FrostedLight,
}

impl ThemeId {
    pub const ALL: [ThemeId; 5] = [
        Self::CosmicGlass,
        Self::Win11Mica,
        Self::NordFrost,
        Self::ObsidianEmerald,
        Self::FrostedLight,
    ];

    pub fn next(self) -> Self {
        match self {
            Self::CosmicGlass => Self::Win11Mica,
            Self::Win11Mica => Self::NordFrost,
            Self::NordFrost => Self::ObsidianEmerald,
            Self::ObsidianEmerald => Self::FrostedLight,
            Self::FrostedLight => Self::CosmicGlass,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::CosmicGlass => "Cosmic Glass",
            Self::Win11Mica => "Win 11 Mica",
            Self::NordFrost => "Nord Frost",
            Self::ObsidianEmerald => "Emerald",
            Self::FrostedLight => "Frosted Day",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::CosmicGlass => "cosmic_glass",
            Self::Win11Mica => "win11_mica",
            Self::NordFrost => "nord_frost",
            Self::ObsidianEmerald => "obsidian_emerald",
            Self::FrostedLight => "frosted_light",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "win11_mica" => Self::Win11Mica,
            "nord_frost" => Self::NordFrost,
            "obsidian_emerald" => Self::ObsidianEmerald,
            "frosted_light" => Self::FrostedLight,
            _ => Self::CosmicGlass,
        }
    }

    pub fn is_light(self) -> bool {
        matches!(self, Self::FrostedLight)
    }

    pub fn swatch_color(self) -> D2D1_COLOR_F {
        match self {
            Self::CosmicGlass => c(0.42, 0.48, 0.96, 1.0),
            Self::Win11Mica => c(0.22, 0.74, 0.97, 1.0),
            Self::NordFrost => c(0.53, 0.75, 0.82, 1.0),
            Self::ObsidianEmerald => c(0.20, 0.83, 0.60, 1.0),
            Self::FrostedLight => c(0.84, 0.91, 0.99, 1.0),
        }
    }

    pub fn palette(self) -> ThemePalette {
        match self {
            Self::CosmicGlass => ThemePalette {
                clear: c(0.08, 0.08, 0.15, 0.42),
                bar: c(0.05, 0.06, 0.11, 0.56),
                sidebar: c(0.06, 0.07, 0.13, 0.40),
                dock: c(0.07, 0.08, 0.14, 0.72),
                card: c(0.10, 0.11, 0.19, 0.94),
                pill: c(1.0, 1.0, 1.0, 0.06),
                border: c(1.0, 1.0, 1.0, 0.11),
                text: c(0.97, 0.98, 1.0, 1.0),
                muted: c(0.68, 0.72, 0.84, 0.88),
                accent: c(0.51, 0.55, 0.98, 1.0),
                accent_soft: c(0.51, 0.55, 0.98, 0.22),
                folder_front: c(0.98, 0.75, 0.16, 1.0),
                folder_back: c(0.88, 0.58, 0.08, 0.92),
                hover: c(1.0, 1.0, 1.0, 0.07),
                danger: c(0.94, 0.27, 0.35, 0.90),
                success: c(0.20, 0.83, 0.60, 1.0),
            },
            Self::Win11Mica => ThemePalette {
                clear: c(0.09, 0.10, 0.13, 0.44),
                bar: c(0.06, 0.07, 0.09, 0.58),
                sidebar: c(0.07, 0.08, 0.11, 0.42),
                dock: c(0.08, 0.09, 0.12, 0.76),
                card: c(0.12, 0.13, 0.17, 0.95),
                pill: c(1.0, 1.0, 1.0, 0.06),
                border: c(1.0, 1.0, 1.0, 0.10),
                text: c(0.95, 0.96, 0.98, 1.0),
                muted: c(0.64, 0.69, 0.76, 0.88),
                accent: c(0.22, 0.74, 0.97, 1.0),
                accent_soft: c(0.22, 0.74, 0.97, 0.20),
                folder_front: c(0.99, 0.78, 0.22, 1.0),
                folder_back: c(0.90, 0.62, 0.10, 0.92),
                hover: c(1.0, 1.0, 1.0, 0.06),
                danger: c(0.94, 0.27, 0.35, 0.90),
                success: c(0.20, 0.83, 0.60, 1.0),
            },
            Self::NordFrost => ThemePalette {
                clear: c(0.15, 0.18, 0.23, 0.48),
                bar: c(0.12, 0.14, 0.18, 0.62),
                sidebar: c(0.13, 0.16, 0.20, 0.45),
                dock: c(0.15, 0.18, 0.23, 0.78),
                card: c(0.18, 0.21, 0.26, 0.95),
                pill: c(0.90, 0.93, 0.96, 0.07),
                border: c(0.85, 0.88, 0.92, 0.13),
                text: c(0.93, 0.94, 0.96, 1.0),
                muted: c(0.68, 0.74, 0.81, 0.88),
                accent: c(0.53, 0.75, 0.82, 1.0),
                accent_soft: c(0.53, 0.75, 0.82, 0.22),
                folder_front: c(0.92, 0.80, 0.55, 1.0),
                folder_back: c(0.80, 0.66, 0.42, 0.92),
                hover: c(0.90, 0.93, 0.96, 0.07),
                danger: c(0.75, 0.38, 0.42, 0.92),
                success: c(0.64, 0.75, 0.55, 1.0),
            },
            Self::ObsidianEmerald => ThemePalette {
                clear: c(0.04, 0.10, 0.08, 0.46),
                bar: c(0.03, 0.07, 0.06, 0.60),
                sidebar: c(0.03, 0.08, 0.07, 0.44),
                dock: c(0.04, 0.09, 0.07, 0.78),
                card: c(0.06, 0.13, 0.10, 0.95),
                pill: c(0.20, 0.83, 0.60, 0.07),
                border: c(0.20, 0.83, 0.60, 0.15),
                text: c(0.93, 0.99, 0.96, 1.0),
                muted: c(0.58, 0.78, 0.70, 0.88),
                accent: c(0.20, 0.83, 0.60, 1.0),
                accent_soft: c(0.20, 0.83, 0.60, 0.20),
                folder_front: c(0.26, 0.86, 0.64, 1.0),
                folder_back: c(0.14, 0.65, 0.48, 0.92),
                hover: c(0.20, 0.83, 0.60, 0.08),
                danger: c(0.94, 0.27, 0.35, 0.90),
                success: c(0.20, 0.83, 0.60, 1.0),
            },
            Self::FrostedLight => ThemePalette {
                clear: c(0.96, 0.97, 0.99, 0.55),
                bar: c(0.94, 0.96, 0.99, 0.70),
                sidebar: c(0.95, 0.97, 0.99, 0.52),
                dock: c(0.96, 0.97, 0.99, 0.80),
                card: c(0.98, 0.99, 1.0, 0.96),
                pill: c(0.06, 0.09, 0.16, 0.05),
                border: c(0.06, 0.09, 0.16, 0.11),
                text: c(0.06, 0.09, 0.16, 1.0),
                muted: c(0.36, 0.42, 0.52, 0.92),
                accent: c(0.01, 0.52, 0.78, 1.0),
                accent_soft: c(0.01, 0.52, 0.78, 0.15),
                folder_front: c(0.96, 0.66, 0.10, 1.0),
                folder_back: c(0.86, 0.54, 0.05, 0.92),
                hover: c(0.06, 0.09, 0.16, 0.06),
                danger: c(0.88, 0.22, 0.30, 0.90),
                success: c(0.05, 0.60, 0.42, 1.0),
            },
        }
    }
}

#[derive(Clone, Copy)]
pub struct ThemePalette {
    pub clear: D2D1_COLOR_F,
    pub bar: D2D1_COLOR_F,
    pub sidebar: D2D1_COLOR_F,
    pub dock: D2D1_COLOR_F,
    pub card: D2D1_COLOR_F,
    pub pill: D2D1_COLOR_F,
    pub border: D2D1_COLOR_F,
    pub text: D2D1_COLOR_F,
    pub muted: D2D1_COLOR_F,
    pub accent: D2D1_COLOR_F,
    pub accent_soft: D2D1_COLOR_F,
    pub folder_front: D2D1_COLOR_F,
    pub folder_back: D2D1_COLOR_F,
    pub hover: D2D1_COLOR_F,
    pub danger: D2D1_COLOR_F,
    pub success: D2D1_COLOR_F,
}

const fn c(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TaskbarStyle {
    FullWidth,
    FloatingDock,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ViewMode {
    List,
    Tiles,
    Grid,
}

impl ViewMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Tiles => "tiles",
            Self::Grid => "grid",
        }
    }

    pub fn label_ru(self) -> &'static str {
        match self {
            Self::List => crate::lang::t("Таблица","List"),
            Self::Tiles => crate::lang::t("Плитка","Tiles"),
            Self::Grid => crate::lang::t("Эскизы","Grid"),
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "tiles" => Self::Tiles,
            "grid" => Self::Grid,
            _ => Self::List,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RecordingFormat { Gif, Mp4, Both }

impl RecordingFormat {
    fn initial() -> Self {
        // Prefer a single MP4 when FFmpeg is installed alongside Rust Explorer.
        if std::env::current_exe().is_ok_and(|p| p.with_file_name("ffmpeg.exe").is_file()) {
            Self::Mp4
        } else {
            Self::Both
        }
    }

    fn key(self) -> &'static str {
        match self { Self::Gif => "gif", Self::Mp4 => "mp4", Self::Both => "both" }
    }
}

#[test]
fn recording_format_roundtrip() {
    for mode in [RecordingFormat::Gif, RecordingFormat::Mp4, RecordingFormat::Both] {
        let s = AppSettings { recording_format: mode, ..AppSettings::default() };
        assert_eq!(AppSettings::parse_ini(&s.to_ini_string()).recording_format, mode);
    }
    assert_eq!(AppSettings::parse_ini("recording_format=unknown").recording_format, RecordingFormat::initial());
}

#[derive(Clone)]
pub struct AppSettings {
    pub theme: ThemeId,
    pub backdrop: BackdropMode,
    pub view_mode: ViewMode,
    pub dual_pane: bool,
    pub folders: Vec<(PathBuf,crate::views::View)>,
    pub drive_views: Vec<(char, ViewMode)>,
    pub drive_sorts: Vec<(char, SortColumn, bool)>,
    pub show_inspector: bool,
    pub taskbar_style: TaskbarStyle,
    pub taskbar_compact: bool,
    pub taskbar_enabled: bool,
    pub hide_windows_taskbar: bool,
    pub auto_check_updates: bool,
    pub font_scale: f32,
    pub explorer_font: u8,
    pub explorer_px: u8,
    pub icon_scale: f32,
    pub sidebar_width: u16,
    pub drive_names: std::collections::BTreeMap<String,String>,
    pub show_hidden: bool,
    pub hide_known_extensions: bool,
    pub mark_recent: bool,
    pub disable_visits: bool,
    pub restore_workspace: bool,
    pub hide_delay:u64,pub hide_except:String,pub quiet:bool,pub extra_panels:bool,
    pub launcher_key:u32,
    pub shortcuts:String,
    pub punto_auto: bool,
    pub taskbar_opacity: f32,
    pub widget_cpu_ram: bool,
    pub widget_media: bool,
    pub widget_weather: bool,
    pub taskbar_network: bool,
    pub taskbar_guard: bool,
    pub weather_city: String,
    pub media_only_patefon: bool,
    pub widget_thermal: bool,
    pub widget_periph_battery: bool,
    pub silent_shell_start: bool,
    pub explorer_watchdog: bool,
    pub auto_restore_desktop_icons: bool,
    pub desk_widget_clock: bool,
    pub analog_clock: bool,
    pub desk_widget_hw: bool,
    pub desk_widget_drives: bool,
    pub desk_network: bool,
    pub desk_network_pos: (i32,i32),
    pub desk_widgets_locked: bool,
    pub desk_clock_pos: (i32, i32),
    pub desk_hw_pos: (i32, i32),
    pub desk_drives_pos: (i32, i32),
    pub fan_control_path: String,
    pub fan_active_profile: String,
    pub fan_dataserver_port: u16,
    pub layout_hotkey_mods: u32,
    pub layout_hotkey_vk: u32,
    pub punto_hotkey_mods: u32,
    pub punto_hotkey_vk: u32,
    pub shot_hotkey_mods: u32,
    pub shot_hotkey_vk: u32,
    pub recording_format: RecordingFormat,
    pub pinned_apps: Vec<String>,
    pub taskbar_layout: Vec<String>,
}

pub fn format_hotkey_label(mods: u32, vk: u32, default_label: &str) -> String {
    if vk == 0 {
        return default_label.to_string();
    }
    let mut parts = Vec::new();
    if (mods & 1) != 0 {
        parts.push("Ctrl".to_string());
    }
    if (mods & 2) != 0 {
        parts.push("Alt".to_string());
    }
    if (mods & 4) != 0 {
        parts.push("Shift".to_string());
    }
    let key_name = match vk {
        0x14 => "CapsLock".to_string(),
        0x13 => "Pause".to_string(),
        0x2C => "PrtSc".to_string(),
        0x91 => "ScrollLock".to_string(),
        0x20 => "Space".to_string(),
        0x09 => "Tab".to_string(),
        0xC0 => "` (~)".to_string(),
        0x2D => "Insert".to_string(),
        0x2E => "Delete".to_string(),
        0x24 => "Home".to_string(),
        0x23 => "End".to_string(),
        0x70..=0x7B => format!("F{}", vk - 0x70 + 1),
        0x30..=0x39 => ((vk as u8) as char).to_string(),
        0x41..=0x5A => ((vk as u8) as char).to_string(),
        _ => format!("VK_{:02X}", vk),
    };
    parts.push(key_name);
    parts.join("+")
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemeId::CosmicGlass,
            backdrop: BackdropMode::Acrylic,
            view_mode: ViewMode::List,
            dual_pane: false,
            folders:Vec::new(),
            drive_views: Vec::new(),
            drive_sorts: Vec::new(),
            show_inspector: false,
            taskbar_style: TaskbarStyle::FullWidth,
            taskbar_compact: true,
            taskbar_enabled: true,
            hide_windows_taskbar: true,
            auto_check_updates: true,
            font_scale: 1.15,
            explorer_font: 0,
            explorer_px: 0,
            icon_scale: 1.25,
            sidebar_width: crate::renderer::SIDEBAR_W as u16,
            drive_names: Default::default(),
            show_hidden: false,
            hide_known_extensions: false,
            mark_recent: false,
            disable_visits: false,
            restore_workspace:false,
            hide_delay:0,hide_except:String::new(),quiet:false,extra_panels:false,
            launcher_key:32,
            shortcuts:"ABCDEGHLPRSTV".to_owned(),
            punto_auto: true,
            taskbar_opacity: 0.40,
            widget_cpu_ram: true,
            widget_media: true,
            widget_weather: true,
            taskbar_network: true,
            taskbar_guard: true,
            weather_city: "Moscow".to_string(),
            media_only_patefon: true,
            widget_thermal: true,
            widget_periph_battery: true,
            silent_shell_start: true,
            explorer_watchdog: true,
            auto_restore_desktop_icons: true,
            desk_widget_clock: true,
            analog_clock: true,
            desk_widget_hw: true,
            desk_widget_drives: true,
            desk_network: false,
            desk_network_pos: (24,544),
            desk_widgets_locked: false,
            desk_clock_pos: (24, 24),
            desk_hw_pos: (24, 168),
            desk_drives_pos: (24, 376),
            fan_control_path: String::new(),
            fan_active_profile: String::new(),
            fan_dataserver_port: 8765,
            layout_hotkey_mods: 0,
            layout_hotkey_vk: 0,
            punto_hotkey_mods: 0,
            punto_hotkey_vk: 0x13, // VK_PAUSE
            recording_format: RecordingFormat::initial(),
            shot_hotkey_mods: 0,
            shot_hotkey_vk: 0x2C, // VK_SNAPSHOT (PrintScreen)
            pinned_apps: Vec::new(),
            taskbar_layout: Vec::new(),
        }
    }
}

pub const EXPLORER_FONTS: [&str;8] = ["Segoe UI", "Play", "Tiny5", "Consolas", "Tahoma", "Verdana", "Arial", "Bahnschrift"];

#[test]
fn explorer_font_preferences() {
    let mut s=AppSettings::parse_ini("font_scale=1.15");
    assert_eq!(s.explorer_size(),15);
    s.explorer_font=2;
    s.resize_text(-1);
    let restored=AppSettings::parse_ini(&s.to_ini_string());
    assert_eq!((restored.explorer_font,restored.explorer_px),(2,14));
    assert_eq!(restored.font_scale,1.15);
    s.resize_text(-99);
    assert_eq!(s.explorer_size(),10);
    s.resize_text(99);
    assert_eq!(s.explorer_size(),20);
    s.resize_text(0);
    assert_eq!(s.explorer_size(),15);
    assert_eq!(s.explorer_px,0);
}

impl AppSettings {
    pub fn explorer_scale(&self)->f32 {
        if self.explorer_px==0 {self.font_scale} else {self.explorer_px as f32/13.}
    }
    pub fn explorer_size(&self)->u8 {
        (self.explorer_scale()*13.).round().clamp(10.,20.) as u8
    }
    pub fn resize_text(&mut self, step:i16) {
        self.explorer_px=if step==0 {0} else {(self.explorer_size() as i16+step).clamp(10,20) as u8};
    }
    fn config_path() -> Option<PathBuf> {
        crate::lang::base()
            .map(|p| PathBuf::from(p).join("rust-explorer").join("config_v2.ini"))
    }

    pub fn is_layout_divider_token(tok: &str) -> Option<u32> {
        let t = tok.trim();
        if t == "|" {
            return Some(0);
        }
        if let Some(rest) = t.strip_prefix("|:") {
            return Some(rest.trim().parse::<u32>().unwrap_or(0));
        }
        None
    }

    pub fn divider_count(&self) -> usize {
        self.taskbar_layout
            .iter()
            .filter(|t| Self::is_layout_divider_token(t).is_some())
            .count()
    }

    pub fn next_divider_id(&self) -> u32 {
        let max_id = self
            .taskbar_layout
            .iter()
            .filter_map(|t| Self::is_layout_divider_token(t))
            .max()
            .unwrap_or(0);
        max_id.saturating_add(1).max(1)
    }

    pub fn normalize_taskbar_layout(&mut self) {
        // Deduplicate pinned_apps case-insensitively (ignoring empty strings)
        let mut clean_pins: Vec<String> = Vec::with_capacity(self.pinned_apps.len());
        for p in &self.pinned_apps {
            let trimmed = p.trim();
            if !trimmed.is_empty()
                && Self::is_layout_divider_token(trimmed).is_none()
                && !trimmed.eq_ignore_ascii_case("__SELF__")
                && !clean_pins.iter().any(|x| x.eq_ignore_ascii_case(trimmed))
            {
                clean_pins.push(trimmed.to_string());
            }
        }
        self.pinned_apps = clean_pins;

        let was_empty = self.taskbar_layout.is_empty();
        let mut out: Vec<String> = Vec::with_capacity(self.taskbar_layout.len() + self.pinned_apps.len() + 2);
        let mut has_self = false;
        let mut used_div_ids: Vec<u32> = Vec::new();
        let mut next_div: u32 = 1;
        let mut seen_pins_low: Vec<String> = Vec::new();
        let mut seen_runs_low: Vec<String> = Vec::new();

        for raw in &self.taskbar_layout {
            let tok = raw.trim();
            if tok.is_empty() {
                continue;
            }
            if tok.eq_ignore_ascii_case("__SELF__") {
                if !has_self {
                    has_self = true;
                    out.push("__SELF__".to_string());
                }
            } else if let Some(parsed_id) = Self::is_layout_divider_token(tok) {
                let mut id = if parsed_id > 0 && !used_div_ids.contains(&parsed_id) {
                    parsed_id
                } else {
                    while used_div_ids.contains(&next_div) {
                        next_div += 1;
                    }
                    next_div
                };
                if id == 0 {
                    id = 1;
                }
                used_div_ids.push(id);
                next_div = next_div.max(id.saturating_add(1));
                out.push(format!("|:{}", id));
            } else if let Some(pin_raw) = tok.strip_prefix("pin:") {
                let p = pin_raw.trim();
                if let Some(canon) = self.pinned_apps.iter().find(|x| x.eq_ignore_ascii_case(p)) {
                    let low = canon.to_lowercase();
                    if !seen_pins_low.contains(&low) {
                        seen_pins_low.push(low);
                        out.push(format!("pin:{}", canon));
                    }
                }
            } else if let Some(run_raw) = tok.strip_prefix("run:") {
                let low = run_raw.trim().to_lowercase();
                if !low.is_empty()
                    && !self.pinned_apps.iter().any(|x| x.eq_ignore_ascii_case(&low))
                    && !seen_runs_low.contains(&low)
                    && seen_runs_low.len() < 64
                {
                    seen_runs_low.push(low.clone());
                    out.push(format!("run:{}", low));
                }
            }
        }

        // Append any pinned_apps not yet represented in taskbar_layout
        for p in &self.pinned_apps {
            let low = p.to_lowercase();
            if !seen_pins_low.contains(&low) {
                seen_pins_low.push(low);
                out.push(format!("pin:{}", p));
            }
        }

        if !has_self {
            if was_empty {
                // Preserve exact v0.7.5 visual order on upgrade: pinned apps first, then Rust Explorer
                out.push("__SELF__".to_string());
            } else {
                out.insert(0, "__SELF__".to_string());
            }
        }

        self.taskbar_layout = out;
    }

    pub fn load() -> Self {
        let Some(path) = Self::config_path() else {
            let mut s = Self::default();
            s.normalize_taskbar_layout();
            return s;
        };
        let Ok(content) = std::fs::read_to_string(path) else {
            let mut s = Self::default();
            s.normalize_taskbar_layout();
            return s;
        };
        Self::parse_ini(&content)
    }

    pub fn parse_ini(content: &str) -> Self {
        let mut s = Self::default();
        for line in content.lines() {
            if let Some((k, v)) = line.split_once('=') {
                let k = k.trim();
                let v = v.trim();
                match k {
                    "theme" => s.theme = ThemeId::from_str(v),
                    "backdrop" => s.backdrop = BackdropMode::from_str(v),
                    "view_mode" => {
                        if v == "dual" {
                            s.dual_pane = true;
                        } else {
                            s.view_mode = ViewMode::from_str(v);
                        }
                    }
                    "dual_pane" => s.dual_pane = v == "true",
                    "folder" if s.folders.len()<128=>{
                        if let Some((code,path))=v.split_once('|'){
                            if let Some(view)=crate::views::View::decode(code){s.folders.push((path.into(),view));}
                        }
                    }
                    "drive_views" => s.drive_views = parse_drive_views(v),
                    "drive_sorts" => s.drive_sorts = parse_drive_sorts(v),
                    "show_inspector" => s.show_inspector = v == "true",
                    "taskbar_style" => {
                        s.taskbar_style = if v == "dock" {
                            TaskbarStyle::FloatingDock
                        } else {
                            TaskbarStyle::FullWidth
                        };
                    }
                    "taskbar_compact" => s.taskbar_compact = v == "true",
                    "taskbar_enabled" => s.taskbar_enabled = v != "false",
                    // Use `hide_native_taskbar` (default true) so legacy rollback-poisoned `hide_windows_taskbar=false`
                    // never causes two stacked taskbars on startup!
                    "hide_native_taskbar" => s.hide_windows_taskbar = v != "false",
                    "auto_check_updates" => s.auto_check_updates = v != "false",
                    "explorer_font" => s.explorer_font=EXPLORER_FONTS.iter().position(|name|*name==v).unwrap_or(0) as u8,
                    "explorer_px" => s.explorer_px=v.parse::<u8>().ok().filter(|n|(10..=20).contains(n)).unwrap_or(0),
                    "font_scale" => {
                        if let Ok(val) = v.parse::<f32>() {
                            s.font_scale = val.clamp(0.85, 1.50);
                        }
                    }
                    "icon_scale" => {
                        if let Ok(val) = v.parse::<f32>() {
                            s.icon_scale = val.clamp(0.85, 1.65);
                        }
                    }
                    "sidebar_width" => if let Ok(width)=v.parse::<u16>(){
                        s.sidebar_width=width.clamp(168,540);
                    },
                    "drive_names" => if let Ok(mut names)=serde_json::from_str::<std::collections::BTreeMap<String,String>>(v){
                        names.retain(|k,n|k.len()==64 && k.bytes().all(|c|c.is_ascii_hexdigit()) && !n.trim().is_empty() && n.chars().count()<=64 && !n.chars().any(char::is_control));
                        s.drive_names=names;
                    },
                    "show_hidden" => s.show_hidden = v == "true",
                    "hide_known_extensions" => s.hide_known_extensions = v == "true",
                    "mark_recent" => s.mark_recent = v == "true",
                    "disable_visits" => s.disable_visits = v == "true",
                    "restore_workspace"=>s.restore_workspace=v=="true",
                    "shortcuts" if v.len()==13 && "ABCDEGHLPRSTV".chars().all(|c|v.contains(c))=>s.shortcuts=v.to_string(),
                    "hide_delay"=>s.hide_delay=v.parse::<u64>().ok().filter(|n|matches!(n,600|1500|3000)).unwrap_or_default(),
                    "hide_except"=>s.hide_except=v.to_owned(),
                    "quiet"=>s.quiet=v=="true",
                    "extra_panels"=>s.extra_panels=v=="true",
                    "launcher_key"=>s.launcher_key=v.parse::<u32>().ok().filter(|v|matches!(*v,0|32|65..=90)).unwrap_or(32),
                    "punto_auto" => s.punto_auto = v != "false",
                    "taskbar_opacity" => {
                        if let Ok(val) = v.parse::<f32>() {
                            s.taskbar_opacity = val.clamp(0.0, 1.0);
                        }
                    }
                    "widget_cpu_ram" => s.widget_cpu_ram = v != "false",
                    "widget_media" => s.widget_media = v != "false",
                    "widget_weather" => s.widget_weather = v != "false",
                    "taskbar_network" => s.taskbar_network = v=="true",
                    "taskbar_guard" => s.taskbar_guard = v=="true",
                    "weather_city" => s.weather_city = v.to_string(),
                    "media_only_patefon" => s.media_only_patefon = v != "false",
                    "widget_thermal" => s.widget_thermal = v != "false",
                    "widget_periph_battery" => s.widget_periph_battery = v != "false",
                    "silent_shell_start" => s.silent_shell_start = v != "false",
                    "explorer_watchdog" => s.explorer_watchdog = v != "false",
                    "auto_restore_desktop_icons" => s.auto_restore_desktop_icons = v != "false",
                    "desk_widget_clock" => s.desk_widget_clock = v != "false",
                    "analog_clock" => s.analog_clock = v != "false",
                    "desk_widget_hw" => s.desk_widget_hw = v != "false",
                    "desk_widget_drives" => s.desk_widget_drives = v != "false",
                    "desk_widgets_locked" => s.desk_widgets_locked = v == "true",
                    "desk_clock_pos" => {
                        if let Some(pos) = parse_xy(v) {
                            s.desk_clock_pos = pos;
                        }
                    }
                    "desk_hw_pos" => {
                        if let Some(pos) = parse_xy(v) {
                            s.desk_hw_pos = pos;
                        }
                    }
                    "desk_network" => s.desk_network = v=="true",
                    "desk_network_pos" => if let Some(pos)=parse_xy(v){s.desk_network_pos=pos;},
                    "desk_drives_pos" => {
                        if let Some(pos) = parse_xy(v) {
                            s.desk_drives_pos = pos;
                        }
                    }
                    "fan_control_path" => s.fan_control_path = v.to_string(),
                    "fan_active_profile" => s.fan_active_profile = v.to_string(),
                    "fan_dataserver_port" => {
                        if let Ok(port) = v.parse::<u16>() {
                            if port > 0 {
                                s.fan_dataserver_port = port;
                            }
                        }
                    }
                    "layout_hotkey_mods" => {
                        if let Ok(val) = v.parse::<u32>() {
                            s.layout_hotkey_mods = val;
                        }
                    }
                    "layout_hotkey_vk" => {
                        if let Ok(val) = v.parse::<u32>() {
                            s.layout_hotkey_vk = val;
                        }
                    }
                    "punto_hotkey_mods" => {
                        if let Ok(val) = v.parse::<u32>() {
                            s.punto_hotkey_mods = val;
                        }
                    }
                    "punto_hotkey_vk" => {
                        if let Ok(val) = v.parse::<u32>() {
                            s.punto_hotkey_vk = val;
                        }
                    }
                    "recording_format" => {
                        s.recording_format = match v {
                            "gif" => RecordingFormat::Gif,
                            "mp4" => RecordingFormat::Mp4,
                            "both" => RecordingFormat::Both,
                            _ => s.recording_format,
                        };
                    }
                    "shot_hotkey_mods" => {
                        if let Ok(val) = v.parse::<u32>() {
                            s.shot_hotkey_mods = val;
                        }
                    }
                    "shot_hotkey_vk" => {
                        if let Ok(val) = v.parse::<u32>() {
                            s.shot_hotkey_vk = val;
                        }
                    }
                    "pinned_app" => {
                        if !v.is_empty()
                            && Self::is_layout_divider_token(v).is_none()
                            && !s.pinned_apps.iter().any(|p| p.eq_ignore_ascii_case(v))
                        {
                            s.pinned_apps.push(v.to_string());
                        }
                    }
                    "taskbar_item" => {
                        if !v.is_empty() {
                            s.taskbar_layout.push(v.to_string());
                        }
                    }
                    _ => {}
                }
            }
        }
        s.normalize_taskbar_layout();
        s
    }

    pub fn to_ini_string(&self) -> String {
        let style = match self.taskbar_style {
            TaskbarStyle::FullWidth => "full",
            TaskbarStyle::FloatingDock => "dock",
        };
        let mut data = format!(
            "theme={}\nbackdrop={}\nview_mode={}\nshow_inspector={}\ntaskbar_style={}\ntaskbar_compact={}\ntaskbar_enabled={}\nhide_native_taskbar={}\nauto_check_updates={}\nfont_scale={:.2}\nicon_scale={:.2}\nshow_hidden={}\nhide_known_extensions={}\nmark_recent={}\ndisable_visits={}\nrestore_workspace={}\nhide_delay={}\nhide_except={}\nquiet={}\nextra_panels={}\nlauncher_key={}\nshortcuts={}\npunto_auto={}\ntaskbar_opacity={:.2}\nwidget_cpu_ram={}\nwidget_media={}\nwidget_weather={}\ntaskbar_network={}\ntaskbar_guard={}\nweather_city={}\nmedia_only_patefon={}\nwidget_thermal={}\nwidget_periph_battery={}\nsilent_shell_start={}\nexplorer_watchdog={}\nauto_restore_desktop_icons={}\ndesk_widget_clock={}\nanalog_clock={}\ndesk_widget_hw={}\ndesk_widget_drives={}\ndesk_network={}\ndesk_network_pos={},{}\ndesk_widgets_locked={}\ndesk_clock_pos={},{}\ndesk_hw_pos={},{}\ndesk_drives_pos={},{}\nfan_control_path={}\nfan_active_profile={}\nfan_dataserver_port={}\nlayout_hotkey_mods={}\nlayout_hotkey_vk={}\npunto_hotkey_mods={}\npunto_hotkey_vk={}\nshot_hotkey_mods={}\nshot_hotkey_vk={}\n",
            self.theme.as_str(),
            self.backdrop.as_str(),
            self.view_mode.as_str(),
            self.show_inspector,
            style,
            self.taskbar_compact,
            self.taskbar_enabled,
            self.hide_windows_taskbar,
            self.auto_check_updates,
            self.font_scale,
            self.icon_scale,
            self.show_hidden,
            self.hide_known_extensions,
            self.mark_recent,
            self.disable_visits,
            self.restore_workspace,
            self.hide_delay,self.hide_except,self.quiet,self.extra_panels,
            self.launcher_key,
            self.shortcuts,
            self.punto_auto,
            self.taskbar_opacity,
            self.widget_cpu_ram,
            self.widget_media,
            self.widget_weather,
            self.taskbar_network,
            self.taskbar_guard,
            self.weather_city,
            self.media_only_patefon,
            self.widget_thermal,
            self.widget_periph_battery,
            self.silent_shell_start,
            self.explorer_watchdog,
            self.auto_restore_desktop_icons,
            self.desk_widget_clock,
            self.analog_clock,
            self.desk_widget_hw,
            self.desk_widget_drives,
            self.desk_network,
            self.desk_network_pos.0,
            self.desk_network_pos.1,
            self.desk_widgets_locked,
            self.desk_clock_pos.0,
            self.desk_clock_pos.1,
            self.desk_hw_pos.0,
            self.desk_hw_pos.1,
            self.desk_drives_pos.0,
            self.desk_drives_pos.1,
            self.fan_control_path,
            self.fan_active_profile,
            self.fan_dataserver_port,
            self.layout_hotkey_mods,
            self.layout_hotkey_vk,
            self.punto_hotkey_mods,
            self.punto_hotkey_vk,
            self.shot_hotkey_mods,
            self.shot_hotkey_vk
        );
        data.push_str(&format!("explorer_font={}\nexplorer_px={}\n",EXPLORER_FONTS[self.explorer_font as usize],self.explorer_px));
        data.push_str("recording_format=");
        data.push_str(self.recording_format.key());
        data.push('\n');
        for p in &self.pinned_apps {
            data.push_str("pinned_app=");
            data.push_str(p);
            data.push('\n');
        }
        for item in &self.taskbar_layout {
            data.push_str("taskbar_item=");
            data.push_str(item);
            data.push('\n');
        }
        let _ = std::fmt::Write::write_fmt(&mut data, format_args!("dual_pane={}\n", self.dual_pane));
        for (path,v) in &self.folders{
            let path=path.to_string_lossy();
            if !path.contains(['\n','\r']){data.push_str(&format!("folder={}|{}\n",v.encode(),path));}
        }
        if !self.drive_views.is_empty() {
            let encoded: Vec<String> = self
                .drive_views
                .iter()
                .map(|(ch, vm)| format!("{}:{}", ch, vm.as_str()))
                .collect();
            data.push_str("drive_views=");
            data.push_str(&encoded.join(","));
            data.push('\n');
        }
        if !self.drive_sorts.is_empty() {
            let encoded: Vec<String> = self
                .drive_sorts
                .iter()
                .map(|(ch, col, asc)| {
                    let cs = match col {
                        SortColumn::Name => "name",
                        SortColumn::Date => "date",
                        SortColumn::Size => "size",
                    };
                    format!("{}:{}:{}", ch, cs, if *asc { 1 } else { 0 })
                })
                .collect();
            data.push_str("drive_sorts=");
            data.push_str(&encoded.join(","));
            data.push('\n');
        }
        data.push_str(&format!("sidebar_width={}\n",self.sidebar_width));
        if !self.drive_names.is_empty(){
            data.push_str(&format!("drive_names={}\n",serde_json::to_string(&self.drive_names).unwrap_or_default()));
        }
        data
    }

    pub fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = save_atomic(&path, &self.to_ini_string()) {
            crate::log_fault("SAVE_SETTINGS", &e.to_string());
        }
    }

    pub fn drive_letter_of(path: &Path) -> Option<char> {
        let s = path.as_os_str().to_str().or_else(|| None);
        let lossy;
        let text = match s {
            Some(t) => t,
            None => {
                lossy = path.to_string_lossy();
                &lossy
            }
        };
        let bytes = text.as_bytes();
        if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
            Some((bytes[0] as char).to_ascii_uppercase())
        } else {
            None
        }
    }

    pub fn folder(&self,path:&Path)->Option<crate::views::View>{
        self.folders.iter().find(|(p,_)|p==path).map(|v|v.1)
    }
    pub fn view_for_path(&self, path: &Path) -> ViewMode {
        if let Some(v)=self.folder(path){return v.mode}
        if let Some(ch) = Self::drive_letter_of(path) {
            if let Some(&(_, vm)) = self.drive_views.iter().find(|(c, _)| *c == ch) {
                return vm;
            }
        }
        self.view_mode
    }

    pub fn set_view_for_path(&mut self, path: &Path, vm: ViewMode) {
        if let Some((_,v))=self.folders.iter_mut().find(|(p,_)|p==path){v.mode=vm;return}
        self.view_mode = vm;
        if let Some(ch) = Self::drive_letter_of(path) {
            if let Some(entry) = self.drive_views.iter_mut().find(|(c, _)| *c == ch) {
                entry.1 = vm;
            } else {
                self.drive_views.push((ch, vm));
            }
        }
    }

    pub fn sort_for_path(&self, path: &Path, default_col: SortColumn, default_asc: bool) -> (SortColumn, bool) {
        if let Some(v)=self.folder(path){return (v.sort,v.asc)}
        if let Some(ch) = Self::drive_letter_of(path) {
            if let Some(&(_, col, asc)) = self.drive_sorts.iter().find(|(c, _, _)| *c == ch) {
                return (col, asc);
            }
        }
        (default_col, default_asc)
    }

    pub fn set_sort_for_path(&mut self, path: &Path, col: SortColumn, asc: bool) {
        if let Some((_,v))=self.folders.iter_mut().find(|(p,_)|p==path){v.sort=col;v.asc=asc;return}
        if let Some(ch) = Self::drive_letter_of(path) {
            if let Some(entry) = self.drive_sorts.iter_mut().find(|(c, _, _)| *c == ch) {
                entry.1 = col;
                entry.2 = asc;
            } else {
                self.drive_sorts.push((ch, col, asc));
            }
        }
    }
}

fn parse_drive_views(raw: &str) -> Vec<(char, ViewMode)> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        if let Some((d, m)) = part.trim().split_once(':') {
            let mut chars = d.trim().chars();
            if let Some(ch) = chars.next() {
                if ch.is_ascii_alphabetic() {
                    let up = ch.to_ascii_uppercase();
                    if !out.iter().any(|(c, _)| *c == up) {
                        out.push((up, ViewMode::from_str(m.trim())));
                    }
                }
            }
        }
    }
    out
}

fn parse_drive_sorts(raw: &str) -> Vec<(char, SortColumn, bool)> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let mut sp = part.trim().split(':');
        let (Some(d), Some(cs), Some(as_s)) = (sp.next(), sp.next(), sp.next()) else {
            continue;
        };
        let Some(ch) = d.trim().chars().next() else {
            continue;
        };
        if !ch.is_ascii_alphabetic() {
            continue;
        }
        let col = match cs.trim() {
            "date" => SortColumn::Date,
            "size" => SortColumn::Size,
            _ => SortColumn::Name,
        };
        let asc = as_s.trim() != "0";
        let up = ch.to_ascii_uppercase();
        if !out.iter().any(|(c, _, _)| *c == up) {
            out.push((up, col, asc));
        }
    }
    out
}

fn parse_xy(v: &str) -> Option<(i32, i32)> {
    let (xs, ys) = v.split_once(',')?;
    let x = xs.trim().parse::<i32>().ok()?;
    let y = ys.trim().parse::<i32>().ok()?;
    Some((x, y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_drive_view_and_sort_preferences_persist_independently() {
        let mut s = AppSettings::default();
        s.set_view_for_path(Path::new("C:\\Users\\sysop"), ViewMode::List);
        s.set_view_for_path(Path::new("H:\\Downloads"), ViewMode::Tiles);
        s.set_view_for_path(Path::new("D:\\Photos\\2026"), ViewMode::Grid);

        assert_eq!(s.view_for_path(Path::new("C:\\Windows")), ViewMode::List);
        assert_eq!(s.view_for_path(Path::new("h:\\downloads\\sub")), ViewMode::Tiles);
        assert_eq!(s.view_for_path(Path::new("D:\\")), ViewMode::Grid);

        let parsed = parse_drive_views("C:list,H:tiles,D:grid");
        assert_eq!(parsed, vec![('C', ViewMode::List), ('H', ViewMode::Tiles), ('D', ViewMode::Grid)]);

        s.set_sort_for_path(Path::new("H:\\Downloads"), SortColumn::Date, false);
        assert_eq!(
            s.sort_for_path(Path::new("H:\\Any"), SortColumn::Name, true),
            (SortColumn::Date, false)
        );
        assert_eq!(
            s.sort_for_path(Path::new("C:\\Any"), SortColumn::Name, true),
            (SortColumn::Name, true)
        );
    }

    #[test]
    fn taskbar_layout_dividers_and_blocks_roundtrip_and_upgrade_cleanly() {
        // 1. Legacy v0.7.5 config without taskbar_item= lines upgrades cleanly
        let legacy_ini = "pinned_app=C:\\Apps\\Firefox.exe\npinned_app=C:\\Apps\\Telegram.exe\n";
        let upgraded = AppSettings::parse_ini(legacy_ini);
        assert_eq!(
            upgraded.pinned_apps,
            vec!["C:\\Apps\\Firefox.exe", "C:\\Apps\\Telegram.exe"]
        );
        assert_eq!(
            upgraded.taskbar_layout,
            vec![
                "pin:C:\\Apps\\Firefox.exe",
                "pin:C:\\Apps\\Telegram.exe",
                "__SELF__"
            ]
        );
        assert_eq!(upgraded.divider_count(), 0);

        // 2. Multiple dividers, pinned blocks, and remembered unpinned app slots roundtrip intact
        let mut s = upgraded;
        s.taskbar_layout = vec![
            "__SELF__".to_string(),
            "|:1".to_string(),
            "pin:C:\\Apps\\Firefox.exe".to_string(),
            "run:c:\\games\\steam\\steam.exe".to_string(),
            "|".to_string(), // bare divider auto-normalizes to unique ID |:2
            "pin:C:\\Apps\\Telegram.exe".to_string(),
        ];
        s.normalize_taskbar_layout();
        assert_eq!(s.divider_count(), 2);
        assert_eq!(s.next_divider_id(), 3);

        let dumped = s.to_ini_string();
        let reloaded = AppSettings::parse_ini(&dumped);
        assert_eq!(reloaded.divider_count(), 2);
        assert_eq!(
            reloaded.taskbar_layout,
            vec![
                "__SELF__",
                "|:1",
                "pin:C:\\Apps\\Firefox.exe",
                "run:c:\\games\\steam\\steam.exe",
                "|:2",
                "pin:C:\\Apps\\Telegram.exe",
            ]
        );
    }
}
#[test]
fn shortcuts_roundtrip(){
 let mut settings=AppSettings::default();
 settings.shortcuts="BACDEGHLPRSTV".into();settings.launcher_key=75;
 let parsed=AppSettings::parse_ini(&settings.to_ini_string());
 assert_eq!(parsed.shortcuts,settings.shortcuts);assert_eq!(parsed.launcher_key,75);
 assert_eq!(AppSettings::parse_ini("shortcuts=ABCD").shortcuts,AppSettings::default().shortcuts);
}

#[test]
fn sidebar_preferences_roundtrip(){
    let mut settings=AppSettings::default();
    assert_eq!(settings.sidebar_width,206);
    assert_eq!(AppSettings::parse_ini("sidebar_width=9999").sidebar_width,540);
    let key="f".repeat(64);
    settings.sidebar_width=331;
    settings.drive_names.insert(key.clone(),"Архив = FTP | Фото".into());
    let copy=AppSettings::parse_ini(&settings.to_ini_string());
    assert_eq!(copy.sidebar_width,331);
    assert_eq!(copy.drive_names.get(&key),settings.drive_names.get(&key));
}
