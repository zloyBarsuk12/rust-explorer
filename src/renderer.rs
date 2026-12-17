use std::collections::HashSet;
use std::fmt::Write;
use std::path::PathBuf;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::GetCurrentProcess;

use crate::icons::*;
use crate::listing::{
    classify_entry, format_date, format_size, DirListing, DriveInfo, FavoriteItem, SortColumn,
};
use crate::settings::{
    format_hotkey_label, AppSettings, BackdropMode, TaskbarStyle, ThemeId, ThemePalette, ViewMode,
};

pub const TITLEBAR_H: f32 = 42.0;
pub const NAVBAR_H: f32 = 46.0;
pub const HEADER_TOTAL_H: f32 = TITLEBAR_H + NAVBAR_H;
pub const COL_HEADER_H: f32 = 30.0;
pub const STATUS_H: f32 = 28.0;
pub const SIDEBAR_W: f32 = 232.0;
pub const INSPECTOR_W: f32 = 248.0;
pub const ROW_H: f32 = 33.0;
pub fn row_h_for_scale(font_scale: f32, icon_scale: f32) -> f32 {
    let s = font_scale.max(icon_scale * 0.92).clamp(0.85, 1.55);
    (ROW_H * s).round().max(30.0)
}
pub fn grid_card_dims(icon_scale: f32) -> (f32, f32) {
    let s = icon_scale.clamp(0.85, 1.65);
    ((124.0 * s).round(), (98.0 * s).round())
}
pub const GRID_GAP: f32 = 10.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ContextAction {
    Open,
    OpenNewTab,
    OpenNotepad,
    OpenTerminal,
    Copy,
    Cut,
    Paste,
    Duplicate,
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

#[derive(Clone)]
pub enum ClickAction {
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
    NavPath(PathBuf),
    FocusSearch,
    ClearSearch,
    SetViewMode(ViewMode),
    ToggleInspector,
    OpenSelected,
    OpenTerminalHere,
    NewFolderBtn,
    FocusPane(usize),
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
    pub title: String,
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
}

pub struct InspectorData<'a> {
    pub name: &'a str,
    pub kind_label: &'a str,
    pub is_dir: bool,
    pub size_str: &'a str,
    pub date_str: &'a str,
    pub preview_text: &'a str,
}

pub struct RenderFrame<'a> {
    pub settings: &'a AppSettings,
    pub tabs: &'a [TabViewInfo],
    pub favorites: &'a [FavoriteItem],
    pub drives: &'a [DriveInfo],
    pub primary: PaneRenderData<'a>,
    pub secondary: Option<PaneRenderData<'a>>,
    pub inspector: Option<InspectorData<'a>>,
    pub context_menu: Option<ContextMenuView<'a>>,
    pub prompt: Option<PromptView<'a>>,
    pub toast: Option<&'a str>,
    pub search_query: &'a str,
    pub search_focused: bool,
    pub can_back: bool,
    pub can_forward: bool,
    pub settings_open: bool,
    pub recording_hotkey: Option<u8>, // 1 = layout switch, 2 = punto convert
    pub hover_close_btn: bool,
    pub sort_col: SortColumn,
    pub sort_asc: bool,
    pub update_btn_label: &'a str,
    pub update_available: bool,
}

pub struct Renderer {
    factory: ID2D1Factory,
    #[allow(dead_code)]
    dwrite: IDWriteFactory,
    target: Option<ID2D1HwndRenderTarget>,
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
    brush_folder_dim: Option<ID2D1SolidColorBrush>,
    brush_danger: Option<ID2D1SolidColorBrush>,
    brush_success: Option<ID2D1SolidColorBrush>,
    utf16_buf: Vec<u16>,
    size_buf: String,
    date_buf: String,
    status_buf: String,
}

impl Renderer {
    pub fn new() -> Result<Self> {
        let factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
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
            }
            Ok(fmt)
        };

        Ok(Self {
            factory,
            text_format: mk_fmt(13.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
            bold_format: mk_fmt(13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
            small_format: mk_fmt(11.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
            tiny_upper_format: mk_fmt(10.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
            center_format: mk_fmt(12.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
            center_small_format: mk_fmt(11.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
            right_format: mk_fmt(11.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?,
            preview_format: mk_fmt(11.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_WORD_WRAPPING_WRAP)?,
            dwrite,
            target: None,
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
            brush_folder_dim: None,
            brush_danger: None,
            brush_success: None,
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
            }
            Ok(fmt)
        };

        self.text_format = mk_fmt(13.0 * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?;
        self.bold_format = mk_fmt(13.0 * s, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?;
        self.small_format = mk_fmt(11.5 * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?;
        self.tiny_upper_format = mk_fmt(10.5 * s, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?;
        self.center_format = mk_fmt(12.5 * s, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?;
        self.center_small_format = mk_fmt(11.5 * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?;
        self.right_format = mk_fmt(11.5 * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP)?;
        self.preview_format = mk_fmt(11.5 * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_WORD_WRAPPING_WRAP)?;
        self.loaded_font_scale = s;
        Ok(())
    }

    fn ensure_target(&mut self, hwnd: HWND, width: u32, height: u32, dpi: f32, theme: ThemeId, font_scale: f32) -> Result<()> {
        if (self.loaded_font_scale - font_scale).abs() > 0.005 {
            self.rebuild_fonts(font_scale)?;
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
                pixelSize: D2D_SIZE_U { width: width.max(1), height: height.max(1) },
                presentOptions: D2D1_PRESENT_OPTIONS_NONE,
            };
            self.target = Some(unsafe { self.factory.CreateHwndRenderTarget(&rt_props, &hwnd_props)? });
            self.loaded_theme = None;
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
            surf.a = if theme.is_light() { 0.88 } else { 0.72 };
            self.brush_surface = Some(mk(surf)?);
            let mut surf_alt = p.card;
            surf_alt.a = if theme.is_light() { 0.96 } else { 0.86 };
            self.brush_surface_alt = Some(mk(surf_alt)?);
            self.brush_card = Some(mk(p.card)?);
            self.brush_pill = Some(mk(p.pill)?);
            self.brush_border = Some(mk(p.border)?);
            let mut b_strong = p.accent;
            b_strong.a = if theme.is_light() { 0.36 } else { 0.42 };
            self.brush_border_strong = Some(mk(b_strong)?);
            let accent_lum = 0.299 * p.accent.r + 0.587 * p.accent.g + 0.114 * p.accent.b;
            let on_acc = if accent_lum > 0.52 {
                D2D1_COLOR_F { r: 0.05, g: 0.09, b: 0.14, a: 1.0 }
            } else {
                D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }
            };
            self.brush_on_accent = Some(mk(on_acc)?);
            let mut f_dim = p.muted;
            f_dim.a = 0.62;
            self.brush_folder_dim = Some(mk(f_dim)?);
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
                let _ = target.Resize(&D2D_SIZE_U { width: width.max(1), height: height.max(1) });
            }
        }
    }

    fn draw_str(
        &mut self,
        target: &ID2D1HwndRenderTarget,
        text: &str,
        format: &IDWriteTextFormat,
        rect: D2D_RECT_F,
        brush: &ID2D1SolidColorBrush,
    ) {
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
        self.ensure_target(hwnd, phys_w, phys_h, dpi, frame.settings.theme, frame.settings.font_scale)?;
        let target = self.target.as_ref().unwrap().clone();

        let scale = dpi / 96.0;
        let w = (phys_w as f32 / scale).max(320.0);
        let h = (phys_h as f32 / scale).max(240.0);

        let b_text = self.brush_text.as_ref().unwrap().clone();
        let b_muted = self.brush_muted.as_ref().unwrap().clone();
        let b_accent = self.brush_accent.as_ref().unwrap().clone();
        let b_soft = self.brush_accent_soft.as_ref().unwrap().clone();
        let b_ffront = self.brush_folder_front.as_ref().unwrap().clone();
        let b_fback = self.brush_folder_back.as_ref().unwrap().clone();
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

        let f_bold = self.bold_format.clone();
        let f_small = self.small_format.clone();
        let f_tiny = self.tiny_upper_format.clone();
        let f_center = self.center_format.clone();
        let f_csmall = self.center_small_format.clone();
        let f_right = self.right_format.clone();
        let f_preview = self.preview_format.clone();

        let mut clear_col = frame.settings.theme.palette().clear;
        if frame.settings.backdrop == BackdropMode::Mica && !frame.settings.theme.is_light() {
            clear_col.a = 0.10;
        }

        unsafe {
            target.BeginDraw();
            target.Clear(Some(&clear_col));

            // Layered Fluent Header: deeper translucent tab strip + elevated command bar strip
            target.FillRectangle(
                &D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: TITLEBAR_H },
                &b_bar,
            );
            target.FillRectangle(
                &D2D_RECT_F { left: 0.0, top: TITLEBAR_H, right: w, bottom: HEADER_TOTAL_H },
                &b_sidebar,
            );
            target.DrawLine(D2D_POINT_2F { x: 0.0, y: TITLEBAR_H }, D2D_POINT_2F { x: w, y: TITLEBAR_H }, &b_border, 1.0, None);
            target.DrawLine(D2D_POINT_2F { x: 0.0, y: HEADER_TOTAL_H }, D2D_POINT_2F { x: w, y: HEADER_TOTAL_H }, &b_border, 1.0, None);
        }

        // 1. INTEGRATED FLUENT TITLEBAR + CONNECTED TABS
        let brand_r = D2D_RECT_F { left: 12.0, top: 9.0, right: 36.0, bottom: 33.0 };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: brand_r, radiusX: 7.5, radiusY: 7.5 }, &b_soft);
        }
        draw_folder_icon(&target, 16.0, 14.5, 0.78, &b_soft, &b_accent);

        let mut tx = 44.0;
        let max_tabs_x = (w - 252.0).max(160.0);
        for (idx, t) in frame.tabs.iter().enumerate() {
            let tab_w = (t.title.chars().count() as f32 * 7.2 + 62.0).clamp(116.0, 196.0);
            if tx + tab_w > max_tabs_x {
                break;
            }
            if t.active {
                let conn_r = D2D_RECT_F { left: tx, top: 6.0, right: tx + tab_w, bottom: TITLEBAR_H + 5.0 };
                let clip_r = D2D_RECT_F { left: tx - 2.0, top: 4.0, right: tx + tab_w + 2.0, bottom: TITLEBAR_H + 1.0 };
                unsafe {
                    target.PushAxisAlignedClip(&clip_r, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: conn_r, radiusX: 9.5, radiusY: 9.5 }, &b_surface);
                    target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: conn_r, radiusX: 9.5, radiusY: 9.5 }, &b_border_strong, 1.1, None);
                    target.PopAxisAlignedClip();
                    // Top accent glow line on active tab
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F { left: tx + 12.0, top: 6.0, right: tx + tab_w - 12.0, bottom: 8.0 },
                            radiusX: 1.0,
                            radiusY: 1.0,
                        },
                        &b_accent,
                    );
                }
                draw_folder_icon(&target, tx + 11.0, 14.5, 0.72, &b_soft, &b_accent);
            } else {
                let rect = D2D_RECT_F { left: tx, top: 7.0, right: tx + tab_w, bottom: TITLEBAR_H - 5.0 };
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: 8.5, radiusY: 8.5 }, &b_pill);
                }
                draw_folder_icon(&target, tx + 11.0, 14.5, 0.70, &b_fback, &b_ffront);
            }
            self.draw_str(
                &target,
                &t.title,
                if t.active { &f_bold } else { &f_small },
                D2D_RECT_F { left: tx + 31.0, top: 6.0, right: tx + tab_w - 24.0, bottom: TITLEBAR_H - 4.0 },
                if t.active { &b_text } else { &b_muted },
            );

            if frame.tabs.len() > 1 {
                let close_l = tx + tab_w - 24.0;
                self.draw_str(&target, "✕", &f_csmall, D2D_RECT_F { left: close_l, top: 6.0, right: tx + tab_w - 4.0, bottom: TITLEBAR_H - 4.0 }, &b_muted);
                hits.push(HitRegion { left: close_l, top: 6.0, right: tx + tab_w, bottom: TITLEBAR_H, is_titlebar_control: true, action: ClickAction::CloseTab(idx) });
                hits.push(HitRegion { left: tx, top: 6.0, right: close_l, bottom: TITLEBAR_H, is_titlebar_control: true, action: ClickAction::SelectTab(idx) });
            } else {
                hits.push(HitRegion { left: tx, top: 6.0, right: tx + tab_w, bottom: TITLEBAR_H, is_titlebar_control: true, action: ClickAction::SelectTab(idx) });
            }
            tx += tab_w + 6.0;
        }

        let plus_r = D2D_RECT_F { left: tx, top: 8.0, right: tx + 28.0, bottom: TITLEBAR_H - 6.0 };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: plus_r, radiusX: 8.0, radiusY: 8.0 }, &b_pill);
            let cx = tx + 14.0;
            let cy = (plus_r.top + plus_r.bottom) * 0.5;
            target.DrawLine(D2D_POINT_2F { x: cx - 4.2, y: cy }, D2D_POINT_2F { x: cx + 4.2, y: cy }, &b_muted, 1.5, None);
            target.DrawLine(D2D_POINT_2F { x: cx, y: cy - 4.2 }, D2D_POINT_2F { x: cx, y: cy + 4.2 }, &b_muted, 1.5, None);
        }
        hits.push(HitRegion { left: plus_r.left, top: plus_r.top, right: plus_r.right, bottom: plus_r.bottom, is_titlebar_control: true, action: ClickAction::NewTab });

        let cap_btn_w = 38.0;
        let close_rect = D2D_RECT_F { left: w - cap_btn_w - 4.0, top: 5.0, right: w - 4.0, bottom: TITLEBAR_H - 5.0 };
        let max_rect = D2D_RECT_F { left: close_rect.left - cap_btn_w, top: 5.0, right: close_rect.left, bottom: TITLEBAR_H - 5.0 };
        let min_rect = D2D_RECT_F { left: max_rect.left - cap_btn_w, top: 5.0, right: max_rect.left, bottom: TITLEBAR_H - 5.0 };
        let set_rect = D2D_RECT_F { left: min_rect.left - 110.0, top: 6.0, right: min_rect.left - 8.0, bottom: TITLEBAR_H - 6.0 };

        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: set_rect, radiusX: 8.0, radiusY: 8.0 }, if frame.settings_open { &b_soft } else { &b_pill });
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: set_rect, radiusX: 8.0, radiusY: 8.0 }, &b_border, 1.0, None);
            if frame.hover_close_btn {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: close_rect, radiusX: 7.0, radiusY: 7.0 }, &b_danger);
            }
            let cy = TITLEBAR_H * 0.5;
            let mcx = (min_rect.left + min_rect.right) * 0.5;
            target.DrawLine(D2D_POINT_2F { x: mcx - 5.0, y: cy }, D2D_POINT_2F { x: mcx + 5.0, y: cy }, &b_muted, 1.3, None);
            let xcx = (max_rect.left + max_rect.right) * 0.5;
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: xcx - 4.5, top: cy - 4.5, right: xcx + 4.5, bottom: cy + 4.5 }, radiusX: 1.2, radiusY: 1.2 }, &b_muted, 1.3, None);
            let ccx = (close_rect.left + close_rect.right) * 0.5;
            let c_brush = if frame.hover_close_btn { &b_text } else { &b_muted };
            target.DrawLine(D2D_POINT_2F { x: ccx - 4.5, y: cy - 4.5 }, D2D_POINT_2F { x: ccx + 4.5, y: cy + 4.5 }, c_brush, 1.4, None);
            target.DrawLine(D2D_POINT_2F { x: ccx + 4.5, y: cy - 4.5 }, D2D_POINT_2F { x: ccx - 4.5, y: cy + 4.5 }, c_brush, 1.4, None);
        }
        draw_gear_icon(&target, set_rect.left + 16.0, TITLEBAR_H * 0.5, &b_accent);
        self.draw_str(&target, "Настройки", &f_small, D2D_RECT_F { left: set_rect.left + 28.0, top: set_rect.top, right: set_rect.right - 4.0, bottom: set_rect.bottom }, &b_text);

        hits.push(HitRegion { left: set_rect.left, top: set_rect.top, right: set_rect.right, bottom: set_rect.bottom, is_titlebar_control: true, action: ClickAction::ToggleSettings });
        hits.push(HitRegion { left: min_rect.left, top: min_rect.top, right: min_rect.right, bottom: min_rect.bottom, is_titlebar_control: true, action: ClickAction::WinMinimize });
        hits.push(HitRegion { left: max_rect.left, top: max_rect.top, right: max_rect.right, bottom: max_rect.bottom, is_titlebar_control: true, action: ClickAction::WinMaximize });
        hits.push(HitRegion { left: close_rect.left, top: close_rect.top, right: close_rect.right, bottom: close_rect.bottom, is_titlebar_control: true, action: ClickAction::WinClose });

        // 2. FLUENT NAVIGATION + BREADCRUMB CHIPS + ACTION COMMAND BAR
        let nav_y0 = TITLEBAR_H + 7.0;
        let nav_y1 = HEADER_TOTAL_H - 7.0;
        let nav_cy = (nav_y0 + nav_y1) * 0.5;

        for (bx, sym, enabled, act) in [
            (12.0, "←", frame.can_back, ClickAction::NavBack),
            (44.0, "→", frame.can_forward, ClickAction::NavForward),
            (76.0, "↑", true, ClickAction::NavUp),
        ] {
            let r = D2D_RECT_F { left: bx, top: nav_y0, right: bx + 28.0, bottom: nav_y1 };
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 8.0, radiusY: 8.0 }, &b_surface);
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 8.0, radiusY: 8.0 }, &b_border, 1.0, None);
            }
            self.draw_str(&target, sym, &f_center, r, if enabled { &b_text } else { &b_muted });
            hits.push(HitRegion { left: r.left, top: r.top, right: r.right, bottom: r.bottom, is_titlebar_control: false, action: act });
        }

        // Right Fluent Command Bar: [+ Создать] [>_ Терминал] [ZIP] [Поиск...] [Вид] [i]
        let compact_toolbar = w < 1060.0;
        let insp_btn_r = D2D_RECT_F { left: w - 40.0, top: nav_y0, right: w - 12.0, bottom: nav_y1 };
        let view_pill_r = D2D_RECT_F { left: insp_btn_r.left - 98.0, top: nav_y0, right: insp_btn_r.left - 6.0, bottom: nav_y1 };
        let search_w = if compact_toolbar { 154.0 } else { 188.0 };
        let search_r = D2D_RECT_F { left: view_pill_r.left - search_w - 6.0, top: nav_y0, right: view_pill_r.left - 6.0, bottom: nav_y1 };
        let zip_w = if compact_toolbar { 44.0 } else { 54.0 };
        let zip_btn_r = D2D_RECT_F { left: search_r.left - zip_w - 6.0, top: nav_y0, right: search_r.left - 6.0, bottom: nav_y1 };
        let term_w = if compact_toolbar { 40.0 } else { 96.0 };
        let term_btn_r = D2D_RECT_F { left: zip_btn_r.left - term_w - 6.0, top: nav_y0, right: zip_btn_r.left - 6.0, bottom: nav_y1 };
        let newf_w = if compact_toolbar { 44.0 } else { 88.0 };
        let newf_btn_r = D2D_RECT_F { left: term_btn_r.left - newf_w - 6.0, top: nav_y0, right: term_btn_r.left - 6.0, bottom: nav_y1 };
        let crumb_pill_r = D2D_RECT_F { left: 112.0, top: nav_y0, right: (newf_btn_r.left - 8.0).max(168.0), bottom: nav_y1 };

        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: crumb_pill_r, radiusX: 9.0, radiusY: 9.0 }, &b_bar);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: crumb_pill_r, radiusX: 9.0, radiusY: 9.0 }, &b_border, 1.0, None);

            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: newf_btn_r, radiusX: 8.5, radiusY: 8.5 }, &b_soft);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: newf_btn_r, radiusX: 8.5, radiusY: 8.5 }, &b_border_strong, 1.0, None);

            for r in [term_btn_r, zip_btn_r, view_pill_r] {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 8.5, radiusY: 8.5 }, &b_surface);
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 8.5, radiusY: 8.5 }, &b_border, 1.0, None);
            }
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: search_r, radiusX: 8.5, radiusY: 8.5 }, &b_bar);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: search_r, radiusX: 8.5, radiusY: 8.5 }, if frame.search_focused { &b_accent } else { &b_border }, 1.1, None);
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: insp_btn_r, radiusX: 8.0, radiusY: 8.0 }, if frame.settings.show_inspector { &b_soft } else { &b_surface });
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: insp_btn_r, radiusX: 8.0, radiusY: 8.0 }, if frame.settings.show_inspector { &b_border_strong } else { &b_border }, 1.0, None);
        }

        self.draw_str(&target, if compact_toolbar { "+П" } else { "+ Создать" }, &f_center, newf_btn_r, &b_accent);
        self.draw_str(&target, if compact_toolbar { ">_" } else { ">_ Терминал" }, &f_csmall, term_btn_r, &b_text);
        self.draw_str(&target, "ZIP", &f_csmall, zip_btn_r, &b_text);
        hits.push(HitRegion { left: newf_btn_r.left, top: newf_btn_r.top, right: newf_btn_r.right, bottom: newf_btn_r.bottom, is_titlebar_control: false, action: ClickAction::NewFolderBtn });
        hits.push(HitRegion { left: term_btn_r.left, top: term_btn_r.top, right: term_btn_r.right, bottom: term_btn_r.bottom, is_titlebar_control: false, action: ClickAction::OpenTerminalHere });
        hits.push(HitRegion { left: zip_btn_r.left, top: zip_btn_r.top, right: zip_btn_r.right, bottom: zip_btn_r.bottom, is_titlebar_control: false, action: ClickAction::ContextItem(ContextAction::ZipArchive) });

        let active_listing = if let Some(ref sec) = frame.secondary {
            if sec.active_pane { sec.listing } else { frame.primary.listing }
        } else {
            frame.primary.listing
        };
        let mut cx = crumb_pill_r.left + 6.0;
        let mut acc_path = PathBuf::new();
        let comps: Vec<_> = active_listing.current_path.components().collect();
        let mut visible_segs: Vec<(String, PathBuf)> = Vec::with_capacity(comps.len());
        for comp in &comps {
            acc_path.push(comp);
            let seg = comp.as_os_str().to_string_lossy();
            if seg != "\\" && !seg.is_empty() {
                visible_segs.push((seg.into_owned(), acc_path.clone()));
            }
        }
        for (si, (display, seg_path)) in visible_segs.iter().enumerate() {
            let is_first = si == 0;
            let is_last = si + 1 == visible_segs.len();
            let seg_w = (display.chars().count() as f32 * 7.4 + 18.0).clamp(34.0, 152.0);
            if cx + seg_w > crumb_pill_r.right - 6.0 {
                break;
            }
            let sr = D2D_RECT_F { left: cx, top: nav_y0 + 3.5, right: cx + seg_w, bottom: nav_y1 - 3.5 };
            unsafe {
                if is_last {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: sr, radiusX: 6.5, radiusY: 6.5 }, &b_soft);
                } else if is_first {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: sr, radiusX: 6.5, radiusY: 6.5 }, &b_surface);
                }
            }
            self.draw_str(
                &target,
                display,
                if is_last || is_first { &f_center } else { &f_csmall },
                sr,
                if is_last || is_first { &b_accent } else { &b_muted },
            );
            hits.push(HitRegion { left: sr.left, top: sr.top, right: sr.right, bottom: sr.bottom, is_titlebar_control: false, action: ClickAction::NavPath(seg_path.clone()) });
            cx += seg_w + 2.0;
            if !is_last && cx + 13.0 < crumb_pill_r.right {
                self.draw_str(&target, "›", &f_csmall, D2D_RECT_F { left: cx, top: nav_y0, right: cx + 11.0, bottom: nav_y1 }, &b_muted);
                cx += 13.0;
            }
        }

        draw_search_icon(&target, search_r.left + 14.0, nav_cy, if frame.search_focused { &b_accent } else { &b_muted });
        if frame.search_query.is_empty() {
            let ph = if frame.search_focused { "Введите имя..." } else { "Поиск (Ctrl+F)..." };
            self.draw_str(&target, ph, &f_small, D2D_RECT_F { left: search_r.left + 28.0, top: nav_y0, right: search_r.right - 8.0, bottom: nav_y1 }, &b_muted);
        } else {
            self.draw_str(&target, frame.search_query, &f_small, D2D_RECT_F { left: search_r.left + 28.0, top: nav_y0, right: search_r.right - 24.0, bottom: nav_y1 }, &b_text);
            let clr_r = D2D_RECT_F { left: search_r.right - 24.0, top: nav_y0, right: search_r.right - 2.0, bottom: nav_y1 };
            self.draw_str(&target, "✕", &f_csmall, clr_r, &b_muted);
            hits.push(HitRegion { left: clr_r.left, top: clr_r.top, right: clr_r.right, bottom: clr_r.bottom, is_titlebar_control: false, action: ClickAction::ClearSearch });
        }
        hits.push(HitRegion { left: search_r.left, top: search_r.top, right: search_r.right - 24.0, bottom: search_r.bottom, is_titlebar_control: false, action: ClickAction::FocusSearch });

        for (dx, vm) in [(0.0, ViewMode::List), (30.0, ViewMode::Grid), (60.0, ViewMode::DualPane)] {
            let vr = D2D_RECT_F { left: view_pill_r.left + 3.0 + dx, top: nav_y0 + 3.0, right: view_pill_r.left + 31.0 + dx, bottom: nav_y1 - 3.0 };
            let active = frame.settings.view_mode == vm;
            if active {
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: vr, radiusX: 6.5, radiusY: 6.5 }, &b_soft);
                }
            }
            let icx = (vr.left + vr.right) * 0.5;
            let ibrush = if active { &b_accent } else { &b_muted };
            match vm {
                ViewMode::List => draw_view_list_icon(&target, icx, nav_cy, ibrush),
                ViewMode::Grid => draw_view_grid_icon(&target, icx, nav_cy, ibrush),
                ViewMode::DualPane => draw_view_dual_icon(&target, icx, nav_cy, ibrush),
            }
            hits.push(HitRegion { left: vr.left, top: vr.top, right: vr.right, bottom: vr.bottom, is_titlebar_control: false, action: ClickAction::SetViewMode(vm) });
        }

        self.draw_str(&target, "i", &f_center, insp_btn_r, if frame.settings.show_inspector { &b_accent } else { &b_muted });
        hits.push(HitRegion { left: insp_btn_r.left, top: insp_btn_r.top, right: insp_btn_r.right, bottom: insp_btn_r.bottom, is_titlebar_control: false, action: ClickAction::ToggleInspector });

        // 3. LAYERED FLUENT THREE-COLUMN BODY (Frameless Mica Sidebar + Elevated Rounded Surface Cards)
        let body_top = HEADER_TOTAL_H;
        let body_bot = (h - STATUS_H).max(body_top + 40.0);
        let show_sidebar = w >= 640.0;
        let show_insp = frame.settings.show_inspector && w >= 860.0 && frame.inspector.is_some();

        let pad = 8.0;
        let content_left = if show_sidebar { SIDEBAR_W } else { pad };
        let content_right = if show_insp { w - INSPECTOR_W - pad } else { w - pad };

        if show_sidebar {
            let mut sy = body_top + 12.0;
            self.draw_str(&target, "ИЗБРАННОЕ", &f_tiny, D2D_RECT_F { left: 18.0, top: sy, right: SIDEBAR_W - 10.0, bottom: sy + 16.0 }, &b_muted);
            sy += 20.0;

            for fav in frame.favorites {
                if sy + 30.0 > body_bot - 150.0 {
                    break;
                }
                let is_cur = active_listing.current_path == fav.path;
                let fr = D2D_RECT_F { left: 10.0, top: sy, right: SIDEBAR_W - 8.0, bottom: sy + 29.0 };
                if is_cur {
                    unsafe {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: fr, radiusX: 8.0, radiusY: 8.0 }, &b_soft);
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F { left: fr.left + 1.5, top: sy + 6.5, right: fr.left + 4.5, bottom: sy + 22.5 },
                                radiusX: 1.5,
                                radiusY: 1.5,
                            },
                            &b_accent,
                        );
                    }
                    draw_folder_icon(&target, 20.0, sy + 8.0, 0.72, &b_soft, &b_accent);
                } else {
                    draw_folder_icon(&target, 20.0, sy + 8.0, 0.72, &b_fback, &b_ffront);
                }
                self.draw_str(&target, fav.label, if is_cur { &f_bold } else { &f_small }, D2D_RECT_F { left: 42.0, top: sy, right: SIDEBAR_W - 14.0, bottom: sy + 29.0 }, if is_cur { &b_accent } else { &b_text });
                hits.push(HitRegion { left: fr.left, top: fr.top, right: fr.right, bottom: fr.bottom, is_titlebar_control: false, action: ClickAction::NavPath(fav.path.clone()) });
                sy += 31.0;
            }

            sy += 12.0;
            self.draw_str(&target, "НАКОПИТЕЛИ", &f_tiny, D2D_RECT_F { left: 18.0, top: sy, right: SIDEBAR_W - 10.0, bottom: sy + 16.0 }, &b_muted);
            sy += 20.0;

            for drv in frame.drives {
                if sy + 42.0 > body_bot - 12.0 {
                    break;
                }
                let on_this_drive = active_listing.current_path.starts_with(&drv.path);
                let dr = D2D_RECT_F { left: 10.0, top: sy, right: SIDEBAR_W - 8.0, bottom: sy + 38.0 };
                if on_this_drive {
                    unsafe {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: dr, radiusX: 9.0, radiusY: 9.0 }, &b_pill);
                    }
                }
                draw_drive_icon(&target, 18.0, sy + 7.0, if on_this_drive { &b_accent } else { &b_muted });
                self.draw_str(&target, &drv.label, &f_bold, D2D_RECT_F { left: 38.0, top: sy + 2.0, right: 76.0, bottom: sy + 20.0 }, &b_text);
                self.draw_str(&target, &drv.stats, &f_small, D2D_RECT_F { left: 68.0, top: sy + 2.0, right: SIDEBAR_W - 48.0, bottom: sy + 20.0 }, &b_muted);
                let pct_txt = format!("{:.0}%", (drv.used_ratio * 100.0).round());
                let is_high = drv.used_ratio > 0.85;
                self.draw_str(&target, &pct_txt, &f_right, D2D_RECT_F { left: SIDEBAR_W - 52.0, top: sy + 2.0, right: SIDEBAR_W - 16.0, bottom: sy + 20.0 }, if is_high { &b_danger } else { &b_accent });

                let bar_bg = D2D_RECT_F { left: 18.0, top: sy + 25.0, right: SIDEBAR_W - 16.0, bottom: sy + 30.0 };
                let fill_w = (bar_bg.right - bar_bg.left) * drv.used_ratio.clamp(0.03, 1.0);
                let bar_fg = D2D_RECT_F { left: 18.0, top: sy + 25.0, right: 18.0 + fill_w, bottom: sy + 30.0 };
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: bar_bg, radiusX: 2.5, radiusY: 2.5 }, &b_bar);
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: bar_fg, radiusX: 2.5, radiusY: 2.5 }, if is_high { &b_danger } else { &b_accent });
                }
                hits.push(HitRegion { left: dr.left, top: dr.top, right: dr.right, bottom: dr.bottom, is_titlebar_control: false, action: ClickAction::NavPath(drv.path.clone()) });
                sy += 42.0;
            }
        }

        // Elevated Rounded File Surface Card
        let card_top = body_top + pad;
        let card_bot = (body_bot - pad).max(card_top + 32.0);
        let center_card = D2D_RECT_F { left: content_left, top: card_top, right: content_right, bottom: card_bot };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: center_card, radiusX: 13.0, radiusY: 13.0 }, &b_surface);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: center_card, radiusX: 13.0, radiusY: 13.0 }, &b_border, 1.0, None);
        }

        if frame.settings.view_mode == ViewMode::DualPane && frame.secondary.is_some() {
            let mid = (content_left + content_right) * 0.5;
            self.draw_pane(&target, 0, &frame.primary, ViewMode::List, frame.settings.icon_scale, frame.sort_col, frame.sort_asc, D2D_RECT_F { left: content_left, top: card_top, right: mid, bottom: card_bot }, true, hits);
            unsafe {
                target.DrawLine(D2D_POINT_2F { x: mid, y: card_top + 4.0 }, D2D_POINT_2F { x: mid, y: card_bot - 4.0 }, &b_border, 1.0, None);
            }
            self.draw_pane(&target, 1, frame.secondary.as_ref().unwrap(), ViewMode::List, frame.settings.icon_scale, frame.sort_col, frame.sort_asc, D2D_RECT_F { left: mid, top: card_top, right: content_right, bottom: card_bot }, true, hits);
        } else {
            self.draw_pane(&target, 0, &frame.primary, frame.settings.view_mode, frame.settings.icon_scale, frame.sort_col, frame.sort_asc, center_card, false, hits);
        }

        // Elevated Rounded Rich Inspector Card
        if show_insp {
            let insp = frame.inspector.as_ref().unwrap();
            let ix0 = content_right + pad;
            let ix1 = w - pad;
            let insp_card = D2D_RECT_F { left: ix0, top: card_top, right: ix1, bottom: card_bot };
            let (badge_s, rich_kind, is_dimmed, is_special) = classify_entry(insp.name, insp.is_dir, false);
            let kind_display = if insp.is_dir { rich_kind } else { insp.kind_label };

            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: insp_card, radiusX: 13.0, radiusY: 13.0 }, &b_surface);
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: insp_card, radiusX: 13.0, radiusY: 13.0 }, &b_border, 1.0, None);
            }

            // Hero Header Box
            let hero_r = D2D_RECT_F { left: ix0 + 10.0, top: card_top + 10.0, right: ix1 - 10.0, bottom: card_top + 66.0 };
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: hero_r, radiusX: 10.0, radiusY: 10.0 }, &b_surface_alt);
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: hero_r, radiusX: 10.0, radiusY: 10.0 }, &b_border, 1.0, None);
            }
            if insp.is_dir {
                let (fb, ff) = if is_special {
                    (&b_soft, &b_accent)
                } else if is_dimmed {
                    (&b_pill, &b_muted)
                } else {
                    (&b_fback, &b_ffront)
                };
                draw_folder_icon(&target, hero_r.left + 12.0, hero_r.top + 15.0, 1.55, fb, ff);
            } else {
                draw_file_icon(&target, hero_r.left + 15.0, hero_r.top + 13.0, 1.55, &b_accent, &b_soft, &b_muted);
            }
            self.draw_str(&target, insp.name, &f_bold, D2D_RECT_F { left: hero_r.left + 52.0, top: hero_r.top + 8.0, right: hero_r.right - 10.0, bottom: hero_r.top + 31.0 }, &b_text);
            self.draw_str(&target, kind_display, &f_small, D2D_RECT_F { left: hero_r.left + 52.0, top: hero_r.top + 29.0, right: hero_r.right - 10.0, bottom: hero_r.bottom - 7.0 }, &b_muted);

            // 2-Column Property Tiles
            let mid_ix = (ix0 + ix1) * 0.5;
            let t1_r = D2D_RECT_F { left: ix0 + 10.0, top: card_top + 74.0, right: mid_ix - 3.0, bottom: card_top + 120.0 };
            let t2_r = D2D_RECT_F { left: mid_ix + 3.0, top: card_top + 74.0, right: ix1 - 10.0, bottom: card_top + 120.0 };
            let t3_r = D2D_RECT_F { left: ix0 + 10.0, top: card_top + 126.0, right: ix1 - 10.0, bottom: card_top + 170.0 };
            unsafe {
                for tr in [t1_r, t2_r, t3_r] {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: tr, radiusX: 8.5, radiusY: 8.5 }, &b_bar);
                    target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: tr, radiusX: 8.5, radiusY: 8.5 }, &b_border, 1.0, None);
                }
            }
            self.draw_str(&target, "ОБЪЁМ", &f_tiny, D2D_RECT_F { left: t1_r.left + 9.0, top: t1_r.top + 5.0, right: t1_r.right - 6.0, bottom: t1_r.top + 21.0 }, &b_muted);
            self.draw_str(&target, insp.size_str, &f_bold, D2D_RECT_F { left: t1_r.left + 9.0, top: t1_r.top + 21.0, right: t1_r.right - 6.0, bottom: t1_r.bottom - 4.0 }, &b_text);

            self.draw_str(&target, "КАТЕГОРИЯ", &f_tiny, D2D_RECT_F { left: t2_r.left + 9.0, top: t2_r.top + 5.0, right: t2_r.right - 6.0, bottom: t2_r.top + 21.0 }, &b_muted);
            self.draw_str(&target, badge_s, &f_bold, D2D_RECT_F { left: t2_r.left + 9.0, top: t2_r.top + 21.0, right: t2_r.right - 6.0, bottom: t2_r.bottom - 4.0 }, &b_accent);

            self.draw_str(&target, "ИЗМЕНЁН", &f_tiny, D2D_RECT_F { left: t3_r.left + 9.0, top: t3_r.top + 5.0, right: t3_r.right - 6.0, bottom: t3_r.top + 20.0 }, &b_muted);
            self.draw_str(&target, insp.date_str, &f_bold, D2D_RECT_F { left: t3_r.left + 9.0, top: t3_r.top + 20.0, right: t3_r.right - 6.0, bottom: t3_r.bottom - 4.0 }, &b_text);

            // Quick Preview Card
            let prev_top = card_top + 178.0;
            let prev_bot = (card_bot - 76.0).max(prev_top + 36.0);
            if prev_bot <= card_bot - 70.0 {
                let prev_r = D2D_RECT_F { left: ix0 + 10.0, top: prev_top, right: ix1 - 10.0, bottom: prev_bot };
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: prev_r, radiusX: 9.0, radiusY: 9.0 }, &b_bar);
                    target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: prev_r, radiusX: 9.0, radiusY: 9.0 }, &b_border, 1.0, None);
                }
                self.draw_str(&target, "БЫСТРОЕ ПРЕВЬЮ", &f_tiny, D2D_RECT_F { left: prev_r.left + 10.0, top: prev_r.top + 6.0, right: prev_r.right - 10.0, bottom: prev_r.top + 22.0 }, &b_accent);
                self.draw_str(&target, insp.preview_text, &f_preview, D2D_RECT_F { left: prev_r.left + 10.0, top: prev_r.top + 24.0, right: prev_r.right - 10.0, bottom: prev_r.bottom - 8.0 }, &b_muted);
            }

            // 3-Button Fluent Action Grid
            let open_r = D2D_RECT_F { left: ix0 + 10.0, top: card_bot - 68.0, right: ix1 - 10.0, bottom: card_bot - 40.0 };
            let act_l_r = D2D_RECT_F { left: ix0 + 10.0, top: card_bot - 34.0, right: mid_ix - 3.0, bottom: card_bot - 8.0 };
            let act_r_r = D2D_RECT_F { left: mid_ix + 3.0, top: card_bot - 34.0, right: ix1 - 10.0, bottom: card_bot - 8.0 };
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: open_r, radiusX: 8.0, radiusY: 8.0 }, &b_accent);
                for ar in [act_l_r, act_r_r] {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: ar, radiusX: 7.5, radiusY: 7.5 }, &b_surface_alt);
                    target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: ar, radiusX: 7.5, radiusY: 7.5 }, &b_border, 1.0, None);
                }
            }
            self.draw_str(&target, "Открыть (Enter)", &f_center, open_r, &b_on_accent);
            self.draw_str(&target, ">_ Терминал", &f_csmall, act_l_r, &b_text);
            self.draw_str(&target, "Копия пути", &f_csmall, act_r_r, &b_text);

            hits.push(HitRegion { left: open_r.left, top: open_r.top, right: open_r.right, bottom: open_r.bottom, is_titlebar_control: false, action: ClickAction::OpenSelected });
            hits.push(HitRegion { left: act_l_r.left, top: act_l_r.top, right: act_l_r.right, bottom: act_l_r.bottom, is_titlebar_control: false, action: ClickAction::ContextItem(ContextAction::OpenTerminal) });
            hits.push(HitRegion { left: act_r_r.left, top: act_r_r.top, right: act_r_r.right, bottom: act_r_r.bottom, is_titlebar_control: false, action: ClickAction::ContextItem(ContextAction::CopyPath) });
        }

        // Toast Banner (above status bar)
        if let Some(toast_msg) = frame.toast {
            let tw = (toast_msg.chars().count() as f32 * 7.2 + 36.0).clamp(180.0, (w - 40.0).max(200.0));
            let tr = D2D_RECT_F {
                left: (content_right - tw - 16.0).max(16.0),
                top: body_bot - 46.0,
                right: (content_right - 16.0).max(200.0),
                bottom: body_bot - 14.0,
            };
            unsafe {
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: tr, radiusX: 10.0, radiusY: 10.0 }, &b_card);
                target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: tr, radiusX: 10.0, radiusY: 10.0 }, &b_accent, 1.2, None);
            }
            self.draw_str(&target, toast_msg, &f_center, tr, &b_text);
        }

        // 4. CLEAN FLUENT STATUS BAR
        unsafe {
            target.FillRectangle(&D2D_RECT_F { left: 0.0, top: h - STATUS_H, right: w, bottom: h }, &b_bar);
            target.DrawLine(D2D_POINT_2F { x: 0.0, y: h - STATUS_H }, D2D_POINT_2F { x: w, y: h - STATUS_H }, &b_border, 1.0, None);
        }

        let active_pane = if let Some(ref sec) = frame.secondary {
            if sec.active_pane {
                sec
            } else {
                &frame.primary
            }
        } else {
            &frame.primary
        };
        let vis_count = active_pane.visible_indices.len();
        let dot_count = active_pane
            .visible_indices
            .iter()
            .filter(|&&ei| {
                active_pane
                    .listing
                    .entries
                    .get(ei)
                    .map(|e| e.is_hidden || active_pane.listing.name_of(e).starts_with('.'))
                    .unwrap_or(false)
            })
            .count();
        let sel_count = active_pane.selected_set.len();
        let sel_name = active_pane
            .selected_vis
            .and_then(|vi| active_pane.visible_indices.get(vi))
            .and_then(|&ei| active_pane.listing.entries.get(ei))
            .map(|e| active_pane.listing.name_of(e))
            .unwrap_or("нет");

        let mut st = std::mem::take(&mut self.status_buf);
        st.clear();
        if sel_count > 1 {
            let _ = write!(st, "{} объектов  •  Выбрано: {} шт.  •  Ctrl+C / Del / ПКМ", vis_count, sel_count);
        } else if dot_count > 0 {
            let _ = write!(st, "{} объектов (скрытых .dot: {})  •  Выбрано: {}", vis_count, dot_count, sel_name);
        } else {
            let _ = write!(st, "{} объектов  •  Выбрано: {}", vis_count, sel_name);
        }
        self.draw_str(&target, &st, &f_small, D2D_RECT_F { left: 16.0, top: h - STATUS_H, right: w * 0.58, bottom: h }, &b_muted);

        st.clear();
        let arena_kb = active_pane.listing.arena_bytes() as f64 / 1024.0;
        let _ = write!(
            st,
            "{} · {} · Arena {:.0} KB · RAM {:.1} MB",
            frame.settings.theme.label(),
            frame.settings.backdrop.label(),
            arena_kb,
            current_private_or_ws_mb()
        );
        self.draw_str(&target, &st, &f_right, D2D_RECT_F { left: w * 0.44, top: h - STATUS_H, right: w - 16.0, bottom: h }, &b_accent);
        self.status_buf = st;

        // 5. RIGHT-CLICK CONTEXT MENU OVERLAY
        if let Some(ref cm) = frame.context_menu {
            self.draw_context_menu(&target, w, h, cm, &b_card, &b_soft, &b_border, &b_text, &b_muted, &b_danger, &f_small, &f_right, hits);
        }

        // 6. RENAME / CREATE PROMPT DIALOG
        if let Some(ref pr) = frame.prompt {
            self.draw_prompt_modal(&target, w, h, pr, &b_card, &b_pill, &b_soft, &b_accent, &b_border, &b_text, &f_bold, &f_small, &f_center, hits);
        }

        // 7. SETTINGS MODAL
        if frame.settings_open {
            self.draw_settings_modal(
                &target, w, h, frame.settings, frame.recording_hotkey, frame.update_btn_label, frame.update_available,
                &b_card, &b_pill, &b_border, &b_text, &b_muted, &b_soft, &b_danger, &f_bold, &f_small, &f_center, hits,
            );
        }

        let hr = unsafe { target.EndDraw(None, None) };
        if hr.is_err() {
            self.target = None;
            self.loaded_theme = None;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_context_menu(
        &mut self,
        target: &ID2D1HwndRenderTarget,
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
        let mw = 256.0;
        let item_h = 28.0;
        let sep_count = cm.items.iter().filter(|i| i.separator_above).count() as f32;
        let mh = 12.0 + (cm.items.len() as f32) * item_h + sep_count * 7.0;

        let mx = cm.x.clamp(8.0, (w - mw - 8.0).max(8.0));
        let my = cm.y.clamp(8.0, (h - mh - 8.0).max(8.0));

        let card_r = D2D_RECT_F { left: mx, top: my, right: mx + mw, bottom: my + mh };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 12.0, radiusY: 12.0 }, b_card);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 12.0, radiusY: 12.0 }, b_border, 1.2, None);
        }

        let mut cy = my + 6.0;
        for (idx, item) in cm.items.iter().enumerate() {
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
            if cm.hover_idx == Some(idx) {
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 7.0, radiusY: 7.0 }, b_soft);
                }
            }
            self.draw_str(
                target,
                item.label,
                f_small,
                D2D_RECT_F { left: mx + 14.0, top: cy, right: mx + mw - 72.0, bottom: cy + item_h },
                if item.danger { b_danger } else { b_text },
            );
            if !item.shortcut.is_empty() {
                self.draw_str(
                    target,
                    item.shortcut,
                    f_right,
                    D2D_RECT_F { left: mx + mw - 86.0, top: cy, right: mx + mw - 14.0, bottom: cy + item_h },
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
        target: &ID2D1HwndRenderTarget,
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
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 14.0, radiusY: 14.0 }, b_card);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 14.0, radiusY: 14.0 }, b_border, 1.2, None);
        }

        self.draw_str(target, pr.title, f_bold, D2D_RECT_F { left: mx + 18.0, top: my + 12.0, right: mx + mw - 18.0, bottom: my + 38.0 }, b_text);

        let inp_r = D2D_RECT_F { left: mx + 18.0, top: my + 46.0, right: mx + mw - 18.0, bottom: my + 82.0 };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: inp_r, radiusX: 8.0, radiusY: 8.0 }, b_pill);
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: inp_r, radiusX: 8.0, radiusY: 8.0 }, b_accent, 1.2, None);
        }
        let with_caret = format!("{}|", pr.input);
        self.draw_str(target, &with_caret, f_small, D2D_RECT_F { left: inp_r.left + 10.0, top: inp_r.top, right: inp_r.right - 10.0, bottom: inp_r.bottom }, b_text);

        let ok_r = D2D_RECT_F { left: mx + mw - 190.0, top: my + 98.0, right: mx + mw - 104.0, bottom: my + 130.0 };
        let cancel_r = D2D_RECT_F { left: mx + mw - 96.0, top: my + 98.0, right: mx + mw - 18.0, bottom: my + 130.0 };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: ok_r, radiusX: 8.0, radiusY: 8.0 }, b_soft);
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: cancel_r, radiusX: 8.0, radiusY: 8.0 }, b_pill);
        }
        self.draw_str(target, "Готово", f_center, ok_r, b_text);
        self.draw_str(target, "Отмена", f_center, cancel_r, b_text);

        hits.push(HitRegion { left: ok_r.left, top: ok_r.top, right: ok_r.right, bottom: ok_r.bottom, is_titlebar_control: false, action: ClickAction::PromptConfirm });
        hits.push(HitRegion { left: cancel_r.left, top: cancel_r.top, right: cancel_r.right, bottom: cancel_r.bottom, is_titlebar_control: false, action: ClickAction::PromptCancel });
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_pane(
        &mut self,
        target: &ID2D1HwndRenderTarget,
        pane_id: usize,
        pane: &PaneRenderData,
        mode: ViewMode,
        icon_scale: f32,
        sort_col: SortColumn,
        sort_asc: bool,
        bounds: D2D_RECT_F,
        show_pane_path_bar: bool,
        hits: &mut Vec<HitRegion>,
    ) {
        let b_text = self.brush_text.as_ref().unwrap().clone();
        let b_muted = self.brush_muted.as_ref().unwrap().clone();
        let b_accent = self.brush_accent.as_ref().unwrap().clone();
        let b_soft = self.brush_accent_soft.as_ref().unwrap().clone();
        let b_ffront = self.brush_folder_front.as_ref().unwrap().clone();
        let b_fback = self.brush_folder_back.as_ref().unwrap().clone();
        let b_fdim = self.brush_folder_dim.as_ref().unwrap().clone();
        let b_hover = self.brush_hover.as_ref().unwrap().clone();
        let b_bar = self.brush_bar.as_ref().unwrap().clone();
        let b_surface_alt = self.brush_surface_alt.as_ref().unwrap().clone();
        let b_pill = self.brush_pill.as_ref().unwrap().clone();
        let b_border = self.brush_border.as_ref().unwrap().clone();
        let b_border_strong = self.brush_border_strong.as_ref().unwrap().clone();

        let f_text = self.text_format.clone();
        let f_bold = self.bold_format.clone();
        let f_small = self.small_format.clone();
        let f_tiny = self.tiny_upper_format.clone();
        let f_csmall = self.center_small_format.clone();
        let f_right = self.right_format.clone();

        let mut list_top = bounds.top;
        let pw = (bounds.right - bounds.left).max(80.0);

        if show_pane_path_bar {
            let p_str = pane.listing.current_path.to_string_lossy();
            let hdr_r = D2D_RECT_F { left: bounds.left + 2.0, top: list_top + 2.0, right: bounds.right - 2.0, bottom: list_top + 26.0 };
            if pane.active_pane {
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: hdr_r, radiusX: 9.0, radiusY: 9.0 }, &b_soft);
                }
            }
            self.draw_str(target, &p_str, &f_small, D2D_RECT_F { left: bounds.left + 12.0, top: list_top, right: bounds.right - 12.0, bottom: list_top + 26.0 }, if pane.active_pane { &b_accent } else { &b_muted });
            hits.push(HitRegion { left: hdr_r.left, top: hdr_r.top, right: hdr_r.right, bottom: hdr_r.bottom, is_titlebar_control: false, action: ClickAction::FocusPane(pane_id) });
            list_top += 26.0;
        }

        if mode == ViewMode::List {
            let col_bot = list_top + COL_HEADER_H;
            let show_date = pw >= 400.0;
            let show_type = pw >= 530.0;
            let arrow = if sort_asc { " ▲" } else { " ▼" };
            let name_hdr = if sort_col == SortColumn::Name { format!("Имя{}", arrow) } else { "Имя".to_string() };
            let date_hdr = if sort_col == SortColumn::Date { format!("Изменён{}", arrow) } else { "Изменён".to_string() };
            let size_hdr = if sort_col == SortColumn::Size { format!("Размер{}", arrow) } else { "Размер".to_string() };

            // Balanced column positions eliminating the wide empty gap
            let size_l = bounds.right - 108.0;
            let date_l = bounds.right - 242.0;
            let type_l = (bounds.left + pw * 0.48).min(date_l - 88.0).max(bounds.left + 190.0);

            unsafe {
                let hdr_bg = D2D_RECT_F { left: bounds.left + 1.0, top: list_top + 1.0, right: bounds.right - 1.0, bottom: col_bot };
                target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: hdr_bg, radiusX: 11.0, radiusY: 11.0 }, &b_bar);
            }

            let name_r = D2D_RECT_F { left: bounds.left + 44.0, top: list_top, right: bounds.left + 210.0, bottom: col_bot };
            self.draw_str(target, &name_hdr, &f_small, name_r, if sort_col == SortColumn::Name { &b_accent } else { &b_muted });
            hits.push(HitRegion { left: bounds.left + 10.0, top: list_top, right: bounds.left + 210.0, bottom: col_bot, is_titlebar_control: false, action: ClickAction::SortBy(SortColumn::Name) });

            if show_type {
                self.draw_str(target, "Тип", &f_small, D2D_RECT_F { left: type_l, top: list_top, right: type_l + 80.0, bottom: col_bot }, &b_muted);
            }
            if show_date {
                let date_r = D2D_RECT_F { left: date_l, top: list_top, right: size_l - 6.0, bottom: col_bot };
                self.draw_str(target, &date_hdr, &f_small, date_r, if sort_col == SortColumn::Date { &b_accent } else { &b_muted });
                hits.push(HitRegion { left: date_r.left, top: list_top, right: date_r.right, bottom: col_bot, is_titlebar_control: false, action: ClickAction::SortBy(SortColumn::Date) });
            }
            let size_r = D2D_RECT_F { left: size_l, top: list_top, right: bounds.right - 18.0, bottom: col_bot };
            self.draw_str(target, &size_hdr, &f_right, size_r, if sort_col == SortColumn::Size { &b_accent } else { &b_muted });
            hits.push(HitRegion { left: size_r.left, top: list_top, right: bounds.right - 8.0, bottom: col_bot, is_titlebar_control: false, action: ClickAction::SortBy(SortColumn::Size) });
            unsafe {
                target.DrawLine(D2D_POINT_2F { x: bounds.left + 6.0, y: col_bot }, D2D_POINT_2F { x: bounds.right - 6.0, y: col_bot }, &b_border, 1.0, None);
            }
            list_top = col_bot + 4.0;

            unsafe {
                target.PushAxisAlignedClip(&D2D_RECT_F { left: bounds.left + 1.0, top: list_top, right: bounds.right - 1.0, bottom: bounds.bottom - 2.0 }, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            }

            let row_h = row_h_for_scale(self.loaded_font_scale, icon_scale);
            let total = pane.visible_indices.len();
            let first_vis = ((pane.scroll_y / row_h).floor() as isize).max(0) as usize;
            let vis_rows = (((bounds.bottom - list_top) / row_h).ceil() as usize) + 2;
            let end_vis = (first_vis + vis_rows).min(total);
            let list_icon_s = (0.94 * icon_scale).clamp(0.85, 1.45);
            let text_left_off = 24.0 + 22.0 * list_icon_s;

            for vi in first_vis..end_vis {
                let ei = pane.visible_indices[vi];
                let entry = &pane.listing.entries[ei];
                let ename = pane.listing.name_of(entry);
                let (badge_s, _kind_s, is_dimmed, is_special) = classify_entry(ename, entry.is_dir, entry.is_hidden);

                let y = list_top + (vi as f32) * row_h - pane.scroll_y;
                let row_r = D2D_RECT_F { left: bounds.left + 6.0, top: y + 1.5, right: bounds.right - 12.0, bottom: y + row_h - 1.5 };
                let is_sel = (pane.selected_set.contains(&vi) || pane.selected_vis == Some(vi)) && pane.active_pane;

                unsafe {
                    if is_sel {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: row_r, radiusX: 7.5, radiusY: 7.5 }, &b_soft);
                        target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: row_r, radiusX: 7.5, radiusY: 7.5 }, &b_border_strong, 1.0, None);
                        // Fluent left vertical accent marker
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F { left: row_r.left + 1.5, top: row_r.top + 5.0, right: row_r.left + 4.5, bottom: row_r.bottom - 5.0 },
                                radiusX: 1.5,
                                radiusY: 1.5,
                            },
                            &b_accent,
                        );
                    } else if pane.hover_vis == Some(vi) {
                        target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: row_r, radiusX: 7.5, radiusY: 7.5 }, &b_hover);
                    } else if vi < total.saturating_sub(1) {
                        target.DrawLine(
                            D2D_POINT_2F { x: bounds.left + text_left_off, y: y + row_h },
                            D2D_POINT_2F { x: bounds.right - 16.0, y: y + row_h },
                            &b_pill,
                            1.0,
                            None,
                        );
                    }
                }

                let icon_y_off = (row_h - 16.0 * list_icon_s) * 0.5;
                if entry.is_dir {
                    let (fb, ff) = if is_special {
                        (&b_soft, &b_accent)
                    } else if is_dimmed && !is_sel {
                        (&b_pill, &b_fdim)
                    } else {
                        (&b_fback, &b_ffront)
                    };
                    draw_folder_icon(target, bounds.left + 16.0, y + icon_y_off, list_icon_s, fb, ff);
                } else {
                    let file_b = if is_special { &b_accent } else { &b_muted };
                    draw_file_icon(target, bounds.left + 18.0, y + icon_y_off - 1.0, list_icon_s, file_b, &b_soft, &b_muted);
                }

                let name_right = if show_type {
                    type_l - 10.0
                } else if show_date {
                    date_l - 10.0
                } else {
                    size_l - 10.0
                };
                self.draw_str(
                    target,
                    ename,
                    if is_sel { &f_bold } else { &f_text },
                    D2D_RECT_F { left: bounds.left + text_left_off, top: y, right: name_right.max(bounds.left + 80.0), bottom: y + row_h },
                    if is_dimmed && !is_sel { &b_muted } else { &b_text },
                );

                if show_type {
                    let bw = (badge_s.chars().count() as f32 * 6.4 + 14.0).clamp(36.0, 66.0);
                    let by0 = y + (row_h - 19.0) * 0.5;
                    let pill_r = D2D_RECT_F { left: type_l, top: by0, right: type_l + bw, bottom: by0 + 19.0 };
                    unsafe {
                        target.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect: pill_r, radiusX: 5.5, radiusY: 5.5 },
                            if is_special || is_sel { &b_soft } else { &b_surface_alt },
                        );
                    }
                    self.draw_str(
                        target,
                        badge_s,
                        &f_csmall,
                        pill_r,
                        if is_special || is_sel { &b_accent } else { &b_muted },
                    );
                }

                if show_date {
                    let mut dbuf = std::mem::take(&mut self.date_buf);
                    format_date(entry.modified_secs, &mut dbuf);
                    self.draw_str(target, &dbuf, &f_small, D2D_RECT_F { left: date_l, top: y, right: size_l - 6.0, bottom: y + row_h }, &b_muted);
                    self.date_buf = dbuf;
                }

                let mut sbuf = std::mem::take(&mut self.size_buf);
                format_size(entry.size, entry.is_dir, &mut sbuf);
                self.draw_str(target, &sbuf, &f_right, D2D_RECT_F { left: size_l, top: y, right: bounds.right - 18.0, bottom: y + row_h }, &b_muted);
                self.size_buf = sbuf;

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
            }

            // Thin Fluent Scrollbar Thumb
            let avail_h = (bounds.bottom - list_top - 6.0).max(20.0);
            let content_h = (total as f32) * row_h;
            if content_h > avail_h + 2.0 {
                let thumb_h = ((avail_h / content_h) * avail_h).clamp(24.0, avail_h);
                let max_sc = (content_h - avail_h).max(1.0);
                let ratio = (pane.scroll_y / max_sc).clamp(0.0, 1.0);
                let ty = list_top + 3.0 + ratio * (avail_h - thumb_h);
                let sb_r = D2D_RECT_F { left: bounds.right - 7.0, top: ty, right: bounds.right - 3.0, bottom: ty + thumb_h };
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: sb_r, radiusX: 2.0, radiusY: 2.0 }, &b_muted);
                }
            }

            unsafe {
                target.PopAxisAlignedClip();
            }
        } else {
            list_top += 10.0;
            unsafe {
                target.PushAxisAlignedClip(&D2D_RECT_F { left: bounds.left + 1.0, top: bounds.top + 1.0, right: bounds.right - 1.0, bottom: bounds.bottom - 2.0 }, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            }

            let (card_w, card_h) = grid_card_dims(icon_scale);
            let cols = (((pw - 24.0) / (card_w + GRID_GAP)).floor() as usize).max(1);
            let step_y = card_h + GRID_GAP;
            let total = pane.visible_indices.len();
            let first_row = ((pane.scroll_y / step_y).floor() as isize).max(0) as usize;
            let vis_rows = (((bounds.bottom - list_top) / step_y).ceil() as usize) + 2;
            let start_vi = first_row * cols;
            let end_vi = ((first_row + vis_rows) * cols).min(total);
            let g_icon_s = (1.55 * icon_scale).clamp(1.25, 2.7);

            for vi in start_vi..end_vi {
                let row = vi / cols;
                let col = vi % cols;
                let cx = bounds.left + 12.0 + (col as f32) * (card_w + GRID_GAP);
                let cy = list_top + (row as f32) * step_y - pane.scroll_y;
                let card_r = D2D_RECT_F { left: cx, top: cy, right: cx + card_w, bottom: cy + card_h };
                let is_sel = pane.selected_set.contains(&vi) || pane.selected_vis == Some(vi);

                let ei = pane.visible_indices[vi];
                let entry = &pane.listing.entries[ei];
                let ename = pane.listing.name_of(entry);
                let (badge_s, _kind_s, is_dimmed, is_special) = classify_entry(ename, entry.is_dir, entry.is_hidden);

                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 11.0, radiusY: 11.0 }, if is_sel { &b_soft } else if pane.hover_vis == Some(vi) { &b_hover } else { &b_surface_alt });
                    target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 11.0, radiusY: 11.0 }, if is_sel { &b_border_strong } else { &b_border }, 1.0, None);
                }

                if entry.is_dir {
                    let (fb, ff) = if is_special {
                        (&b_soft, &b_accent)
                    } else if is_dimmed && !is_sel {
                        (&b_pill, &b_fdim)
                    } else {
                        (&b_fback, &b_ffront)
                    };
                    draw_folder_icon(target, cx + 12.0, cy + 12.0, g_icon_s, fb, ff);
                } else {
                    draw_file_icon(target, cx + 14.0, cy + 11.0, g_icon_s * 0.92, if is_special { &b_accent } else { &b_muted }, &b_soft, &b_muted);
                }

                // Top-right badge chip inside grid card
                let bw = (badge_s.chars().count() as f32 * 5.8 + 10.0).clamp(28.0, 52.0);
                let br = D2D_RECT_F { left: cx + card_w - bw - 8.0, top: cy + 10.0, right: cx + card_w - 8.0, bottom: cy + 26.0 };
                unsafe {
                    target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: br, radiusX: 4.5, radiusY: 4.5 }, &b_bar);
                }
                self.draw_str(target, badge_s, &f_csmall, br, if is_special { &b_accent } else { &b_muted });

                self.draw_str(target, ename, &f_bold, D2D_RECT_F { left: cx + 10.0, top: cy + card_h * 0.52, right: cx + card_w - 10.0, bottom: cy + card_h * 0.76 }, if is_dimmed && !is_sel { &b_muted } else { &b_text });

                let mut sbuf = std::mem::take(&mut self.size_buf);
                format_size(entry.size, entry.is_dir, &mut sbuf);
                self.draw_str(target, &sbuf, &f_tiny, D2D_RECT_F { left: cx + 10.0, top: cy + card_h * 0.76, right: cx + card_w - 10.0, bottom: cy + card_h - 6.0 }, &b_muted);
                self.size_buf = sbuf;

                if cy + card_h > bounds.top && cy < bounds.bottom {
                    hits.push(HitRegion {
                        left: card_r.left,
                        top: card_r.top.max(bounds.top),
                        right: card_r.right,
                        bottom: card_r.bottom.min(bounds.bottom),
                        is_titlebar_control: false,
                        action: ClickAction::SelectEntry { pane: pane_id, visible_idx: vi },
                    });
                }
            }

            unsafe {
                target.PopAxisAlignedClip();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_settings_modal(
        &mut self,
        target: &ID2D1HwndRenderTarget,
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
            target.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card_r, radiusX: 16.0, radiusY: 16.0 }, b_border, 1.2, None);
        }

        self.draw_str(target, "Настройки Rust Shell & Explorer", f_bold, D2D_RECT_F { left: mx + 20.0, top: my + 12.0, right: mx + mw - 56.0, bottom: my + 38.0 }, b_text);

        let close_r = D2D_RECT_F { left: mx + mw - 44.0, top: my + 12.0, right: mx + mw - 16.0, bottom: my + 38.0 };
        unsafe {
            target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: close_r, radiusX: 7.0, radiusY: 7.0 }, b_pill);
        }
        self.draw_str(target, "✕", f_center, close_r, b_text);
        hits.push(HitRegion { left: close_r.left, top: close_r.top, right: close_r.right, bottom: close_r.bottom, is_titlebar_control: false, action: ClickAction::ToggleSettings });

        let mut cy = my + 46.0;
        self.draw_str(target, "Цветовая тема оформления:", f_small, D2D_RECT_F { left: mx + 20.0, top: cy, right: mx + mw - 20.0, bottom: cy + 18.0 }, b_muted);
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

        self.draw_str(target, "Материал стекла DWM:", f_small, D2D_RECT_F { left: mx + 20.0, top: cy, right: mx + 335.0, bottom: cy + 18.0 }, b_muted);
        self.draw_str(target, "Размер шрифта (Ctrl +/-):", f_small, D2D_RECT_F { left: mx + 350.0, top: cy, right: mx + mw - 20.0, bottom: cy + 18.0 }, b_muted);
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

        // Font Scale [ A- ]  115%  [ A+ ]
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

        // Icon Scale + Taskbar Opacity + Show Hidden
        self.draw_str(target, "Иконки:", f_small, D2D_RECT_F { left: mx + 20.0, top: cy, right: mx + 76.0, bottom: cy + 28.0 }, b_muted);
        let im_r = D2D_RECT_F { left: mx + 78.0, top: cy, right: mx + 108.0, bottom: cy + 28.0 };
        let iv_r = D2D_RECT_F { left: mx + 110.0, top: cy, right: mx + 156.0, bottom: cy + 28.0 };
        let ip_r = D2D_RECT_F { left: mx + 158.0, top: cy, right: mx + 188.0, bottom: cy + 28.0 };

        self.draw_str(target, "Прозрачн.:", f_small, D2D_RECT_F { left: mx + 198.0, top: cy, right: mx + 278.0, bottom: cy + 28.0 }, b_muted);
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

        self.draw_str(target, if settings.show_hidden { "Скрытые: Вкл" } else { "Скрытые: Выкл" }, f_center, hid_r, b_text);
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

        // Widgets Section
        self.draw_str(target, "Виджеты на панели задач:", f_small, D2D_RECT_F { left: mx + 20.0, top: cy, right: mx + mw - 20.0, bottom: cy + 18.0 }, b_muted);
        cy += 22.0;
        draw_btn(self, mx + 20.0, cy, 124.0, if settings.widget_cpu_ram { "✓ CPU / ОЗУ" } else { "CPU / ОЗУ" }, settings.widget_cpu_ram, false, ClickAction::ToggleWidgetCpuRam);
        draw_btn(self, mx + 152.0, cy, 124.0, if settings.widget_media { "✓ Медиа « ▶ »" } else { "Медиа « ▶ »" }, settings.widget_media, false, ClickAction::ToggleWidgetMedia);
        draw_btn(self, mx + 284.0, cy, 140.0, if settings.media_only_patefon { "✓ Только Патефонъ" } else { "Плеер: Все" }, settings.media_only_patefon, false, ClickAction::ToggleMediaOnlyPatefon);
        draw_btn(self, mx + 432.0, cy, 108.0, if settings.widget_weather { "✓ Погода °C" } else { "Погода °C" }, settings.widget_weather, false, ClickAction::ToggleWidgetWeather);
        cy += 38.0;

        // Keyboard Layout, Punto & Screenshot Hotkeys Section
        self.draw_str(target, "Горячие клавиши (кликните чтобы задать свою клавишу, Esc = сброс):", f_small, D2D_RECT_F { left: mx + 20.0, top: cy, right: mx + mw - 20.0, bottom: cy + 18.0 }, b_muted);
        cy += 22.0;
        let l_lbl = if recording_hotkey == Some(1) {
            "Нажмите...".to_string()
        } else {
            format!("Язык: {}", format_hotkey_label(settings.layout_hotkey_mods, settings.layout_hotkey_vk, "Win+Spc"))
        };
        let p_lbl = if recording_hotkey == Some(2) {
            "Нажмите...".to_string()
        } else {
            format!("Punto: {}", format_hotkey_label(settings.punto_hotkey_mods, settings.punto_hotkey_vk, "Pause"))
        };
        let s_lbl = if recording_hotkey == Some(3) {
            "Нажмите...".to_string()
        } else {
            format!("Шот: {}", format_hotkey_label(settings.shot_hotkey_mods, settings.shot_hotkey_vk, "PrtSc"))
        };
        draw_btn(self, mx + 20.0, cy, 132.0, &l_lbl, recording_hotkey == Some(1), false, ClickAction::RecordLayoutHotkey);
        draw_btn(self, mx + 158.0, cy, 122.0, &p_lbl, recording_hotkey == Some(2), false, ClickAction::RecordPuntoHotkey);
        draw_btn(self, mx + 286.0, cy, 132.0, &s_lbl, recording_hotkey == Some(3), false, ClickAction::RecordShotHotkey);
        draw_btn(self, mx + 424.0, cy, 116.0, if settings.punto_auto { "Авто: Вкл" } else { "Авто: Выкл" }, settings.punto_auto, false, ClickAction::TogglePuntoAuto);
        cy += 38.0;

        // Taskbar Format Section
        self.draw_str(target, "Формат панели задач (Rust Taskbar):", f_small, D2D_RECT_F { left: mx + 20.0, top: cy, right: mx + mw - 20.0, bottom: cy + 18.0 }, b_muted);
        cy += 22.0;

        draw_btn(self, mx + 20.0, cy, 255.0, "Во всю ширину (по умолчанию)", settings.taskbar_style == TaskbarStyle::FullWidth, false, ClickAction::SetTaskbarStyle(TaskbarStyle::FullWidth));
        draw_btn(self, mx + 285.0, cy, 255.0, "Плавающий док по центру", settings.taskbar_style == TaskbarStyle::FloatingDock, false, ClickAction::SetTaskbarStyle(TaskbarStyle::FloatingDock));
        cy += 36.0;

        draw_btn(self, mx + 20.0, cy, 255.0, if settings.taskbar_compact { "Иконки: Компактные (Win 11)" } else { "Иконки: С подписями" }, settings.taskbar_compact, false, ClickAction::ToggleTaskbarCompact);
        draw_btn(self, mx + 285.0, cy, 255.0, if settings.hide_windows_taskbar { "Штатная панель Win: Скрыта" } else { "Штатная панель Win: Видна" }, settings.hide_windows_taskbar, false, ClickAction::ToggleHideWinTaskbar);
        cy += 36.0;

        draw_btn(self, mx + 20.0, cy, 255.0, if settings.taskbar_enabled { "Rust Taskbar: Включена" } else { "Rust Taskbar: Выключена" }, settings.taskbar_enabled, false, ClickAction::ToggleTaskbarEnabled);
        draw_btn(self, mx + 285.0, cy, 255.0, "Откатить Shell (explorer.exe)", false, true, ClickAction::RollbackShell);
        cy += 38.0;

        let admin_lbl = if crate::sys_controls::is_process_elevated() {
            "✓ Режим Администратора"
        } else {
            "Права Админа (UAC)"
        };
        draw_btn(self, mx + 20.0, cy, 178.0, admin_lbl, crate::sys_controls::is_process_elevated(), false, ClickAction::RelaunchAsAdmin);
        draw_btn(self, mx + 206.0, cy, 334.0, update_btn_label, update_available, false, ClickAction::CheckOrApplyUpdate);
    }
}

pub fn current_private_or_ws_mb() -> f64 {
    let mut pmc = PROCESS_MEMORY_COUNTERS::default();
    pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let ok = unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    };
    if ok.is_ok() {
        let priv_bytes = if pmc.PagefileUsage > 0 { pmc.PagefileUsage } else { pmc.WorkingSetSize };
        priv_bytes as f64 / (1024.0 * 1024.0)
    } else {
        0.0
    }
}
