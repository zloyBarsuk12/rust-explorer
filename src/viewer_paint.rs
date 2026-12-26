use super::*;
use crate::lang::t;
use crate::window::viewer::{buttons, rect, Action, View, FOOT};
use windows::Foundation::Numerics::Matrix3x2;
// Map the source rectangle into its rotated bounds in logical coordinates.
// The strip translation must be applied after this local rotation.
fn rotation(b: D2D_RECT_F, turns: u8) -> (D2D_RECT_F, Matrix3x2) {
    let (x, y) = (b.left, b.top);
    let (w, h) = (b.right - x, b.bottom - y);
    let (c, s, tx, ty) = match turns % 4 {
        1 => (0., 1., b.right, y),
        2 => (-1., 0., b.right, b.bottom),
        3 => (0., -1., x, b.bottom),
        _ => (1., 0., x, y),
    };
    (
        if turns % 2 == 0 {
            rect(0., 0., w, h)
        } else {
            rect(0., 0., h, w)
        },
        Matrix3x2 {
            M11: c,
            M12: s,
            M21: -s,
            M22: c,
            M31: tx,
            M32: ty,
        },
    )
}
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
            rect(
                110.,
                0.,
                w - if v.playback_label().is_some() && w >= 395. {
                    400.
                } else {
                    324.
                },
                TITLEBAR_H,
            ),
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
                    let mut original = Matrix3x2::default();
                    target.GetTransform(&mut original);
                    let (dst, local) = rotation(b, v.turns);
                    target.SetTransform(&(local * original));
                    target.DrawBitmap(
                        bmp,
                        Some(&dst),
                        1.,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                    target.SetTransform(&original);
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
        for (a, b, label) in buttons(w, h, v.playback_label()) {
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
        let mut v = crate::window::viewer::sample();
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
                v.turns = (v.turns + 1) % 4;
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
#[test]
fn rotations_map_to_destination() {
    let b = rect(30., 40., 110., 240.);
    for turns in 0..4 {
        let (r, m) = rotation(b, turns);
        let mut points = vec![];
        for x in [r.left, r.right] {
            for y in [r.top, r.bottom] {
                points.push((
                    (m.M11 * x + m.M21 * y + m.M31) as i32,
                    (m.M12 * x + m.M22 * y + m.M32) as i32,
                ));
            }
        }
        points.sort();
        assert_eq!(points, [(30, 40), (30, 280), (140, 40), (140, 280)]);
    }
}
