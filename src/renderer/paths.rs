use super::*;

// Keep the loader registered until DirectWrite releases our private formats.
pub(crate) struct Loader(IDWriteFactory, IDWriteInMemoryFontFileLoader);
impl Drop for Loader {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.UnregisterFontFileLoader(&self.1);
        }
    }
}

fn play(dw: &IDWriteFactory) -> Result<(IDWriteFontCollection, Loader)> {
    embedded(dw, false)
}
fn embedded(dw: &IDWriteFactory, tiny: bool) -> Result<(IDWriteFontCollection, Loader)> {
    let data: &[u8] = if tiny {
        std::hint::black_box(include_str!("../../Tiny5-OFL.txt"));
        include_bytes!("../../Tiny5.ttf")
    } else {
        std::hint::black_box(include_str!("../../Play-OFL.txt"));
        include_bytes!("../../Play-Regular.ttf")
    };
    unsafe {
        let factory: IDWriteFactory5 = dw.cast()?;
        let loader = factory.CreateInMemoryFontFileLoader()?;
        dw.RegisterFontFileLoader(&loader)?;
        let guard = Loader(dw.clone(), loader);
        let file = guard.1.CreateInMemoryFontFileReference(
            dw,
            data.as_ptr().cast(),
            data.len() as u32,
            None,
        )?;
        let builder = factory.CreateFontSetBuilder()?;
        builder.AddFontFile(&file)?;
        let collection = factory.CreateFontCollectionFromFontSet(&builder.CreateFontSet()?)?;
        Ok((collection.cast()?, guard))
    }
}

pub(crate) struct ExplorerFace {
    pub id: u8,
    pub name: HSTRING,
    pub collection: Option<IDWriteFontCollection>,
    _guard: Option<Loader>,
}
impl ExplorerFace {
    pub fn new(dw: &IDWriteFactory, id: u8) -> Self {
        let private = if matches!(id, 1 | 2) {
            embedded(dw, id == 2).ok()
        } else {
            None
        };
        let family = if id == 0 || (matches!(id, 1 | 2) && private.is_none()) {
            "Segoe UI Variable Text"
        } else {
            crate::settings::EXPLORER_FONTS[id as usize]
        };
        let (collection, guard) = private.unzip();
        Self {
            id,
            name: HSTRING::from(family),
            collection,
            _guard: guard,
        }
    }
}
#[test]
fn private_ui_fonts_resolve() {
    let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap() };
    for id in [1, 2] {
        let face = ExplorerFace::new(&dw, id);
        let mut found = BOOL(0);
        let mut index = 0;
        unsafe {
            face.collection
                .unwrap()
                .FindFamilyName(&face.name, &mut index, &mut found)
                .unwrap();
        }
        assert!(found.as_bool(), "font {:?}", face.name);
    }
}

pub(super) struct Paths {
    font: IDWriteTextFormat,
    tip: IDWriteTextFormat,
    _loader: Option<Loader>,
    widths: HashMap<String, f32>,
    pub bars: Vec<(D2D_RECT_F, PathBuf)>,
    pub hover: Option<(f32, f32)>,
}
impl Paths {
    pub fn new(dw: &IDWriteFactory) -> Result<Self> {
        let private = play(dw).ok();
        let family = if private.is_some() {
            w!("Play")
        } else {
            w!("Segoe UI")
        };
        let make = || unsafe {
            dw.CreateTextFormat(
                family,
                private.as_ref().map(|p| &p.0),
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                13.,
                w!("ru-ru"),
            )
        };
        let font = make()?;
        let tip = make()?;
        unsafe {
            font.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            font.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            let sign = dw.CreateEllipsisTrimmingSign(&font)?;
            font.SetTrimming(
                &DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    ..Default::default()
                },
                &sign,
            )?;
            tip.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK)?;
        }
        Ok(Self {
            font,
            tip,
            _loader: private.map(|p| p.1),
            widths: HashMap::new(),
            bars: Vec::with_capacity(3),
            hover: None,
        })
    }

    fn width(&mut self, dw: &IDWriteFactory, s: &str) -> f32 {
        if let Some(w) = self.widths.get(s) {
            return *w;
        }
        let text: Vec<_> = s.encode_utf16().collect();
        let mut m = DWRITE_TEXT_METRICS::default();
        let width = unsafe {
            dw.CreateTextLayout(&text, &self.font, 65536., 100.)
                .and_then(|l| l.GetMetrics(&mut m))
                .map(|_| m.widthIncludingTrailingWhitespace.ceil() + 2.)
                .unwrap_or(text.len() as f32 * 13.)
        };
        if self.widths.len() >= 256 {
            self.widths.clear();
        }
        self.widths.insert(s.into(), width);
        width
    }
    pub fn natural_width(&mut self, dw: &IDWriteFactory, path: &Path) -> f32 {
        path.components()
            .map(|c| c.as_os_str().to_string_lossy())
            .filter(|s| s.as_ref() != "\\" && !s.is_empty())
            .enumerate()
            .map(|(i, s)| self.width(dw, &s) + if i == 0 { 10. } else { 22. })
            .sum()
    }
    pub fn at(&self, x: f32, y: f32) -> Option<&(D2D_RECT_F, PathBuf)> {
        self.bars
            .iter()
            .find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
    }
}

// None represents a collapsed run of ancestors. Never hide the destination.
fn fit(widths: &[f32], space: f32) -> Vec<(Option<usize>, f32)> {
    let n = widths.len();
    let mut out = Vec::new();
    if n == 0 || space <= 0. {
        return out;
    }
    if widths.iter().sum::<f32>() <= space + 0.01 {
        return widths
            .iter()
            .enumerate()
            .map(|(i, w)| (Some(i), *w))
            .collect();
    }
    if n == 1 || space < 70. {
        return vec![(Some(n - 1), space)];
    }
    let root = widths[0].min((space - widths[n - 1]).max(42.).min(space - 28.));
    out.push((Some(0), root));
    let mut left = space - root;
    if n > 2 && left >= 54. {
        out.push((None, 21.));
        left -= 21.;
    }
    let mut start = n - 1;
    let last = widths[start].min(left);
    left -= last;
    while start > 2 && widths[start - 1] <= left {
        start -= 1;
        left -= widths[start];
    }
    for (i, &w) in widths.iter().enumerate().take(n - 1).skip(start) {
        out.push((Some(i), w));
    }
    out.push((Some(n - 1), last));
    out
}

impl Renderer {
    pub fn over_path(&self, x: f32, y: f32) -> bool {
        self.paths.at(x, y).is_some()
    }
    pub fn hover_path(&mut self, point: Option<(f32, f32)>) -> bool {
        let old = self.paths.hover;
        self.paths.hover = point;
        old != point
    }
    pub(super) fn breadcrumbs(
        &mut self,
        target: &ID2D1RenderTarget,
        mut rect: D2D_RECT_F,
        path: &Path,
        pane: Option<usize>,
        volume: Option<&str>,
        hits: &mut Vec<HitRegion>,
    ) {
        let mut parts = split_path_breadcrumbs(path);
        if parts.is_empty() {
            return;
        }
        self.paths.bars.push((rect, path.into()));
        let mut widths: Vec<_> = parts
            .iter()
            .enumerate()
            .map(|(i, (s, _))| self.paths.width(&self.dwrite, s) + if i == 0 { 10. } else { 22. })
            .collect();
        let total = widths.iter().sum::<f32>();
        let mut space = rect.right - rect.left;
        if let Some(name) = volume.filter(|s| !s.is_empty()) {
            let label = format!("{}  {}", parts[0].0, name);
            let width = self.paths.width(&self.dwrite, &label) + 10.;
            if total - widths[0] + width <= space {
                parts[0].0 = label;
                widths[0] = width;
            }
        }
        if space < total && parts.len() > 1 {
            // Recover separator padding before omitting any folder.
            let saving = ((total - space) / (parts.len() - 1) as f32).min(6.);
            for w in &mut widths[1..] {
                *w -= saving;
            }
        }
        space = space.max(0.);
        let fmt = self.paths.font.clone();
        let text = self.brush_text.clone().unwrap();
        let muted = self.brush_muted.clone().unwrap();
        let soft = self.brush_accent_soft.clone().unwrap();
        let sep = self.center_small_format.clone();
        rect.top += 3.;
        rect.bottom -= 3.;
        for (idx, width) in fit(&widths, space) {
            let end = rect.left + width;
            let Some(i) = idx else {
                self.draw_str(target, "…", &sep, D2D_RECT_F { right: end, ..rect }, &muted);
                rect.left = end;
                continue;
            };
            let last = i + 1 == parts.len();
            if i > 0 && width > 24. {
                let gap =
                    (width - self.paths.width(&self.dwrite, &parts[i].0) - 10.).clamp(6., 12.);
                self.draw_str(
                    target,
                    "›",
                    &sep,
                    D2D_RECT_F {
                        right: rect.left + gap,
                        ..rect
                    },
                    &muted,
                );
                rect.left += gap;
            }
            let r = D2D_RECT_F { right: end, ..rect };
            if last {
                unsafe {
                    target.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: r,
                            radiusX: 4.,
                            radiusY: 4.,
                        },
                        &soft,
                    );
                }
            }
            self.draw_str(
                target,
                &parts[i].0,
                &fmt,
                D2D_RECT_F {
                    left: r.left + 5.,
                    right: end - 5.,
                    ..r
                },
                if last || i == 0 { &text } else { &muted },
            );
            let path = parts[i].1.clone();
            hits.push(HitRegion {
                left: r.left,
                right: end,
                top: r.top,
                bottom: r.bottom,
                is_titlebar_control: false,
                action: match pane {
                    Some(pane) => ClickAction::PaneNavPath { pane, path },
                    None => ClickAction::NavPath(path),
                },
            });
            rect.left = end;
        }
    }

    pub(super) fn path_tip(&self, target: &ID2D1RenderTarget, w: f32, h: f32) {
        let Some((x, y)) = self.paths.hover else {
            return;
        };
        let Some((bar, path)) = self.paths.at(x, y) else {
            return;
        };
        let text: Vec<_> = path.as_os_str().to_string_lossy().encode_utf16().collect();
        unsafe {
            let Ok(layout) = self
                .dwrite
                .CreateTextLayout(&text, &self.paths.tip, w - 40., h - 32.)
            else {
                return;
            };
            let mut m = DWRITE_TEXT_METRICS::default();
            if layout.GetMetrics(&mut m).is_err() {
                return;
            }
            let width = (m.width.ceil() + 22.).min(w - 16.);
            let height = (m.height.ceil() + 14.).min(h - 16.);
            let left = bar.left.min(w - width - 8.).max(8.);
            let top = (bar.bottom + 4.).min(h - height - 8.).max(8.);
            let box_r = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left,
                    top,
                    right: left + width,
                    bottom: top + height,
                },
                radiusX: 5.,
                radiusY: 5.,
            };
            target.FillRoundedRectangle(&box_r, self.brush_card.as_ref().unwrap());
            target.DrawRoundedRectangle(
                &box_r,
                self.brush_border_strong.as_ref().unwrap(),
                1.,
                None,
            );
            target.DrawTextLayout(
                D2D_POINT_2F {
                    x: left + 10.,
                    y: top + 6.,
                },
                &layout,
                self.brush_text.as_ref().unwrap(),
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embedded_play_measures_real_glyphs() {
        let dw: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap() };
        let mut paths = Paths::new(&dw).unwrap();
        assert!(paths._loader.is_some());
        assert!(paths.width(&dw, "ШШШШ") > paths.width(&dw, "iiii"));
        assert!(paths.width(&dw, "Очень длинная папка с фотографиями из отпуска") > 178.);
    }
    #[test]
    fn draw_paths_and_check_navigation() -> Result<()> {
        let _apartment = crate::shot::ImagingApartment::enter();
        let mut renderer = Renderer::new()?;
        let path = Path::new(r"K:\Downloads\Очень длинная папка с фотографиями из отпуска\Экспорт");
        let rect = D2D_RECT_F {
            left: 10.,
            top: 0.,
            right: 850.,
            bottom: 28.,
        };
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let (_strip, surface) = Strip::new(
                &factory,
                &D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 120.,
                    dpiY: 120.,
                    ..Default::default()
                },
                1280,
                BAND_HEIGHT,
            )?;
            let brush = surface.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 1.,
                    g: 1.,
                    b: 1.,
                    a: 1.,
                },
                None,
            )?;
            renderer.brush_text = Some(brush.clone());
            renderer.brush_muted = Some(brush.clone());
            renderer.brush_accent_soft = Some(brush.clone());
            renderer.brush_card = Some(brush.clone());
            renderer.brush_border_strong = Some(brush);
            surface.BeginDraw();
            for pane in [None, Some(0), Some(1)] {
                let mut hits = Vec::new();
                renderer.breadcrumbs(&surface, rect, path, pane, None, &mut hits);
                assert_eq!(hits.len(), 4);
                assert!(hits[2].right - hits[2].left > 178.);
                for (hit, expected) in hits.iter().rev().zip(path.ancestors()) {
                    match &hit.action {
                        ClickAction::NavPath(p) => {
                            assert!(pane.is_none());
                            assert_eq!(p, expected);
                        }
                        ClickAction::PaneNavPath { pane: id, path: p } => {
                            assert_eq!(Some(*id), pane);
                            assert_eq!(p, expected);
                        }
                        _ => panic!("unexpected action"),
                    }
                }
            }
            assert!(renderer.over_path(40., 12.));
            assert!(!renderer.over_path(40., 29.));
            renderer.hover_path(Some((40., 12.)));
            renderer.path_tip(&surface, 400., 125.);
            surface.EndDraw(None, None)?;
        }
        Ok(())
    }
    #[test]
    fn wide_and_narrow_paths() {
        let widths = [26., 230., 75., 98.];
        assert_eq!(fit(&widths, 429.).len(), 4);
        assert_eq!(
            fit(&widths, 220.),
            vec![(Some(0), 26.), (None, 21.), (Some(2), 75.), (Some(3), 98.)]
        );
        for w in 1..500 {
            let result = fit(&widths, w as f32);
            assert_eq!(result.last().unwrap().0, Some(3));
            assert!(result.iter().map(|i| i.1).sum::<f32>() <= w as f32);
        }
    }
}
