use windows::Win32::Graphics::Gdi::HDC;

// BindDC uses the same raster dimensions for every strip, even the last
// partial one. The client DC clips the excess. Keep the high-water width
// until idle so dragging back and forth across a boundary never thrashes.
const BAND_HEIGHT: u32 = 160;

fn band_width(previous: u32, width: u32) -> u32 {
    previous.max(width.max(1).next_multiple_of(512))
}

fn bind_band(
    surface: &ID2D1DCRenderTarget, dc: HDC, width: u32, y: u32, dpi: f32,
) -> Result<(f32, f32)> {
    let rect = RECT {
        left: 0, top: y as i32, right: width as i32,
        bottom: (y + BAND_HEIGHT) as i32,
    };
    let top = y as f32 * 96.0 / dpi;
    let bottom = rect.bottom as f32 * 96.0 / dpi;
    unsafe {
        surface.BindDC(dc, &rect)?;
        surface.SetTransform(&windows::Foundation::Numerics::Matrix3x2 {
            M11: 1.0, M22: 1.0, M32: -top, ..Default::default()
        });
    }
    // Allow for stroke thickness and fractional DPI rounding.
    Ok((top - 2.0, bottom + 2.0))
}

use crate::strip::{Strip, WindowDc};
macro_rules! status_label {
 ($buf:expr,$ru:literal,$en:literal $(,$arg:expr)* $(,)?) => {
 if crate::lang::english(){write!($buf,$en $(,$arg)*)}else{write!($buf,$ru $(,$arg)*)}
 }
}
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::System::ProcessStatus::*;
use windows::Win32::System::Threading::GetCurrentProcess;

use crate::icons::*;
use crate::listing::{
    classify_entry, extract_drive_letter, format_date, format_size, is_drive_known_hdd,
    is_this_pc_path, DirListing, DriveInfo, FavoriteItem, SortColumn, THIS_PC_SENTINEL,
};
use crate::settings::{
    format_hotkey_label, AppSettings, BackdropMode, TaskbarStyle, ThemeId, ThemePalette, ViewMode,
};

pub const TITLEBAR_H: f32 = 38.0;
pub const ADDRBAR_H: f32 = 42.0;
pub const CMDBAR_H: f32 = 38.0;
pub const HEADER_TOTAL_H: f32 = TITLEBAR_H + ADDRBAR_H + CMDBAR_H;
pub const COL_HEADER_H: f32 = 30.0;
pub const PANE_DRIVE_BAR_H: f32 = 28.0;
pub const PANE_CRUMB_BAR_H: f32 = 28.0;
pub const PANE_UP_ROW_H: f32 = 28.0;
pub const STATUS_H: f32 = 26.0;
pub const SIDEBAR_W: f32 = 206.0;
pub fn sidebar_width(requested:f32,content_right:f32,dual:bool)->f32{
    let reserve=if dual {410.0}else{330.0};
    requested.round().clamp(168.0,(content_right-reserve).clamp(168.0,540.0))
}
pub const INSPECTOR_W: f32 = 256.0;
pub const ROW_H: f32 = 32.0;

pub fn drive_root_of_path(path: &Path) -> Option<PathBuf> {
    if is_this_pc_path(path) || path.as_os_str() == "benchmark://50k-virtual-entries" {
        return None;
    }
    let mut root = PathBuf::new();
    let mut has_prefix_or_root = false;
    for comp in path.components() {
        match comp {
            std::path::Component::Prefix(p) => {
                root.push(p.as_os_str());
                has_prefix_or_root = true;
            }
            std::path::Component::RootDir => {
                root.push(comp.as_os_str());
                has_prefix_or_root = true;
                break;
            }
            _ => break,
        }
    }
    if !has_prefix_or_root {
        return None;
    }
    let s = root.to_string_lossy();
    if s.len() == 2 && s.as_bytes()[1] == b':' {
        root.push("\\");
    }
    Some(root)
}

pub fn is_at_drive_root(path: &Path) -> bool {
    if is_this_pc_path(path) || path.as_os_str() == "benchmark://50k-virtual-entries" {
        return false;
    }
    path.parent()
        .map(|p| p.as_os_str().is_empty() || p == path)
        .unwrap_or(true)
}

pub fn split_path_breadcrumbs(path: &Path) -> Vec<(String, PathBuf)> {
    if is_this_pc_path(path) || path.as_os_str() == "benchmark://50k-virtual-entries" {
        return Vec::new();
    }
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    let mut acc = PathBuf::new();
    for comp in path.components() {
        acc.push(comp);
        let seg = comp.as_os_str().to_string_lossy();
        if seg == "\\" || seg.is_empty() {
            continue;
        }
        if out.is_empty() && seg.len() == 2 && seg.as_bytes()[1] == b':' {
            acc.push("\\");
        }
        out.push((seg.into_owned(), acc.clone()));
    }
    out
}

pub fn row_h_for_scale(font_scale: f32, icon_scale: f32) -> f32 {
    let s = font_scale.max(icon_scale * 0.90).clamp(0.85, 1.55);
    (ROW_H * s).round().max(29.0)
}

pub fn grid_card_dims(icon_scale: f32) -> (f32, f32) {
    let s = icon_scale.clamp(0.85, 1.65);
    ((142.0 * s).round(), (122.0 * s).round())
}

pub fn tile_card_dims(font_scale: f32, icon_scale: f32) -> (f32, f32) {
    let s = font_scale.max(icon_scale * 0.90).clamp(0.85, 1.55);
    ((246.0 * s).round(), (62.0 * s).round())
}

pub const GRID_GAP: f32 = 10.0;
pub const TILE_GAP: f32 = 8.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ContextAction {
    AnalyzeSpace, DriveHealth, OpenDrive,
    PickDetach, DetachDrive(char,crate::listing::Detach), DriveName(bool),
    BrowseNetwork, NetworkPath, MapDrive, DisconnectDrive, FtpMount, FtpDisconnect,
    Section(u8), CommandKey(u16,bool,bool), DiskTool(i32), FocusFilter, Dual, Details, Shot(u8),
    Mask, Invert, PinFolder,
    Open,
    OpenNewTab,
    OpenNotepad,
    OpenTerminal,
    Copy,
    Cut,
    Paste,
    PasteIntoFolder,
    Duplicate,
    ToOtherPane(bool),
    CopyPath,
    CopyName,
    ComputeSha256,
    ZipArchive,
    ZipExtract,
    Rename,
    NewFolder,
    NewTextFile,
    Refresh,
    Trash,
    DeletePermanent,
    RevealWinExplorer,
    Properties,
}

#[derive(Clone)]
pub struct ContextMenuItem {
    pub label: &'static str,
    pub shortcut: &'static str,
    pub danger: bool,
    pub separator_above: bool,
    pub action: ContextAction,
}

pub struct ContextMenuView<'a> {
    pub x: f32,
    pub y: f32,
    pub items: &'a [ContextMenuItem],
    pub hover_idx: Option<usize>,
}

pub struct PromptView<'a> {
    pub title: &'a str,
    pub input: &'a str,
}

pub struct FileOpBannerView<'a> {
    pub headline: &'a str,
    pub detail: &'a str,
    pub ratio: f32,
    pub indeterminate: bool,
    pub anim_tick: u32,
    pub cancellable: bool,
}

#[derive(Clone)]
pub enum ClickAction {
    PinHere,
    SelectTab(usize),
    CloseTab(usize),
    NewTab,
    ToggleSettings,
    WinMinimize,
    WinMaximize,
    WinClose,
    NavBack,
    NavForward,
    NavUp,
    NavRoot,
    RefreshBtn,
    NavPath(PathBuf),
    PaneNavBack(usize),
    PaneNavForward(usize),
    PaneNavUp(usize),
    PaneNavRoot(usize),
    PaneNavPath { pane: usize, path: PathBuf },
    ToggleSidebar,
    CycleSort,
    FocusSearch,
    ClearSearch,
    SetViewMode(ViewMode),
    ToggleDualPane,
    ToggleInspector,
    OpenSelected,
    OpenTerminalHere,
    NewFolderBtn,
    FocusPane(usize),
    FocusPaneBody(usize),
    SelectEntry { pane: usize, visible_idx: usize },
    ContextItem(ContextAction),
    PromptConfirm,
    PromptCancel,
    SetTheme(ThemeId),
    SetBackdrop(BackdropMode),
    ToggleTaskbarEnabled,
    SetTaskbarStyle(TaskbarStyle),
    ToggleTaskbarCompact,
    ToggleHideWinTaskbar,
    FontScaleDown,
    FontScaleUp,
    IconScaleDown,
    IconScaleUp,
    ToggleShowHidden,
    TaskbarOpacityDown,
    TaskbarOpacityUp,
    ToggleWidgetCpuRam,
    ToggleWidgetMedia,
    ToggleMediaOnlyPatefon,
    ToggleWidgetWeather,
    RecordLayoutHotkey,
    RecordPuntoHotkey,
    RecordShotHotkey,
    TogglePuntoAuto,
    SortBy(SortColumn),
    CheckOrApplyUpdate,
    RelaunchAsAdmin,
    RollbackShell,
    CancelFileOp,
}

#[derive(Clone)]
pub struct HitRegion {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub is_titlebar_control: bool,
    pub action: ClickAction,
}

impl HitRegion {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }
}

pub struct TabViewInfo {
    pub pinned:bool,pub color:u8,
    pub title: String,
    pub path: PathBuf,
    pub active: bool,
}

pub struct PaneRenderData<'a> {
    pub listing: &'a DirListing,
    pub visible_indices: &'a [usize],
    pub scroll_y: f32,
    pub selected_vis: Option<usize>,
    pub selected_set: &'a HashSet<usize>,
    pub hover_vis: Option<usize>,
    pub active_pane: bool,
    pub view_mode: ViewMode,
    pub loading: bool,
    pub loading_ticks: u32,
    pub can_back: bool,
    pub can_forward: bool,
}

pub struct InspectorData<'a> {
    pub full_path: &'a Path,
    pub name: &'a str,
    pub kind_label: &'a str,
    pub is_dir: bool,
    pub size_str: &'a str,
    pub date_str: &'a str,
    pub preview_text: &'a str,
}

#[path = "viewer_paint.rs"]
mod viewer_paint;

pub struct RenderFrame<'a> {
    pub viewer:Option<&'a crate::window::viewer::View>,
    pub marquee: Option<D2D_RECT_F>,
    pub settings: &'a AppSettings,
    pub tabs: &'a [TabViewInfo],
    pub favorites: &'a [FavoriteItem],
    pub drives: &'a [DriveInfo],
    pub primary: PaneRenderData<'a>,
    pub secondary: Option<PaneRenderData<'a>>,
    pub inspector: Option<InspectorData<'a>>,
    pub context_menu: Option<ContextMenuView<'a>>,
    pub prompt: Option<PromptView<'a>>,
    pub file_op_banner: Option<FileOpBannerView<'a>>,
    pub toast: Option<&'a str>,
    pub search_query: &'a str,
    pub search_focused: bool,
    pub can_back: bool,
    pub can_forward: bool,
    pub settings_open: bool,
    pub recording_hotkey: Option<u8>,
    pub hover_close_btn: bool,
    pub sort_col: SortColumn,
    pub sort_asc: bool,
    pub update_btn_label: &'a str,
    pub update_available: bool,
    pub notify_hwnd: HWND,
    pub sidebar_collapsed: bool,
    pub sidebar_resizing: bool,
    pub sidebar_scroll_y: f32,
    pub dual_split: f32,
    pub active_view_mode: ViewMode,
    pub loading_anim_tick: u32,
}

pub struct Renderer {
    picture: Option<ID2D1Bitmap>,
    // The target owns its factory. Keep only DPI-independent source pixels
    // and text formats for the first paint after idle.
    stock: [Option<RawPremulBitmap>; 4],
    dwrite: IDWriteFactory,
    target: Option<ID2D1RenderTarget>,
    band_width: u32,
    frame_factory: Option<std::rc::Rc<ID2D1Factory>>,
    strip: Option<Strip>,
    use_dc: bool,
    paint_range: (f32, f32),
    prefer_hwnd: bool,
    loaded_theme: Option<ThemeId>,
    loaded_font_scale: f32,
    text_format: IDWriteTextFormat,
    bold_format: IDWriteTextFormat,
    small_format: IDWriteTextFormat,
    tiny_upper_format: IDWriteTextFormat,
    center_format: IDWriteTextFormat,
    center_small_format: IDWriteTextFormat,
    right_format: IDWriteTextFormat,
    preview_format: IDWriteTextFormat,
    section_format: IDWriteTextFormat,
    brush_text: Option<ID2D1SolidColorBrush>,
    brush_muted: Option<ID2D1SolidColorBrush>,
    brush_accent: Option<ID2D1SolidColorBrush>,
    brush_accent_soft: Option<ID2D1SolidColorBrush>,
    brush_folder_front: Option<ID2D1SolidColorBrush>,
    brush_folder_back: Option<ID2D1SolidColorBrush>,
    brush_hover: Option<ID2D1SolidColorBrush>,
    brush_bar: Option<ID2D1SolidColorBrush>,
    brush_sidebar: Option<ID2D1SolidColorBrush>,
    brush_surface: Option<ID2D1SolidColorBrush>,
    brush_surface_alt: Option<ID2D1SolidColorBrush>,
    brush_card: Option<ID2D1SolidColorBrush>,
    brush_pill: Option<ID2D1SolidColorBrush>,
    brush_border: Option<ID2D1SolidColorBrush>,
    brush_border_strong: Option<ID2D1SolidColorBrush>,
    brush_on_accent: Option<ID2D1SolidColorBrush>,
    brush_danger: Option<ID2D1SolidColorBrush>,
    brush_success: Option<ID2D1SolidColorBrush>,
    pub selection_layouts: [Option<crate::marquee::Layout>; 2],
    shell_ext_cache: HashMap<String, Option<ID2D1Bitmap>>,
    async_bmp_cache: crate::memory::Cache<ID2D1Bitmap>,
    utf16_buf: Vec<u16>,
    size_buf: String,
    date_buf: String,
    status_buf: String,
}

impl Renderer {
    pub fn release_surface(&mut self) {
        self.drop_picture();
        self.target = None;
        self.band_width = 0;
        self.strip = None;
        self.frame_factory = None;
        self.loaded_theme = None;
        self.shell_ext_cache.clear();
        self.async_bmp_cache.clear();
        self.brush_text = None;
        self.brush_muted = None;
        self.brush_accent = None;
        self.brush_accent_soft = None;
        self.brush_folder_front = None;
        self.brush_folder_back = None;
        self.brush_hover = None;
        self.brush_bar = None;
        self.brush_sidebar = None;
        self.brush_surface = None;
        self.brush_surface_alt = None;
        self.brush_card = None;
        self.brush_pill = None;
        self.brush_border = None;
        self.brush_border_strong = None;
        self.brush_on_accent = None;
        self.brush_danger = None;
        self.brush_success = None;
    }

    pub fn invalidate_media(&mut self) {
        self.stock = Default::default();
        self.shell_ext_cache.clear();
        self.async_bmp_cache.clear();
    }

    pub fn new() -> Result<Self> {
        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };

        let mk_fmt = |size: f32,
                      weight: DWRITE_FONT_WEIGHT,
                      align: DWRITE_TEXT_ALIGNMENT,
                      palign: DWRITE_PARAGRAPH_ALIGNMENT,
                      wrap: DWRITE_WORD_WRAPPING|
         -> Result<IDWriteTextFormat> {
            let fmt = unsafe {
                dwrite.CreateTextFormat(
                    w!("Segoe UI Variable Text"),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("ru-ru"),
                )?
            };
            unsafe {
                fmt.SetWordWrapping(wrap)?;
                fmt.SetParagraphAlignment(palign)?;
                fmt.SetTextAlignment(align)?;
                if wrap == DWRITE_WORD_WRAPPING_NO_WRAP {
                    let trim = DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    };
                    if let Ok(sign) = dwrite.CreateEllipsisTrimmingSign(&fmt) {
                        let _ = fmt.SetTrimming(&trim, &sign);
                    }
                }
            }
            Ok(fmt)
        };

        Ok(Self {
            stock: Default::default(),
            text_format: mk_fmt(13.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
            bold_format: mk_fmt(13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
            small_format: mk_fmt(11.8, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
            tiny_upper_format: mk_fmt(10.8, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
            center_format: mk_fmt(12.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
            center_small_format: mk_fmt(11.8, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
            right_format: mk_fmt(11.8, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
            preview_format: mk_fmt(11.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_WORD_WRAPPING_WRAP)?,
            section_format: mk_fmt(14.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
            dwrite,
            picture: None,
            target: None,
            band_width: 0,
            frame_factory: None,
            strip: None,
            use_dc: false,
            paint_range: (f32::MIN, f32::MAX),
            prefer_hwnd: std::env::var("RUST_EXPLORER_RENDERER").as_deref() == Ok("auto"),
            loaded_theme: None,
            loaded_font_scale: 1.0,
            brush_text: None,
            brush_muted: None,
            brush_accent: None,
            brush_accent_soft: None,
            brush_folder_front: None,
            brush_folder_back: None,
            brush_hover: None,
            brush_bar: None,
            brush_sidebar: None,
            brush_surface: None,
            brush_surface_alt: None,
            brush_card: None,
            brush_pill: None,
            brush_border: None,
            brush_border_strong: None,
            brush_on_accent: None,
            brush_danger: None,
            brush_success: None,
            selection_layouts: [None; 2],
            shell_ext_cache: HashMap::with_capacity(64),
            async_bmp_cache: Default::default(),
            utf16_buf: Vec::with_capacity(256),
            size_buf: String::with_capacity(32),
            date_buf: String::with_capacity(32),
            status_buf: String::with_capacity(128),
        })
    }

    fn rebuild_fonts(&mut self, s: f32) -> Result<()> {
        let mk_fmt = |size: f32,
                      weight: DWRITE_FONT_WEIGHT,
                      align: DWRITE_TEXT_ALIGNMENT,
                      palign: DWRITE_PARAGRAPH_ALIGNMENT,
                      wrap: DWRITE_WORD_WRAPPING|
         -> Result<IDWriteTextFormat> {
            let fmt = unsafe {
                self.dwrite.CreateTextFormat(
                    w!("Segoe UI Variable Text"),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("ru-ru"),
                )?
            };
            unsafe {
                fmt.SetWordWrapping(wrap)?;
                fmt.SetParagraphAlignment(palign)?;
                fmt.SetTextAlignment(align)?;
                if wrap == DWRITE_WORD_WRAPPING_NO_WRAP {
                    let trim = DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    };
                    if let Ok(sign) = self.dwrite.CreateEllipsisTrimmingSign(&fmt) {
                        let _ = fmt.SetTrimming(&trim, &sign);
                    }
                }
            }
            Ok(fmt)
        };

        self.text_format = mk_fmt(13.0 * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?;
        self.bold_format = mk_fmt(13.0 * s, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?;
        self.small_format = mk_fmt(11.8 * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?;
        self.tiny_upper_format = mk_fmt(10.8 * s, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?;
        self.center_format = mk_fmt(12.5 * s, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?;
        self.center_small_format = mk_fmt(11.8 * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?;
        self.right_format = mk_fmt(11.8 * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?;
        self.preview_format = mk_fmt(11.5 * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_WORD_WRAPPING_WRAP)?;
        self.section_format = mk_fmt(14.2 * s, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?;
        self.loaded_font_scale = s;
        Ok(())
    }

    fn ensure_target(
        &mut self,
        hwnd: HWND,
        width: u32,
        height: u32,
        dpi: f32,
        theme: ThemeId,
        font_scale: f32,
    ) -> Result<()> {
        if (self.loaded_font_scale - font_scale).abs() > 0.005 {
            self.rebuild_fonts(font_scale)?;
        }
        // Use 96 logical units per band. This bounds the scratch buffer and
        // keeps text aligned even on a monitor with fractional scaling.
        if self.strip.as_ref().is_some_and(|s| width > s.width || s.height != dpi.max(1.0) as u32) {
            self.release_surface();
        }
        if self.target.is_none() {
            let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi,
                dpiY: dpi,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                hwnd,
                pixelSize: D2D_SIZE_U {
                    width: width.max(1),
                    height: height.max(1),
                },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            let factory = crate::graphics::frame_factory()?;
            self.frame_factory = Some(factory.clone());
            if !self.prefer_hwnd && !self.use_dc {
                if let Ok((strip, target)) = Strip::new(&factory, &rt_props, band_width(0, width), dpi.max(1.0) as u32) {
                    self.strip = Some(strip);
                    self.target = Some(target);
                }
            }
            if self.target.is_none() && !self.prefer_hwnd {
                let props = D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                    ..rt_props
                };
                self.target = unsafe { factory.CreateDCRenderTarget(&props) }
                    .and_then(|dc| dc.cast()).ok();
            }
            if self.target.is_none() {
                self.target = Some(crate::graphics::hwnd_target(&factory, &rt_props, &hwnd_props)?.cast()?);
            }
            self.loaded_theme = None;
            self.shell_ext_cache.clear();
            self.async_bmp_cache.clear();
        }

        if self.loaded_theme != Some(theme) {
            let rt: ID2D1RenderTarget = self.target.as_ref().unwrap().cast()?;
            let p: ThemePalette = theme.palette();
            let mk = |col: D2D1_COLOR_F| -> Result<ID2D1SolidColorBrush> {
                unsafe { rt.CreateSolidColorBrush(&col, None) }
            };
            self.brush_text = Some(mk(p.text)?);
            self.brush_muted = Some(mk(p.muted)?);
            self.brush_accent = Some(mk(p.accent)?);
            self.brush_accent_soft = Some(mk(p.accent_soft)?);
            self.brush_folder_front = Some(mk(p.folder_front)?);
            self.brush_folder_back = Some(mk(p.folder_back)?);
            self.brush_hover = Some(mk(p.hover)?);
            self.brush_bar = Some(mk(p.bar)?);
            self.brush_sidebar = Some(mk(p.sidebar)?);
            let mut surf = p.card;
            surf.a = if theme.is_light() { 0.90 } else { 0.78 };
            self.brush_surface = Some(mk(surf)?);
            let mut surf_alt = p.card;
            surf_alt.a = if theme.is_light() { 0.97 } else { 0.89 };
            self.brush_surface_alt = Some(mk(surf_alt)?);
            self.brush_card = Some(mk(p.card)?);
            self.brush_pill = Some(mk(p.pill)?);
            let mut hair = p.border;
            hair.a = if theme.is_light() { 0.08 } else { 0.08 };
            self.brush_border = Some(mk(hair)?);
            let mut b_strong = p.accent;
            b_strong.a = if theme.is_light() { 0.30 } else { 0.36 };
            self.brush_border_strong = Some(mk(b_strong)?);
            let accent_lum = 0.299 * p.accent.r + 0.587 * p.accent.g + 0.114 * p.accent.b;
            let on_acc = if accent_lum > 0.52 {
                D2D1_COLOR_F { r: 0.05, g: 0.09, b: 0.14, a: 1.0 }
            } else {
                D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }
            };
            self.brush_on_accent = Some(mk(on_acc)?);
            self.brush_danger = Some(mk(p.danger)?);
            self.brush_success = Some(mk(p.success)?);
            self.loaded_theme = Some(theme);
        }
        Ok(())
    }

    pub fn resize(&mut self, width: u32, height: u32, dpi: f32) {
        if let Some(ref target) = self.target {
            unsafe {
                target.SetDpi(dpi, dpi);
                if let Ok(window) = target.cast::<ID2D1HwndRenderTarget>() {
                    let old = window.GetPixelSize();
                    if old.width != width || old.height != height {
                        let _ = window.Resize(&D2D_SIZE_U { width: width.max(1), height: height.max(1) });
                    }
                }
            }
        }
    }

    fn draw_str(
        &mut self,
        target: &ID2D1RenderTarget,
        text: &str,
        format: &IDWriteTextFormat,
        rect: D2D_RECT_F,
        brush: &ID2D1SolidColorBrush,
    ) {
        if self.outside_band(rect) || rect.right <= rect.left + 2.0 {
            return;
        }
        self.utf16_buf.clear();
        self.utf16_buf.extend(text.encode_utf16());
        unsafe {
            target.DrawText(
                &self.utf16_buf,
                format,
                &rect,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    fn get_this_pc_bitmap(&mut self, target: &ID2D1RenderTarget) -> Option<ID2D1Bitmap> {
        if let Some(cached) = self.shell_ext_cache.get("__this_pc__") {
            return cached.clone();
        }
        if self.stock[0].is_none() {
            self.stock[0] = load_this_pc_shell_icon();
        }
        let bmp = self.stock[0].as_ref().and_then(|raw| raw_premul_to_d2d(target, raw));
        self.shell_ext_cache.insert("__this_pc__".to_string(), bmp.clone());
        bmp
    }

    fn get_stock_folder_bitmap(&mut self, target: &ID2D1RenderTarget) -> Option<ID2D1Bitmap> {
        if let Some(cached) = self.shell_ext_cache.get("__dir__") {
            return cached.clone();
        }
        if self.stock[1].is_none() {
            self.stock[1] = load_stock_folder_icon();
        }
        let bmp = self.stock[1].as_ref().and_then(|raw| raw_premul_to_d2d(target, raw));
        self.shell_ext_cache.insert("__dir__".to_string(), bmp.clone());
        bmp
    }

    fn get_stock_drive_bitmap(&mut self, target: &ID2D1RenderTarget) -> Option<ID2D1Bitmap> {
        if let Some(cached) = self.shell_ext_cache.get("__drive__") {
            return cached.clone();
        }
        if self.stock[2].is_none() {
            self.stock[2] = load_stock_fixed_drive_icon();
        }
        let bmp = self.stock[2].as_ref().and_then(|raw| raw_premul_to_d2d(target, raw));
        self.shell_ext_cache.insert("__drive__".to_string(), bmp.clone());
        bmp
    }

    fn get_stock_generic_file_bitmap(
        &mut self,
        target: &ID2D1RenderTarget,
    ) -> Option<ID2D1Bitmap> {
        if let Some(cached) = self.shell_ext_cache.get("__file__") {
            return cached.clone();
        }
        if self.stock[3].is_none() {
            self.stock[3] = load_stock_generic_file_icon();
        }
        let bmp = self.stock[3].as_ref().and_then(|raw| raw_premul_to_d2d(target, raw));
        self.shell_ext_cache.insert("__file__".to_string(), bmp.clone());
        bmp
    }

    fn get_ext_shell_bitmap(
        &mut self,
        target: &ID2D1RenderTarget,
        ext_low: &str,
        is_dir: bool,
        notify_hwnd: HWND,
    ) -> Option<ID2D1Bitmap> {
        if is_dir {
            return self.get_stock_folder_bitmap(target);
        }
        if ext_low.is_empty() {
            return self.get_stock_generic_file_bitmap(target);
        }
        let key = format!("ext:{}", ext_low);
        if let Some(cached) = self.shell_ext_cache.get(&key) {
            return cached.clone();
        }
        if let Some(raw_arc) = query_or_enqueue_ext_shell_icon(ext_low, notify_hwnd) {
            let bmp = raw_premul_to_d2d(target, &raw_arc);
            if self.shell_ext_cache.len() >= 192 {
                self.shell_ext_cache.clear();
            }
            self.shell_ext_cache.insert(key, bmp.clone());
            if bmp.is_some() {
                return bmp;
            }
        }
        self.get_stock_generic_file_bitmap(target)
    }

    fn get_async_path_bitmap(
        &mut self,
        target: &ID2D1RenderTarget,
        path: &Path,
        want_thumb: bool,
        notify_hwnd: HWND,
    ) -> Option<ID2D1Bitmap> {
        let prefix = if want_thumb { "thumb:" } else { "icon:" };
        let key = format!("{}{}", prefix, path.to_string_lossy().to_lowercase());
        if let Some(existing) = self.async_bmp_cache.get(&key) {
            return Some(existing.clone());
        }
        let raw_arc = query_or_enqueue_async_media(path, want_thumb, notify_hwnd)?;
        let bmp = raw_premul_to_d2d(target, &raw_arc)?;
        self.async_bmp_cache.put(key, bmp.clone(), raw_arc.pbgra.len());
        Some(bmp)
    }

    /// Draws a Windows 11 shell icon without EVER calling blocking `SHGetFileInfoW` on the UI thread!
    #[allow(clippy::too_many_arguments)]
    fn draw_entry_shell_icon(
        &mut self,
        target: &ID2D1RenderTarget,
        full_path: Option<&Path>,
        name: &str,
        is_dir: bool,
        x: f32,
        y: f32,
        size: f32,
        opacity: f32,
        notify_hwnd: HWND,
    ) {
        let ext_low = if is_dir {
            String::new()
        } else {
            name.rsplit_once('.')
                .map(|(_, e)| e.to_ascii_lowercase())
                .unwrap_or_default()
        };

        let bmp_opt = if let Some(p) = full_path {
            let ps = p.as_os_str().to_string_lossy();
            let is_drive_root = ps.len() <= 3 && ps.as_bytes().get(1) == Some(&b':');
            if is_this_pc_path(p) {
                self.get_this_pc_bitmap(target)
            } else if is_drive_root {
                self.get_stock_drive_bitmap(target)
            } else if is_dir {
                let icon=crate::library::read().icons.get(p).cloned();
                if let Some(icon)=icon{
                    self.get_async_path_bitmap(target,&icon,false,notify_hwnd).or_else(||self.get_stock_folder_bitmap(target))
                }else if is_special_shell_folder_path(p) {
                    self.get_async_path_bitmap(target, p, false, notify_hwnd)
                        .or_else(|| self.get_stock_folder_bitmap(target))
                } else {
                    self.get_stock_folder_bitmap(target)
                }
            } else if needs_per_file_shell_icon(&ext_low) {
                self.get_async_path_bitmap(target, p, false, notify_hwnd)
                    .or_else(|| self.get_ext_shell_bitmap(target, &ext_low, false, notify_hwnd))
            } else {
                self.get_ext_shell_bitmap(target, &ext_low, false, notify_hwnd)
            }
        } else {
            self.get_ext_shell_bitmap(target, &ext_low, is_dir, notify_hwnd)
        };

        let dst = D2D_RECT_F {
            left: x,
            top: y,
            right: x + size,
            bottom: y + size,
        };
        if let Some(bmp) = bmp_opt {
            unsafe {
                target.DrawBitmap(
                    &bmp,
                    Some(&dst),
                    opacity,
                    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                    None,
                );
            }
        } else if is_dir {
            let b_fb = self.brush_folder_back.as_ref().unwrap().clone();
            let b_ff = self.brush_folder_front.as_ref().unwrap().clone();
            draw_folder_icon(target, x, y + size * 0.10, size / 20.0, &b_fb, &b_ff);
        } else {
            let b_acc = self.brush_accent.as_ref().unwrap().clone();
            let b_soft = self.brush_accent_soft.as_ref().unwrap().clone();
            let b_mut = self.brush_muted.as_ref().unwrap().clone();
            draw_file_icon(target, x + size * 0.10, y + size * 0.05, size / 19.0, &b_acc, &b_soft, &b_mut);
        }
    }

    pub fn render(
        &mut self,
        hwnd: HWND,
        phys_w: u32,
        phys_h: u32,
        dpi: f32,
        frame: &RenderFrame,
        hits: &mut Vec<HitRegion>,
    ) -> Result<()> {
        hits.clear();
        self.selection_layouts = [None; 2];
        self.ensure_target(
            hwnd,
            phys_w,
            phys_h,
            dpi,
            frame.settings.theme,
            frame.settings.font_scale,
        )?;
        let target = self.target.as_ref().unwrap().clone();
        if let Some(strip) = self.strip.take() {
            let result = (|| -> Result<()> {
                let dc = WindowDc::new(hwnd)?;
                for y in (0..phys_h).step_by(strip.height as usize) {
                    let top = y as f32 * 96.0 / dpi;
                    Strip::position(&target, top);
                    self.paint_range = (top - 2., (y + strip.height) as f32 * 96.0 / dpi + 2.);
                    self.paint(&target, phys_w, phys_h, dpi, frame, hits)?;
                    strip.present(dc.1, y, phys_h - y)?;
                }
                Ok(())
            })();
            if result.is_ok() {
                self.strip = Some(strip);
                return result;
            }
            self.release_surface();
            self.use_dc = true;
            return self.render(hwnd, phys_w, phys_h, dpi, frame, hits);
        }
        if let Ok(surface) = target.cast::<ID2D1DCRenderTarget>() {
            let result = (|| -> Result<()> {
                let dc = WindowDc::new(hwnd)?;
                self.band_width = band_width(self.band_width, phys_w);
                for y in (0..phys_h).step_by(BAND_HEIGHT as usize) {
                    self.paint_range = bind_band(&surface, dc.1, self.band_width, y, dpi)?;
                    self.paint(&target, phys_w, phys_h, dpi, frame, hits)?;
                }
                Ok(())
            })();
            if result.is_ok() {
                return result;
            }
            // Some remote displays cannot bind a DC. Retry the whole frame
            // with the original HWND renderer, without mixing brush domains.
            self.release_surface();
            self.prefer_hwnd = true;
            self.ensure_target(hwnd, phys_w, phys_h, dpi, frame.settings.theme, frame.settings.font_scale)?;
        }
        self.paint_range = (f32::MIN, f32::MAX);
        let target = self.target.as_ref().unwrap().clone();
        self.paint(&target, phys_w, phys_h, dpi, frame, hits)
    }

    fn outside_band(&self, rect: D2D_RECT_F) -> bool {
        rect.bottom < self.paint_range.0 || rect.top > self.paint_range.1
    }

    fn paint(
        &mut self,
        surface: &ID2D1RenderTarget,
        phys_w: u32,
        phys_h: u32,
        dpi: f32,
        frame: &RenderFrame,
        hits: &mut Vec<HitRegion>,
    ) -> Result<()> {
        // Each pass rebuilds the same complete hit map in z-order, including
        // controls outside this strip. Only the raster work is culled.
        hits.clear();
        self.selection_layouts = [None; 2];
        let target = surface.clone();
        let scale = dpi / 96.0;
        let w = (phys_w as f32 / scale).max(320.0);
        let h = (phys_h as f32 / scale).max(240.0);

        let b_text = self.brush_text.as_ref().unwrap().clone();
        let b_muted = self.brush_muted.as_ref().unwrap().clone();
        let b_accent = self.brush_accent.as_ref().unwrap().clone();
        let b_soft = self.brush_accent_soft.as_ref().unwrap().clone();
        let b_bar = self.brush_bar.as_ref().unwrap().clone();
        let b_sidebar = self.brush_sidebar.as_ref().unwrap().clone();
        let b_surface = self.brush_surface.as_ref().unwrap().clone();
        let b_surface_alt = self.brush_surface_alt.as_ref().unwrap().clone();
        let b_card = self.brush_card.as_ref().unwrap().clone();
        let b_pill = self.brush_pill.as_ref().unwrap().clone();
        let b_border = self.brush_border.as_ref().unwrap().clone();
        let b_border_strong = self.brush_border_strong.as_ref().unwrap().clone();
        let b_on_accent = self.brush_on_accent.as_ref().unwrap().clone();
        let b_danger = self.brush_danger.as_ref().unwrap().clone();
        let b_success = self.brush_success.as_ref().unwrap().clone();

        let f_bold = self.bold_format.clone();
        let f_small = self.small_format.clone();
        let f_center = self.center_format.clone();
        let f_csmall = self.center_small_format.clone();
        let f_right = self.right_format.clone();
        let f_preview = self.preview_format.clone();

        let mut clear_col = frame.settings.theme.palette().clear;
        if frame.settings.backdrop == BackdropMode::Mica && !frame.settings.theme.is_light() {
            clear_col.a = 0.10;
        }

        let addr_bot = TITLEBAR_H + ADDRBAR_H;

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&clear_col));
            if let Some(view)=frame.viewer {
                self.paint_viewer(&target,view,w,h,scale);
                let hr=target.EndDraw(None,None);
                if hr.is_err(){ self.release_surface(); }
                return hr;
            }

            // Row 1: Translucent Win11 Tab Strip (`0..TITLEBAR_H`)
            target.FillRectangle(
                &D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: TITLEBAR_H },
                &b_bar,
            );
            // Row 2 + Row 3: Elevated Win11 Address & Command Bar (`TITLEBAR_H..HEADER_TOTAL_H`)
            target.FillRectangle(
                &D2D_RECT_F { left: 0.0, top: TITLEBAR_H, right: w, bottom: HEADER_TOTAL_H },
                &b_surface,
            );
            target.DrawLine(
                D2D_POINT_2F { x: 0.0, y: TITLEBAR_H },
                D2D_POINT_2F { x: w, y: TITLEBAR_H },
                &b_border,
                1.0,
                None,
            );
            target.DrawLine(
                D2D_POINT_2F { x: 0.0, y: addr_bot },
                D2D_POINT_2F { x: w, y: addr_bot },
                &b_border,
                1.0,
                None,
            );
            target.DrawLine(
                D2D_POINT_2F { x: 0.0, y: HEADER_TOTAL_H },
                D2D_POINT_2F { x: w, y: HEADER_TOTAL_H },
                &b_border,
                1.0,
                None,
            );
        }

        // ====================================================================
        // 1. ROW 1: WINDOWS 11 BROWSER-STYLE TAB STRIP + CAPTION CONTROLS
        // ====================================================================
        let sb_btn_r = D2D_RECT_F { left: 8.0, top: 6.0, right: 36.0, bottom: TITLEBAR_H - 4.0 };
        unsafe {
            if frame.sidebar_collapsed {
                target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: sb_btn_r, radiusX: 6.0, radiusY: 6.0 },
                    &b_pill,
                );
            }
            let scx = (sb_btn_r.left + sb_btn_r.right) * 0.5;
            let scy = (sb_btn_r.top + sb_btn_r.bottom) * 0.5;
            target.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: scx - 6.5, top: scy - 5.0, right: scx + 6.5, bottom: scy + 5.0 },
                    radiusX: 1.8,
                    radiusY: 1.8,
                },
                if frame.sidebar_collapsed { &b_accent } else { &b_muted },
                1.3,
                None,
            );
            target.DrawLine(
                D2D_POINT_2F { x: scx - 2.2, y: scy - 5.0 },
                D2D_POINT_2F { x: scx - 2.2, y: scy + 5.0 },
                if frame.sidebar_collapsed { &b_accent } else { &b_muted },
                1.3,
                None,
            );
        }
        hits.push(HitRegion {
            left: sb_btn_r.left,
            top: sb_btn_r.top,
            right: sb_btn_r.right,
            bottom: sb_btn_r.bottom,
            is_titlebar_control: true,
            action: ClickAction::ToggleSidebar,
        });

        let mut tx = 42.0;
        let max_tabs_x = (w - 260.0).max(168.0);
        for (idx, t) in frame.tabs.iter().enumerate() {
            let tab_w = (t.title.chars().count() as f32 * 7.2 + 64.0).clamp(124.0, 212.0);
            if tx + tab_w > max_tabs_x {
                break;
            }
            if t.active {
                // Connected Windows 11 tab merging seamlessly into Row 2 (`b_surface`)
                let conn_r = D2D_RECT_F { left: tx, top: 6.0, right: tx + tab_w, bottom: TITLEBAR_H + 6.0 };
                let clip_r = D2D_RECT_F { left: tx - 2.0, top: 4.0, right: tx + tab_w + 2.0, bottom: TITLEBAR_H + 1.0 };
                unsafe {
                    target.PushAxisAlignedClip(&clip_r, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: conn_r, radiusX: 8.0, radiusY: 8.0 },
                        &b_surface,
                    );
                    target.DrawRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: conn_r, radiusX: 8.0, radiusY: 8.0 },
                        &b_border,
                        1.0,
                        None,
                    );
                    target.PopAxisAlignedClip();
                }
            } else if idx > 0 {
                // Subtle vertical tab divider between inactive tabs
                unsafe {
                    target.DrawLine(
                        D2D_POINT_2F { x: tx - 2.0, y: 12.0 },
                        D2D_POINT_2F { x: tx - 2.0, y: TITLEBAR_H - 8.0 },
                        &b_border,
                        1.0,
                        None,
                    );
                }
            }

            let tab_is_dir = !is_this_pc_path(&t.path);
            self.draw_entry_shell_icon(
                &target,
                Some(&t.path),
                &t.title,
                tab_is_dir,
                tx + 11.0,
                12.5,
                16.0,
                if t.active { 1.0 } else { 0.80 },
                frame.notify_hwnd,
            );

            self.draw_str(
                &target,
                &t.title,
                if t.active { &f_bold } else { &f_small },
                D2D_RECT_F { left: tx + 33.0, top: 6.0, right: tx + tab_w - 26.0, bottom: TITLEBAR_H },
                if t.active { &b_text } else { &b_muted },
            );

            if t.color!=0 {
                let (r,g,b)=[(0.3,0.65,1.),(0.3,0.8,0.55),(1.,0.69,0.24),(0.96,0.39,0.42),(0.7,0.48,1.)][t.color as usize-1];
                unsafe{if let Ok(brush)=target.CreateSolidColorBrush(&D2D1_COLOR_F{r,g,b,a:1.},None){
                    target.FillRectangle(&D2D_RECT_F{left:tx+7.,top:5.,right:tx+tab_w-7.,bottom:8.},&brush);
                }}
            }
            if t.pinned {self.draw_str(&target,"◆",&f_csmall,D2D_RECT_F{left:tx+tab_w-25.,top:6.,right:tx+tab_w-5.,bottom:TITLEBAR_H},&b_text);}
            if frame.tabs.len() > 1 && !t.pinned {
                let close_l = tx + tab_w - 25.0;
                self.draw_str(
                    &target,
                    "✕",
                    &f_csmall,
                    D2D_RECT_F { left: close_l, top: 6.0, right: tx + tab_w - 5.0, bottom: TITLEBAR_H },
                    &b_muted,
                );
                hits.push(HitRegion {
                    left: close_l,
                    top: 6.0,
                    right: tx + tab_w,
                    bottom: TITLEBAR_H,
                    is_titlebar_control: true,
                    action: ClickAction::CloseTab(idx),
                });
                hits.push(HitRegion {
                    left: tx,
                    top: 6.0,
                    right: close_l,
                    bottom: TITLEBAR_H,
                    is_titlebar_control: true,
                    action: ClickAction::SelectTab(idx),
                });
            } else {
                hits.push(HitRegion {
                    left: tx,
                    top: 6.0,
                    right: tx + tab_w,
                    bottom: TITLEBAR_H,
                    is_titlebar_control: true,
                    action: ClickAction::SelectTab(idx),
                });
            }
            tx += tab_w + 4.0;
        }

        let plus_r = D2D_RECT_F { left: tx + 2.0, top: 8.0, right: tx + 30.0, bottom: TITLEBAR_H - 4.0 };
        unsafe {
            let cx = (plus_r.left + plus_r.right) * 0.5;
            let cy = (plus_r.top + plus_r.bottom) * 0.5;
            target.DrawLine(D2D_POINT_2F { x: cx - 4.2, y: cy }, D2D_POINT_2F { x: cx + 4.2, y: cy }, &b_muted, 1.4, None);
            target.DrawLine(D2D_POINT_2F { x: cx, y: cy - 4.2 }, D2D_POINT_2F { x: cx, y: cy + 4.2 }, &b_muted, 1.4, None);
        }
        hits.push(HitRegion {
            left: plus_r.left,
            top: plus_r.top,
            right: plus_r.right,
            bottom: plus_r.bottom,
            is_titlebar_control: true,
            action: ClickAction::NewTab,
        });

        let cap_btn_w = 42.0;
        let close_rect = D2D_RECT_F { left: w - cap_btn_w, top: 0.0, right: w, bottom: TITLEBAR_H };
        let max_rect = D2D_RECT_F { left: close_rect.left - cap_btn_w, top: 0.0, right: close_rect.left, bottom: TITLEBAR_H };
        let min_rect = D2D_RECT_F { left: max_rect.left - cap_btn_w, top: 0.0, right: max_rect.left, bottom: TITLEBAR_H };
        let set_rect = D2D_RECT_F { left: min_rect.left - 106.0, top: 6.0, right: min_rect.left - 6.0, bottom: TITLEBAR_H - 6.0 };

        unsafe {
            if frame.settings_open {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: set_rect, radiusX: 6.5, radiusY: 6.5 }, &b_soft);
            }
            if frame.hover_close_btn {
                target.FillRectangle(&close_rect, &b_danger);
            }
            let cy = TITLEBAR_H * 0.5;
            let mcx = (min_rect.left + min_rect.right) * 0.5;
            target.DrawLine(D2D_POINT_2F { x: mcx - 5.0, y: cy }, D2D_POINT_2F { x: mcx + 5.0, y: cy }, &b_muted, 1.2, None);
            let xcx = (max_rect.left + max_rect.right) * 0.5;
            target.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: xcx - 4.5, top: cy - 4.5, right: xcx + 4.5, bottom: cy + 4.5 },
                    radiusX: 1.0,
                    radiusY: 1.0,
                },
                &b_muted,
                1.2,
                None,
            );
            let ccx = (close_rect.left + close_rect.right) * 0.5;
            let c_brush = if frame.hover_close_btn { &b_text } else { &b_muted };
            target.DrawLine(D2D_POINT_2F { x: ccx - 4.5, y: cy - 4.5 }, D2D_POINT_2F { x: ccx + 4.5, y: cy + 4.5 }, c_brush, 1.3, None);
            target.DrawLine(D2D_POINT_2F { x: ccx + 4.5, y: cy - 4.5 }, D2D_POINT_2F { x: ccx - 4.5, y: cy + 4.5 }, c_brush, 1.3, None);
        }
        draw_gear_icon(&target, set_rect.left + 14.0, TITLEBAR_H * 0.5, &b_muted);
        self.draw_str(
            &target,
            crate::lang::t("Настройки","Settings"),
            &f_small,
            D2D_RECT_F { left: set_rect.left + 26.0, top: set_rect.top, right: set_rect.right - 4.0, bottom: set_rect.bottom },
            &b_muted,
        );
        if frame.update_available {
            unsafe {
                target.FillEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F { x: set_rect.left + 19.0, y: set_rect.top + 6.0 },
                        radiusX: 3.0,
                        radiusY: 3.0,
                    },
                    &b_success,
                );
            }
        }

        hits.push(HitRegion { left: set_rect.left, top: set_rect.top, right: set_rect.right, bottom: set_rect.bottom, is_titlebar_control: true, action: ClickAction::ToggleSettings });
        hits.push(HitRegion { left: min_rect.left, top: min_rect.top, right: min_rect.right, bottom: min_rect.bottom, is_titlebar_control: true, action: ClickAction::WinMinimize });
        hits.push(HitRegion { left: max_rect.left, top: max_rect.top, right: max_rect.right, bottom: max_rect.bottom, is_titlebar_control: true, action: ClickAction::WinMaximize });
        hits.push(HitRegion { left: close_rect.left, top: close_rect.top, right: close_rect.right, bottom: close_rect.bottom, is_titlebar_control: true, action: ClickAction::WinClose });

        // ====================================================================
        // 2. ROW 2: WINDOWS 11 ADDRESS BREADCRUMB BAR + SEARCH INPUT
        // ====================================================================
        let active_pane = if let Some(ref sec) = frame.secondary {
            if sec.active_pane { sec } else { &frame.primary }
        } else {
            &frame.primary
        };
        let active_listing = active_pane.listing;
        let on_this_pc = is_this_pc_path(&active_listing.current_path);
        let at_drive_root = is_at_drive_root(&active_listing.current_path);

        let addr_y0 = TITLEBAR_H + 5.0;
        let addr_y1 = addr_bot - 5.0;
        let addr_cy = (addr_y0 + addr_y1) * 0.5;

        // Crisp Cosmic Glass navigation pills: [←] [→] [↑ Вверх] [\ Корень] [↻]
        for (bx, bw, sym, enabled, act) in [
            (8.0, 28.0, "←", frame.can_back, ClickAction::NavBack),
            (40.0, 28.0, "→", frame.can_forward, ClickAction::NavForward),
            (72.0, 64.0, crate::lang::t("↑ Вверх","↑ Up"), !on_this_pc, ClickAction::NavUp),
            (
                140.0,
                72.0,
                "\\ Корень",
                !on_this_pc && !at_drive_root,
                ClickAction::NavRoot,
            ),
            (216.0, 28.0, "↻", true, ClickAction::RefreshBtn),
        ] {
            let r = D2D_RECT_F {
                left: bx,
                top: addr_y0,
                right: bx + bw,
                bottom: addr_y1,
            };
            unsafe {
                target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: r,
                        radiusX: 6.0,
                        radiusY: 6.0,
                    },
                    if enabled { &b_bar } else { &b_surface },
                );
                target.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: r,
                        radiusX: 6.0,
                        radiusY: 6.0,
                    },
                    &b_border,
                    1.0,
                    None,
                );
            }
            self.draw_str(
                &target,
                sym,
                &f_csmall,
                r,
                if enabled { &b_text } else { &b_muted },
            );
            if enabled {
                hits.push(HitRegion {
                    left: r.left,
                    top: r.top,
                    right: r.right,
                    bottom: r.bottom,
                    is_titlebar_control: false,
                    action: act,
                });
            }
        }

        let search_w = if w < 960.0 { 168.0 } else { 224.0 };
        let search_r = D2D_RECT_F { left: w - search_w - 12.0, top: addr_y0, right: w - 12.0, bottom: addr_y1 };
        let addr_box_r = D2D_RECT_F { left: 250.0, top: addr_y0, right: (search_r.left - 8.0).max(310.0), bottom: addr_y1 };

        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: addr_box_r, radiusX: 6.5, radiusY: 6.5 }, &b_bar);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: addr_box_r, radiusX: 6.5, radiusY: 6.5 }, &b_border, 1.0, None);

            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: search_r, radiusX: 6.5, radiusY: 6.5 }, &b_bar);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: search_r, radiusX: 6.5, radiusY: 6.5 }, &b_border, 1.0, None);
            if frame.search_focused {
                // Authentic Windows 11 Fluent 2px bottom accent underline on focused TextBox
                target.DrawLine(
                    D2D_POINT_2F { x: search_r.left + 6.0, y: search_r.bottom - 0.5 },
                    D2D_POINT_2F { x: search_r.right - 6.0, y: search_r.bottom - 0.5 },
                    &b_accent,
                    2.0,
                    None,
                );
            }
        }

        // Root breadcrumb: `💻 Этот компьютер`
        let this_pc_p = PathBuf::from(THIS_PC_SENTINEL);
        self.draw_entry_shell_icon(
            &target,
            Some(&this_pc_p),
            crate::lang::t("Этот компьютер","This PC"),
            false,
            addr_box_r.left + 9.0,
            addr_cy - 8.0,
            16.0,
            1.0,
            frame.notify_hwnd,
        );
        let root_w = 112.0;
        let root_r = D2D_RECT_F {
            left: addr_box_r.left + 29.0,
            top: addr_y0,
            right: (addr_box_r.left + 29.0 + root_w).min(addr_box_r.right - 6.0),
            bottom: addr_y1,
        };
        self.draw_str(
            &target,
            crate::lang::t("Этот компьютер","This PC"),
            if on_this_pc { &f_bold } else { &f_small },
            root_r,
            if on_this_pc { &b_text } else { &b_muted },
        );
        hits.push(HitRegion {
            left: addr_box_r.left + 4.0,
            top: addr_y0,
            right: root_r.right,
            bottom: addr_y1,
            is_titlebar_control: false,
            action: ClickAction::NavPath(this_pc_p.clone()),
        });

        if !on_this_pc {
            let mut cx = root_r.right + 2.0;
            let mut visible_segs = split_path_breadcrumbs(&active_listing.current_path);
            if let Some((first_lbl, _)) = visible_segs.first_mut() {
                let raw_drive = first_lbl.clone();
                if addr_box_r.right - cx > 260.0 {
                    if let Some(d) = frame
                        .drives
                        .iter()
                        .find(|d| d.label.eq_ignore_ascii_case(&raw_drive))
                    {
                        *first_lbl = format!("{}  {}", d.label, d.volume_name);
                    }
                }
            }

            // If deeply nested, ALWAYS keep segment 0 (drive root e.g. `F:`) clickable and skip middle segments!
            let max_avail = (addr_box_r.right - cx - 10.0).max(0.0);
            let total_est: f32 = visible_segs
                .iter()
                .map(|(s, _)| (s.chars().count() as f32 * 7.1 + 28.0).min(175.0))
                .sum();
            let skip_from = if total_est > max_avail && visible_segs.len() > 3 {
                visible_segs.len().saturating_sub(2)
            } else {
                0
            };

            for (si, (display, seg_path)) in visible_segs.iter().enumerate() {
                if si > 0 && si < skip_from {
                    if si == 1 && cx + 22.0 < addr_box_r.right {
                        self.draw_str(&target, "›  …", &f_csmall, D2D_RECT_F { left: cx, top: addr_y0, right: cx + 24.0, bottom: addr_y1 }, &b_muted);
                        cx += 26.0;
                    }
                    continue;
                }
                if cx + 14.0 >= addr_box_r.right - 8.0 {
                    break;
                }
                self.draw_str(&target, "›", &f_csmall, D2D_RECT_F { left: cx, top: addr_y0, right: cx + 12.0, bottom: addr_y1 }, &b_muted);
                cx += 14.0;

                let is_last = si + 1 == visible_segs.len();
                let seg_w = (display.chars().count() as f32 * 7.1 + 14.0).clamp(28.0, 178.0);
                let right_edge = (cx + seg_w).min(addr_box_r.right - 6.0);
                if right_edge <= cx + 16.0 {
                    break;
                }
                let sr = D2D_RECT_F { left: cx, top: addr_y0 + 3.0, right: right_edge, bottom: addr_y1 - 3.0 };
                unsafe {
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: sr, radiusX: 4.5, radiusY: 4.5 },
                        if is_last { &b_soft } else { &b_pill },
                    );
                }
                self.draw_str(
                    &target,
                    display,
                    if is_last { &f_bold } else { &f_small },
                    D2D_RECT_F { left: sr.left + 6.0, top: sr.top, right: sr.right - 4.0, bottom: sr.bottom },
                    if is_last { &b_text } else { &b_muted },
                );
                hits.push(HitRegion {
                    left: sr.left,
                    top: sr.top,
                    right: sr.right,
                    bottom: sr.bottom,
                    is_titlebar_control: false,
                    action: ClickAction::NavPath(seg_path.clone()),
                });
                cx = right_edge + 3.0;
            }
        }

        draw_search_icon(&target, search_r.left + 14.0, addr_cy, if frame.search_focused { &b_accent } else { &b_muted });
        if frame.search_query.is_empty() {
            let ph = if on_this_pc {
                crate::lang::t("Поиск","Search")
            } else if frame.search_focused {
                crate::lang::t("Введите имя файла...","Enter a file name…")
            } else {
                crate::lang::t("Поиск в папке (Ctrl+F)","Search folder (Ctrl+F)")
            };
            self.draw_str(
                &target,
                ph,
                &f_small,
                D2D_RECT_F { left: search_r.left + 28.0, top: addr_y0, right: search_r.right - 8.0, bottom: addr_y1 },
                &b_muted,
            );
        } else {
            self.draw_str(
                &target,
                frame.search_query,
                &f_small,
                D2D_RECT_F { left: search_r.left + 28.0, top: addr_y0, right: search_r.right - 24.0, bottom: addr_y1 },
                &b_text,
            );
            let clr_r = D2D_RECT_F { left: search_r.right - 24.0, top: addr_y0, right: search_r.right - 2.0, bottom: addr_y1 };
            self.draw_str(&target, "✕", &f_csmall, clr_r, &b_muted);
            hits.push(HitRegion { left: clr_r.left, top: clr_r.top, right: clr_r.right, bottom: clr_r.bottom, is_titlebar_control: false, action: ClickAction::ClearSearch });
        }
        hits.push(HitRegion { left: search_r.left, top: search_r.top, right: search_r.right - 24.0, bottom: search_r.bottom, is_titlebar_control: false, action: ClickAction::FocusSearch });

        // ====================================================================
        // 3. ROW 3: WINDOWS 11 BORDERLESS ICON COMMAND BAR
        // ====================================================================
        let cmd_y0 = addr_bot + 4.0;
        let cmd_y1 = HEADER_TOTAL_H - 4.0;
        let cmd_cy = (cmd_y0 + cmd_y1) * 0.5;
        let has_sel = !on_this_pc && (!active_pane.selected_set.is_empty() || active_pane.selected_vis.is_some());
        let compact_cmd = w < 1150.0;

        // Right-side command controls: [⇅ Сортировка] | [☰ ▤ ⊞ | ◫] | [>_] | [◨ Сведения]
        let det_w = if w < 940.0 { 36.0 } else { 96.0 };
        let det_r = D2D_RECT_F { left: w - det_w - 12.0, top: cmd_y0, right: w - 12.0, bottom: cmd_y1 };
        let term_r = D2D_RECT_F { left: det_r.left - 38.0, top: cmd_y0, right: det_r.left - 6.0, bottom: cmd_y1 };
        let view_r = D2D_RECT_F { left: term_r.left - 128.0, top: cmd_y0, right: term_r.left - 6.0, bottom: cmd_y1 };
        let sort_lbl = match frame.sort_col {
            SortColumn::Name => crate::lang::t("⇅ Имя","⇅ Name"),
            SortColumn::Date => crate::lang::t("⇅ Дата","⇅ Date"),
            SortColumn::Size => crate::lang::t("⇅ Размер","⇅ Size"),
        };
        let sort_r = D2D_RECT_F { left: view_r.left - 80.0, top: cmd_y0, right: view_r.left - 6.0, bottom: cmd_y1 };

        let detach_drive = if on_this_pc {
            active_pane.selected_vis.and_then(|i|frame.drives.get(i))
        }else{
            crate::listing::extract_drive_letter(&active_pane.listing.current_path)
                .and_then(|l|frame.drives.iter().find(|d|crate::listing::extract_drive_letter(&d.path)==Some(l)))
        }.and_then(|d|Some((crate::listing::extract_drive_letter(&d.path)?,d.detach?)));
        let detach_width=if detach_drive.is_some() && sort_r.left>305. {if compact_cmd{86.}else{125.}}else{0.};
        // Left-side command controls: [⊕ Создать] | [Вырезать] [Копировать] [Вставить] [Имя] [В ZIP] [Удалить]
        let menu_r=D2D_RECT_F{left:12.,top:cmd_y0,right:104.,bottom:cmd_y1};
        unsafe{target.FillRoundedRectangle(&D2D1_ROUNDED_RECT{rect:menu_r,radiusX:6.,radiusY:6.},&b_soft);}
        self.draw_str(&target,crate::lang::t("☰  Меню","☰  Menu"),&f_center,menu_r,&b_accent);
        hits.push(HitRegion{left:menu_r.left,top:menu_r.top,right:menu_r.right,bottom:menu_r.bottom,is_titlebar_control:false,action:ClickAction::ContextItem(ContextAction::Section(99))});
        let mut lx = menu_r.right + 8.0;
        let new_w = if compact_cmd { 86.0 } else { 96.0 };
        let new_r = D2D_RECT_F { left: lx, top: cmd_y0, right: lx + new_w, bottom: cmd_y1 };
        if !on_this_pc {
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: new_r, radiusX: 6.0, radiusY: 6.0 }, &b_pill);
            }
        }
        let n_brush = if on_this_pc { &b_muted } else { &b_accent };
        draw_cmd_plus_circle(&target, new_r.left + 15.0, cmd_cy, n_brush);
        self.draw_str(
            &target,
            crate::lang::t("Создать","New"),
            &f_small,
            D2D_RECT_F { left: new_r.left + 29.0, top: cmd_y0, right: new_r.right - 4.0, bottom: cmd_y1 },
            if on_this_pc { &b_muted } else { &b_text },
        );
        hits.push(HitRegion { left: new_r.left, top: new_r.top, right: new_r.right, bottom: new_r.bottom, is_titlebar_control: false, action: ClickAction::NewFolderBtn });
        lx = new_r.right + 8.0;

        unsafe {
            target.DrawLine(D2D_POINT_2F { x: lx, y: cmd_cy - 8.0 }, D2D_POINT_2F { x: lx, y: cmd_cy + 8.0 }, &b_border, 1.0, None);
        }
        lx += 8.0;

        let cmd_actions: [(u8, &str, bool, ContextAction); 6] = [
            (0, crate::lang::t("Вырезать","Cut"), has_sel, ContextAction::Cut),
            (1, crate::lang::t("Копировать","Copy"), has_sel, ContextAction::Copy),
            (2, crate::lang::t("Вставить","Paste"), !on_this_pc, ContextAction::Paste),
            (3, crate::lang::t("Имя","Name"), has_sel, ContextAction::Rename),
            (4, crate::lang::t("В ZIP","ZIP"), has_sel, ContextAction::ZipArchive),
            (5, crate::lang::t("Удалить","Delete"), has_sel, ContextAction::Trash),
        ];
        let hidden_commands=crate::library::read().commands;
        for (glyph_id, lbl, enabled, c_act) in cmd_actions {
            if hidden_commands & (1<<glyph_id)!=0{continue}
            let bw = if compact_cmd {
                34.0
            } else {
                (lbl.chars().count() as f32 * 7.6 + 39.0).clamp(58.0, 120.0)
            };
            if lx + bw > sort_r.left - 8.0 - detach_width {
                break;
            }
            let br = D2D_RECT_F { left: lx, top: cmd_y0, right: lx + bw, bottom: cmd_y1 };
            let ic_x = if compact_cmd { (br.left + br.right) * 0.5 } else { br.left + 14.0 };
            let ic_brush = if !enabled {
                &b_muted
            } else if glyph_id == 5 {
                &b_danger
            } else {
                &b_accent
            };
            draw_win11_cmd_glyph(&target, glyph_id, ic_x, cmd_cy, ic_brush);
            if !compact_cmd {
                self.draw_str(
                    &target,
                    lbl,
                    &f_small,
                    D2D_RECT_F { left: br.left + 27.0, top: cmd_y0, right: br.right - 4.0, bottom: cmd_y1 },
                    if enabled { &b_text } else { &b_muted },
                );
            }
            if enabled {
                hits.push(HitRegion {
                    left: br.left,
                    top: br.top,
                    right: br.right,
                    bottom: br.bottom,
                    is_titlebar_control: false,
                    action: ClickAction::ContextItem(c_act),
                });
            }
            lx += bw + 4.0;
        }

        if let Some((letter,kind))=detach_drive.filter(|_|detach_width>0.) {
            use crate::listing::Detach;
            let r=D2D_RECT_F{left:sort_r.left-detach_width-4.,right:sort_r.left-8.,top:cmd_y0,bottom:cmd_y1};
            let caption=if compact_cmd{format!("⏏  {letter}:")}else{
                let verb=match kind{
                    Detach::Usb|Detach::Optical=>crate::lang::t("Извлечь","Eject"),
                    _=>crate::lang::t("Отключить","Disconnect"),
                };
                format!("{verb}  {letter}:")
            };
            unsafe{target.FillRoundedRectangle(&D2D1_ROUNDED_RECT{rect:r,radiusX:5.,radiusY:5.},&b_pill);}
            self.draw_str(&target,&caption,&f_csmall,r,&b_accent);
            hits.push(HitRegion{left:r.left,top:r.top,right:r.right,bottom:r.bottom,is_titlebar_control:false,action:ClickAction::ContextItem(ContextAction::DetachDrive(letter,kind))});
        }

        // Right Command Bar Controls
        self.draw_str(&target, sort_lbl, &f_csmall, sort_r, if on_this_pc { &b_muted } else { &b_text });
        if !on_this_pc {
            hits.push(HitRegion { left: sort_r.left, top: sort_r.top, right: sort_r.right, bottom: sort_r.bottom, is_titlebar_control: false, action: ClickAction::CycleSort });
        }

        // Determine highlighted ViewMode on Command Bar (for This PC, shows the selected drive's saved ViewMode!)
        let highlighted_vm = if on_this_pc {
            active_pane
                .selected_vis
                .and_then(|vi| frame.drives.get(vi))
                .map(|d| frame.settings.view_for_path(&d.path))
                .unwrap_or(frame.active_view_mode)
        } else {
            frame.active_view_mode
        };

        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: view_r, radiusX: 6.5, radiusY: 6.5 }, &b_pill);
        }
        for (dx, vm) in [(0.0, ViewMode::List), (29.0, ViewMode::Tiles), (58.0, ViewMode::Grid)] {
            let vr = D2D_RECT_F { left: view_r.left + 3.0 + dx, top: cmd_y0 + 2.5, right: view_r.left + 29.5 + dx, bottom: cmd_y1 - 2.5 };
            let active = highlighted_vm == vm;
            if active {
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: vr, radiusX: 5.0, radiusY: 5.0 }, &b_soft);
                }
            }
            let icx = (vr.left + vr.right) * 0.5;
            let ibrush = if active { &b_accent } else { &b_muted };
            match vm {
                ViewMode::List => draw_view_list_icon(&target, icx, cmd_cy, ibrush),
                ViewMode::Tiles => draw_view_tiles_icon(&target, icx, cmd_cy, ibrush),
                ViewMode::Grid => draw_view_grid_icon(&target, icx, cmd_cy, ibrush),
            }
            hits.push(HitRegion { left: vr.left, top: vr.top, right: vr.right, bottom: vr.bottom, is_titlebar_control: false, action: ClickAction::SetViewMode(vm) });
        }
        // Subtle separator + 2-pane toggle button `[◫]`
        unsafe {
            target.DrawLine(
                D2D_POINT_2F { x: view_r.left + 92.5, y: cmd_cy - 7.0 },
                D2D_POINT_2F { x: view_r.left + 92.5, y: cmd_cy + 7.0 },
                &b_border,
                1.0,
                None,
            );
        }
        let dual_vr = D2D_RECT_F { left: view_r.left + 96.0, top: cmd_y0 + 2.5, right: view_r.right - 3.0, bottom: cmd_y1 - 2.5 };
        if frame.settings.dual_pane {
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: dual_vr, radiusX: 5.0, radiusY: 5.0 }, &b_soft);
            }
        }
        draw_view_dual_icon(
            &target,
            (dual_vr.left + dual_vr.right) * 0.5,
            cmd_cy,
            if frame.settings.dual_pane { &b_accent } else { &b_muted },
        );
        hits.push(HitRegion { left: dual_vr.left, top: dual_vr.top, right: dual_vr.right, bottom: dual_vr.bottom, is_titlebar_control: false, action: ClickAction::ToggleDualPane });

        self.draw_str(&target, ">_", &f_center, term_r, &b_text);
        hits.push(HitRegion { left: term_r.left, top: term_r.top, right: term_r.right, bottom: term_r.bottom, is_titlebar_control: false, action: ClickAction::OpenTerminalHere });

        unsafe {
            target.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: det_r, radiusX: 6.5, radiusY: 6.5 },
                if frame.settings.show_inspector { &b_soft } else { &b_pill },
            );
            let dcx = if det_w < 50.0 { (det_r.left + det_r.right) * 0.5 } else { det_r.left + 15.0 };
            let d_brush = if frame.settings.show_inspector { &b_accent } else { &b_muted };
            target.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: dcx - 6.0, top: cmd_cy - 4.8, right: dcx + 6.0, bottom: cmd_cy + 4.8 },
                    radiusX: 1.8,
                    radiusY: 1.8,
                },
                d_brush,
                1.3,
                None,
            );
            target.DrawLine(D2D_POINT_2F { x: dcx + 1.8, y: cmd_cy - 4.8 }, D2D_POINT_2F { x: dcx + 1.8, y: cmd_cy + 4.8 }, d_brush, 1.3, None);
        }
        if det_w >= 50.0 {
            self.draw_str(
                &target,
                crate::lang::t("Сведения","Details"),
                &f_small,
                D2D_RECT_F { left: det_r.left + 26.0, top: cmd_y0, right: det_r.right - 4.0, bottom: cmd_y1 },
                if frame.settings.show_inspector { &b_accent } else { &b_text },
            );
        }
        hits.push(HitRegion { left: det_r.left, top: det_r.top, right: det_r.right, bottom: det_r.bottom, is_titlebar_control: false, action: ClickAction::ToggleInspector });

        // ====================================================================
        // 4. SEAMLESS BORDERLESS WINDOWS 11 BODY (TREE | CANVAS | DETAILS)
        // ====================================================================
        let body_top = HEADER_TOTAL_H;
        let body_bot = (h - STATUS_H).max(body_top + 40.0);
        let show_sidebar = !frame.sidebar_collapsed && w >= 620.0;
        let min_for_insp = if frame.settings.dual_pane { 1060.0 } else { 820.0 };
        let show_insp = frame.settings.show_inspector && w >= min_for_insp && frame.inspector.is_some();

        let content_right = if show_insp { w - INSPECTOR_W } else { w };
        let content_left=if show_sidebar {sidebar_width(frame.settings.sidebar_width as f32,content_right,frame.settings.dual_pane)} else {0.0};

        // Left Navigation Tree (Borderless Mica Surface + 1px hairline)
        if show_sidebar {
            unsafe {
                target.FillRectangle(
                    &D2D_RECT_F { left: 0.0, top: body_top, right: content_left, bottom: body_bot },
                    &b_sidebar,
                );
                target.DrawLine(
                    D2D_POINT_2F { x: content_left, y: body_top },
                    D2D_POINT_2F { x: content_left, y: body_bot },
                    &b_border,
                    1.0,
                    None,
                );
            }

            let mut sy = body_top + 10.0;

            // Top item: `💻 Этот компьютер`
            let tpc_r = D2D_RECT_F { left: 8.0, top: sy, right: content_left - 8.0, bottom: sy + 30.0 };
            if on_this_pc {
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: tpc_r, radiusX: 6.0, radiusY: 6.0 }, &b_soft);
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F { left: tpc_r.left, top: sy + 7.0, right: tpc_r.left + 3.0, bottom: sy + 23.0 },
                            radiusX: 1.5,
                            radiusY: 1.5,
                        },
                        &b_accent,
                    );
                }
            }
            self.draw_entry_shell_icon(
                &target,
                Some(&this_pc_p),
                crate::lang::t("Этот компьютер","This PC"),
                false,
                18.0,
                sy + 6.0,
                18.0,
                1.0,
                frame.notify_hwnd,
            );
            self.draw_str(
                &target,
                crate::lang::t("Этот компьютер","This PC"),
                if on_this_pc { &f_bold } else { &f_small },
                D2D_RECT_F { left: 44.0, top: sy, right: content_left - 12.0, bottom: sy + 30.0 },
                &b_text,
            );
            hits.push(HitRegion {
                left: tpc_r.left,
                top: tpc_r.top,
                right: tpc_r.right,
                bottom: tpc_r.bottom,
                is_titlebar_control: false,
                action: ClickAction::NavPath(this_pc_p.clone()),
            });
            sy += 34.0;

            let net = D2D_RECT_F { left: 8., top: sy, right: content_left - 8., bottom: sy + 30. };
            let on_net = frame.context_menu.as_ref().is_some_and(|cm| cm.items.iter().any(|i|i.action==ContextAction::BrowseNetwork));
            if on_net {
                unsafe { target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: net, radiusX: 6., radiusY: 6. }, &b_soft); }
            }
            self.draw_str(&target, "◎", &f_bold, D2D_RECT_F {left:18.,right:42.,..net}, &b_accent);
            self.draw_str(&target,crate::lang::t("Сеть","Network"),&f_small,D2D_RECT_F {left:44.,..net},&b_text);
            self.draw_str(&target,"›",&f_bold,D2D_RECT_F {left:net.right-16.,..net},&b_muted);
            hits.push(HitRegion{left:net.left,top:net.top,right:net.right,bottom:net.bottom,is_titlebar_control:false,action:ClickAction::ContextItem(ContextAction::Section(9))});
            sy += 34.0;
            let pin=D2D_RECT_F{left:8.0,top:sy,right:content_left-8.0,bottom:sy+24.0};
            self.draw_str(&target,crate::lang::t("  ＋  Избранное","  ＋  Favorites"),&f_small,pin,&b_muted);
            hits.push(HitRegion{left:pin.left,top:pin.top,right:pin.right,bottom:pin.bottom,is_titlebar_control:false,action:ClickAction::PinHere});
            sy+=26.0;
            // Pinned Favorites with real Windows 11 colorful folder icons
            for fav in frame.favorites {
                if sy + 30.0 > body_bot - 140.0 {
                    break;
                }
                let is_cur = !on_this_pc && active_listing.current_path == fav.path;
                let fr = D2D_RECT_F { left: 8.0, top: sy, right: content_left - 8.0, bottom: sy + 29.0 };
                if is_cur {
                    unsafe {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: fr, radiusX: 6.0, radiusY: 6.0 }, &b_soft);
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F { left: fr.left, top: sy + 7.0, right: fr.left + 3.0, bottom: sy + 22.0 },
                                radiusX: 1.5,
                                radiusY: 1.5,
                            },
                            &b_accent,
                        );
                    }
                }
                self.draw_entry_shell_icon(
                    &target,
                    Some(&fav.path),
                    &fav.label,
                    true,
                    18.0,
                    sy + 5.5,
                    18.0,
                    1.0,
                    frame.notify_hwnd,
                );
                self.draw_str(
                    &target,
                    &fav.label,
                    if is_cur { &f_bold } else { &f_small },
                    D2D_RECT_F { left: 44.0, top: sy, right: content_left - 12.0, bottom: sy + 29.0 },
                    &b_text,
                );
                hits.push(HitRegion {
                    left: fr.left,
                    top: fr.top,
                    right: fr.right,
                    bottom: fr.bottom,
                    is_titlebar_control: false,
                    action: ClickAction::NavPath(fav.path.clone()),
                });
                sy += 30.0;
            }

            // Hairline divider before compact borderless Drives
            sy += 6.0;
            unsafe {
                target.DrawLine(
                    D2D_POINT_2F { x: 16.0, y: sy },
                    D2D_POINT_2F { x: content_left - 16.0, y: sy },
                    &b_border,
                    1.0,
                    None,
                );
            }
            sy += 8.0;

            let drv_top = sy;
            let drv_bot = (body_bot - 6.0).max(drv_top + 32.0);
            let drv_clip_r = D2D_RECT_F {
                left: 0.0,
                top: drv_top,
                right: content_left,
                bottom: drv_bot,
            };
            unsafe {
                target.PushAxisAlignedClip(&drv_clip_r, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            }

            let mut dy_drv = drv_top - frame.sidebar_scroll_y;
            for drv in frame.drives {
                let row_bot = dy_drv + 31.0;
                if row_bot > drv_top && dy_drv < drv_bot {
                    let on_this_drive =
                        !on_this_pc && active_listing.current_path.starts_with(&drv.path);
                    let dr = D2D_RECT_F {
                        left: 8.0,
                        top: dy_drv,
                        right: content_left - 8.0,
                        bottom: row_bot,
                    };
                    if on_this_drive {
                        unsafe {
                            target.FillRoundedRectangle(
                                &D2D1_ROUNDED_RECT { rect: dr, radiusX: 6.0, radiusY: 6.0 },
                                &b_soft,
                            );
                            target.FillRoundedRectangle(
                                &D2D1_ROUNDED_RECT {
                                    rect: D2D_RECT_F {
                                        left: dr.left,
                                        top: dy_drv + 7.0,
                                        right: dr.left + 3.0,
                                        bottom: dy_drv + 24.0,
                                    },
                                    radiusX: 1.5,
                                    radiusY: 1.5,
                                },
                                &b_accent,
                            );
                        }
                    }
                    self.draw_entry_shell_icon(
                        &target,
                        Some(&drv.path),
                        &drv.label,
                        true,
                        18.0,
                        dy_drv + 5.5,
                        18.0,
                        1.0,
                        frame.notify_hwnd,
                    );
                    let is_optical = drv.volume_name == crate::lang::t("Оптический привод","Optical drive")
                        || drv.hw_info.contains("UDF")
                        || drv.hw_info.contains("CDFS");
                    let nav_title = if drv.volume_name == crate::lang::t("Оптический привод","Optical drive") {
                        format!("{}  DVD/ISO", drv.label)
                    } else {
                        format!("{}  {}", drv.label, drv.volume_name)
                    };
                    self.draw_str(
                        &target,
                        &nav_title,
                        if on_this_drive { &f_bold } else { &f_small },
                        D2D_RECT_F {
                            left: 44.0,
                            top: dy_drv,
                            right: content_left - 44.0,
                            bottom: dy_drv + 26.0,
                        },
                        &b_text,
                    );
                    let is_high = drv.used_ratio > 0.85 && !is_optical && !drv.is_sleeping;
                    let pct_txt = if drv.is_sleeping {
                        crate::lang::t("сон","idle").to_string()
                    } else if is_optical {
                        "ISO".to_string()
                    } else {
                        format!("{:.0}%", (drv.used_ratio * 100.0).round())
                    };
                    self.draw_str(
                        &target,
                        &pct_txt,
                        &f_right,
                        D2D_RECT_F {
                            left: content_left - 44.0,
                            top: dy_drv,
                            right: content_left - 14.0,
                            bottom: dy_drv + 26.0,
                        },
                        if is_high { &b_danger } else { &b_muted },
                    );

                    // Subtle 2px micro-bar under drive label (zero heavy borders!)
                    let bar_bg = D2D_RECT_F {
                        left: 44.0,
                        top: dy_drv + 25.5,
                        right: content_left - 14.0,
                        bottom: dy_drv + 27.5,
                    };
                    let fill_w =
                        (bar_bg.right - bar_bg.left) * drv.used_ratio.clamp(0.03, 1.0);
                    let bar_fg = D2D_RECT_F {
                        left: 44.0,
                        top: dy_drv + 25.5,
                        right: 44.0 + fill_w,
                        bottom: dy_drv + 27.5,
                    };
                    unsafe {
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: bar_bg, radiusX: 1.0, radiusY: 1.0 },
                            &b_pill,
                        );
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: bar_fg, radiusX: 1.0, radiusY: 1.0 },
                            if is_high { &b_danger } else { &b_accent },
                        );
                    }

                    hits.push(HitRegion {
                        left: dr.left,
                        top: dr.top.max(drv_top),
                        right: dr.right,
                        bottom: dr.bottom.min(drv_bot),
                        is_titlebar_control: false,
                        action: ClickAction::NavPath(drv.path.clone()),
                    });
                }
                dy_drv += 33.0;
            }

            // Thin sidebar drives scrollbar indicator when 12+ drives exist
            let drv_avail_h = (drv_bot - drv_top).max(32.0);
            let drv_content_h = (frame.drives.len() as f32) * 33.0;
            if drv_content_h > drv_avail_h + 4.0 {
                let thumb_h = ((drv_avail_h / drv_content_h) * drv_avail_h).clamp(20.0, drv_avail_h.max(20.0));
                let max_sc = (drv_content_h - drv_avail_h).max(1.0);
                let ratio = (frame.sidebar_scroll_y / max_sc).clamp(0.0, 1.0);
                let ty = drv_top + ratio * (drv_avail_h - thumb_h);
                let sb_r = D2D_RECT_F {
                    left: content_left - 4.5,
                    top: ty,
                    right: content_left - 1.8,
                    bottom: ty + thumb_h,
                };
                unsafe {
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: sb_r, radiusX: 1.4, radiusY: 1.4 },
                        &b_muted,
                    );
                }
            }

            unsafe {
                target.PopAxisAlignedClip();
                let cy=(body_top+body_bot)*0.5;
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT{
                    rect:D2D_RECT_F{left:content_left-3.,right:content_left,top:cy-16.,bottom:cy+16.},
                    radiusX:1.5,radiusY:1.5
                },if frame.sidebar_resizing{&b_accent}else{&b_muted});
            }
        }

        // Main Seamless File Canvas (`content_left .. content_right`)
        let canvas_r = D2D_RECT_F { left: content_left, top: body_top, right: content_right, bottom: body_bot };
        unsafe {
            target.FillRectangle(&canvas_r, &b_surface_alt);
        }

        if frame.settings.dual_pane && frame.secondary.is_some() {
            let split = frame.dual_split.clamp(0.24, 0.76);
            let mid = (content_left + (content_right - content_left) * split).round();
            let sec_ref = frame.secondary.as_ref().unwrap();
            self.draw_pane(
                &target,
                0,
                &frame.primary,
                frame.settings,
                frame.favorites,
                frame.drives,
                frame.primary.view_mode,
                frame.settings.icon_scale,
                frame.sort_col,
                frame.sort_asc,
                frame.can_back,
                frame.loading_anim_tick,
                D2D_RECT_F { left: content_left, top: body_top, right: mid - 1.0, bottom: body_bot },
                true,
                frame.notify_hwnd,
                hits,
            );
            unsafe {
                target.DrawLine(
                    D2D_POINT_2F { x: mid, y: body_top },
                    D2D_POINT_2F { x: mid, y: body_bot },
                    &b_border,
                    1.5,
                    None,
                );
                // Draggable splitter pill grip in the middle
                let mcy = (body_top + body_bot) * 0.5;
                target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: mid - 1.5, top: mcy - 16.0, right: mid + 1.5, bottom: mcy + 16.0 },
                        radiusX: 1.5,
                        radiusY: 1.5,
                    },
                    &b_muted,
                );
            }
            self.draw_pane(
                &target,
                1,
                sec_ref,
                frame.settings,
                frame.favorites,
                frame.drives,
                sec_ref.view_mode,
                frame.settings.icon_scale,
                frame.sort_col,
                frame.sort_asc,
                frame.can_back,
                frame.loading_anim_tick,
                D2D_RECT_F { left: mid + 1.0, top: body_top, right: content_right, bottom: body_bot },
                true,
                frame.notify_hwnd,
                hits,
            );
        } else {
            self.draw_pane(
                &target,
                0,
                &frame.primary,
                frame.settings,
                frame.favorites,
                frame.drives,
                frame.primary.view_mode,
                frame.settings.icon_scale,
                frame.sort_col,
                frame.sort_asc,
                frame.can_back,
                frame.loading_anim_tick,
                canvas_r,
                false,
                frame.notify_hwnd,
                hits,
            );
        }

        // Right Windows 11 Details Pane («Сведения» — clean borderless panel toggled by button!)
        if show_insp {
            let insp = frame.inspector.as_ref().unwrap();
            let ix0 = content_right;
            let ix1 = w;
            unsafe {
                target.FillRectangle(
                    &D2D_RECT_F { left: ix0, top: body_top, right: ix1, bottom: body_bot },
                    &b_sidebar,
                );
                target.DrawLine(
                    D2D_POINT_2F { x: ix0, y: body_top },
                    D2D_POINT_2F { x: ix0, y: body_bot },
                    &b_border,
                    1.0,
                    None,
                );
            }

            let (_badge_s, rich_kind, _is_dimmed, _is_special) =
                classify_entry(insp.name, insp.is_dir, false);
            let ext_low = if insp.is_dir {
                String::new()
            } else {
                insp.name
                    .rsplit_once('.')
                    .map(|(_, e)| e.to_ascii_lowercase())
                    .unwrap_or_default()
            };

            let thumb_opt = if !insp.is_dir && is_thumbnail_image_ext(&ext_low) {
                self.get_async_path_bitmap(&target, insp.full_path, true, frame.notify_hwnd)
            } else {
                None
            };

            let mut dy = body_top + 14.0;
            if let Some(bmp) = thumb_opt {
                let box_r = D2D_RECT_F { left: ix0 + 16.0, top: dy, right: ix1 - 16.0, bottom: dy + 132.0 };
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: box_r, radiusX: 8.0, radiusY: 8.0 }, &b_bar);
                }
                draw_bitmap_aspect_fit(&target, &bmp, D2D_RECT_F { left: box_r.left + 6.0, top: box_r.top + 6.0, right: box_r.right - 6.0, bottom: box_r.bottom - 6.0 }, 1.0);
                dy += 142.0;
            } else {
                self.draw_entry_shell_icon(
                    &target,
                    Some(insp.full_path),
                    insp.name,
                    insp.is_dir,
                    ix0 + 18.0,
                    dy,
                    44.0,
                    1.0,
                    frame.notify_hwnd,
                );
                dy += 54.0;
            }

            self.draw_str(
                &target,
                insp.name,
                &f_bold,
                D2D_RECT_F { left: ix0 + 18.0, top: dy, right: ix1 - 16.0, bottom: dy + 22.0 },
                &b_text,
            );
            dy += 22.0;
            let kind_display = if rich_kind == crate::lang::t("Файл данных","Data file") && !insp.kind_label.is_empty() {
                insp.kind_label
            } else {
                rich_kind
            };
            self.draw_str(
                &target,
                kind_display,
                &f_small,
                D2D_RECT_F { left: ix0 + 18.0, top: dy, right: ix1 - 16.0, bottom: dy + 19.0 },
                &b_muted,
            );
            dy += 26.0;

            unsafe {
                target.DrawLine(D2D_POINT_2F { x: ix0 + 18.0, y: dy }, D2D_POINT_2F { x: ix1 - 18.0, y: dy }, &b_border, 1.0, None);
            }
            dy += 10.0;

            for (k, v) in [(crate::lang::t("Размер","Size"), insp.size_str), (crate::lang::t("Изменён","Modified"), insp.date_str)] {
                self.draw_str(&target, k, &f_small, D2D_RECT_F { left: ix0 + 18.0, top: dy, right: ix0 + 96.0, bottom: dy + 22.0 }, &b_muted);
                self.draw_str(&target, v, &f_small, D2D_RECT_F { left: ix0 + 98.0, top: dy, right: ix1 - 16.0, bottom: dy + 22.0 }, &b_text);
                dy += 24.0;
            }

            dy += 6.0;
            unsafe {
                target.DrawLine(D2D_POINT_2F { x: ix0 + 18.0, y: dy }, D2D_POINT_2F { x: ix1 - 18.0, y: dy }, &b_border, 1.0, None);
            }
            dy += 10.0;

            let prev_bot = (body_bot - 76.0).max(dy + 20.0);
            if prev_bot > dy + 24.0 {
                self.draw_str(
                    &target,
                    insp.preview_text,
                    &f_preview,
                    D2D_RECT_F { left: ix0 + 18.0, top: dy, right: ix1 - 16.0, bottom: prev_bot },
                    &b_muted,
                );
            }

            let mid_ix = (ix0 + ix1) * 0.5;
            let open_r = D2D_RECT_F { left: ix0 + 16.0, top: body_bot - 68.0, right: ix1 - 16.0, bottom: body_bot - 40.0 };
            let act_l_r = D2D_RECT_F { left: ix0 + 16.0, top: body_bot - 34.0, right: mid_ix - 3.0, bottom: body_bot - 8.0 };
            let act_r_r = D2D_RECT_F { left: mid_ix + 3.0, top: body_bot - 34.0, right: ix1 - 16.0, bottom: body_bot - 8.0 };
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: open_r, radiusX: 6.5, radiusY: 6.5 }, &b_accent);
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: act_l_r, radiusX: 6.5, radiusY: 6.5 }, &b_pill);
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: act_r_r, radiusX: 6.5, radiusY: 6.5 }, &b_pill);
            }
            self.draw_str(&target, crate::lang::t("Открыть","Open"), &f_center, open_r, &b_on_accent);
            self.draw_str(&target, crate::lang::t(">_ Терминал",">_ Terminal"), &f_csmall, act_l_r, &b_text);
            self.draw_str(&target, crate::lang::t("Копия пути","Copy path"), &f_csmall, act_r_r, &b_text);

            hits.push(HitRegion { left: open_r.left, top: open_r.top, right: open_r.right, bottom: open_r.bottom, is_titlebar_control: false, action: ClickAction::OpenSelected });
            hits.push(HitRegion { left: act_l_r.left, top: act_l_r.top, right: act_l_r.right, bottom: act_l_r.bottom, is_titlebar_control: false, action: ClickAction::ContextItem(ContextAction::OpenTerminal) });
            hits.push(HitRegion { left: act_r_r.left, top: act_r_r.top, right: act_r_r.right, bottom: act_r_r.bottom, is_titlebar_control: false, action: ClickAction::ContextItem(ContextAction::CopyPath) });
        }

        // Live Non-Blocking File Transfer / Operation Card (Windows 11 Fluent Floating Progress Pill)
        let mut toast_bottom_y = body_bot - 12.0;
        if let Some(ref fob) = frame.file_op_banner {
            let cw = 396.0_f32.min((w - 36.0).max(240.0));
            let ch = 76.0;
            let cr = D2D_RECT_F {
                left: (content_right - cw - 16.0).max(16.0),
                top: body_bot - ch - 12.0,
                right: (content_right - 16.0).max(256.0),
                bottom: body_bot - 12.0,
            };
            toast_bottom_y = cr.top - 8.0;

            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: cr, radiusX: 10.0, radiusY: 10.0 }, &b_card);
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: cr, radiusX: 10.0, radiusY: 10.0 }, &b_border_strong, 1.1, None);
            }

            let cancel_w = if fob.cancellable { 74.0 } else { 0.0 };
            let text_right = if fob.cancellable {
                cr.right - cancel_w - 18.0
            } else {
                cr.right - 14.0
            };

            self.draw_str(
                &target,
                fob.headline,
                &f_bold,
                D2D_RECT_F { left: cr.left + 14.0, top: cr.top + 8.0, right: text_right, bottom: cr.top + 28.0 },
                &b_text,
            );
            self.draw_str(
                &target,
                fob.detail,
                &f_small,
                D2D_RECT_F { left: cr.left + 14.0, top: cr.top + 28.0, right: text_right, bottom: cr.top + 48.0 },
                &b_muted,
            );

            if fob.cancellable {
                let btn_r = D2D_RECT_F {
                    left: cr.right - cancel_w - 12.0,
                    top: cr.top + 12.0,
                    right: cr.right - 12.0,
                    bottom: cr.top + 38.0,
                };
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: btn_r, radiusX: 6.0, radiusY: 6.0 }, &b_pill);
                    target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: btn_r, radiusX: 6.0, radiusY: 6.0 }, &b_border, 1.0, None);
                }
                self.draw_str(&target, crate::lang::t("Отмена","Cancel"), &f_csmall, btn_r, &b_danger);
                hits.push(HitRegion {
                    left: btn_r.left,
                    top: btn_r.top,
                    right: btn_r.right,
                    bottom: btn_r.bottom,
                    is_titlebar_control: false,
                    action: ClickAction::CancelFileOp,
                });
            }

            // Progress track & fill
            let bar_track = D2D_RECT_F {
                left: cr.left + 14.0,
                top: cr.bottom - 16.0,
                right: cr.right - 14.0,
                bottom: cr.bottom - 10.0,
            };
            let track_w = (bar_track.right - bar_track.left).max(16.0);
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: bar_track, radiusX: 3.0, radiusY: 3.0 }, &b_pill);
                if fob.indeterminate {
                    let phase = ((fob.anim_tick % 20) as f32) / 20.0;
                    let seg_w = (track_w * 0.34).max(32.0);
                    let travel = track_w + seg_w;
                    let bt_r = bar_track.right.max(bar_track.left);
                    let fx0 = (bar_track.left - seg_w + travel * phase).clamp(bar_track.left, bt_r);
                    let fx1 = (bar_track.left + travel * phase).clamp(bar_track.left, bt_r);
                    if fx1 > fx0 + 1.0 {
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F { left: fx0, top: bar_track.top, right: fx1, bottom: bar_track.bottom },
                                radiusX: 3.0,
                                radiusY: 3.0,
                            },
                            &b_accent,
                        );
                    }
                } else {
                    let fill_w = (track_w * fob.ratio.clamp(0.02, 1.0)).min(track_w);
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F { left: bar_track.left, top: bar_track.top, right: bar_track.left + fill_w, bottom: bar_track.bottom },
                            radiusX: 3.0,
                            radiusY: 3.0,
                        },
                        &b_accent,
                    );
                }
            }
        }

        // Toast Banner
        if let Some(toast_msg) = frame.toast {
            let tw = (toast_msg.chars().count() as f32 * 7.2 + 36.0).clamp(180.0, (w - 40.0).max(200.0));
            let tr = D2D_RECT_F {
                left: (content_right - tw - 16.0).max(16.0),
                top: toast_bottom_y - 32.0,
                right: (content_right - 16.0).max(200.0),
                bottom: toast_bottom_y,
            };
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: tr, radiusX: 8.0, radiusY: 8.0 }, &b_card);
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: tr, radiusX: 8.0, radiusY: 8.0 }, &b_border_strong, 1.0, None);
            }
            self.draw_str(&target, toast_msg, &f_center, tr, &b_text);
        }

        // ====================================================================
        // 5. CLEAN WINDOWS 11 STATUS BAR
        // ====================================================================
        unsafe {
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: h - STATUS_H, right: w, bottom: h }, &b_surface);
            target.DrawLine(D2D_POINT_2F { x: 0.0, y: h - STATUS_H }, D2D_POINT_2F { x: w, y: h - STATUS_H }, &b_border, 1.0, None);
        }

        let mut st = std::mem::take(&mut self.status_buf);
        st.clear();
        if on_this_pc {
            if let Some(vi) = active_pane.selected_vis {
                if let Some(drv) = frame.drives.get(vi) {
                    if drv.hw_info.is_empty() {
                        let _ = status_label!(st,"Выбрано: {} ({})  •  {}  •  Двойной клик / Enter — открыть","Selected {} ({})  •  {}  •  Double-click or Enter to open",
                            drv.volume_name, drv.label, drv.free_line
                        );
                    } else {
                        let _ = status_label!(st,"Выбрано: {} ({})  •  {}  •  Двойной клик / Enter — открыть","Selected {} ({})  •  {}  •  Double-click or Enter to open",
                            drv.volume_name, drv.label, drv.hw_info
                        );
                    }
                } else if let Some(fav) = frame.favorites.get(vi.saturating_sub(frame.drives.len())) {
                    let _ = status_label!(st,"Выбрано: {} (Быстрый доступ)  •  Двойной клик / Enter — открыть","Selected {} (Quick access)  •  Double-click or Enter to open",
                        fav.label
                    );
                } else {
                    let _ = status_label!(st,"Устройств и дисков: {}","Drives and devices  {}", frame.drives.len());
                }
            } else {
                let _ = status_label!(st,"Устройств и дисков: {}  |  Двойной клик — открыть диск","Drives and devices  {}  ∙  Double-click to open",
                    frame.drives.len()
                );
            }
        } else {
            let vis_count = active_pane.visible_indices.len();
            let sel_count = active_pane.selected_set.len();
            if sel_count > 1 {
                let _ = status_label!(st,"Элементов: {}   |   Выбрано элементов: {}","Items  {}   ∙   Selected  {}", vis_count, sel_count);
            } else if let Some(sel_e) = active_pane
                .selected_vis
                .and_then(|vi| active_pane.visible_indices.get(vi))
                .and_then(|&ei| active_pane.listing.entries.get(ei))
            {
                let sname = active_pane.listing.name_of(sel_e);
                if sel_e.is_dir {
                    let _ = status_label!(st,"Элементов: {}   |   Выбрано: {}","Items  {}   ∙   Selected  {}", vis_count, sname);
                } else {
                    let mut sb = String::new();
                    format_size(sel_e.size, false, &mut sb);
                    let _ = status_label!(st,"Элементов: {}   |   Выбрано: {} ({})","Items  {}   ∙   Selected  {} ({})", vis_count, sname, sb);
                }
            } else {
                let _ = status_label!(st,"Элементов: {}","Items  {}", vis_count);
            }
        }
        self.draw_str(&target, &st, &f_small, D2D_RECT_F { left: 16.0, top: h - STATUS_H, right: w * 0.62, bottom: h }, &b_muted);

        st.clear();
        let arena_kb = active_pane.listing.arena_bytes() as f64 / 1024.0;
        if on_this_pc {
            let _ = write!(
                st,
                "{} · {} · RAM {:.1} MB",
                frame.settings.theme.label(),
                frame.settings.backdrop.label(),
                current_private_or_ws_mb()
            );
        } else {
            let _ = write!(
                st,
                "{} · {} · Arena {:.0} KB · RAM {:.1} MB",
                frame.settings.theme.label(),
                frame.settings.backdrop.label(),
                arena_kb,
                current_private_or_ws_mb()
            );
        }
        self.draw_str(&target, &st, &f_right, D2D_RECT_F { left: w * 0.60, top: h - STATUS_H, right: w - 16.0, bottom: h }, &b_muted);
        self.status_buf = st;

        if let Some(rect) = frame.marquee {
            unsafe {
                let opacity = b_accent.GetOpacity();
                b_accent.SetOpacity(0.18);
                target.FillRectangle(&rect, &b_accent);
                b_accent.SetOpacity(opacity);
                target.DrawRectangle(&rect, &b_accent, 1.0, None);
            }
        }
        if let Some(ref cm) = frame.context_menu {
            self.draw_context_menu(&target, w, h, cm, &b_card, &b_soft, &b_border, &b_text, &b_muted, &b_danger, &f_small, &f_right, hits);
        }
        if let Some(ref pr) = frame.prompt {
            self.draw_prompt_modal(&target, w, h, pr, &b_card, &b_pill, &b_soft, &b_accent, &b_border, &b_text, &f_bold, &f_small, &f_center, hits);
        }
        if frame.settings_open {
            self.draw_settings_modal(
                &target, w, h, frame.settings, frame.recording_hotkey, frame.update_btn_label, frame.update_available,
                &b_card, &b_pill, &b_border, &b_text, &b_muted, &b_soft, &b_danger, &f_bold, &f_small, &f_center, hits,
            );
        }

        let hr = unsafe { target.EndDraw(None, None) };
        if hr.is_err() {
            self.release_surface();
        }
        hr
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_this_pc_dashboard(
        &mut self,
        target: &ID2D1RenderTarget,
        pane_id: usize,
        pane: &PaneRenderData,
        settings: &AppSettings,
        favorites: &[FavoriteItem],
        drives: &[DriveInfo],
        bounds: D2D_RECT_F,
        notify_hwnd: HWND,
        hits: &mut Vec<HitRegion>,
    ) {
        let b_text = self.brush_text.as_ref().unwrap().clone();
        let b_muted = self.brush_muted.as_ref().unwrap().clone();
        let b_accent = self.brush_accent.as_ref().unwrap().clone();
        let b_soft = self.brush_accent_soft.as_ref().unwrap().clone();
        let b_danger = self.brush_danger.as_ref().unwrap().clone();
        let b_surface = self.brush_surface.as_ref().unwrap().clone();
        let b_pill = self.brush_pill.as_ref().unwrap().clone();
        let b_border = self.brush_border.as_ref().unwrap().clone();
        let b_border_strong = self.brush_border_strong.as_ref().unwrap().clone();
        let b_hover = self.brush_hover.as_ref().unwrap().clone();
        let f_section = self.section_format.clone();
        let f_bold = self.bold_format.clone();
        let f_small = self.small_format.clone();
        let f_tiny = self.tiny_upper_format.clone();
        let f_csmall = self.center_small_format.clone();

        unsafe {
            target.PushAxisAlignedClip(&bounds, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        let pad_x = 22.0;
        let avail_w = (bounds.right - bounds.left - pad_x * 2.0).max(160.0);
        let mut cy = bounds.top + 16.0 - pane.scroll_y;

        // Section 1: Устройства и диски (N)
        let drv_hdr = local_format!("▾   Устройства и диски ({})","▾   Devices and drives ({})", drives.len());
        self.draw_str(
            target,
            &drv_hdr,
            &f_section,
            D2D_RECT_F { left: bounds.left + pad_x, top: cy, right: bounds.right - pad_x, bottom: cy + 26.0 },
            &b_text,
        );
        cy += 34.0;

        let drv_cols = if avail_w >= 820.0 {
            3usize
        } else if avail_w >= 500.0 {
            2usize
        } else {
            1usize
        };
        let gap = 12.0;
        let tile_w = ((avail_w - gap * (drv_cols.saturating_sub(1) as f32)) / (drv_cols as f32)).max(170.0);
        let tile_h = 98.0;

        for (i, drv) in drives.iter().enumerate() {
            let row = i / drv_cols;
            let col = i % drv_cols;
            let tx = bounds.left + pad_x + (col as f32) * (tile_w + gap);
            let ty = cy + (row as f32) * (tile_h + gap);
            let tr = D2D_RECT_F { left: tx, top: ty, right: tx + tile_w, bottom: ty + tile_h };
            let is_sel = pane.active_pane && pane.selected_vis == Some(i);
            let is_hov = pane.hover_vis == Some(i);

            unsafe {
                target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: tr, radiusX: 8.5, radiusY: 8.5 },
                    if is_sel {
                        &b_soft
                    } else if is_hov {
                        &b_hover
                    } else {
                        &b_surface
                    },
                );
                target.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: tr, radiusX: 8.5, radiusY: 8.5 },
                    if is_sel { &b_border_strong } else { &b_border },
                    if is_sel { 1.3 } else { 1.0 },
                    None,
                );
                if is_sel {
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F { left: tx + 1.0, top: ty + 16.0, right: tx + 4.0, bottom: tr.bottom - 16.0 },
                            radiusX: 1.5,
                            radiusY: 1.5,
                        },
                        &b_accent,
                    );
                }
            }

            self.draw_entry_shell_icon(
                target,
                Some(&drv.path),
                &drv.label,
                true,
                tx + 14.0,
                ty + 24.0,
                42.0,
                1.0,
                notify_hwnd,
            );

            // Small per-drive view badge in top-right corner (`Таблица` / `Плитка` / `Эскизы` + `Сон`)
            let d_vm = settings.view_for_path(&drv.path);
            let vm_lbl = if drv.is_sleeping {
                local_format!("Сон · {}","Sleep · {}", d_vm.label_ru())
            } else {
                d_vm.label_ru().to_string()
            };
            let badge_w = if drv.is_sleeping { 86.0 } else { 56.0 };
            let badge_r = D2D_RECT_F { left: tr.right - badge_w - 10.0, top: ty + 9.0, right: tr.right - 10.0, bottom: ty + 26.0 };
            if tile_w >= 230.0 {
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: badge_r, radiusX: 4.5, radiusY: 4.5 }, &b_pill);
                }
                self.draw_str(target, &vm_lbl, &f_csmall, badge_r, if is_sel { &b_accent } else { &b_muted });
            }

            let title_right = if tile_w >= 230.0 { badge_r.left - 6.0 } else { tr.right - 12.0 };
            let title = format!("{}  {}", drv.label, drv.volume_name);
            self.draw_str(
                target,
                &title,
                &f_bold,
                D2D_RECT_F { left: tx + 66.0, top: ty + 8.0, right: title_right.max(tx + 90.0), bottom: ty + 28.0 },
                &b_text,
            );

            // Authentic Windows 11 Drive capacity bar
            let bar_bg = D2D_RECT_F { left: tx + 66.0, top: ty + 33.0, right: (tr.right - 12.0).max(tx + 90.0), bottom: ty + 40.5 };
            let fill_w = (bar_bg.right - bar_bg.left) * drv.used_ratio.clamp(0.03, 1.0);
            let bar_fg = D2D_RECT_F { left: bar_bg.left, top: bar_bg.top, right: bar_bg.left + fill_w, bottom: bar_bg.bottom };
            let is_high = drv.used_ratio > 0.85;
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: bar_bg, radiusX: 3.8, radiusY: 3.8 }, &b_pill);
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: bar_fg, radiusX: 3.8, radiusY: 3.8 }, if is_high { &b_danger } else { &b_accent });
            }

            self.draw_str(
                target,
                &drv.free_line,
                &f_small,
                D2D_RECT_F { left: tx + 66.0, top: ty + 44.0, right: tr.right - 12.0, bottom: ty + 64.0 },
                &b_text,
            );

            // Smaller muted hardware model / bus type / filesystem line (`Samsung SSD 980 PRO · NVMe SSD · NTFS`)
            if !drv.hw_info.is_empty() {
                self.draw_str(
                    target,
                    &drv.hw_info,
                    &f_tiny,
                    D2D_RECT_F { left: tx + 66.0, top: ty + 65.0, right: tr.right - 12.0, bottom: ty + 86.0 },
                    &b_muted,
                );
            }

            if tr.bottom > bounds.top && tr.top < bounds.bottom {
                hits.push(HitRegion {
                    left: tr.left,
                    top: tr.top.max(bounds.top),
                    right: tr.right,
                    bottom: tr.bottom.min(bounds.bottom),
                    is_titlebar_control: false,
                    action: ClickAction::SelectEntry {
                        pane: pane_id,
                        visible_idx: i,
                    },
                });
            }
        }

        let drv_rows = (drives.len() + drv_cols - 1) / drv_cols;
        cy += (drv_rows as f32) * (tile_h + gap) + 18.0;

        // Section 2: Быстрый доступ (Pinned Folders — single-click selects, double-click opens!)
        if !favorites.is_empty() && cy + 30.0 < bounds.bottom {
            let fav_hdr = local_format!("▾   Быстрый доступ ({})","▾   Quick access ({})", favorites.len());
            self.draw_str(
                target,
                &fav_hdr,
                &f_section,
                D2D_RECT_F { left: bounds.left + pad_x, top: cy, right: bounds.right - pad_x, bottom: cy + 26.0 },
                &b_text,
            );
            cy += 34.0;

            let fav_cols = if avail_w >= 820.0 {
                4usize
            } else if avail_w >= 560.0 {
                3usize
            } else {
                2usize
            };
            let f_w = ((avail_w - gap * (fav_cols.saturating_sub(1) as f32)) / (fav_cols as f32)).max(130.0);
            let f_h = 58.0;

            for (i, fav) in favorites.iter().enumerate() {
                let vis_idx = drives.len() + i;
                let row = i / fav_cols;
                let col = i % fav_cols;
                let fx = bounds.left + pad_x + (col as f32) * (f_w + gap);
                let fy = cy + (row as f32) * (f_h + gap);
                let fr = D2D_RECT_F { left: fx, top: fy, right: fx + f_w, bottom: fy + f_h };
                let is_sel = pane.active_pane && pane.selected_vis == Some(vis_idx);
                let is_hov = pane.hover_vis == Some(vis_idx);

                unsafe {
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: fr, radiusX: 8.0, radiusY: 8.0 },
                        if is_sel {
                            &b_soft
                        } else if is_hov {
                            &b_hover
                        } else {
                            &b_surface
                        },
                    );
                    target.DrawRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: fr, radiusX: 8.0, radiusY: 8.0 },
                        if is_sel { &b_border_strong } else { &b_border },
                        if is_sel { 1.3 } else { 1.0 },
                        None,
                    );
                }

                self.draw_entry_shell_icon(
                    target,
                    Some(&fav.path),
                    &fav.label,
                    true,
                    fx + 12.0,
                    fy + 13.0,
                    32.0,
                    1.0,
                    notify_hwnd,
                );
                self.draw_str(
                    target,
                    &fav.label,
                    &f_bold,
                    D2D_RECT_F { left: fx + 54.0, top: fy + 9.0, right: fr.right - 10.0, bottom: fy + 30.0 },
                    &b_text,
                );
                self.draw_str(
                    target,
                    crate::lang::t("Закреплённая папка","Pinned folder"),
                    &f_small,
                    D2D_RECT_F { left: fx + 54.0, top: fy + 29.0, right: fr.right - 10.0, bottom: fy + 49.0 },
                    &b_muted,
                );

                if fr.bottom > bounds.top && fr.top < bounds.bottom {
                    hits.push(HitRegion {
                        left: fr.left,
                        top: fr.top.max(bounds.top),
                        right: fr.right,
                        bottom: fr.bottom.min(bounds.bottom),
                        is_titlebar_control: false,
                        action: ClickAction::SelectEntry {
                            pane: pane_id,
                            visible_idx: vis_idx,
                        },
                    });
                }
            }
        }

        unsafe {
            target.PopAxisAlignedClip();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_pane(
        &mut self,
        target: &ID2D1RenderTarget,
        pane_id: usize,
        pane: &PaneRenderData,
        settings: &AppSettings,
        favorites: &[FavoriteItem],
        drives: &[DriveInfo],
        mode: ViewMode,
        icon_scale: f32,
        sort_col: SortColumn,
        sort_asc: bool,
        can_back: bool,
        loading_anim_tick: u32,
        bounds: D2D_RECT_F,
        show_pane_path_bar: bool,
        notify_hwnd: HWND,
        hits: &mut Vec<HitRegion>,
    ) {
        let b_text = self.brush_text.as_ref().unwrap().clone();
        let b_muted = self.brush_muted.as_ref().unwrap().clone();
        let b_accent = self.brush_accent.as_ref().unwrap().clone();
        let b_soft = self.brush_accent_soft.as_ref().unwrap().clone();
        let b_hover = self.brush_hover.as_ref().unwrap().clone();
        let b_bar = self.brush_bar.as_ref().unwrap().clone();
        let b_surface = self.brush_surface.as_ref().unwrap().clone();
        let b_sidebar = self.brush_sidebar.as_ref().unwrap().clone();
        let b_pill = self.brush_pill.as_ref().unwrap().clone();
        let b_border = self.brush_border.as_ref().unwrap().clone();
        let b_border_strong = self.brush_border_strong.as_ref().unwrap().clone();

        let f_text = self.text_format.clone();
        let f_bold = self.bold_format.clone();
        let f_small = self.small_format.clone();
        let f_tiny = self.tiny_upper_format.clone();
        let f_center = self.center_format.clone();
        let f_csmall = self.center_small_format.clone();
        let f_preview = self.preview_format.clone();
        let f_right = self.right_format.clone();
        let _ = can_back;

        let mut list_top = bounds.top;
        let pw = (bounds.right - bounds.left).max(80.0);
        let pane_is_tpc = is_this_pc_path(&pane.listing.current_path);
        let tag=|name:&str,r:D2D_RECT_F|{
            let n=crate::library::read().tag(&pane.listing.current_path,name);
            if n==0{return}
            let (red,g,b)=[(0.3,0.65,1.),(0.3,0.8,0.55),(1.,0.69,0.24),(0.96,0.39,0.42),(0.7,0.48,1.)][n as usize-1];
            unsafe{if let Ok(brush)=target.CreateSolidColorBrush(&D2D1_COLOR_F{r:red,g,b,a:1.},None){
                target.FillRectangle(&D2D_RECT_F{left:r.right-7.,top:r.top+4.,right:r.right-3.,bottom:r.bottom-4.},&brush);
            }}
        };
        let now=if settings.mark_recent {std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs()} else {0};
        let pane_at_root = is_at_drive_root(&pane.listing.current_path);
        let pane_drive_letter = extract_drive_letter(&pane.listing.current_path);

        // Full-pane background hit region (pushed FIRST so headers, column sorts, and entries take priority
        // during reverse hit-testing, while clicking anywhere in an empty folder / whitespace focuses this pane!).
        hits.push(HitRegion {
            left: bounds.left,
            top: bounds.top,
            right: bounds.right,
            bottom: bounds.bottom,
            is_titlebar_control: false,
            action: ClickAction::FocusPaneBody(pane_id),
        });

        if show_pane_path_bar {
            // ================================================================
            // ROW 1: PER-PANE QUICK DRIVE STRIP + [\] ROOT & [↑ ..] UP BUTTONS
            // ================================================================
            let dbar_r = D2D_RECT_F {
                left: bounds.left,
                top: list_top,
                right: bounds.right,
                bottom: list_top + PANE_DRIVE_BAR_H,
            };
            unsafe {
                target.FillRectangle(&dbar_r, &b_sidebar);
                target.DrawLine(
                    D2D_POINT_2F { x: bounds.left, y: dbar_r.bottom },
                    D2D_POINT_2F { x: bounds.right, y: dbar_r.bottom },
                    &b_border,
                    1.0,
                    None,
                );
            }
            hits.push(HitRegion {
                left: dbar_r.left,
                top: dbar_r.top,
                right: dbar_r.right,
                bottom: dbar_r.bottom,
                is_titlebar_control: false,
                action: ClickAction::FocusPane(pane_id),
            });

            // Right-aligned [\] (Root) and [↑ ..] (Up) buttons for THIS pane
            let up_btn_r = D2D_RECT_F {
                left: (bounds.right - 50.0).max(bounds.left + 8.0),
                top: dbar_r.top + 3.5,
                right: bounds.right - 8.0,
                bottom: dbar_r.bottom - 3.5,
            };
            let root_btn_r = D2D_RECT_F {
                left: (up_btn_r.left - 34.0).max(bounds.left + 8.0),
                top: dbar_r.top + 3.5,
                right: up_btn_r.left - 4.0,
                bottom: dbar_r.bottom - 3.5,
            };
            for (br, lbl, en, act) in [
                (
                    root_btn_r,
                    "\\",
                    !pane_is_tpc && !pane_at_root,
                    ClickAction::PaneNavRoot(pane_id),
                ),
                (
                    up_btn_r,
                    "↑ ..",
                    !pane_is_tpc,
                    ClickAction::PaneNavUp(pane_id),
                ),
            ] {
                if br.right > br.left + 12.0 {
                    unsafe {
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: br, radiusX: 5.0, radiusY: 5.0 },
                            if en { &b_bar } else { &b_surface },
                        );
                        target.DrawRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: br, radiusX: 5.0, radiusY: 5.0 },
                            &b_border,
                            1.0,
                            None,
                        );
                    }
                    self.draw_str(&target, lbl, &f_csmall, br, if en { &b_text } else { &b_muted });
                    if en {
                        hits.push(HitRegion {
                            left: br.left,
                            top: br.top,
                            right: br.right,
                            bottom: br.bottom,
                            is_titlebar_control: false,
                            action: act,
                        });
                    }
                }
            }

            // Left-aligned [💻] + [C:] [D:] [F:] quick drive pills for THIS pane
            let mut dx = bounds.left + 8.0;
            let max_dx = (root_btn_r.left - 8.0).max(dx);
            let tpc_pill = D2D_RECT_F {
                left: dx,
                top: dbar_r.top + 3.5,
                right: (dx + 28.0).min(max_dx),
                bottom: dbar_r.bottom - 3.5,
            };
            if tpc_pill.right - tpc_pill.left >= 22.0 {
                unsafe {
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: tpc_pill, radiusX: 5.0, radiusY: 5.0 },
                        if pane_is_tpc { &b_soft } else { &b_bar },
                    );
                    target.DrawRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: tpc_pill, radiusX: 5.0, radiusY: 5.0 },
                        if pane_is_tpc { &b_accent } else { &b_border },
                        if pane_is_tpc { 1.2 } else { 1.0 },
                        None,
                    );
                }
                self.draw_str(
                    &target,
                    "💻",
                    &f_csmall,
                    tpc_pill,
                    if pane_is_tpc { &b_accent } else { &b_text },
                );
                hits.push(HitRegion {
                    left: tpc_pill.left,
                    top: tpc_pill.top,
                    right: tpc_pill.right,
                    bottom: tpc_pill.bottom,
                    is_titlebar_control: false,
                    action: ClickAction::PaneNavPath {
                        pane: pane_id,
                        path: PathBuf::from(THIS_PC_SENTINEL),
                    },
                });
                dx = tpc_pill.right + 4.0;
            }

            for drv in drives {
                if dx + 34.0 > max_dx {
                    break;
                }
                let dp_r = D2D_RECT_F {
                    left: dx,
                    top: dbar_r.top + 3.5,
                    right: dx + 34.0,
                    bottom: dbar_r.bottom - 3.5,
                };
                let drv_ch = drv.label.chars().next().map(|c| c.to_ascii_uppercase());
                let is_cur_drv = !pane_is_tpc && pane_drive_letter == drv_ch && drv_ch.is_some();
                unsafe {
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: dp_r, radiusX: 5.0, radiusY: 5.0 },
                        if is_cur_drv { &b_soft } else { &b_bar },
                    );
                    target.DrawRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: dp_r, radiusX: 5.0, radiusY: 5.0 },
                        if is_cur_drv { &b_accent } else { &b_border },
                        if is_cur_drv { 1.2 } else { 1.0 },
                        None,
                    );
                }
                self.draw_str(
                    &target,
                    &drv.label,
                    &f_csmall,
                    dp_r,
                    if is_cur_drv { &b_accent } else { &b_muted },
                );
                hits.push(HitRegion {
                    left: dp_r.left,
                    top: dp_r.top,
                    right: dp_r.right,
                    bottom: dp_r.bottom,
                    is_titlebar_control: false,
                    action: ClickAction::PaneNavPath {
                        pane: pane_id,
                        path: drv.path.clone(),
                    },
                });
                dx += 38.0;
            }
            list_top += PANE_DRIVE_BAR_H;

            // ================================================================
            // ROW 2: PER-PANE [←] [→] + CLICKABLE FOLDER BREADCRUMBS
            // ================================================================
            let hdr_r = D2D_RECT_F {
                left: bounds.left,
                top: list_top,
                right: bounds.right,
                bottom: list_top + PANE_CRUMB_BAR_H,
            };
            unsafe {
                target.FillRectangle(&hdr_r, if pane.active_pane { &b_soft } else { &b_surface });
                target.DrawLine(
                    D2D_POINT_2F { x: bounds.left, y: hdr_r.bottom },
                    D2D_POINT_2F { x: bounds.right, y: hdr_r.bottom },
                    &b_border,
                    1.0,
                    None,
                );
            }
            hits.push(HitRegion {
                left: hdr_r.left,
                top: hdr_r.top,
                right: hdr_r.right,
                bottom: hdr_r.bottom,
                is_titlebar_control: false,
                action: ClickAction::FocusPane(pane_id),
            });

            let mut bx = bounds.left + 8.0;
            for (sym, en, act) in [
                ("←", pane.can_back, ClickAction::PaneNavBack(pane_id)),
                ("→", pane.can_forward, ClickAction::PaneNavForward(pane_id)),
            ] {
                let br = D2D_RECT_F {
                    left: bx,
                    top: hdr_r.top + 3.5,
                    right: bx + 24.0,
                    bottom: hdr_r.bottom - 3.5,
                };
                if br.right < bounds.right - 24.0 {
                    unsafe {
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: br, radiusX: 4.5, radiusY: 4.5 },
                            if en { &b_bar } else { &b_surface },
                        );
                        target.DrawRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: br, radiusX: 4.5, radiusY: 4.5 },
                            &b_border,
                            1.0,
                            None,
                        );
                    }
                    self.draw_str(&target, sym, &f_csmall, br, if en { &b_text } else { &b_muted });
                    if en {
                        hits.push(HitRegion {
                            left: br.left,
                            top: br.top,
                            right: br.right,
                            bottom: br.bottom,
                            is_titlebar_control: false,
                            action: act,
                        });
                    }
                    bx += 27.0;
                }
            }
            bx += 3.0;

            if pane_is_tpc {
                self.draw_str(
                    target,
                    crate::lang::t("💻 Этот компьютер","💻 This PC"),
                    if pane.active_pane { &f_bold } else { &f_small },
                    D2D_RECT_F {
                        left: bx,
                        top: hdr_r.top,
                        right: bounds.right - 10.0,
                        bottom: hdr_r.bottom,
                    },
                    if pane.active_pane { &b_accent } else { &b_muted },
                );
            } else {
                let segs = split_path_breadcrumbs(&pane.listing.current_path);
                let avail_crumb_w = (bounds.right - bx - 10.0).max(0.0);
                let est_w: f32 = segs
                    .iter()
                    .map(|(s, _)| (s.chars().count() as f32 * 7.0 + 24.0).min(150.0))
                    .sum();
                let skip_from = if est_w > avail_crumb_w && segs.len() > 3 {
                    segs.len().saturating_sub(2)
                } else {
                    0
                };

                for (si, (lbl, spath)) in segs.iter().enumerate() {
                    if si > 0 && si < skip_from {
                        if si == 1 && bx + 20.0 < bounds.right - 8.0 {
                            self.draw_str(
                                target,
                                "› …",
                                &f_csmall,
                                D2D_RECT_F {
                                    left: bx,
                                    top: hdr_r.top,
                                    right: bx + 20.0,
                                    bottom: hdr_r.bottom,
                                },
                                &b_muted,
                            );
                            bx += 21.0;
                        }
                        continue;
                    }
                    if si > 0 {
                        if bx + 11.0 >= bounds.right - 8.0 {
                            break;
                        }
                        self.draw_str(
                            target,
                            "›",
                            &f_csmall,
                            D2D_RECT_F {
                                left: bx,
                                top: hdr_r.top,
                                right: bx + 10.0,
                                bottom: hdr_r.bottom,
                            },
                            &b_muted,
                        );
                        bx += 11.0;
                    }

                    let is_last = si + 1 == segs.len();
                    let sw = (lbl.chars().count() as f32 * 7.0 + 12.0).clamp(24.0, 154.0);
                    let rx = (bx + sw).min(bounds.right - 6.0);
                    if rx <= bx + 14.0 {
                        break;
                    }
                    let cr = D2D_RECT_F {
                        left: bx,
                        top: hdr_r.top + 3.5,
                        right: rx,
                        bottom: hdr_r.bottom - 3.5,
                    };
                    unsafe {
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: cr, radiusX: 4.5, radiusY: 4.5 },
                            if is_last { &b_bar } else { &b_pill },
                        );
                    }
                    self.draw_str(
                        target,
                        lbl,
                        if is_last { &f_bold } else { &f_small },
                        D2D_RECT_F {
                            left: cr.left + 5.0,
                            top: hdr_r.top,
                            right: cr.right - 3.0,
                            bottom: hdr_r.bottom,
                        },
                        if is_last {
                            if pane.active_pane { &b_accent } else { &b_text }
                        } else {
                            &b_muted
                        },
                    );
                    hits.push(HitRegion {
                        left: cr.left,
                        top: cr.top,
                        right: cr.right,
                        bottom: cr.bottom,
                        is_titlebar_control: false,
                        action: ClickAction::PaneNavPath {
                            pane: pane_id,
                            path: spath.clone(),
                        },
                    });
                    bx = rx + 2.0;
                }
            }
            list_top += PANE_CRUMB_BAR_H;
        }

        if is_this_pc_path(&pane.listing.current_path) {
            self.draw_this_pc_dashboard(
                target,
                pane_id,
                pane,
                settings,
                favorites,
                drives,
                D2D_RECT_F { left: bounds.left, top: list_top, right: bounds.right, bottom: bounds.bottom },
                notify_hwnd,
                hits,
            );
            return;
        }

        if let Some(reason) = pane.listing.read_error.as_deref().filter(|_| !pane.loading && pane.listing.entries.is_empty()) {
            self.draw_str(target, crate::lang::t("Не удалось прочитать папку","Could not read folder"), &f_bold,
                D2D_RECT_F { left: bounds.left+20., top: list_top+20., right: bounds.right-20., bottom: list_top+48. }, &b_text);
            self.draw_str(target, reason, &f_preview,
                D2D_RECT_F { left: bounds.left+20., top: list_top+50., right: bounds.right-20., bottom: list_top+114. }, &b_muted);
        }
        // Smooth Windows 11 indeterminate progress bar while an async folder load (>30ms) is in flight!
        if pane.loading {
            let phase = ((loading_anim_tick % 24) as f32) / 24.0;
            let bar_w = (pw * 0.28).clamp(64.0, 220.0);
            let travel = pw + bar_w;
            let br_max = bounds.right.max(bounds.left);
            let bx0 = (bounds.left - bar_w + travel * phase).clamp(bounds.left, br_max);
            let bx1 = (bounds.left + travel * phase).clamp(bounds.left, br_max);
            if bx1 > bx0 + 1.0 {
                unsafe {
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F { left: bx0, top: list_top, right: bx1, bottom: list_top + 2.8 },
                            radiusX: 1.4,
                            radiusY: 1.4,
                        },
                        &b_accent,
                    );
                }
            }

            if pane.visible_indices.is_empty() {
                // Only render the detailed card once loading exceeds ~250ms (`loading_ticks >= 3`),
                // and distinguish mechanical HDD standby wake-up from normal SSD / network folder reads!
                if pane.loading_ticks >= 3 {
                    let is_hdd_target = extract_drive_letter(&pane.listing.current_path)
                        .map(|ch| {
                            is_drive_known_hdd(ch)
                                || drives.iter().any(|d| {
                                    d.label.starts_with(ch)
                                        && (d.is_sleeping || d.hw_info.contains("HDD"))
                                })
                        })
                        .unwrap_or(false);

                    let card_w = 460.0_f32.min((pw - 32.0).max(200.0));
                    let card_h = 148.0;
                    let cx = bounds.left + (pw - card_w) * 0.5;
                    let cy = (list_top + (bounds.bottom - list_top - card_h) * 0.38).max(list_top + 16.0);
                    let cr = D2D_RECT_F { left: cx, top: cy, right: cx + card_w, bottom: cy + card_h };
                    unsafe {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: cr, radiusX: 10.0, radiusY: 10.0 }, &b_surface);
                        target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: cr, radiusX: 10.0, radiusY: 10.0 }, &b_border, 1.0, None);
                    }
                    let p_disp = pane.listing.current_path.to_string_lossy();
                    self.draw_entry_shell_icon(
                        target,
                        Some(&pane.listing.current_path),
                        &p_disp,
                        true,
                        cx + 18.0,
                        cy + 20.0,
                        40.0,
                        1.0,
                        notify_hwnd,
                    );
                    let title = if is_hdd_target {
                        local_format!("Пробуждение жёсткого диска «{}»…","Waking drive {}…", p_disp)
                    } else {
                        local_format!("Чтение каталога «{}»…","Reading folder {}…", p_disp)
                    };
                    let desc = if is_hdd_target {
                        "Жёсткий диск (HDD) выходит из спящего режима — раскрутка шпинделя займёт несколько секунд. Окно и панель задач не зависают — можно вернуться назад."
                    } else {
                        "Загрузка списка файлов выполняется в фоновом потоке. Окно и панель задач не блокируются — при необходимости можно сразу вернуться назад."
                    };
                    self.draw_str(
                        target,
                        &title,
                        &f_bold,
                        D2D_RECT_F { left: cx + 70.0, top: cy + 16.0, right: cr.right - 16.0, bottom: cy + 38.0 },
                        &b_text,
                    );
                    self.draw_str(
                        target,
                        desc,
                        &f_preview,
                        D2D_RECT_F { left: cx + 70.0, top: cy + 40.0, right: cr.right - 16.0, bottom: cy + 98.0 },
                        &b_muted,
                    );

                    let back_r = D2D_RECT_F { left: cx + 70.0, top: cy + 104.0, right: cx + 216.0, bottom: cy + 132.0 };
                    unsafe {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: back_r, radiusX: 6.5, radiusY: 6.5 }, &b_pill);
                        target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: back_r, radiusX: 6.5, radiusY: 6.5 }, &b_border, 1.0, None);
                    }
                    self.draw_str(target, crate::lang::t("← Вернуться назад","← Go back"), &f_center, back_r, &b_text);
                    let cancel_act = if pane.can_back {
                        ClickAction::PaneNavBack(pane_id)
                    } else {
                        ClickAction::PaneNavPath {
                            pane: pane_id,
                            path: PathBuf::from(THIS_PC_SENTINEL),
                        }
                    };
                    hits.push(HitRegion {
                        left: back_r.left,
                        top: back_r.top,
                        right: back_r.right,
                        bottom: back_r.bottom,
                        is_titlebar_control: false,
                        action: cancel_act,
                    });
                }
                return;
            }
        }

        let is_bench = pane.listing.current_path.as_os_str() == "benchmark://50k-virtual-entries";

        if mode == ViewMode::List {
            let col_bot = list_top + COL_HEADER_H;
            let options=settings.folder(&pane.listing.current_path).unwrap_or_else(||crate::views::View::new(mode,sort_col,sort_asc));
            let show_date = options.date && pw >= 420.0;
            let show_type = (options.kind||options.groups) && pw >= if show_date{600.0}else{440.0};
            let checkbox=if options.checks{22.0}else{0.0};
            let tint=if options.colors{unsafe{target.CreateSolidColorBrush(&D2D1_COLOR_F::default(),None).ok()}}else{None};
            let sort_col=options.sort;
            let sort_asc=options.asc;
            let arrow = if sort_asc { "  ˄" } else { "  ˅" };
            let name_hdr = if sort_col == SortColumn::Name { local_format!("Имя{}","Name{}", arrow) } else { crate::lang::t("Имя","Name").to_string() };
            let date_hdr = if sort_col == SortColumn::Date { local_format!("Дата изменения{}","Modified{}", arrow) } else { crate::lang::t("Дата изменения","Date modified").to_string() };
            let size_hdr = if sort_col == SortColumn::Size { local_format!("Размер{}","Size{}", arrow) } else { crate::lang::t("Размер","Size").to_string() };

            // Authentic Windows 11 Details column layout: Имя | Дата изменения | Тип | Размер
            let size_l = bounds.right - if !options.size{12.0}else if options.bytes{135.0}else{106.0};
            let type_l = if show_type { size_l - 156.0 } else { size_l };
            let date_l = if show_date { type_l - 144.0 } else { type_l };

            let name_r = D2D_RECT_F { left: bounds.left + 44.0, top: list_top, right: (date_l - 12.0).max(bounds.left + 120.0), bottom: col_bot };
            self.draw_str(target, &name_hdr, &f_small, name_r, if sort_col == SortColumn::Name { &b_text } else { &b_muted });
            hits.push(HitRegion { left: bounds.left + 10.0, top: list_top, right: name_r.right, bottom: col_bot, is_titlebar_control: false, action: ClickAction::SortBy(SortColumn::Name) });

            if show_date {
                let date_r = D2D_RECT_F { left: date_l, top: list_top, right: type_l - 8.0, bottom: col_bot };
                self.draw_str(target, &date_hdr, &f_small, date_r, if sort_col == SortColumn::Date { &b_text } else { &b_muted });
                hits.push(HitRegion { left: date_r.left, top: list_top, right: date_r.right, bottom: col_bot, is_titlebar_control: false, action: ClickAction::SortBy(SortColumn::Date) });
            }
            if show_type {
                self.draw_str(target, if options.groups{crate::lang::t("Группа","Group")}else if options.extension{crate::lang::t("Расширение","Extension")}else{crate::lang::t("Тип","Type")}, &f_small, D2D_RECT_F { left: type_l, top: list_top, right: size_l - 8.0, bottom: col_bot }, &b_muted);
            }
            if options.size {
            let size_r = D2D_RECT_F { left: size_l, top: list_top, right: bounds.right - 18.0, bottom: col_bot };
            self.draw_str(target, &size_hdr, &f_right, size_r, if sort_col == SortColumn::Size { &b_text } else { &b_muted });
            hits.push(HitRegion { left: size_r.left, top: list_top, right: bounds.right - 8.0, bottom: col_bot, is_titlebar_control: false, action: ClickAction::SortBy(SortColumn::Size) });
            }

            unsafe {
                // Subtle Windows 11 column header dividers
                for sep_x in [date_l - 6.0, type_l - 6.0, size_l - 6.0] {
                    if sep_x > bounds.left + 120.0 && sep_x < bounds.right - 40.0 {
                        target.DrawLine(
                            D2D_POINT_2F { x: sep_x, y: list_top + 7.0 },
                            D2D_POINT_2F { x: sep_x, y: col_bot - 7.0 },
                            &b_border,
                            1.0,
                            None,
                        );
                    }
                }
                target.DrawLine(D2D_POINT_2F { x: bounds.left, y: col_bot }, D2D_POINT_2F { x: bounds.right, y: col_bot }, &b_border, 1.0, None);
            }
            list_top = col_bot;
            list_top = self.draw_sticky_parent_up_row(
                target,
                pane_id,
                &pane.listing.current_path,
                pane_at_root,
                bounds.left,
                bounds.right,
                list_top,
                &b_surface,
                &b_bar,
                &b_border,
                &b_accent,
                &b_text,
                &f_bold,
                &f_csmall,
                hits,
            );
            list_top += 2.0;

            unsafe {
                target.PushAxisAlignedClip(
                    &D2D_RECT_F {
                        left: bounds.left,
                        top: list_top,
                        right: bounds.right.max(bounds.left),
                        bottom: bounds.bottom.max(list_top),
                    },
                    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                );
            }

            let row_h = row_h_for_scale(self.loaded_font_scale, icon_scale);
            self.selection_layouts[pane_id] = Some(crate::marquee::Layout {
                clip: D2D_RECT_F {
                    top: list_top,
                    ..bounds
                },
                first: D2D_RECT_F {
                    left: bounds.left + 8.0,
                    top: list_top + 1.0,
                    right: bounds.right - 12.0,
                    bottom: list_top + row_h - 1.0,
                },
                step: (pw, row_h),
                cols: 1,
            });
            let total = pane.visible_indices.len();
            let first_vis = ((pane.scroll_y / row_h).floor() as isize).max(0) as usize;
            let vis_rows = (((bounds.bottom - list_top).max(0.0) / row_h).ceil() as usize) + 2;
            let end_vis = (first_vis + vis_rows).min(total);
            let icon_px = (20.0 * icon_scale.clamp(0.85, 1.40)).round();
            let text_left_off = 22.0 + icon_px + 10.0+checkbox;

            for vi in first_vis..end_vis {
                let ei = pane.visible_indices[vi];
                let entry = &pane.listing.entries[ei];
                let ename = pane.listing.name_of(entry);
                let (_badge_s, kind_s, is_dimmed, _is_special) =
                    classify_entry(ename, entry.is_dir, entry.is_hidden);

                let y = list_top + (vi as f32) * row_h - pane.scroll_y;
                let row_r = D2D_RECT_F { left: bounds.left + 8.0, top: y + 1.0, right: bounds.right - 12.0, bottom: y + row_h - 1.0 };
                if y + row_h > list_top && y < bounds.bottom {
                    hits.push(HitRegion {
                        left: row_r.left,
                        top: row_r.top.max(list_top),
                        right: row_r.right,
                        bottom: row_r.bottom.min(bounds.bottom),
                        is_titlebar_control: false,
                        action: ClickAction::SelectEntry { pane: pane_id, visible_idx: vi },
                    });
                }
                if self.outside_band(row_r) { continue; }
                let is_sel = (pane.selected_set.contains(&vi) || pane.selected_vis == Some(vi)) && pane.active_pane;

                unsafe {
                    if is_sel {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: row_r, radiusX: 5.5, radiusY: 5.5 }, &b_soft);
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F { left: row_r.left, top: row_r.top + 6.0, right: row_r.left + 3.0, bottom: row_r.bottom - 6.0 },
                                radiusX: 1.5,
                                radiusY: 1.5,
                            },
                            &b_accent,
                        );
                    } else if pane.hover_vis == Some(vi) {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: row_r, radiusX: 5.5, radiusY: 5.5 }, &b_hover);
                    }
                }

                let full_p_opt = if !is_bench && (entry.is_dir || ename.ends_with(".exe") || ename.ends_with(".lnk") || ename.ends_with(".ico")) {
                    Some(pane.listing.current_path.join(ename))
                } else {
                    None
                };
                self.draw_entry_shell_icon(
                    target,
                    full_p_opt.as_deref(),
                    ename,
                    entry.is_dir,
                    bounds.left + 16.0+checkbox,
                    y + (row_h - icon_px) * 0.5,
                    icon_px,
                    if is_dimmed && !is_sel { 0.58 } else { 1.0 },
                    notify_hwnd,
                );

                let group=if options.groups||options.colors{crate::views::group(entry,ename)}else{0};
                if options.groups && vi>0{
                    let prev=&pane.listing.entries[pane.visible_indices[vi-1]];
                    if crate::views::group(prev,pane.listing.name_of(prev))!=group{
                        unsafe{target.DrawLine(D2D_POINT_2F{x:row_r.left,y},D2D_POINT_2F{x:row_r.right,y},&b_border_strong,1.,None);}
                    }
                }
                if options.checks{
                    let rect=D2D_RECT_F{left:row_r.left+5.,top:y+row_h/2.-7.,right:row_r.left+19.,bottom:y+row_h/2.+7.};
                    unsafe{
                        target.DrawRectangle(&rect,if is_sel{&b_accent}else{&b_muted},1.,None);
                        if is_sel{target.FillRectangle(&D2D_RECT_F{left:rect.left+3.,right:rect.right-3.,top:rect.top+3.,bottom:rect.bottom-3.},&b_accent);}
                    }
                }
                let mut ink=&b_text;
                if let Some(t)=tint.as_ref().filter(|_|(1..=6).contains(&group)){
                    let (r,g,b)=[(0.36,0.84,0.67),(0.80,0.64,1.),(0.49,0.79,1.),(1.,0.75,0.43),(0.98,0.60,0.75),(0.97,0.55,0.49)][group as usize-1];
                    let k=if settings.theme.is_light(){0.47}else{1.};
                    unsafe{t.SetColor(&D2D1_COLOR_F{r:r*k,g:g*k,b:b*k,a:1.})}
                    ink=t;
                }
                let name_right = if show_date {
                    date_l - 10.0
                } else if show_type {
                    type_l - 10.0
                } else {
                    size_l - 10.0
                };
                self.draw_str(
                    target,
                    crate::preview::display_name(ename,entry.is_dir,settings.hide_known_extensions),
                    &f_text,
                    D2D_RECT_F { left: bounds.left + text_left_off, top: y, right: name_right.max(bounds.left + 84.0), bottom: y + row_h },
                    if is_dimmed && !is_sel { &b_muted } else if settings.mark_recent && now.checked_sub(entry.modified_secs).is_some_and(|age|age<86400) { &b_accent } else { ink },
                );

                if show_date {
                    let mut dbuf = std::mem::take(&mut self.date_buf);
                    format_date(entry.modified_secs, &mut dbuf);
                    self.draw_str(target, &dbuf, &f_small, D2D_RECT_F { left: date_l, top: y, right: type_l - 8.0, bottom: y + row_h }, &b_muted);
                    self.date_buf = dbuf;
                }

                if show_type {
                    let label=if options.groups{crate::views::groups()[group as usize]}else if options.extension&&!entry.is_dir{crate::views::extension(ename)}else{kind_s};
                    self.draw_str(target, label, &f_small, D2D_RECT_F { left: type_l, top: y, right: size_l - 8.0, bottom: y + row_h }, &b_muted);
                }

                if !entry.is_dir && options.size {
                    let mut sbuf = std::mem::take(&mut self.size_buf);
                    if options.bytes{sbuf.clear();let _=std::fmt::Write::write_fmt(&mut sbuf,format_args!("{}",entry.size));}else{format_size(entry.size, false, &mut sbuf);}
                    self.draw_str(target, &sbuf, &f_right, D2D_RECT_F { left: size_l, top: y, right: bounds.right - 18.0, bottom: y + row_h }, &b_muted);
                    self.size_buf = sbuf;
                }

                tag(ename,row_r);

            }

            // Thin Windows 11 Scrollbar Thumb (safe even when pane height is collapsed/minimized)
            let raw_avail_h = bounds.bottom - list_top - 6.0;
            let avail_h = raw_avail_h.max(24.0);
            let content_h = (total as f32) * row_h;
            if raw_avail_h >= 24.0 && content_h > avail_h + 2.0 {
                let thumb_h = ((avail_h / content_h) * avail_h).clamp(18.0, avail_h);
                let max_sc = (content_h - avail_h).max(1.0);
                let ratio = (pane.scroll_y / max_sc).clamp(0.0, 1.0);
                let ty = list_top + 3.0 + ratio * (avail_h - thumb_h);
                let sb_r = D2D_RECT_F { left: bounds.right - 6.5, top: ty, right: bounds.right - 3.0, bottom: ty + thumb_h };
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: sb_r, radiusX: 1.8, radiusY: 1.8 }, &b_muted);
                }
            }

            unsafe {
                target.PopAxisAlignedClip();
            }
        } else if mode == ViewMode::Tiles {
            // ================================================================
            // AUTHENTIC WINDOWS EXPLORER crate::lang::t("ПЛИТКА","TILES") (HORIZONTAL MULTI-COLUMN TILES)
            // ================================================================
            list_top = self.draw_sticky_parent_up_row(
                target,
                pane_id,
                &pane.listing.current_path,
                pane_at_root,
                bounds.left,
                bounds.right,
                list_top,
                &b_surface,
                &b_bar,
                &b_border,
                &b_accent,
                &b_text,
                &f_bold,
                &f_csmall,
                hits,
            );
            let clip_top = list_top;
            list_top += 10.0;
            unsafe {
                target.PushAxisAlignedClip(
                    &D2D_RECT_F {
                        left: bounds.left,
                        top: clip_top,
                        right: bounds.right.max(bounds.left),
                        bottom: bounds.bottom.max(clip_top),
                    },
                    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                );
            }

            let (min_tw, tile_h) = tile_card_dims(self.loaded_font_scale, icon_scale);
            let avail_w = (pw - 28.0).max(min_tw);
            let cols = ((avail_w / (min_tw + TILE_GAP)).floor() as usize).max(1);
            let tile_w = ((avail_w - TILE_GAP * (cols.saturating_sub(1) as f32)) / (cols as f32)).max(150.0);
            let step_y = tile_h + TILE_GAP;
            self.selection_layouts[pane_id] = Some(crate::marquee::Layout {
                clip: D2D_RECT_F {
                    top: clip_top,
                    ..bounds
                },
                first: D2D_RECT_F {
                    left: bounds.left + 14.0,
                    top: list_top,
                    right: bounds.left + 14.0 + tile_w,
                    bottom: list_top + tile_h,
                },
                step: (tile_w + TILE_GAP, step_y),
                cols,
            });
            let total = pane.visible_indices.len();
            let first_row = ((pane.scroll_y / step_y).floor() as isize).max(0) as usize;
            let vis_rows = (((bounds.bottom - list_top).max(0.0) / step_y).ceil() as usize) + 2;
            let start_vi = first_row * cols;
            let end_vi = ((first_row + vis_rows) * cols).min(total);
            let icon_box = (tile_h - 18.0).clamp(32.0, 56.0);

            for vi in start_vi..end_vi {
                let row = vi / cols;
                let col = vi % cols;
                let cx = bounds.left + 14.0 + (col as f32) * (tile_w + TILE_GAP);
                let cy = list_top + (row as f32) * step_y - pane.scroll_y;
                let tile_r = D2D_RECT_F { left: cx, top: cy, right: cx + tile_w, bottom: cy + tile_h };
                if cy + tile_h > clip_top && cy < bounds.bottom {
                    hits.push(HitRegion {
                        left: tile_r.left,
                        top: tile_r.top.max(clip_top),
                        right: tile_r.right,
                        bottom: tile_r.bottom.min(bounds.bottom),
                        is_titlebar_control: false,
                        action: ClickAction::SelectEntry { pane: pane_id, visible_idx: vi },
                    });
                }
                if self.outside_band(tile_r) { continue; }
                let is_sel = (pane.selected_set.contains(&vi) || pane.selected_vis == Some(vi)) && pane.active_pane;

                let ei = pane.visible_indices[vi];
                let entry = &pane.listing.entries[ei];
                let ename = pane.listing.name_of(entry);
                let (_badge_s, kind_s, is_dimmed, _is_special) =
                    classify_entry(ename, entry.is_dir, entry.is_hidden);

                unsafe {
                    if is_sel {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: tile_r, radiusX: 7.0, radiusY: 7.0 }, &b_soft);
                        target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: tile_r, radiusX: 7.0, radiusY: 7.0 }, &b_border_strong, 1.1, None);
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F { left: cx + 1.0, top: cy + 10.0, right: cx + 3.8, bottom: cy + tile_h - 10.0 },
                                radiusX: 1.4,
                                radiusY: 1.4,
                            },
                            &b_accent,
                        );
                    } else if pane.hover_vis == Some(vi) {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: tile_r, radiusX: 7.0, radiusY: 7.0 }, &b_hover);
                    }
                }

                let ext_low = if entry.is_dir {
                    String::new()
                } else {
                    ename
                        .rsplit_once('.')
                        .map(|(_, e)| e.to_ascii_lowercase())
                        .unwrap_or_default()
                };

                let full_path_opt = if !is_bench {
                    Some(pane.listing.current_path.join(ename))
                } else {
                    None
                };

                tag(ename,if mode==ViewMode::Grid{D2D_RECT_F{left:cx,top:cy,right:cx+grid_card_dims(icon_scale).0,bottom:cy+grid_card_dims(icon_scale).1}}else{
                    let (_,h)=tile_card_dims(self.loaded_font_scale,icon_scale);
                    D2D_RECT_F{left:cx,top:cy,right:cx+9.,bottom:cy+h}
                });
                let live_thumb = if !entry.is_dir && is_thumbnail_image_ext(&ext_low) {
                    full_path_opt
                        .as_deref()
                        .and_then(|p| self.get_async_path_bitmap(target, p, true, notify_hwnd))
                } else {
                    None
                };

                let iy = cy + (tile_h - icon_box) * 0.5;
                if let Some(bmp) = live_thumb {
                    let frame_r = D2D_RECT_F { left: cx + 10.0, top: iy, right: cx + 10.0 + icon_box, bottom: iy + icon_box };
                    unsafe {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: frame_r, radiusX: 5.0, radiusY: 5.0 }, &b_bar);
                    }
                    draw_bitmap_aspect_fit(
                        target,
                        &bmp,
                        D2D_RECT_F { left: frame_r.left + 2.0, top: frame_r.top + 2.0, right: frame_r.right - 2.0, bottom: frame_r.bottom - 2.0 },
                        if is_dimmed && !is_sel { 0.68 } else { 1.0 },
                    );
                } else {
                    self.draw_entry_shell_icon(
                        target,
                        full_path_opt.as_deref(),
                        ename,
                        entry.is_dir,
                        cx + 10.0,
                        iy,
                        icon_box,
                        if is_dimmed && !is_sel { 0.58 } else { 1.0 },
                        notify_hwnd,
                    );
                }

                // 3-line Windows Tile text block: Name / File Type / Size · Date
                let tx0 = cx + 18.0 + icon_box;
                let tx1 = (cx + tile_w - 10.0).max(tx0 + 24.0);
                let h3 = (tile_h - 10.0) / 3.0;
                self.draw_str(
                    target,
                    crate::preview::display_name(ename,entry.is_dir,settings.hide_known_extensions),
                    if is_sel { &f_bold } else { &f_text },
                    D2D_RECT_F { left: tx0, top: cy + 5.0, right: tx1, bottom: cy + 5.0 + h3 + 2.0 },
                    if is_dimmed && !is_sel { &b_muted } else if settings.mark_recent && now.checked_sub(entry.modified_secs).is_some_and(|age|age<86400) { &b_accent } else { &b_text },
                );
                self.draw_str(
                    target,
                    kind_s,
                    &f_small,
                    D2D_RECT_F { left: tx0, top: cy + 5.0 + h3, right: tx1, bottom: cy + 5.0 + h3 * 2.0 + 1.0 },
                    &b_muted,
                );

                let mut dbuf = std::mem::take(&mut self.date_buf);
                format_date(entry.modified_secs, &mut dbuf);
                if entry.is_dir {
                    self.draw_str(
                        target,
                        &dbuf,
                        &f_tiny,
                        D2D_RECT_F { left: tx0, top: cy + 5.0 + h3 * 2.0, right: tx1, bottom: cy + tile_h - 4.0 },
                        &b_muted,
                    );
                } else {
                    let mut sbuf = std::mem::take(&mut self.size_buf);
                    format_size(entry.size, false, &mut sbuf);
                    let meta_line = format!("{}  ·  {}", sbuf, dbuf);
                    self.draw_str(
                        target,
                        &meta_line,
                        &f_tiny,
                        D2D_RECT_F { left: tx0, top: cy + 5.0 + h3 * 2.0, right: tx1, bottom: cy + tile_h - 4.0 },
                        &b_muted,
                    );
                    self.size_buf = sbuf;
                }
                self.date_buf = dbuf;


            }

            let total_rows = (total + cols - 1) / cols;
            let raw_avail_h = bounds.bottom - list_top - 6.0;
            let avail_h = raw_avail_h.max(24.0);
            let content_h = (total_rows as f32) * step_y;
            if raw_avail_h >= 24.0 && content_h > avail_h + 2.0 {
                let thumb_h = ((avail_h / content_h) * avail_h).clamp(18.0, avail_h);
                let max_sc = (content_h - avail_h).max(1.0);
                let ratio = (pane.scroll_y / max_sc).clamp(0.0, 1.0);
                let ty = list_top + 3.0 + ratio * (avail_h - thumb_h);
                let sb_r = D2D_RECT_F { left: bounds.right - 6.5, top: ty, right: bounds.right - 3.0, bottom: ty + thumb_h };
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: sb_r, radiusX: 1.8, radiusY: 1.8 }, &b_muted);
                }
            }

            unsafe {
                target.PopAxisAlignedClip();
            }
        } else {
            // ================================================================
            // WINDOWS 11 TILES / GALLERY GRID WITH LIVE PHOTO THUMBNAILS
            // ================================================================
            list_top = self.draw_sticky_parent_up_row(
                target,
                pane_id,
                &pane.listing.current_path,
                pane_at_root,
                bounds.left,
                bounds.right,
                list_top,
                &b_surface,
                &b_bar,
                &b_border,
                &b_accent,
                &b_text,
                &f_bold,
                &f_csmall,
                hits,
            );
            let clip_top = list_top;
            list_top += 12.0;
            unsafe {
                target.PushAxisAlignedClip(
                    &D2D_RECT_F {
                        left: bounds.left,
                        top: clip_top,
                        right: bounds.right.max(bounds.left),
                        bottom: bounds.bottom.max(clip_top),
                    },
                    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                );
            }

            let (card_w, card_h) = grid_card_dims(icon_scale);
            let cols = (((pw - 28.0) / (card_w + GRID_GAP)).floor() as usize).max(1);
            let step_y = card_h + GRID_GAP;
            self.selection_layouts[pane_id] = Some(crate::marquee::Layout {
                clip: D2D_RECT_F {
                    top: clip_top,
                    ..bounds
                },
                first: D2D_RECT_F {
                    left: bounds.left + 14.0,
                    top: list_top,
                    right: bounds.left + 14.0 + card_w,
                    bottom: list_top + card_h,
                },
                step: (card_w + GRID_GAP, step_y),
                cols,
            });
            let total = pane.visible_indices.len();
            let first_row = ((pane.scroll_y / step_y).floor() as isize).max(0) as usize;
            let vis_rows = (((bounds.bottom - list_top) / step_y).ceil() as usize) + 2;
            let start_vi = first_row * cols;
            let end_vi = ((first_row + vis_rows) * cols).min(total);
            let big_icon = (46.0 * icon_scale.clamp(0.85, 1.45)).round();

            for vi in start_vi..end_vi {
                let row = vi / cols;
                let col = vi % cols;
                let cx = bounds.left + 14.0 + (col as f32) * (card_w + GRID_GAP);
                let cy = list_top + (row as f32) * step_y - pane.scroll_y;
                let card_r = D2D_RECT_F { left: cx, top: cy, right: cx + card_w, bottom: cy + card_h };
                if cy + card_h > clip_top && cy < bounds.bottom {
                    hits.push(HitRegion {
                        left: card_r.left,
                        top: card_r.top.max(clip_top),
                        right: card_r.right,
                        bottom: card_r.bottom.min(bounds.bottom),
                        is_titlebar_control: false,
                        action: ClickAction::SelectEntry { pane: pane_id, visible_idx: vi },
                    });
                }
                if self.outside_band(card_r) { continue; }
                let is_sel = pane.selected_set.contains(&vi) || pane.selected_vis == Some(vi);

                let ei = pane.visible_indices[vi];
                let entry = &pane.listing.entries[ei];
                let ename = pane.listing.name_of(entry);
                let (_badge_s, kind_s, is_dimmed, _is_special) =
                    classify_entry(ename, entry.is_dir, entry.is_hidden);

                unsafe {
                    if is_sel {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 8.0, radiusY: 8.0 }, &b_soft);
                        target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 8.0, radiusY: 8.0 }, &b_border_strong, 1.2, None);
                    } else if pane.hover_vis == Some(vi) {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 8.0, radiusY: 8.0 }, &b_hover);
                    } else {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 8.0, radiusY: 8.0 }, &b_surface);
                    }
                }

                let ext_low = if entry.is_dir {
                    String::new()
                } else {
                    ename
                        .rsplit_once('.')
                        .map(|(_, e)| e.to_ascii_lowercase())
                        .unwrap_or_default()
                };

                let preview_zone_h = card_h * 0.64;
                let full_path_opt = if !is_bench {
                    Some(pane.listing.current_path.join(ename))
                } else {
                    None
                };

                tag(ename,if mode==ViewMode::Grid{D2D_RECT_F{left:cx,top:cy,right:cx+grid_card_dims(icon_scale).0,bottom:cy+grid_card_dims(icon_scale).1}}else{
                    let (_,h)=tile_card_dims(self.loaded_font_scale,icon_scale);
                    D2D_RECT_F{left:cx,top:cy,right:cx+9.,bottom:cy+h}
                });
                let live_thumb = if !entry.is_dir && is_thumbnail_image_ext(&ext_low) {
                    full_path_opt
                        .as_deref()
                        .and_then(|p| self.get_async_path_bitmap(target, p, true, notify_hwnd))
                } else {
                    None
                };

                if let Some(bmp) = live_thumb {
                    let frame_r = D2D_RECT_F {
                        left: cx + 8.0,
                        top: cy + 8.0,
                        right: cx + card_w - 8.0,
                        bottom: cy + preview_zone_h,
                    };
                    unsafe {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: frame_r, radiusX: 6.0, radiusY: 6.0 }, &b_bar);
                    }
                    draw_bitmap_aspect_fit(
                        target,
                        &bmp,
                        D2D_RECT_F {
                            left: frame_r.left + 3.0,
                            top: frame_r.top + 3.0,
                            right: frame_r.right - 3.0,
                            bottom: frame_r.bottom - 3.0,
                        },
                        if is_dimmed && !is_sel { 0.68 } else { 1.0 },
                    );
                } else {
                    self.draw_entry_shell_icon(
                        target,
                        full_path_opt.as_deref(),
                        ename,
                        entry.is_dir,
                        cx + (card_w - big_icon) * 0.5,
                        cy + (preview_zone_h - big_icon) * 0.5 + 4.0,
                        big_icon,
                        if is_dimmed && !is_sel { 0.58 } else { 1.0 },
                        notify_hwnd,
                    );
                }

                self.draw_str(
                    target,
                    crate::preview::display_name(ename,entry.is_dir,settings.hide_known_extensions),
                    &f_bold,
                    D2D_RECT_F { left: cx + 10.0, top: cy + preview_zone_h + 2.0, right: cx + card_w - 10.0, bottom: cy + card_h - 20.0 },
                    if is_dimmed && !is_sel { &b_muted } else if settings.mark_recent && now.checked_sub(entry.modified_secs).is_some_and(|age|age<86400) { &b_accent } else { &b_text },
                );

                if entry.is_dir {
                    self.draw_str(
                        target,
                        kind_s,
                        &f_tiny,
                        D2D_RECT_F { left: cx + 10.0, top: cy + card_h - 21.0, right: cx + card_w - 10.0, bottom: cy + card_h - 5.0 },
                        &b_muted,
                    );
                } else {
                    let mut sbuf = std::mem::take(&mut self.size_buf);
                    format_size(entry.size, false, &mut sbuf);
                    self.draw_str(
                        target,
                        &sbuf,
                        &f_tiny,
                        D2D_RECT_F { left: cx + 10.0, top: cy + card_h - 21.0, right: cx + card_w - 10.0, bottom: cy + card_h - 5.0 },
                        &b_muted,
                    );
                    self.size_buf = sbuf;
                }


            }

            unsafe {
                target.PopAxisAlignedClip();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_sticky_parent_up_row(
        &mut self,
        target: &ID2D1RenderTarget,
        pane_id: usize,
        cur_path: &Path,
        at_drive_root: bool,
        left: f32,
        right: f32,
        top: f32,
        b_surface: &ID2D1SolidColorBrush,
        b_bar: &ID2D1SolidColorBrush,
        b_border: &ID2D1SolidColorBrush,
        b_accent: &ID2D1SolidColorBrush,
        b_text: &ID2D1SolidColorBrush,
        f_bold: &IDWriteTextFormat,
        f_csmall: &IDWriteTextFormat,
        hits: &mut Vec<HitRegion>,
    ) -> f32 {
        let bot = top + PANE_UP_ROW_H;
        let row_r = D2D_RECT_F {
            left,
            top,
            right,
            bottom: bot,
        };
        unsafe {
            target.FillRectangle(&row_r, b_surface);
            target.DrawLine(
                D2D_POINT_2F { x: left, y: bot },
                D2D_POINT_2F { x: right, y: bot },
                b_border,
                1.0,
                None,
            );
        }
        hits.push(HitRegion {
            left: row_r.left,
            top: row_r.top,
            right: row_r.right,
            bottom: row_r.bottom,
            is_titlebar_control: false,
            action: ClickAction::PaneNavUp(pane_id),
        });

        let mut text_right = right - 12.0;
        if !at_drive_root && (right - left) >= 240.0 {
            let root_lbl = drive_root_of_path(cur_path)
                .map(|r| format!("\\ В корень {}", r.to_string_lossy()))
                .unwrap_or_else(|| "\\ В корень".to_string());
            let bw = (root_lbl.chars().count() as f32 * 6.8 + 16.0).clamp(88.0, 128.0);
            let br = D2D_RECT_F {
                left: right - bw - 10.0,
                top: top + 3.5,
                right: right - 10.0,
                bottom: bot - 3.5,
            };
            unsafe {
                target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: br, radiusX: 5.0, radiusY: 5.0 },
                    b_bar,
                );
                target.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: br, radiusX: 5.0, radiusY: 5.0 },
                    b_border,
                    1.0,
                    None,
                );
            }
            self.draw_str(target, &root_lbl, f_csmall, br, b_text);
            hits.push(HitRegion {
                left: br.left,
                top: br.top,
                right: br.right,
                bottom: br.bottom,
                is_titlebar_control: false,
                action: ClickAction::PaneNavRoot(pane_id),
            });
            text_right = br.left - 8.0;
        }

        let up_lbl = if at_drive_root {
            crate::lang::t("⤴  [..]  К списку дисков (Этот компьютер)","⤴  [..]  Drives (This PC)")
        } else {
            crate::lang::t("⤴  [..]  На уровень выше","⤴  [..]  Parent folder")
        };
        self.draw_str(
            target,
            up_lbl,
            f_bold,
            D2D_RECT_F {
                left: left + 16.0,
                top,
                right: text_right.max(left + 64.0),
                bottom: bot,
            },
            b_accent,
        );
        bot
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_context_menu(
        &mut self,
        target: &ID2D1RenderTarget,
        w: f32,
        h: f32,
        cm: &ContextMenuView,
        b_card: &ID2D1SolidColorBrush,
        b_soft: &ID2D1SolidColorBrush,
        b_border: &ID2D1SolidColorBrush,
        b_text: &ID2D1SolidColorBrush,
        b_muted: &ID2D1SolidColorBrush,
        b_danger: &ID2D1SolidColorBrush,
        f_small: &IDWriteTextFormat,
        f_right: &IDWriteTextFormat,
        hits: &mut Vec<HitRegion>,
    ) {
        let sections=cm.items.iter().take_while(|i|matches!(i.action,ContextAction::Section(_))).count();
        let main=sections!=0;
        let mw=if main{580f32.min(w-16.)}else{312f32.min(w-16.)};
        let sep_count = cm.items.iter().filter(|i| i.separator_above).count() as f32;
        let item_h=if main{((h-28.)/11.).clamp(18.,30.)}else{
            ((h-28.-sep_count*7.) / cm.items.len().max(1) as f32).clamp(17.,30.)
        };
        let mh = 12.0 + (if main {11.}else{cm.items.len() as f32}) * item_h + sep_count * 7.0;

        let mx = cm.x.clamp(8.0, (w - mw - 8.0).max(8.0));
        let my = cm.y.clamp(8.0, (h - mh - 8.0).max(8.0));

        let card_r = D2D_RECT_F { left: mx, top: my, right: mx + mw, bottom: my + mh };
        unsafe {
            let original=b_card.GetColor();
            let mut opaque=original;
            opaque.a=1.;
            b_card.SetColor(&opaque);
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 10.0, radiusY: 10.0 }, b_card);
            b_card.SetColor(&original);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 10.0, radiusY: 10.0 }, b_border, 1.0, None);
        }

        let mut cy = my + 6.0;
        let divider=if main{(mw*0.36).min(200.)}else{0.};
        if main{
            unsafe{target.DrawLine(D2D_POINT_2F{x:mx+divider,y:my+8.},D2D_POINT_2F{x:mx+divider,y:my+mh-8.},b_border,1.,None);}
        }
        for (idx, item) in cm.items.iter().enumerate() {
            if main && idx==sections{cy=my+6.;}
            let (mx,mw)=if idx<sections{(mx,divider)}else{(mx+divider,mw-divider)};
            let hint=if idx<sections{30.}else if main{114.}else if item.shortcut.is_empty(){14.}else{72.};
            if item.separator_above {
                unsafe {
                    target.DrawLine(
                        D2D_POINT_2F { x: mx + 10.0, y: cy + 3.5 },
                        D2D_POINT_2F { x: mx + mw - 10.0, y: cy + 3.5 },
                        b_border,
                        1.0,
                        None,
                    );
                }
                cy += 7.0;
            }
            let r = D2D_RECT_F { left: mx + 6.0, top: cy, right: mx + mw - 6.0, bottom: cy + item_h };
            if cm.hover_idx == Some(idx) || item.shortcut=="●" {
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 6.0, radiusY: 6.0 }, b_soft);
                }
            }
            self.draw_str(
                target,
                item.label,
                f_small,
                D2D_RECT_F { left: mx + 14.0, top: cy, right: mx + mw - hint, bottom: cy + item_h },
                if item.danger { b_danger } else { b_text },
            );
            if !item.shortcut.is_empty() {
                self.draw_str(
                    target,
                    item.shortcut,
                    f_right,
                    D2D_RECT_F { left: mx + mw - hint - 8., top: cy, right: mx + mw - 14.0, bottom: cy + item_h },
                    b_muted,
                );
            }
            hits.push(HitRegion {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
                is_titlebar_control: false,
                action: ClickAction::ContextItem(item.action),
            });
            cy += item_h;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_prompt_modal(
        &mut self,
        target: &ID2D1RenderTarget,
        w: f32,
        h: f32,
        pr: &PromptView,
        b_card: &ID2D1SolidColorBrush,
        b_pill: &ID2D1SolidColorBrush,
        b_soft: &ID2D1SolidColorBrush,
        b_accent: &ID2D1SolidColorBrush,
        b_border: &ID2D1SolidColorBrush,
        b_text: &ID2D1SolidColorBrush,
        f_bold: &IDWriteTextFormat,
        f_small: &IDWriteTextFormat,
        f_center: &IDWriteTextFormat,
        hits: &mut Vec<HitRegion>,
    ) {
        let mw = 380.0_f32.min(w - 32.0);
        let mh = 148.0;
        let mx = (w - mw) * 0.5;
        let my = (h - mh) * 0.45;
        let card_r = D2D_RECT_F { left: mx, top: my, right: mx + mw, bottom: my + mh };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 12.0, radiusY: 12.0 }, b_card);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 12.0, radiusY: 12.0 }, b_border, 1.0, None);
        }

        self.draw_str(target, pr.title, f_bold, D2D_RECT_F { left: mx + 18.0, top: my + 12.0, right: mx + mw - 18.0, bottom: my + 38.0 }, b_text);

        let inp_r = D2D_RECT_F { left: mx + 18.0, top: my + 46.0, right: mx + mw - 18.0, bottom: my + 82.0 };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: inp_r, radiusX: 6.5, radiusY: 6.5 }, b_pill);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: inp_r, radiusX: 6.5, radiusY: 6.5 }, b_accent, 1.2, None);
        }
        let with_caret = format!("{}|", pr.input);
        self.draw_str(target, &with_caret, f_small, D2D_RECT_F { left: inp_r.left + 10.0, top: inp_r.top, right: inp_r.right - 10.0, bottom: inp_r.bottom }, b_text);

        let ok_r = D2D_RECT_F { left: mx + mw - 190.0, top: my + 98.0, right: mx + mw - 104.0, bottom: my + 130.0 };
        let cancel_r = D2D_RECT_F { left: mx + mw - 96.0, top: my + 98.0, right: mx + mw - 18.0, bottom: my + 130.0 };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: ok_r, radiusX: 6.5, radiusY: 6.5 }, b_soft);
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: cancel_r, radiusX: 6.5, radiusY: 6.5 }, b_pill);
        }
        self.draw_str(target, crate::lang::t("Готово","Ready"), f_center, ok_r, b_text);
        self.draw_str(target, crate::lang::t("Отмена","Cancel"), f_center, cancel_r, b_text);

        hits.push(HitRegion { left: ok_r.left, top: ok_r.top, right: ok_r.right, bottom: ok_r.bottom, is_titlebar_control: false, action: ClickAction::PromptConfirm });
        hits.push(HitRegion { left: cancel_r.left, top: cancel_r.top, right: cancel_r.right, bottom: cancel_r.bottom, is_titlebar_control: false, action: ClickAction::PromptCancel });
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_settings_modal(
        &mut self,
        target: &ID2D1RenderTarget,
        w: f32,
        h: f32,
        settings: &AppSettings,
        recording_hotkey: Option<u8>,
        update_btn_label: &str,
        update_available: bool,
        b_card: &ID2D1SolidColorBrush,
        b_pill: &ID2D1SolidColorBrush,
        b_border: &ID2D1SolidColorBrush,
        b_text: &ID2D1SolidColorBrush,
        b_muted: &ID2D1SolidColorBrush,
        b_soft: &ID2D1SolidColorBrush,
        b_danger: &ID2D1SolidColorBrush,
        f_bold: &IDWriteTextFormat,
        f_small: &IDWriteTextFormat,
        f_center: &IDWriteTextFormat,
        hits: &mut Vec<HitRegion>,
    ) {
        let mw = 560.0_f32.min(w - 32.0);
        let mh = 598.0_f32.min(h - 32.0);
        let mx = (w - mw) * 0.5;
        let my = (h - mh) * 0.5;

        let card_r = D2D_RECT_F { left: mx, top: my, right: mx + mw, bottom: my + mh };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 16.0, radiusY: 16.0 }, b_card);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 16.0, radiusY: 16.0 }, b_border, 1.0, None);
        }

        self.draw_str(target, crate::lang::t("Настройки Rust Shell & Explorer","Rust Shell & Explorer Settings"), f_bold, D2D_RECT_F { left: mx + 20.0, top: my + 12.0, right: mx + mw - 56.0, bottom: my + 38.0 }, b_text);

        let close_r = D2D_RECT_F { left: mx + mw - 44.0, top: my + 12.0, right: mx + mw - 16.0, bottom: my + 38.0 };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: close_r, radiusX: 7.0, radiusY: 7.0 }, b_pill);
        }
        self.draw_str(target, "✕", f_center, close_r, b_text);
        hits.push(HitRegion { left: close_r.left, top: close_r.top, right: close_r.right, bottom: close_r.bottom, is_titlebar_control: false, action: ClickAction::ToggleSettings });

        let mut cy = my + 46.0;
        self.draw_str(target, crate::lang::t("Цветовая тема оформления:","Color theme"), f_small, D2D_RECT_F { left: mx + 20.0, top: cy, right: mx + mw - 20.0, bottom: cy + 18.0 }, b_muted);
        cy += 22.0;

        let mut px = mx + 20.0;
        for th in ThemeId::ALL {
            let bw = 99.0;
            let r = D2D_RECT_F { left: px, top: cy, right: px + bw, bottom: cy + 28.0 };
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 8.0, radiusY: 8.0 }, if settings.theme == th { b_soft } else { b_pill });
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 8.0, radiusY: 8.0 }, b_border, 1.0, None);
            }
            self.draw_str(target, th.label(), f_center, r, b_text);
            hits.push(HitRegion { left: r.left, top: r.top, right: r.right, bottom: r.bottom, is_titlebar_control: false, action: ClickAction::SetTheme(th) });
            px += bw + 6.0;
        }
        cy += 36.0;

        self.draw_str(target, crate::lang::t("Материал стекла DWM:","DWM material"), f_small, D2D_RECT_F { left: mx + 20.0, top: cy, right: mx + 335.0, bottom: cy + 18.0 }, b_muted);
        self.draw_str(target, crate::lang::t("Размер шрифта (Ctrl +/-):","Font size (Ctrl +/-)"), f_small, D2D_RECT_F { left: mx + 350.0, top: cy, right: mx + mw - 20.0, bottom: cy + 18.0 }, b_muted);
        cy += 22.0;
        let mut bx = mx + 20.0;
        for bd in [BackdropMode::Acrylic, BackdropMode::Mica, BackdropMode::MicaAlt] {
            let bw = 102.0;
            let r = D2D_RECT_F { left: bx, top: cy, right: bx + bw, bottom: cy + 28.0 };
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 8.0, radiusY: 8.0 }, if settings.backdrop == bd { b_soft } else { b_pill });
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 8.0, radiusY: 8.0 }, b_border, 1.0, None);
            }
            self.draw_str(target, bd.label(), f_center, r, b_text);
            hits.push(HitRegion { left: r.left, top: r.top, right: r.right, bottom: r.bottom, is_titlebar_control: false, action: ClickAction::SetBackdrop(bd) });
            bx += bw + 6.0;
        }

        let fm_r = D2D_RECT_F { left: mx + 350.0, top: cy, right: mx + 398.0, bottom: cy + 28.0 };
        let fv_r = D2D_RECT_F { left: mx + 404.0, top: cy, right: mx + 482.0, bottom: cy + 28.0 };
        let fp_r = D2D_RECT_F { left: mx + 488.0, top: cy, right: mx + 540.0, bottom: cy + 28.0 };
        unsafe {
            for r in [fm_r, fp_r] {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 8.0, radiusY: 8.0 }, b_pill);
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 8.0, radiusY: 8.0 }, b_border, 1.0, None);
            }
        }
        self.draw_str(target, "A−", f_center, fm_r, b_text);
        let pct_s = format!("{:.0}%", settings.font_scale * 100.0);
        self.draw_str(target, &pct_s, f_center, fv_r, b_text);
        self.draw_str(target, "A+", f_center, fp_r, b_text);
        hits.push(HitRegion { left: fm_r.left, top: fm_r.top, right: fm_r.right, bottom: fm_r.bottom, is_titlebar_control: false, action: ClickAction::FontScaleDown });
        hits.push(HitRegion { left: fp_r.left, top: fp_r.top, right: fp_r.right, bottom: fp_r.bottom, is_titlebar_control: false, action: ClickAction::FontScaleUp });
        cy += 36.0;

        self.draw_str(target, crate::lang::t("Иконки:","Icons"), f_small, D2D_RECT_F { left: mx + 20.0, top: cy, right: mx + 76.0, bottom: cy + 28.0 }, b_muted);
        let im_r = D2D_RECT_F { left: mx + 78.0, top: cy, right: mx + 108.0, bottom: cy + 28.0 };
        let iv_r = D2D_RECT_F { left: mx + 110.0, top: cy, right: mx + 156.0, bottom: cy + 28.0 };
        let ip_r = D2D_RECT_F { left: mx + 158.0, top: cy, right: mx + 188.0, bottom: cy + 28.0 };

        self.draw_str(target, crate::lang::t("Прозрачн.:","Opacity"), f_small, D2D_RECT_F { left: mx + 198.0, top: cy, right: mx + 278.0, bottom: cy + 28.0 }, b_muted);
        let om_r = D2D_RECT_F { left: mx + 280.0, top: cy, right: mx + 310.0, bottom: cy + 28.0 };
        let ov_r = D2D_RECT_F { left: mx + 312.0, top: cy, right: mx + 362.0, bottom: cy + 28.0 };
        let op_r = D2D_RECT_F { left: mx + 364.0, top: cy, right: mx + 394.0, bottom: cy + 28.0 };

        let hid_r = D2D_RECT_F { left: mx + 406.0, top: cy, right: mx + 540.0, bottom: cy + 28.0 };
        unsafe {
            for r in [im_r, ip_r, om_r, op_r] {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 7.0, radiusY: 7.0 }, b_pill);
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 7.0, radiusY: 7.0 }, b_border, 1.0, None);
            }
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: hid_r, radiusX: 8.0, radiusY: 8.0 }, if settings.show_hidden { b_soft } else { b_pill });
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: hid_r, radiusX: 8.0, radiusY: 8.0 }, b_border, 1.0, None);
        }
        self.draw_str(target, "−", f_center, im_r, b_text);
        let ipct = format!("{:.0}%", settings.icon_scale * 100.0);
        self.draw_str(target, &ipct, f_center, iv_r, b_text);
        self.draw_str(target, "+", f_center, ip_r, b_text);

        self.draw_str(target, "−", f_center, om_r, b_text);
        let transp_pct = ((1.0 - settings.taskbar_opacity.clamp(0.0, 1.0)) * 100.0).round();
        let opct = format!("{:.0}%", transp_pct);
        self.draw_str(target, &opct, f_center, ov_r, b_text);
        self.draw_str(target, "+", f_center, op_r, b_text);

        self.draw_str(target, if settings.show_hidden { crate::lang::t("Скрытые: Вкл","Hidden files on") } else { crate::lang::t("Скрытые: Выкл","Hidden files off") }, f_center, hid_r, b_text);
        hits.push(HitRegion { left: im_r.left, top: im_r.top, right: im_r.right, bottom: im_r.bottom, is_titlebar_control: false, action: ClickAction::IconScaleDown });
        hits.push(HitRegion { left: ip_r.left, top: ip_r.top, right: ip_r.right, bottom: ip_r.bottom, is_titlebar_control: false, action: ClickAction::IconScaleUp });
        hits.push(HitRegion { left: om_r.left, top: om_r.top, right: om_r.right, bottom: om_r.bottom, is_titlebar_control: false, action: ClickAction::TaskbarOpacityDown });
        hits.push(HitRegion { left: op_r.left, top: op_r.top, right: op_r.right, bottom: op_r.bottom, is_titlebar_control: false, action: ClickAction::TaskbarOpacityUp });
        hits.push(HitRegion { left: hid_r.left, top: hid_r.top, right: hid_r.right, bottom: hid_r.bottom, is_titlebar_control: false, action: ClickAction::ToggleShowHidden });
        cy += 38.0;

        let mut draw_btn = |this: &mut Self, x: f32, y: f32, bw: f32, label: &str, active: bool, danger: bool, action: ClickAction| {
            let r = D2D_RECT_F { left: x, top: y, right: x + bw, bottom: y + 30.0 };
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 8.0, radiusY: 8.0 }, if danger { b_danger } else if active { b_soft } else { b_pill });
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 8.0, radiusY: 8.0 }, b_border, 1.0, None);
            }
            this.draw_str(target, label, f_center, r, b_text);
            hits.push(HitRegion { left: r.left, top: r.top, right: r.right, bottom: r.bottom, is_titlebar_control: false, action });
        };

        self.draw_str(target, crate::lang::t("Виджеты на панели задач:","Taskbar widgets"), f_small, D2D_RECT_F { left: mx + 20.0, top: cy, right: mx + mw - 20.0, bottom: cy + 18.0 }, b_muted);
        cy += 22.0;
        draw_btn(self, mx + 20.0, cy, 124.0, if settings.widget_cpu_ram { crate::lang::t("✓ CPU / ОЗУ","✓ CPU / RAM") } else { crate::lang::t("CPU / ОЗУ","CPU / RAM") }, settings.widget_cpu_ram, false, ClickAction::ToggleWidgetCpuRam);
        draw_btn(self, mx + 152.0, cy, 124.0, if settings.widget_media { crate::lang::t("✓ Медиа « ▶ »","✓ Media « ▶ »") } else { crate::lang::t("Медиа « ▶ »","Media « ▶ »") }, settings.widget_media, false, ClickAction::ToggleWidgetMedia);
        draw_btn(self, mx + 284.0, cy, 140.0, if settings.media_only_patefon { crate::lang::t("✓ Только Патефонъ","✓ Patefon only") } else { crate::lang::t("Плеер: Все","All players") }, settings.media_only_patefon, false, ClickAction::ToggleMediaOnlyPatefon);
        draw_btn(self, mx + 432.0, cy, 108.0, if settings.widget_weather { crate::lang::t("✓ Погода °C","✓ Weather °C") } else { crate::lang::t("Погода °C","Weather °C") }, settings.widget_weather, false, ClickAction::ToggleWidgetWeather);
        cy += 38.0;

        self.draw_str(target, crate::lang::t("Горячие клавиши (кликните чтобы задать свою клавишу, Esc = сброс):","Click a shortcut to record a new one, Esc to reset"), f_small, D2D_RECT_F { left: mx + 20.0, top: cy, right: mx + mw - 20.0, bottom: cy + 18.0 }, b_muted);
        cy += 22.0;
        let l_lbl = if recording_hotkey == Some(1) {
            crate::lang::t("Нажмите...","Press…").to_string()
        } else {
            local_format!("Язык: {}","Language  {}", format_hotkey_label(settings.layout_hotkey_mods, settings.layout_hotkey_vk, "Win+Spc"))
        };
        let p_lbl = if recording_hotkey == Some(2) {
            crate::lang::t("Нажмите...","Press…").to_string()
        } else {
            format!("Punto: {}", format_hotkey_label(settings.punto_hotkey_mods, settings.punto_hotkey_vk, "Pause"))
        };
        let s_lbl = if recording_hotkey == Some(3) {
            crate::lang::t("Нажмите...","Press…").to_string()
        } else {
            local_format!("Шот: {}","Capture  {}", format_hotkey_label(settings.shot_hotkey_mods, settings.shot_hotkey_vk, "PrtSc"))
        };
        draw_btn(self, mx + 20.0, cy, 132.0, &l_lbl, recording_hotkey == Some(1), false, ClickAction::RecordLayoutHotkey);
        draw_btn(self, mx + 158.0, cy, 122.0, &p_lbl, recording_hotkey == Some(2), false, ClickAction::RecordPuntoHotkey);
        draw_btn(self, mx + 286.0, cy, 132.0, &s_lbl, recording_hotkey == Some(3), false, ClickAction::RecordShotHotkey);
        draw_btn(self, mx + 424.0, cy, 116.0, if settings.punto_auto { crate::lang::t("Авто: Вкл","Auto on") } else { crate::lang::t("Авто: Выкл","Auto off") }, settings.punto_auto, false, ClickAction::TogglePuntoAuto);
        cy += 38.0;

        self.draw_str(target, crate::lang::t("Формат панели задач (Rust Taskbar):","Taskbar layout"), f_small, D2D_RECT_F { left: mx + 20.0, top: cy, right: mx + mw - 20.0, bottom: cy + 18.0 }, b_muted);
        cy += 22.0;

        draw_btn(self, mx + 20.0, cy, 255.0, crate::lang::t("Во всю ширину (по умолчанию)","Full width (default)"), settings.taskbar_style == TaskbarStyle::FullWidth, false, ClickAction::SetTaskbarStyle(TaskbarStyle::FullWidth));
        draw_btn(self, mx + 285.0, cy, 255.0, crate::lang::t("Плавающий док по центру","Centered floating dock"), settings.taskbar_style == TaskbarStyle::FloatingDock, false, ClickAction::SetTaskbarStyle(TaskbarStyle::FloatingDock));
        cy += 36.0;

        draw_btn(self, mx + 20.0, cy, 255.0, if settings.taskbar_compact { crate::lang::t("Иконки: Компактные (Win 11)","Compact icons (Win 11)") } else { crate::lang::t("Иконки: С подписями","Labeled icons") }, settings.taskbar_compact, false, ClickAction::ToggleTaskbarCompact);
        draw_btn(self, mx + 285.0, cy, 255.0, if settings.hide_windows_taskbar { crate::lang::t("Штатная панель Win: Скрыта","Win taskbar hidden") } else { crate::lang::t("Штатная панель Win: Видна","Win taskbar visible") }, settings.hide_windows_taskbar, false, ClickAction::ToggleHideWinTaskbar);
        cy += 36.0;

        draw_btn(self, mx + 20.0, cy, 255.0, if settings.taskbar_enabled { crate::lang::t("Rust Taskbar: Включена","Rust Taskbar enabled") } else { crate::lang::t("Rust Taskbar: Выключена","Rust Taskbar disabled") }, settings.taskbar_enabled, false, ClickAction::ToggleTaskbarEnabled);
        draw_btn(self, mx + 285.0, cy, 255.0, crate::lang::t("Откатить Shell (explorer.exe)","Restore Windows shell"), false, true, ClickAction::RollbackShell);
        cy += 38.0;

        let admin_lbl = if crate::sys_controls::is_process_elevated() {
            crate::lang::t("✓ Режим Администратора","✓ Administrator")
        } else {
            crate::lang::t("Права Админа (UAC)","Admin (UAC)")
        };
        draw_btn(self, mx + 20.0, cy, 178.0, admin_lbl, crate::sys_controls::is_process_elevated(), false, ClickAction::RelaunchAsAdmin);
        draw_btn(self, mx + 206.0, cy, 334.0, update_btn_label, update_available, false, ClickAction::CheckOrApplyUpdate);
    }
}

fn draw_bitmap_aspect_fit(
    target: &ID2D1RenderTarget,
    bmp: &ID2D1Bitmap,
    box_r: D2D_RECT_F,
    opacity: f32,
) {
    let sz = unsafe { bmp.GetPixelSize() };
    let bw = (sz.width as f32).max(1.0);
    let bh = (sz.height as f32).max(1.0);
    let box_w = (box_r.right - box_r.left).max(1.0);
    let box_h = (box_r.bottom - box_r.top).max(1.0);
    let scale = (box_w / bw).min(box_h / bh);
    let dw = (bw * scale).round();
    let dh = (bh * scale).round();
    let dx = box_r.left + (box_w - dw) * 0.5;
    let dy = box_r.top + (box_h - dh) * 0.5;
    let dst = D2D_RECT_F {
        left: dx,
        top: dy,
        right: dx + dw,
        bottom: dy + dh,
    };
    unsafe {
        target.DrawBitmap(bmp, Some(&dst), opacity, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
    }
}

fn draw_cmd_plus_circle(
    target: &ID2D1RenderTarget,
    cx: f32,
    cy: f32,
    brush: &ID2D1SolidColorBrush,
) {
    unsafe {
        target.DrawEllipse(
            &D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: 6.2, radiusY: 6.2 },
            brush,
            1.35,
            None,
        );
        target.DrawLine(D2D_POINT_2F { x: cx - 3.0, y: cy }, D2D_POINT_2F { x: cx + 3.0, y: cy }, brush, 1.4, None);
        target.DrawLine(D2D_POINT_2F { x: cx, y: cy - 3.0 }, D2D_POINT_2F { x: cx, y: cy + 3.0 }, brush, 1.4, None);
    }
}

/// Crisp vector Windows 11 Command Bar icons (`0=Cut`, `1=Copy`, `2=Paste`, `3=Rename`, `4=Zip`, `5=Delete`).
fn draw_win11_cmd_glyph(
    target: &ID2D1RenderTarget,
    kind: u8,
    cx: f32,
    cy: f32,
    brush: &ID2D1SolidColorBrush,
) {
    unsafe {
        match kind {
            0 => {
                // Scissors (Cut)
                target.DrawEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx - 3.2, y: cy + 3.5 }, radiusX: 2.1, radiusY: 2.1 }, brush, 1.3, None);
                target.DrawEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx + 3.2, y: cy + 3.5 }, radiusX: 2.1, radiusY: 2.1 }, brush, 1.3, None);
                target.DrawLine(D2D_POINT_2F { x: cx - 2.0, y: cy + 1.8 }, D2D_POINT_2F { x: cx + 4.2, y: cy - 5.2 }, brush, 1.35, None);
                target.DrawLine(D2D_POINT_2F { x: cx + 2.0, y: cy + 1.8 }, D2D_POINT_2F { x: cx - 4.2, y: cy - 5.2 }, brush, 1.35, None);
            }
            1 => {
                // Overlapping sheets (Copy)
                target.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: cx - 2.2, top: cy - 5.5, right: cx + 5.2, bottom: cy + 3.5 },
                        radiusX: 1.5,
                        radiusY: 1.5,
                    },
                    brush,
                    1.25,
                    None,
                );
                target.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: cx - 5.2, top: cy - 2.8, right: cx + 2.2, bottom: cy + 5.8 },
                        radiusX: 1.5,
                        radiusY: 1.5,
                    },
                    brush,
                    1.25,
                    None,
                );
            }
            2 => {
                // Clipboard (Paste)
                target.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: cx - 4.8, top: cy - 4.2, right: cx + 4.8, bottom: cy + 5.8 },
                        radiusX: 1.6,
                        radiusY: 1.6,
                    },
                    brush,
                    1.3,
                    None,
                );
                target.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: cx - 2.4, top: cy - 5.8, right: cx + 2.4, bottom: cy - 3.2 },
                        radiusX: 1.0,
                        radiusY: 1.0,
                    },
                    brush,
                    1.2,
                    None,
                );
            }
            3 => {
                // Rename cursor / text box (F2)
                target.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: cx - 6.0, top: cy - 3.8, right: cx + 6.0, bottom: cy + 3.8 },
                        radiusX: 1.6,
                        radiusY: 1.6,
                    },
                    brush,
                    1.25,
                    None,
                );
                target.DrawLine(D2D_POINT_2F { x: cx + 1.5, y: cy - 5.8 }, D2D_POINT_2F { x: cx + 1.5, y: cy + 5.8 }, brush, 1.4, None);
            }
            4 => {
                // Archive box (ZIP)
                target.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: cx - 5.4, top: cy - 4.8, right: cx + 5.4, bottom: cy + 5.4 },
                        radiusX: 1.6,
                        radiusY: 1.6,
                    },
                    brush,
                    1.3,
                    None,
                );
                target.DrawLine(D2D_POINT_2F { x: cx, y: cy - 4.8 }, D2D_POINT_2F { x: cx, y: cy + 2.5 }, brush, 1.4, None);
            }
            _ => {
                // Trash can (Delete)
                target.DrawLine(D2D_POINT_2F { x: cx - 5.5, y: cy - 3.6 }, D2D_POINT_2F { x: cx + 5.5, y: cy - 3.6 }, brush, 1.35, None);
                target.DrawLine(D2D_POINT_2F { x: cx - 2.2, y: cy - 5.4 }, D2D_POINT_2F { x: cx + 2.2, y: cy - 5.4 }, brush, 1.35, None);
                target.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: cx - 4.2, top: cy - 3.4, right: cx + 4.2, bottom: cy + 5.6 },
                        radiusX: 1.4,
                        radiusY: 1.4,
                    },
                    brush,
                    1.3,
                    None,
                );
            }
        }
    }
}

/// Windows versions without EX2 can still report the full resident working set.
/// Keep commit separate: PagefileUsage includes nonresident pages.
pub(crate) fn process_memory() -> PROCESS_MEMORY_COUNTERS_EX2 {
    let mut m = PROCESS_MEMORY_COUNTERS_EX2::default();
    let ptr = (&mut m as *mut PROCESS_MEMORY_COUNTERS_EX2).cast();
    unsafe {
        let p = GetCurrentProcess();
        if GetProcessMemoryInfo(p, ptr, std::mem::size_of_val(&m) as u32).is_err() {
            m = PROCESS_MEMORY_COUNTERS_EX2::default();
            let _ = GetProcessMemoryInfo(
                p,
                (&mut m as *mut PROCESS_MEMORY_COUNTERS_EX2).cast(),
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            );
        }
    }
    m
}

fn resident_bytes(m: &PROCESS_MEMORY_COUNTERS_EX2) -> usize {
    if m.PrivateWorkingSetSize != 0 { m.PrivateWorkingSetSize } else { m.WorkingSetSize }
}

pub fn current_private_or_ws_mb() -> f64 {
    resident_bytes(&process_memory()) as f64 / 1048576.
}

#[test]
fn ram_indicator_uses_resident_pages() {
    let mut m = PROCESS_MEMORY_COUNTERS_EX2 {
        WorkingSetSize: 64, PrivateWorkingSetSize: 23, PrivateUsage: 91, PagefileUsage: 91,
        ..Default::default()
    };
    assert_eq!(resident_bytes(&m), 23);
    m.PrivateWorkingSetSize = 0;
    assert_eq!(resident_bytes(&m), 64);
    assert!(current_private_or_ws_mb() > 0.);
}

#[cfg(test)]
mod surface_tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
    use windows::Win32::UI::WindowsAndMessaging::*;

    #[test]
    fn resize_reuses_band_across_width_boundaries() {
        let mut width = 0;
        for w in [2494, 1655, 2047, 2049, 2494, 2560] {
            width = band_width(width, w);
            assert_eq!(width, 2560);
        }
        assert_eq!(band_width(width, 2561), 3072);
    }

    #[test]
    fn software_bands_preserve_alpha_and_cross_boundary_at_fractional_dpi() -> Result<()> {
        use windows::Win32::Graphics::Gdi::*;
        unsafe {
            let mut bi = BITMAPINFO::default();
            bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = 64;
            bi.bmiHeader.biHeight = -(BAND_HEIGHT as i32 + 11);
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            let mut bits = std::ptr::null_mut();
            let dc = CreateCompatibleDC(None);
            let bitmap = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let old = SelectObject(dc, bitmap);
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let surface = factory.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 120., dpiY: 120., ..Default::default()
            })?;
            let red = surface.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1., g: 0., b: 0., a: 1. }, None)?;
            for y in [0, BAND_HEIGHT] {
                bind_band(&surface, dc, 512, y, 120.)?;
                surface.BeginDraw();
                surface.Clear(Some(&D2D1_COLOR_F { r: 0., g: 0., b: 0., a: 0.5 }));
                let mid = BAND_HEIGHT as f32 / 1.25;
                surface.FillRectangle(&D2D_RECT_F {
                    left: 0., top: mid - 4., right: 40., bottom: mid + 4.,
                }, &red);
                surface.EndDraw(None, None)?;
            }
            let _ = GdiFlush();
            let pixel = |y: u32| *bits.cast::<u32>().add(y as usize * 64 + 10);
            let samples = [pixel(BAND_HEIGHT - 1), pixel(BAND_HEIGHT), pixel(BAND_HEIGHT + 10)];
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap);
            let _ = DeleteDC(dc);
            assert_eq!(samples[0], 0xffff0000);
            assert_eq!(samples[1], samples[0]);
            assert!((127..=128).contains(&(samples[2] >> 24)), "{samples:x?}");
        }
        Ok(())
    }

    #[test]
    fn wic_bands_preserve_alpha_and_cross_boundary_at_fractional_dpi() -> Result<()> {
        use windows::Win32::Graphics::Gdi::*;
        let _apartment = crate::shot::ImagingApartment::enter();
        unsafe {
            let mut bi = BITMAPINFO::default();
            bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = 64;
            bi.bmiHeader.biHeight = -(BAND_HEIGHT as i32 + 11);
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            let mut bits = std::ptr::null_mut();
            let dc = CreateCompatibleDC(None);
            let bitmap = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let old = SelectObject(dc, bitmap);
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let (strip, surface) = Strip::new(&factory, &D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 120., dpiY: 120., ..Default::default()
            }, 512, BAND_HEIGHT)?;
            let red = surface.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1., g: 0., b: 0., a: 1. }, None)?;
            for y in [0, BAND_HEIGHT] {
                Strip::position(&surface, y as f32 / 1.25);
                surface.BeginDraw();
                surface.Clear(Some(&D2D1_COLOR_F { r: 0., g: 0., b: 0., a: 0.5 }));
                let mid = BAND_HEIGHT as f32 / 1.25;
                surface.FillRectangle(&D2D_RECT_F {
                    left: 0., top: mid - 4., right: 40., bottom: mid + 4.,
                }, &red);
                surface.EndDraw(None, None)?;
                strip.present(dc, y, BAND_HEIGHT + 11 - y)?;
            }
            let _ = GdiFlush();
            let pixel = |y: u32| *bits.cast::<u32>().add(y as usize * 64 + 10);
            let samples = [pixel(BAND_HEIGHT - 1), pixel(BAND_HEIGHT), pixel(BAND_HEIGHT + 10)];
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap);
            let _ = DeleteDC(dc);
            assert_eq!(samples[0], 0xffff0000);
            assert_eq!(samples[1], samples[0]);
            assert!((127..=128).contains(&(samples[2] >> 24)), "{samples:x?}");
        }
        Ok(())
    }

    // Do not register any shell hooks or use the user's file manager.
    unsafe fn cycle(visible: bool) -> Result<()> {
        let _apartment = crate::shot::ImagingApartment::enter();
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("STATIC"), None, WS_POPUP, 60, 60, 128, 80,
            None, None, None, None,
        )?;
        let result = (|| -> Result<()> {
            let mut r = Renderer::new()?;
            let theme = AppSettings::default().theme;
            let sample = || {
                let dc = GetDC(hwnd);
                let px = [GetPixel(dc, 24, 28), GetPixel(dc, 90, 28)];
                ReleaseDC(hwnd, dc);
                px
            };
            if visible {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                let _ = windows::Win32::Graphics::Gdi::UpdateWindow(hwnd);
            }
            for i in 0..25 {
                r.ensure_target(hwnd, 128, 80, 96.0, theme, 1.0)?;
                let target = r.target.as_ref().unwrap();
                let dc = WindowDc::new(hwnd)?;
                if let Ok(surface) = target.cast::<ID2D1DCRenderTarget>() {
                    surface.BindDC(dc.1, &RECT{left:0,top:0,right:128,bottom:80})?;
                }
                target.BeginDraw();
                target.Clear(Some(&D2D1_COLOR_F { r:0.04, g:0.13, b:0.25, a:1.0 }));
                target.FillRectangle(
                    &D2D_RECT_F { left:0., top:0., right:64., bottom:80. },
                    r.brush_text.as_ref().unwrap(),
                );
                target.EndDraw(None,None)?;
                if let Some(strip) = &r.strip {
                    strip.present(dc.1, 0, 80)?;
                }
                let before = if visible && i == 0 {
                    windows::Win32::Graphics::Dwm::DwmFlush()?;
                    let px = sample();
                    assert_ne!(px[0], px[1]);
                    Some(px)
                } else { None };
                r.release_surface();
                assert!(r.target.is_none() && r.brush_text.is_none() && r.loaded_theme.is_none());
                if let Some(px) = before {
                    windows::Win32::Graphics::Dwm::DwmFlush()?;
                    std::thread::sleep(std::time::Duration::from_millis(180));
                    assert_eq!(sample(), px);
                }
            }
            Ok(())
        })();
        let _ = DestroyWindow(hwnd);
        result
    }

    #[test]
    fn recreate_software_target() {
        unsafe { cycle(false).unwrap() }
    }

    #[test]
    #[ignore = "requires an interactive desktop"]
    fn presented_frame_survives_idle() {
        unsafe { cycle(true).unwrap() }
    }
}

#[test]
fn sidebar_leaves_room_for_both_panes(){
    assert_eq!(sidebar_width(206.,620.,true),206.);
    assert_eq!(sidebar_width(355.,900.,true),355.);
    assert_eq!(sidebar_width(540.,810.,true),400.);
    assert_eq!(sidebar_width(45.,850.,false),168.);
    assert_eq!(sidebar_width(740.,1750.,false),540.);
}
