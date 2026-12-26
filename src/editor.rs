//! Pure bounding-box editing logic. All coordinates are normalized image space [0,1].

use std::collections::BTreeMap;
use std::ops::Range;

use eframe::egui::{Pos2, Rect, Vec2, pos2, vec2};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BBox {
    pub class: u32,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl BBox {
    pub fn contains(&self, p: Pos2) -> bool {
        p.x >= self.x0 && p.x <= self.x1 && p.y >= self.y0 && p.y <= self.y1
    }

    pub fn area(&self) -> f32 {
        (self.x1 - self.x0) * (self.y1 - self.y0)
    }

    pub fn min(&self) -> Pos2 {
        pos2(self.x0, self.y0)
    }

    pub fn max(&self) -> Pos2 {
        pos2(self.x1, self.y1)
    }

    pub fn from_rect(class: u32, r: Rect) -> Self {
        Self {
            class,
            x0: r.min.x,
            y0: r.min.y,
            x1: r.max.x,
            y1: r.max.y,
        }
    }

    pub fn rect(&self) -> Rect {
        Rect::from_min_max(self.min(), self.max())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    N,
    S,
    E,
    W,
    NE,
    NW,
    SE,
    SW,
}

impl Handle {
    /// Corners first so they win hit-tests on small boxes.
    pub const ALL: [Handle; 8] = [
        Handle::NW,
        Handle::NE,
        Handle::SE,
        Handle::SW,
        Handle::N,
        Handle::S,
        Handle::E,
        Handle::W,
    ];

    pub fn pos(self, b: &BBox) -> Pos2 {
        let cx = (b.x0 + b.x1) * 0.5;
        let cy = (b.y0 + b.y1) * 0.5;
        match self {
            Handle::N => pos2(cx, b.y0),
            Handle::S => pos2(cx, b.y1),
            Handle::E => pos2(b.x1, cy),
            Handle::W => pos2(b.x0, cy),
            Handle::NE => pos2(b.x1, b.y0),
            Handle::NW => pos2(b.x0, b.y0),
            Handle::SE => pos2(b.x1, b.y1),
            Handle::SW => pos2(b.x0, b.y1),
        }
    }

    fn moves_left(self) -> bool {
        matches!(self, Handle::W | Handle::NW | Handle::SW)
    }
    fn moves_right(self) -> bool {
        matches!(self, Handle::E | Handle::NE | Handle::SE)
    }
    fn moves_top(self) -> bool {
        matches!(self, Handle::N | Handle::NE | Handle::NW)
    }
    fn moves_bottom(self) -> bool {
        matches!(self, Handle::S | Handle::SE | Handle::SW)
    }

    /// Handle of `b` within `tol` (normalized, per axis) of `p`.
    fn near(b: &BBox, p: Pos2, tol: Vec2) -> Option<Handle> {
        Handle::ALL.into_iter().find(|h| {
            let hp = h.pos(b);
            (hp.x - p.x).abs() <= tol.x && (hp.y - p.y).abs() <= tol.y
        })
    }
}

/// `orig` with the edges grabbed by `handle` moved to `p` (clamped to the image),
/// normalized so min <= max and kept at least `min` in size.
fn resize(orig: BBox, handle: Handle, p: Pos2, min: Vec2) -> BBox {
    let p = clamp01(p);
    let mut b = orig;
    if handle.moves_left() {
        b.x0 = p.x;
    }
    if handle.moves_right() {
        b.x1 = p.x;
    }
    if handle.moves_top() {
        b.y0 = p.y;
    }
    if handle.moves_bottom() {
        b.y1 = p.y;
    }
    if b.x0 > b.x1 {
        std::mem::swap(&mut b.x0, &mut b.x1);
    }
    if b.y0 > b.y1 {
        std::mem::swap(&mut b.y0, &mut b.y1);
    }
    if b.x1 - b.x0 < min.x {
        b.x1 = (b.x0 + min.x).min(1.0);
        b.x0 = b.x1 - min.x;
    }
    if b.y1 - b.y0 < min.y {
        b.y1 = (b.y0 + min.y).min(1.0);
        b.y0 = b.y1 - min.y;
    }
    b
}

/// Top-left corner for a `size` rectangle grabbed at offset `grab` and dragged to `p`,
/// kept inside the image.
fn moved_min(p: Pos2, grab: Vec2, size: Vec2) -> Pos2 {
    pos2(
        (p.x - grab.x).clamp(0.0, (1.0 - size.x).max(0.0)),
        (p.y - grab.y).clamp(0.0, (1.0 - size.y).max(0.0)),
    )
}

/// (min, max) of a rectangle being drawn from `start` to `current`, clamped to the image.
fn drawn_rect(drag: Drag) -> Option<(Pos2, Pos2)> {
    match drag {
        Drag::Creating { start, current } => {
            let (a, b) = (clamp01(start), clamp01(current));
            Some((a.min(b), a.max(b)))
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Drag {
    #[default]
    None,
    Creating {
        start: Pos2,
        current: Pos2,
    },
    Moving {
        idx: usize,
        grab: Vec2,
    },
    Resizing {
        idx: usize,
        handle: Handle,
        orig: BBox,
    },
}

#[derive(Debug)]
pub struct BoxEditor {
    pub boxes: Vec<BBox>,
    pub selected: Option<usize>,
    pub pending_class: Option<u32>,
    pub dirty: bool,
    drag: Drag,
    /// Size of one image pixel in normalized units (minimum box size when resizing).
    pixel: Vec2,
}

fn clamp01(p: Pos2) -> Pos2 {
    pos2(p.x.clamp(0.0, 1.0), p.y.clamp(0.0, 1.0))
}

impl BoxEditor {
    pub fn new(boxes: Vec<BBox>, img_w: u32, img_h: u32) -> Self {
        Self {
            boxes,
            selected: None,
            pending_class: None,
            dirty: false,
            drag: Drag::None,
            pixel: vec2(1.0 / img_w.max(1) as f32, 1.0 / img_h.max(1) as f32),
        }
    }

    /// Replace boxes (e.g. when switching video frames); clears selection, drag and dirty.
    pub fn set_boxes(&mut self, boxes: Vec<BBox>) {
        self.boxes = boxes;
        self.selected = None;
        self.drag = Drag::None;
        self.dirty = false;
    }

    /// Class chosen by key or label list: reassign the selected box, else arm the next box.
    pub fn choose_class(&mut self, class: u32, label_count: usize) {
        if class as usize >= label_count {
            return;
        }
        match self.selected {
            Some(i) => {
                if self.boxes[i].class != class {
                    self.boxes[i].class = class;
                    self.dirty = true;
                }
            }
            None => self.pending_class = Some(class),
        }
    }

    /// Digit key 1..9 → class 0..8, 0 → class 9.
    pub fn digit(&mut self, d: u32, label_count: usize) {
        let class = if d == 0 { 9 } else { d - 1 };
        self.choose_class(class, label_count);
    }

    /// Rectangle being drawn with RMB, as (min, max) clamped to the image.
    pub fn creating_rect(&self) -> Option<(Pos2, Pos2)> {
        drawn_rect(self.drag)
    }

    pub fn is_dragging(&self) -> bool {
        self.drag != Drag::None
    }

    pub fn press_secondary(&mut self, p: Pos2) {
        if self.drag == Drag::None {
            self.drag = Drag::Creating {
                start: p,
                current: p,
            };
        }
    }

    pub fn drag_secondary(&mut self, p: Pos2) {
        if let Drag::Creating { current, .. } = &mut self.drag {
            *current = p;
        }
    }

    /// Finish RMB creation. `min_size` is the minimum accepted size in normalized units.
    pub fn release_secondary(&mut self, min_size: Vec2) {
        let Some((a, b)) = self.creating_rect() else {
            return;
        };
        self.drag = Drag::None;
        if b.x - a.x < min_size.x || b.y - a.y < min_size.y {
            return;
        }
        self.boxes.push(BBox {
            class: self.pending_class.take().unwrap_or(0),
            x0: a.x,
            y0: a.y,
            x1: b.x,
            y1: b.y,
        });
        self.dirty = true;
    }

    /// Index of the smallest box containing `p`.
    pub fn hit_test(&self, p: Pos2) -> Option<usize> {
        self.boxes
            .iter()
            .enumerate()
            .filter(|(_, b)| b.contains(p))
            .min_by(|a, b| a.1.area().total_cmp(&b.1.area()))
            .map(|(i, _)| i)
    }

    /// Handle of the selected box within `tol` (normalized, per axis) of `p`.
    pub fn handle_at(&self, p: Pos2, tol: Vec2) -> Option<Handle> {
        Handle::near(&self.boxes[self.selected?], p, tol)
    }

    pub fn press_primary(&mut self, p: Pos2, handle_tol: Vec2) {
        if self.drag != Drag::None {
            return;
        }
        if let Some(handle) = self.handle_at(p, handle_tol) {
            let idx = self.selected.unwrap();
            self.drag = Drag::Resizing {
                idx,
                handle,
                orig: self.boxes[idx],
            };
            return;
        }
        match self.hit_test(p) {
            Some(idx) => {
                self.selected = Some(idx);
                self.drag = Drag::Moving {
                    idx,
                    grab: p - self.boxes[idx].min(),
                };
            }
            None => self.selected = None,
        }
    }

    pub fn drag_primary(&mut self, p: Pos2) {
        match self.drag {
            Drag::Moving { idx, grab } => {
                let b = self.boxes[idx];
                let r = b.rect();
                let min = moved_min(p, grab, r.size());
                if min != r.min {
                    self.boxes[idx] = BBox::from_rect(b.class, Rect::from_min_size(min, r.size()));
                    self.dirty = true;
                }
            }
            Drag::Resizing { idx, handle, orig } => {
                let b = resize(orig, handle, p, self.pixel);
                if self.boxes[idx] != b {
                    self.boxes[idx] = b;
                    self.dirty = true;
                }
            }
            Drag::None | Drag::Creating { .. } => {}
        }
    }

    pub fn release_primary(&mut self) {
        if matches!(self.drag, Drag::Moving { .. } | Drag::Resizing { .. }) {
            self.drag = Drag::None;
        }
    }

    pub fn delete_selected(&mut self) {
        if let Some(i) = self.selected.take() {
            self.boxes.remove(i);
            self.drag = Drag::None;
            self.dirty = true;
        }
    }

    pub fn deselect(&mut self) {
        self.selected = None;
    }
}

/// Crop rectangle editing (crop tool). The crop is the part of the image that gets exported.
#[derive(Debug)]
pub struct CropEditor {
    /// Kept part of the image in normalized coordinates; `None` = whole image.
    pub rect: Option<Rect>,
    /// Crop tool selected: pointer input edits the crop instead of boxes.
    pub active: bool,
    /// `rect` changed since it was last persisted.
    pub dirty: bool,
    drag: Drag,
    pixel: Vec2,
}

impl CropEditor {
    pub fn new(rect: Option<Rect>, img_w: u32, img_h: u32) -> Self {
        Self {
            rect,
            active: false,
            dirty: false,
            drag: Drag::None,
            pixel: vec2(1.0 / img_w.max(1) as f32, 1.0 / img_h.max(1) as f32),
        }
    }

    pub fn set_active(&mut self, active: bool) {
        self.active = active;
        self.drag = Drag::None;
    }

    pub fn is_dragging(&self) -> bool {
        self.drag != Drag::None
    }

    /// Crop to display: the rectangle being drawn, else the current crop.
    pub fn display_rect(&self) -> Option<Rect> {
        drawn_rect(self.drag)
            .map(|(a, b)| Rect::from_min_max(a, b))
            .or(self.rect)
    }

    /// Handle of the current crop within `tol` of `p`.
    pub fn handle_at(&self, p: Pos2, tol: Vec2) -> Option<Handle> {
        Handle::near(&BBox::from_rect(0, self.rect?), p, tol)
    }

    pub fn contains(&self, p: Pos2) -> bool {
        self.rect.is_some_and(|r| r.contains(p))
    }

    /// Grab a handle (resize), the inside (move), or start drawing a new crop elsewhere.
    pub fn press(&mut self, p: Pos2, handle_tol: Vec2) {
        if self.drag != Drag::None {
            return;
        }
        self.drag = if let (Some(handle), Some(r)) = (self.handle_at(p, handle_tol), self.rect) {
            Drag::Resizing {
                idx: 0,
                handle,
                orig: BBox::from_rect(0, r),
            }
        } else if let Some(r) = self.rect.filter(|r| r.contains(p)) {
            Drag::Moving {
                idx: 0,
                grab: p - r.min,
            }
        } else {
            Drag::Creating {
                start: p,
                current: p,
            }
        };
    }

    pub fn drag_to(&mut self, p: Pos2) {
        let new = match &mut self.drag {
            Drag::None => return,
            Drag::Creating { current, .. } => {
                *current = p;
                return;
            }
            Drag::Moving { grab, .. } => {
                let Some(r) = self.rect else { return };
                Rect::from_min_size(moved_min(p, *grab, r.size()), r.size())
            }
            Drag::Resizing { handle, orig, .. } => resize(*orig, *handle, p, self.pixel).rect(),
        };
        if self.rect != Some(new) {
            self.rect = Some(new);
            self.dirty = true;
        }
    }

    /// Finish the drag. A drawn crop smaller than `min_size` is ignored;
    /// a crop covering the whole image is the same as no crop.
    pub fn release(&mut self, min_size: Vec2) {
        if let Some((a, b)) = drawn_rect(self.drag)
            && b.x - a.x >= min_size.x
            && b.y - a.y >= min_size.y
        {
            self.rect = Some(Rect::from_min_max(a, b));
            self.dirty = true;
        }
        self.drag = Drag::None;
        let half = self.pixel * 0.5;
        if let Some(r) = self.rect
            && r.min.x <= half.x
            && r.min.y <= half.y
            && r.max.x >= 1.0 - half.x
            && r.max.y >= 1.0 - half.y
        {
            self.rect = None;
            self.dirty = true;
        }
    }

    pub fn clear(&mut self) {
        self.drag = Drag::None;
        if self.rect.take().is_some() {
            self.dirty = true;
        }
    }
}

/// Crop of a photo, or of a video over time, as intervals of frames.
/// Each key is the first frame of an interval and maps to that interval's crop
/// (`None` = whole image); an interval lasts until the next key. Frames before the first
/// key are not cropped. Photos only use frame 0.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CropTrack {
    keys: BTreeMap<u32, Option<Rect>>,
}

impl CropTrack {
    pub fn from_keys(keys: impl IntoIterator<Item = (u32, Option<Rect>)>) -> Self {
        let mut t = Self {
            keys: keys.into_iter().collect(),
        };
        t.normalize();
        t
    }

    pub fn keys(&self) -> impl Iterator<Item = (u32, Option<Rect>)> + '_ {
        self.keys.iter().map(|(k, r)| (*k, *r))
    }

    /// No frame is cropped.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn at(&self, frame: u32) -> Option<Rect> {
        self.keys.range(..=frame).next_back().and_then(|(_, r)| *r)
    }

    /// First frame of the interval containing `frame`, and first frame of the next interval.
    pub fn interval(&self, frame: u32) -> (u32, Option<u32>) {
        let start = self.keys.range(..=frame).next_back().map_or(0, |(k, _)| *k);
        let end = self
            .keys
            .range(frame.saturating_add(1)..)
            .next()
            .map(|(k, _)| *k);
        (start, end)
    }

    /// Cropped intervals as `(first frame, first frame after it)`; `None` = to the end.
    pub fn cropped_intervals(&self) -> Vec<(u32, Option<u32>)> {
        let mut out = Vec::new();
        let mut it = self.keys.iter().peekable();
        while let Some((k, r)) = it.next() {
            if r.is_some() {
                out.push((*k, it.peek().map(|(n, _)| **n)));
            }
        }
        out
    }

    /// Store the crop edited at `frame`. A crop drawn where there was none starts at `frame`;
    /// otherwise the whole interval containing `frame` gets the new crop (or loses it).
    pub fn set(&mut self, frame: u32, rect: Option<Rect>) {
        let key = if self.at(frame).is_none() && rect.is_some() {
            frame
        } else {
            self.interval(frame).0
        };
        self.keys.insert(key, rect);
        self.normalize();
    }

    /// Start a new interval at `frame` with the same crop, so later edits there
    /// leave the earlier frames alone.
    pub fn split(&mut self, frame: u32) {
        if self.at(frame).is_some() {
            self.keys.insert(frame, self.at(frame));
        }
    }

    /// End the crop of the interval containing `frame` after that frame.
    pub fn end_after(&mut self, frame: u32) {
        let next = frame.saturating_add(1);
        if self.at(frame).is_some() && self.interval(frame).1 != Some(next) {
            self.keys.insert(next, None);
        }
    }

    /// One crop for every frame.
    pub fn set_whole(&mut self, rect: Option<Rect>) {
        self.keys.clear();
        self.keys.insert(0, rect);
        self.normalize();
    }

    /// The intervals of a video of `frames` frames after the `removed` ones (sorted,
    /// disjoint) are cut out: every remaining frame keeps its crop.
    pub fn without(&self, removed: &[Range<u32>], frames: u32) -> Self {
        let mut out = Self::default();
        let (mut from, mut gone) = (0, 0);
        let end = std::iter::once(frames..frames);
        for r in removed.iter().cloned().chain(end) {
            if from < r.start {
                let first = from - gone;
                if self.keys.contains_key(&from) || self.at(from) != out.at(first) {
                    out.keys.insert(first, self.at(from));
                }
                for (k, rect) in self.keys.range(from + 1..r.start) {
                    out.keys.insert(k - gone, *rect);
                }
            }
            gone += r.end - r.start;
            from = r.end;
        }
        out.normalize();
        out
    }

    /// Drop keys that change nothing: uncropped intervals following uncropped frames.
    /// Equal neighboring crops stay separate intervals (made by `split`).
    fn normalize(&mut self) {
        let mut prev_cropped = false;
        self.keys.retain(|_, r| {
            let keep = r.is_some() || prev_cropped;
            prev_cropped = r.is_some();
            keep
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOL: Vec2 = vec2(0.01, 0.01);
    const MIN: Vec2 = vec2(0.01, 0.01);

    fn bx(class: u32, x0: f32, y0: f32, x1: f32, y1: f32) -> BBox {
        BBox {
            class,
            x0,
            y0,
            x1,
            y1,
        }
    }

    fn create(e: &mut BoxEditor, a: Pos2, b: Pos2) {
        e.press_secondary(a);
        e.drag_secondary(b);
        e.release_secondary(MIN);
    }

    #[test]
    fn create_uses_pending_class_once() {
        let mut e = BoxEditor::new(vec![], 100, 100);
        e.digit(2, 3);
        assert_eq!(e.pending_class, Some(1));
        create(&mut e, pos2(0.1, 0.1), pos2(0.3, 0.4));
        create(&mut e, pos2(0.5, 0.5), pos2(0.6, 0.6));
        assert_eq!(e.boxes.len(), 2);
        assert_eq!(e.boxes[0], bx(1, 0.1, 0.1, 0.3, 0.4));
        assert_eq!(e.boxes[1].class, 0);
        assert_eq!(e.pending_class, None);
        assert_eq!(e.selected, None);
        assert!(e.dirty);
    }

    #[test]
    fn create_normalizes_and_clamps() {
        let mut e = BoxEditor::new(vec![], 100, 100);
        create(&mut e, pos2(1.2, 0.5), pos2(0.5, -0.3));
        assert_eq!(e.boxes, vec![bx(0, 0.5, 0.0, 1.0, 0.5)]);
    }

    #[test]
    fn too_small_box_ignored_and_pending_kept() {
        let mut e = BoxEditor::new(vec![], 100, 100);
        e.digit(3, 3);
        create(&mut e, pos2(0.1, 0.1), pos2(0.105, 0.5));
        assert!(e.boxes.is_empty());
        assert_eq!(e.pending_class, Some(2));
        assert!(!e.dirty);
    }

    #[test]
    fn hit_test_picks_smallest_nested() {
        let mut e = BoxEditor::new(
            vec![bx(0, 0.0, 0.0, 1.0, 1.0), bx(1, 0.4, 0.4, 0.6, 0.6)],
            100,
            100,
        );
        e.press_primary(pos2(0.5, 0.5), TOL);
        assert_eq!(e.selected, Some(1));
        e.release_primary();
        e.press_primary(pos2(0.1, 0.1), TOL);
        assert_eq!(e.selected, Some(0));
    }

    #[test]
    fn click_empty_space_deselects() {
        let mut e = BoxEditor::new(vec![bx(0, 0.4, 0.4, 0.6, 0.6)], 100, 100);
        e.press_primary(pos2(0.5, 0.5), TOL);
        e.release_primary();
        assert_eq!(e.selected, Some(0));
        e.press_primary(pos2(0.9, 0.9), TOL);
        assert_eq!(e.selected, None);
    }

    #[test]
    fn move_clamps_at_borders() {
        let mut e = BoxEditor::new(vec![bx(0, 0.4, 0.4, 0.6, 0.6)], 100, 100);
        e.press_primary(pos2(0.5, 0.5), TOL);
        e.drag_primary(pos2(0.2, 0.55));
        let b = e.boxes[0];
        assert!((b.x0 - 0.1).abs() < 1e-6 && (b.y0 - 0.45).abs() < 1e-6);
        e.drag_primary(pos2(-5.0, 5.0));
        let b = e.boxes[0];
        assert_eq!((b.x0, b.y1), (0.0, 1.0));
        assert!((b.x1 - 0.2).abs() < 1e-6 && (b.y0 - 0.8).abs() < 1e-6);
        assert!(e.dirty);
        e.release_primary();
        assert!(!e.is_dragging());
    }

    #[test]
    fn resize_past_opposite_edge_normalizes() {
        let mut e = BoxEditor::new(vec![bx(0, 0.4, 0.4, 0.6, 0.6)], 100, 100);
        e.press_primary(pos2(0.5, 0.5), TOL);
        e.release_primary();
        // grab the E handle and drag it past the W edge
        e.press_primary(pos2(0.6, 0.5), TOL);
        e.drag_primary(pos2(0.2, 0.9));
        let b = e.boxes[0];
        assert!((b.x0 - 0.2).abs() < 1e-6 && (b.x1 - 0.4).abs() < 1e-6);
        assert!((b.y0 - 0.4).abs() < 1e-6 && (b.y1 - 0.6).abs() < 1e-6);
        // SE corner collapsed onto NW corner keeps one image pixel
        e.release_primary();
        e.press_primary(pos2(0.4, 0.6), TOL);
        e.drag_primary(pos2(0.2, 0.4));
        let b = e.boxes[0];
        assert!((b.x1 - b.x0 - 0.01).abs() < 1e-6 && (b.y1 - b.y0 - 0.01).abs() < 1e-6);
    }

    #[test]
    fn digit_with_selection_reassigns_class() {
        let mut e = BoxEditor::new(vec![bx(0, 0.4, 0.4, 0.6, 0.6)], 100, 100);
        e.press_primary(pos2(0.5, 0.5), TOL);
        e.release_primary();
        e.digit(2, 2);
        assert_eq!(e.boxes[0].class, 1);
        assert_eq!(e.pending_class, None);
        assert!(e.dirty);
    }

    #[test]
    fn digit_zero_is_class_nine_and_out_of_range_ignored() {
        let mut e = BoxEditor::new(vec![], 100, 100);
        e.digit(0, 10);
        assert_eq!(e.pending_class, Some(9));
        let mut e = BoxEditor::new(vec![], 100, 100);
        e.digit(0, 9);
        e.digit(4, 3);
        assert_eq!(e.pending_class, None);
    }

    fn crop_drag(c: &mut CropEditor, a: Pos2, b: Pos2) {
        c.press(a, TOL);
        c.drag_to(b);
        c.release(MIN);
    }

    fn approx(r: Rect, x0: f32, y0: f32, x1: f32, y1: f32) -> bool {
        [r.min.x - x0, r.min.y - y0, r.max.x - x1, r.max.y - y1]
            .iter()
            .all(|d| d.abs() < 1e-6)
    }

    #[test]
    fn crop_draw_move_resize_clear() {
        let mut c = CropEditor::new(None, 100, 100);
        // drawing from bottom-right to top-left, past the image border
        crop_drag(&mut c, pos2(0.5, 1.2), pos2(0.1, 0.2));
        assert!(approx(c.rect.unwrap(), 0.1, 0.2, 0.5, 1.0));
        assert!(c.dirty);
        // moving keeps the size and stays inside the image
        crop_drag(&mut c, pos2(0.3, 0.5), pos2(0.9, 0.5));
        assert!(approx(c.rect.unwrap(), 0.6, 0.2, 1.0, 1.0));
        // resizing by the W edge
        crop_drag(&mut c, pos2(0.6, 0.6), pos2(0.5, 0.6));
        assert!(approx(c.rect.unwrap(), 0.5, 0.2, 1.0, 1.0));
        // a press outside the crop draws a new one; too small ones are ignored
        crop_drag(&mut c, pos2(0.1, 0.1), pos2(0.105, 0.3));
        assert!(approx(c.rect.unwrap(), 0.5, 0.2, 1.0, 1.0));
        c.dirty = false;
        c.clear();
        assert_eq!(c.rect, None);
        assert!(c.dirty);
    }

    #[test]
    fn crop_covering_whole_image_is_no_crop() {
        let mut c = CropEditor::new(None, 100, 100);
        crop_drag(&mut c, pos2(-0.1, -0.1), pos2(1.1, 1.1));
        assert_eq!(c.rect, None);
        let mut c = CropEditor::new(
            Some(Rect::from_min_max(pos2(0.0, 0.0), pos2(0.5, 1.0))),
            100,
            100,
        );
        crop_drag(&mut c, pos2(0.5, 0.5), pos2(1.0, 0.5));
        assert_eq!(c.rect, None);
        assert!(c.dirty);
    }

    fn rect(x0: f32, x1: f32) -> Rect {
        Rect::from_min_max(pos2(x0, 0.0), pos2(x1, 1.0))
    }

    #[test]
    fn crop_track_intervals() {
        let (a, b) = (rect(0.0, 0.5), rect(0.5, 1.0));
        let mut t = CropTrack::default();
        assert!(t.is_empty());
        // drawn at frame 100: cropped from there to the end
        t.set(100, Some(a));
        assert_eq!((t.at(99), t.at(100), t.at(5000)), (None, Some(a), Some(a)));
        // ends after frame 400
        t.end_after(400);
        assert_eq!((t.at(400), t.at(401)), (Some(a), None));
        assert_eq!(t.cropped_intervals(), vec![(100, Some(401))]);
        // editing inside the interval changes all of it, nothing else
        t.set(250, Some(b));
        assert_eq!(
            (t.at(99), t.at(100), t.at(400), t.at(401)),
            (None, Some(b), Some(b), None)
        );
        // split at 300, then edit the second part only
        t.split(300);
        t.set(350, Some(a));
        assert_eq!((t.at(299), t.at(300)), (Some(b), Some(a)));
        assert_eq!(
            t.cropped_intervals(),
            vec![(100, Some(300)), (300, Some(401))]
        );
        // clearing an interval merges it into the uncropped neighbors
        t.set(120, None);
        assert_eq!(t.cropped_intervals(), vec![(300, Some(401))]);
        t.set(300, None);
        assert!(t.is_empty());
        // splitting or ending where nothing is cropped does nothing
        t.split(10);
        t.end_after(10);
        assert!(t.is_empty());
        t.set_whole(Some(a));
        assert_eq!((t.at(0), t.at(u32::MAX)), (Some(a), Some(a)));
        t.set_whole(None);
        assert!(t.is_empty());
    }

    #[test]
    fn delete_and_escape() {
        let mut e = BoxEditor::new(
            vec![bx(0, 0.1, 0.1, 0.2, 0.2), bx(1, 0.4, 0.4, 0.6, 0.6)],
            100,
            100,
        );
        e.press_primary(pos2(0.5, 0.5), TOL);
        e.release_primary();
        e.deselect();
        assert_eq!(e.selected, None);
        e.delete_selected();
        assert_eq!(e.boxes.len(), 2);
        e.press_primary(pos2(0.5, 0.5), TOL);
        e.release_primary();
        e.delete_selected();
        assert_eq!(e.boxes, vec![bx(0, 0.1, 0.1, 0.2, 0.2)]);
        assert_eq!(e.selected, None);
        assert!(e.dirty);
    }
}
