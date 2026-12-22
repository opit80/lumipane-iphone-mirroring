//! Image-space edits, independent of the window and its DPI.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point { pub x: f32, pub y: f32 }

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area { pub left: f32, pub top: f32, pub right: f32, pub bottom: f32 }

impl Area {
    pub fn full(w: u32, h: u32) -> Self { Self { left: 0.0, top: 0.0, right: w as f32, bottom: h as f32 } }

    pub fn between(a: Point, b: Point, w: u32, h: u32) -> Self {
        let left = a.x.min(b.x).floor().clamp(0.0, w.saturating_sub(1) as f32);
        let top = a.y.min(b.y).floor().clamp(0.0, h.saturating_sub(1) as f32);
        Self { left, top, right: a.x.max(b.x).ceil().clamp(left + 1.0, w as f32),
            bottom: a.y.max(b.y).ceil().clamp(top + 1.0, h as f32) }
    }

    pub fn contains(self, p: Point) -> bool {
        p.x >= self.left && p.x <= self.right && p.y >= self.top && p.y <= self.bottom
    }
}

#[derive(Clone, Copy, Debug)]
pub struct View { pub scale: f32, pub x: f32, pub y: f32 }

impl View {
    pub fn fit(w: u32, h: u32, bounds: Area) -> Self {
        let scale = ((bounds.right - bounds.left).max(1.0) / w as f32)
            .min((bounds.bottom - bounds.top).max(1.0) / h as f32).min(1.0);
        Self { scale, x: bounds.left + (bounds.right - bounds.left - w as f32 * scale) / 2.0,
            y: bounds.top + (bounds.bottom - bounds.top - h as f32 * scale) / 2.0 }
    }
    pub fn screen(self, p: Point) -> Point { Point { x: self.x + p.x * self.scale, y: self.y + p.y * self.scale } }
    pub fn image(self, p: Point, w: u32, h: u32) -> Point {
        Point { x: ((p.x - self.x) / self.scale).clamp(0.0, w as f32), y: ((p.y - self.y) / self.scale).clamp(0.0, h as f32) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tool { Crop, Pen, Line, Arrow, Box, Highlight }

pub const TOOLS: [(Tool, &str); 6] = [(Tool::Crop, "1 Crop"), (Tool::Pen, "2 Pen"), (Tool::Line, "3 Line"),
    (Tool::Arrow, "4 Arrow"), (Tool::Box, "5 Box"), (Tool::Highlight, "6 Highlight")];
pub const COLORS: [[u8; 3]; 6] = [[247, 77, 91], [255, 205, 61], [70, 211, 142], [87, 157, 255], [244, 244, 248], [35, 36, 43]];
pub const WIDTHS: [f32; 4] = [2.0, 4.0, 8.0, 14.0];

#[derive(Clone, Debug, PartialEq)]
pub struct Stroke { pub tool: Tool, pub points: Vec<Point>, pub color: [u8; 3], pub width: f32 }

/// The two wings, measured backwards from the tip. Short arrows stay bounded.
pub fn arrow_head(start: Point, tip: Point, width: f32) -> Option<[Point; 2]> {
    let (dx, dy) = (tip.x - start.x, tip.y - start.y);
    let len = dx.hypot(dy);
    if len < 0.01 { return None; }
    let head = (width * 4.0).max(12.0).min(len * 0.65);
    let (ux, uy) = (dx / len, dy / len);
    Some([Point { x: tip.x - ux * head - uy * head * 0.5, y: tip.y - uy * head + ux * head * 0.5 },
        Point { x: tip.x - ux * head + uy * head * 0.5, y: tip.y - uy * head - ux * head * 0.5 }])
}

#[derive(Clone, Debug, PartialEq)]
pub struct Edit { pub crop: Area, pub strokes: Vec<Stroke> }

pub struct History { pub current: Edit, undo: Vec<Edit>, redo: Vec<Edit> }

impl History {
    pub fn new(w: u32, h: u32) -> Self { Self { current: Edit { crop: Area::full(w, h), strokes: Vec::new() }, undo: Vec::new(), redo: Vec::new() } }
    pub fn commit(&mut self, edit: Edit) -> bool {
        if self.current == edit { return false; }
        self.undo.push(std::mem::replace(&mut self.current, edit));
        // Bound vector history, never duplicate full-resolution images.
        if self.undo.len() > 100 { self.undo.remove(0); }
        self.redo.clear();
        true
    }
    pub fn undo(&mut self) -> bool {
        let Some(edit) = self.undo.pop() else { return false; };
        self.redo.push(std::mem::replace(&mut self.current, edit)); true
    }
    pub fn redo(&mut self) -> bool {
        let Some(edit) = self.redo.pop() else { return false; };
        self.undo.push(std::mem::replace(&mut self.current, edit)); true
    }
    pub fn can_undo(&self) -> bool { !self.undo.is_empty() }
    pub fn can_redo(&self) -> bool { !self.redo.is_empty() }
}

/// Opposite corner / edge for resizing. Interior drags start a new selection.
pub fn crop_anchor(crop: Area, p: Point, tolerance: f32) -> Option<(Point, bool, bool)> {
    let l = (p.x - crop.left).abs() <= tolerance;
    let r = (p.x - crop.right).abs() <= tolerance;
    let t = (p.y - crop.top).abs() <= tolerance;
    let b = (p.y - crop.bottom).abs() <= tolerance;
    if !(l || r || t || b) || p.x < crop.left - tolerance || p.x > crop.right + tolerance
        || p.y < crop.top - tolerance || p.y > crop.bottom + tolerance { return None; }
    Some((Point { x: if l { crop.right } else { crop.left }, y: if t { crop.bottom } else { crop.top } }, l || r, t || b))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fit_and_round_trip_across_dpi_and_portrait_landscape() {
        for (w, h) in [(1179, 2556), (2556, 1179)] {
            for dpi in [1.0, 1.5, 2.0] {
                let v = View::fit(w, h, Area { left: 12.0 * dpi, top: 110.0 * dpi, right: 950.0 * dpi, bottom: 850.0 * dpi });
                let p = Point { x: 638.25, y: 873.5 };
                let q = v.image(v.screen(p), w, h);
                assert!((p.x - q.x).abs() < 0.001 && (p.y - q.y).abs() < 0.001);
                assert!(v.screen(Point { x: w as f32, y: h as f32 }).y <= 850.0 * dpi + 0.01);
                assert_eq!(v.image(Point { x: -100.0, y: -100.0 }, w, h), Point::default());
            }
        }
    }
    #[test]
    fn crop_normalizes_clamps_and_preserves_one_pixel() {
        assert_eq!(Area::between(Point { x: 120.4, y: 44.2 }, Point { x: -4.0, y: 2.5 }, 100, 80),
            Area { left: 0.0, top: 2.0, right: 100.0, bottom: 45.0 });
        assert_eq!(Area::between(Point { x: 100.0, y: 80.0 }, Point { x: 100.0, y: 80.0 }, 100, 80),
            Area { left: 99.0, top: 79.0, right: 100.0, bottom: 80.0 });
    }
    #[test]
    fn resize_edges_and_corners() {
        let c = Area::full(100, 200);
        assert_eq!(crop_anchor(c, Point { x: 0.0, y: 80.0 }, 2.0), Some((Point { x: 100.0, y: 0.0 }, true, false)));
        assert_eq!(crop_anchor(c, Point { x: 100.0, y: 200.0 }, 2.0), Some((Point::default(), true, true)));
        assert!(crop_anchor(c, Point { x: 50.0, y: 80.0 }, 2.0).is_none());
    }
    #[test]
    fn arrow_wings_are_symmetric_and_zero_length_is_safe() {
        let start = Point::default(); let tip = Point { x: 100.0, y: 0.0 };
        let [a, b] = arrow_head(start, tip, 4.0).unwrap();
        assert_eq!(a.x, b.x); assert_eq!(a.y, -b.y); assert!(a.x < tip.x && a.x > start.x);
        assert!(arrow_head(start, start, 4.0).is_none());
        let [a, _] = arrow_head(start, Point { x: 0.0, y: 2.0 }, 14.0).unwrap();
        assert!(a.y > 0.0 && a.y < 2.0);
    }
    #[test]
    fn undo_redo_and_new_branch() {
        let mut h = History::new(100, 200); let original = h.current.clone();
        let mut changed = original.clone(); changed.crop.right = 50.0;
        assert!(h.commit(changed.clone())); assert!(h.undo()); assert_eq!(h.current, original);
        assert!(h.redo()); assert_eq!(h.current, changed); assert!(!h.redo());
        assert!(h.undo()); changed.crop.right = 60.0; assert!(h.commit(changed)); assert!(!h.redo());
        assert!(!h.commit(h.current.clone()));
    }
}
