use super::*;
use crate::lang::t;
use crate::window::viewer::{buttons, rect, Action, View, FOOT};
impl Renderer {
    pub fn drop_picture(&mut self) {
        self.picture = None;
    }

    pub(super) unsafe fn paint_viewer(
        &mut self,
        target: &ID2D1RenderTarget,
        v: &View,
        w: f32,
        h: f32,
        scale: f32,
    ) {
        let text = self.brush_text.as_ref().unwrap().clone();
        let muted = self.brush_muted.as_ref().unwrap().clone();
        let accent = self.brush_accent.as_ref().unwrap().clone();
        let panel = self.brush_bar.as_ref().unwrap().clone();
        let pill = self.brush_pill.as_ref().unwrap().clone();
        let soft = self.brush_accent_soft.as_ref().unwrap().clone();
        let center = self.center_small_format.clone();
        let font = self.small_format.clone();
        let bold = self.bold_format.clone();
        let canvas = rect(0., TITLEBAR_H, w, h - TITLEBAR_H - FOOT);
        target.FillRectangle(&canvas, self.brush_surface.as_ref().unwrap());
        target.FillRectangle(&rect(0., 0., w, TITLEBAR_H), &panel);
        target.FillRectangle(&rect(0., h - FOOT, w, FOOT), &panel);
        let name = v.path.file_name().unwrap_or_default().to_string_lossy();
        self.draw_str(
            target,
            &name,
            &bold,
            rect(116., 0., w - 252., TITLEBAR_H),
            &text,
        );
        if let Some((raw, iw, ih)) = &v.image {
            if self.picture.is_none() {
                self.picture = crate::icons::raw_premul_to_d2d(target, raw);
            }
            if let Some(bmp) = &self.picture {
                let b = v.bounds(w, h, scale);
                if !self.outside_band(b) {
                    target.PushAxisAlignedClip(&canvas, D2D1_ANTIALIAS_MODE_ALIASED);
                    target.DrawBitmap(
                        bmp,
                        Some(&b),
                        1.,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                    target.PopAxisAlignedClip();
                }
            } else {
                self.draw_str(
                    target,
                    t(
                        "Не удалось отобразить изображение",
                        "Unable to display image",
                    ),
                    &center,
                    canvas,
                    &text,
                );
            }
            if w >= 590. {
                let pct = 100. * v.fit(w, h, scale) * v.zoom * scale;
                let label = if w >= 740. {
                    format!("{iw} × {ih}    ·    {pct:.0}%")
                } else {
                    format!("{pct:.0}%")
                };
                self.draw_str(
                    target,
                    &label,
                    &font,
                    rect(16., h - FOOT, w / 2. - 180., FOOT),
                    &muted,
                );
            }
        } else {
            let msg = if v.loading {
                t("Загрузка…", "Loading…")
            } else {
                t(
                    "Не удалось открыть изображение. Нажмите O для открытия в Windows.",
                    "Unable to load image. Press O to open externally.",
                )
            };
            self.draw_str(target, msg, &center, canvas, &text);
        }
        for (a, b, label) in buttons(w, h) {
            let active = a == Action::Back || (a == Action::Fit && v.zoom == 1.);
            if !matches!(a, Action::Min | Action::Max | Action::Close) {
                target.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT {
                        rect: b,
                        radiusX: 7.,
                        radiusY: 7.,
                    },
                    if active { &soft } else { &pill },
                );
            }
            self.draw_str(
                target,
                label,
                &center,
                b,
                if active { &accent } else { &text },
            );
        }
    }
}

#[test]
fn viewer_repaints_after_idle() {
    unsafe {
        let _com = crate::shot::ImagingApartment::enter();
        let mut r = Renderer::new().unwrap();
        r.use_dc = false;
        r.prefer_hwnd = false;
        let v = crate::window::viewer::sample();
        for dpi in [96., 144.] {
            r.ensure_target(
                HWND::default(),
                960,
                600,
                dpi,
                AppSettings::default().theme,
                1.,
            )
            .unwrap();
            let target = r.target.as_ref().unwrap().clone();
            assert!(r.strip.is_some());
            for top in [0., 96., 192., 288.] {
                Strip::position(&target, top);
                r.paint_range = (top - 2., top + 98.);
                target.BeginDraw();
                r.paint_viewer(&target, &v, 640., 384., dpi / 96.);
                target.EndDraw(None, None).unwrap();
                assert!(r.picture.is_some());
            }
            r.release_surface();
            assert!(r.picture.is_none());
        }
    }
}
