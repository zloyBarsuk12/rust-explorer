//! Selection geometry in logical pixels. The anchor stays in content coordinates
//! while the pointer and the clip are in client coordinates.
use std::collections::HashSet;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F as Rect;

#[derive(Clone, Copy)]
pub struct Layout {
    pub clip: Rect,
    pub first: Rect,
    pub step: (f32, f32),
    pub cols: usize,
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Cells {
    rows: (usize, usize),
    cols: (usize, usize),
}

fn span(lo: f32, hi: f32, start: f32, end: f32, step: f32, count: usize) -> (usize, usize) {
    // Half-open cell range. A pointer moving along one axis still has width.
    let a = (((lo - end) / step).floor() + 1.0) as usize;
    let b = ((hi - start) / step).ceil() as usize;
    (a.min(count), b.min(count))
}

pub struct Drag {
    pub layout: Layout,
    pub tab: u64,
    pub pane: usize,
    pub request: u64,
    pub original: HashSet<usize>,
    pub focus: Option<usize>,
    pub pending_click: Option<usize>,
    pub ctrl: bool,
    pub shift: bool,
    pub pointer: (f32, f32),
    pub active: bool,
    anchor: (f32, f32),
    origin_y: f32,
    last: Option<Cells>,
}

impl Drag {
    pub fn new(
        layout: Layout,
        target: (u64, usize, u64),
        point: (f32, f32),
        scroll: f32,
        original: HashSet<usize>,
        focus: Option<usize>,
        modifiers: (bool, bool),
    ) -> Self {
        Self {
            layout,
            tab: target.0,
            pane: target.1,
            request: target.2,
            original,
            focus,
            pending_click: None,
            ctrl: modifiers.0,
            shift: modifiers.1,
            pointer: point,
            active: false,
            anchor: (point.0, point.1 + scroll),
            origin_y: point.1,
            last: None,
        }
    }

    pub fn moved(&self) -> bool {
        (self.pointer.0 - self.anchor.0)
            .abs()
            .max((self.pointer.1 - self.origin_y).abs())
            >= 4.0
    }

    pub fn scroll_step(&self) -> f32 {
        let c = self.layout.clip;
        let edge = 20.0_f32.min((c.bottom - c.top) * 0.25);
        let y = self.pointer.1;
        if y < c.top + edge {
            (y - c.top - edge).max(-36.0)
        } else if y > c.bottom - edge {
            (y - c.bottom + edge).min(36.0)
        } else {
            0.0
        }
    }

    fn bounds(&self, scroll: f32) -> Rect {
        let c = self.layout.clip;
        let x = self.pointer.0.clamp(c.left, c.right);
        let y = self.pointer.1.clamp(c.top, c.bottom) + scroll;
        Rect {
            left: self.anchor.0.min(x),
            right: self.anchor.0.max(x),
            top: self.anchor.1.min(y),
            bottom: self.anchor.1.max(y),
        }
    }

    pub fn overlay(&self, scroll: f32) -> Option<Rect> {
        if !self.active {
            return None;
        }
        let mut r = self.bounds(scroll);
        let c = self.layout.clip;
        r.top = (r.top - scroll).clamp(c.top, c.bottom);
        r.bottom = (r.bottom - scroll).clamp(c.top, c.bottom);
        Some(r)
    }

    pub fn update(
        &mut self,
        scroll: f32,
        count: usize,
        selected: &mut HashSet<usize>,
        focus: &mut Option<usize>,
    ) {
        let r = self.bounds(scroll);
        let l = self.layout;
        let f = l.first;
        let cells = Cells {
            rows: span(
                r.top - 0.01,
                r.bottom + 0.01,
                f.top,
                f.bottom,
                l.step.1,
                count.div_ceil(l.cols),
            ),
            cols: span(
                r.left - 0.01,
                r.right + 0.01,
                f.left,
                f.right,
                l.step.0,
                l.cols,
            ),
        };
        if self.last == Some(cells) {
            return;
        }
        self.last = Some(cells);
        selected.clear();
        if self.ctrl || self.shift {
            selected.extend(self.original.iter().copied());
        }
        let mut first = None;
        let mut last = None;
        for row in cells.rows.0..cells.rows.1 {
            for col in cells.cols.0..cells.cols.1 {
                let idx = row * l.cols + col;
                if idx >= count {
                    break;
                }
                if self.ctrl && self.original.contains(&idx) {
                    selected.remove(&idx);
                } else {
                    selected.insert(idx);
                    first.get_or_insert(idx);
                    last = Some(idx);
                }
            }
        }
        let reverse = self.pointer.1 + scroll < self.anchor.1
            || (cells.rows.1 == cells.rows.0 + 1 && self.pointer.0 < self.anchor.0);
        *focus = if reverse { first } else { last }
            .or_else(|| self.focus.filter(|idx| selected.contains(idx)))
            .or_else(|| selected.iter().min().copied());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gesture(ctrl: bool, shift: bool) -> Drag {
        let layout = Layout {
            clip: Rect {
                left: 10.,
                top: 40.,
                right: 130.,
                bottom: 170.,
            },
            first: Rect {
                left: 20.,
                top: 50.,
                right: 60.,
                bottom: 80.,
            },
            step: (50., 40.),
            cols: 2,
        };
        Drag::new(
            layout,
            (1, 0, 1),
            (24., 55.),
            0.,
            HashSet::from([0, 5]),
            Some(5),
            (ctrl, shift),
        )
    }

    #[test]
    fn ctrl_toggles_from_initial_snapshot_and_shrinking_restores_items() {
        let mut d = gesture(true, false);
        let mut set = HashSet::new();
        let mut focus = None;
        d.pointer = (90., 150.);
        d.update(0., 6, &mut set, &mut focus);
        assert_eq!(set, HashSet::from([1, 2, 3, 4]));
        assert_eq!(focus, Some(4));
        d.pointer = (24., 110.);
        d.update(0., 6, &mut set, &mut focus);
        assert_eq!(set, HashSet::from([2, 5]));
        assert_eq!(focus, Some(2));
    }

    #[test]
    fn shift_adds_and_skips_gaps() {
        let mut d = gesture(false, true);
        let mut set = HashSet::new();
        let mut focus = None;
        d.pointer = (65., 85.);
        d.update(0., 6, &mut set, &mut focus);
        assert_eq!(set, HashSet::from([0, 5]));
        d.pointer = (85., 100.);
        d.update(0., 6, &mut set, &mut focus);
        assert_eq!(set, HashSet::from([0, 1, 2, 3, 5]));
    }

    #[test]
    fn scroll_preserves_offscreen_rows_and_clips_partial_last_row() {
        let mut d = gesture(false, false);
        d.active = true;
        d.pointer = (240., 230.);
        assert!(d.scroll_step() > 0.);
        let mut set = HashSet::new();
        let mut focus = None;
        d.update(120., 11, &mut set, &mut focus);
        assert_eq!(set, (0..11).collect());
        assert_eq!(focus, Some(10));
        let r = d.overlay(120.).unwrap();
        assert_eq!((r.top, r.right, r.bottom), (40., 130., 170.));
    }

    #[test]
    fn upward_drag_from_whitespace_and_click_threshold() {
        let mut d = gesture(false, false);
        d.anchor = (120., 160.);
        d.origin_y = 160.;
        d.pointer = (118., 159.);
        assert!(!d.moved());
        assert!(d.overlay(0.).is_none());
        d.pointer = (75., 53.);
        assert!(d.moved());
        let mut set = HashSet::new();
        let mut focus = None;
        d.update(0., 7, &mut set, &mut focus);
        assert_eq!(set, HashSet::from([1, 3, 5]));
        assert_eq!(focus, Some(1));
    }
}
