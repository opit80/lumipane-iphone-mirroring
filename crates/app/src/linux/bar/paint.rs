//! Bar body, macOS window buttons, grouped line icons and the optional device
//! status. Icons are round-cap strokes on a 20-unit grid, one unit per logical
//! px, so every silhouette shares one optical size and stroke weight.

use cosmic_text::{Align, Weight};
use input::geom::Rect;
use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, Path, PathBuilder,
    Point, SpreadMode, Stroke, Transform,
};

use super::{
    BarState, BarStatus, Canvas, Control, Toolbar,
    text::{Format, STATUS_FAMILY, Text},
};
use crate::layout::PHONE_CONTROLS;

const WHITE: [u8; 4] = [255, 255, 255, 255];
const BODY: [u8; 4] = [40, 40, 42, 255];
const ICON: [u8; 4] = [255, 255, 255, 214];
const ICON_HOVER: [u8; 4] = [255, 255, 255, 250];
const HOVER: [u8; 4] = [255, 255, 255, 28];
const SEPARATOR: [u8; 4] = [255, 255, 255, 36];
const RED: [u8; 4] = [255, 69, 58, 255];
const BLUE: [u8; 4] = [10, 132, 255, 255];
const PRIMARY: [u8; 4] = [255, 255, 255, 224];
const SECONDARY: [u8; 4] = [255, 255, 255, 140];
/// Logical px: icon box (20 grid units), stroke, hover corner radius.
const ICON_SIZE: f64 = 20.0;
const ICON_STROKE: f64 = 1.5;
const HOVER_RADIUS: f64 = 7.0;

pub(super) fn draw(
    canvas: &mut Canvas,
    text: &mut Text,
    toolbar: &Toolbar,
    scale: f64,
    state: &BarState,
) {
    canvas.clear();
    // Paint only the requested bar, never spare backing-store pixels. Keeping
    // this independent of the allocation prevents a grey tail after resizing.
    let w = toolbar.bar.w.min(canvas.pixmap.width() as f64);
    // A free-standing pill above the phone: every corner rounded alike.
    let h = toolbar.bar.h.min(canvas.pixmap.height() as f64);
    rounded(
        canvas,
        Rect {
            x: 0.0,
            y: 0.0,
            w,
            h,
        },
        12.0 * scale,
        BODY,
    );

    lights(canvas, toolbar, scale, state);

    for &(control, rect) in &toolbar.icons {
        let hovered = state.hover == Some(control);
        if hovered {
            rounded(canvas, rect, HOVER_RADIUS * scale, HOVER);
        }
        let color = if hovered { ICON_HOVER } else { ICON };
        icon(
            canvas,
            glyph(control, state),
            center(rect),
            scale,
            ICON_STROKE * scale,
            color,
        );
    }
    if let (Some(phone), Some(capture)) = (
        toolbar.icons.get(PHONE_CONTROLS - 1),
        toolbar.icons.get(PHONE_CONTROLS),
    ) {
        let width = scale.round().max(1.0);
        let x = ((capture.1.x + capture.1.w + phone.1.x) / 2.0 - width / 2.0).round();
        let height = (16.0 * scale).round();
        canvas.rect(
            Rect {
                x,
                y: (toolbar.bar.y + (toolbar.bar.h - height) / 2.0).round(),
                w: width,
                h: height,
            },
            0.0,
            SEPARATOR,
        );
    }

    if let (Some(rect), Some(label)) = (toolbar.shelf, &state.shelf) {
        let alpha = if state.hover == Some(Control::Shelf) {
            255
        } else {
            224
        };
        rounded(
            canvas,
            rect,
            rect.h / 2.0,
            [BLUE[0], BLUE[1], BLUE[2], alpha],
        );
        let glyph = if state.shelf_media {
            Glyph::Photo
        } else {
            Glyph::Document
        };
        let image = Rect {
            x: rect.x + 7.0 * scale,
            y: rect.y,
            w: 16.0 * scale,
            h: rect.h,
        };
        icon(
            canvas,
            glyph,
            center(image),
            0.75 * scale,
            1.25 * scale,
            WHITE,
        );
        let label_rect = Rect {
            x: image.x + image.w + 4.0 * scale,
            y: rect.y,
            w: rect.x + rect.w - (image.x + image.w + 4.0 * scale) - 10.0 * scale,
            h: rect.h,
        };
        text.label(canvas, label, label_rect, 12.0 * scale, WHITE, false);
    } else if let Some(status) = &state.status {
        draw_status(canvas, text, toolbar, scale, status);
    }
}

/// macOS window buttons: fill, a darker hairline ring, a faint top sheen and,
/// while any of them is hovered, vector ×, − and full-screen arrows.
fn lights(canvas: &mut Canvas, toolbar: &Toolbar, scale: f64, state: &BarState) {
    let lights_hovered = state
        .hover
        .is_some_and(|c| matches!(c, Control::Close | Control::Minimize | Control::Zoom));
    for &(control, cx, cy, radius) in &toolbar.lights {
        // (fill, ring, glyph) as on macOS.
        let (color, ring, ink) = match control {
            Control::Close => ([255, 95, 87, 255], [224, 68, 62, 255], [77, 0, 0, 200]),
            Control::Minimize => ([254, 188, 46, 255], [222, 161, 35, 255], [153, 87, 0, 200]),
            _ => ([40, 200, 64, 255], [26, 171, 41, 255], [0, 101, 0, 200]),
        };
        let (x, y, r) = (cx as f32, cy as f32, radius as f32);
        let mut circle = PathBuilder::new();
        circle.push_circle(x, y, r);
        let circle = circle.finish();
        fill(canvas, circle.clone(), color, Transform::identity());
        if let (Some(path), Some(shader)) = (
            &circle,
            LinearGradient::new(
                Point::from_xy(x, y - r),
                Point::from_xy(x, y),
                vec![
                    GradientStop::new(0.0, Color::from_rgba8(255, 255, 255, 46)),
                    GradientStop::new(1.0, Color::from_rgba8(255, 255, 255, 0)),
                ],
                SpreadMode::Pad,
                Transform::identity(),
            ),
        ) {
            let sheen = Paint {
                shader,
                ..Paint::default()
            };
            canvas
                .pixmap
                .fill_path(path, &sheen, FillRule::Winding, Transform::identity(), None);
        }
        let line = (0.5 * scale).max(1.0) as f32;
        let mut edge = PathBuilder::new();
        edge.push_circle(x, y, r - line / 2.0);
        if let Some(path) = edge.finish() {
            canvas.pixmap.stroke_path(
                &path,
                &paint(ring),
                &Stroke {
                    width: line,
                    ..Stroke::default()
                },
                Transform::identity(),
                None,
            );
        }
        if lights_hovered {
            light_glyph(canvas, control, x, y, scale as f32, ink);
        }
    }
}

/// Glyphs in logical px around the light's centre, for a 12 px light.
fn light_glyph(canvas: &mut Canvas, control: Control, x: f32, y: f32, s: f32, ink: [u8; 4]) {
    let at = |dx: f32, dy: f32| (x + dx * s, y + dy * s);
    let mut p = PathBuilder::new();
    match control {
        Control::Close => {
            let d = 2.6;
            for (a, b) in [((-d, -d), (d, d)), ((d, -d), (-d, d))] {
                let (ax, ay) = at(a.0, a.1);
                let (bx, by) = at(b.0, b.1);
                p.move_to(ax, ay);
                p.line_to(bx, by);
            }
        }
        Control::Minimize => {
            let (ax, ay) = at(-3.25, 0.0);
            let (bx, by) = at(3.25, 0.0);
            p.move_to(ax, ay);
            p.line_to(bx, by);
        }
        _ => {
            // Two right triangles in opposite corners, as in full-screen.
            let mut arrows = PathBuilder::new();
            for k in [-1.0, 1.0] {
                let points = [at(-2.6 * k, -2.6 * k), at(0.7 * k, -2.6 * k), at(-2.6 * k, 0.7 * k)];
                arrows.move_to(points[0].0, points[0].1);
                arrows.line_to(points[1].0, points[1].1);
                arrows.line_to(points[2].0, points[2].1);
                arrows.close();
            }
            fill(canvas, arrows.finish(), ink, Transform::identity());
            return;
        }
    }
    if let Some(path) = p.finish() {
        canvas.pixmap.stroke_path(
            &path,
            &paint(ink),
            &Stroke {
                width: 1.25 * s,
                line_cap: LineCap::Round,
                ..Stroke::default()
            },
            Transform::identity(),
            None,
        );
    }
}

fn center(r: Rect) -> (f64, f64) {
    (r.x + r.w / 2.0, r.y + r.h / 2.0)
}

/// One element of the status line, with its advance in physical px.
enum Item {
    Name(String),
    Transport(bool),
    Label(&'static str),
    Battery(u8),
    Percent(String),
    Gap,
    Space,
}

/// The device line, centered in the free middle between the window buttons
/// and the icons. When space is tight the transport word goes first, then the
/// name is elided, then the battery and transport glyph go, or nothing is
/// drawn.
fn draw_status(
    canvas: &mut Canvas,
    text: &mut Text,
    toolbar: &Toolbar,
    scale: f64,
    status: &BarStatus,
) {
    let (light, lx, _, lr) = toolbar.lights[2];
    debug_assert_eq!(light, Control::Zoom);
    let left = lx + lr + 18.0 * scale;
    let right = toolbar
        .icons
        .last()
        .map_or(toolbar.bar.x + toolbar.bar.w, |i| i.1.x)
        - 18.0 * scale;
    let room = right - left;
    if room <= 0.0 {
        return;
    }
    let name_size = 13.0 * scale;
    let detail_size = 12.0 * scale;
    let width = |text: &mut Text, item: &Item| match item {
        Item::Name(name) => text.measure(name, name_size, Weight::SEMIBOLD),
        Item::Transport(_) => 14.0 * scale,
        Item::Label(label) => text.measure(label, detail_size, Weight::MEDIUM),
        Item::Battery(_) => 23.0 * scale,
        Item::Percent(p) => text.measure(p, detail_size, Weight::MEDIUM),
        Item::Gap => 14.0 * scale,
        Item::Space => 5.0 * scale,
    };
    let transport = [
        Item::Gap,
        Item::Transport(status.wifi),
        Item::Space,
        Item::Label(if status.wifi { "Wi-Fi" } else { "USB" }),
    ];
    let battery = status.battery.map(|level| {
        let level = level.min(100);
        [
            Item::Gap,
            Item::Battery(level),
            Item::Space,
            Item::Percent(format!("{level}%")),
        ]
    });
    let battery = battery.as_ref().map_or(&[][..], |b| &b[..]);
    let options: [Vec<&Item>; 3] = [
        transport.iter().chain(battery).collect(),
        transport[..2].iter().chain(battery).collect(),
        Vec::new(),
    ];
    // Whole name with all detail, then without the transport word; after that
    // the name is elided while it stays readable, losing detail last.
    let name_width = text.measure(&status.name, name_size, Weight::SEMIBOLD);
    let mut chosen = None;
    for (detail, shortest) in [
        (&options[0], None),
        (&options[1], None),
        (&options[1], Some(96.0)),
        (&options[2], Some(36.0)),
    ] {
        let rest: f64 = detail.iter().map(|i| width(text, i)).sum();
        let name = match shortest {
            None if name_width + rest <= room => Some(status.name.clone()),
            Some(shortest) if room - rest >= shortest * scale => text
                .elide(&status.name, name_size, Weight::SEMIBOLD, room - rest)
                .map(|e| e.0),
            _ => None,
        };
        if let Some(name) = name {
            chosen = Some((Item::Name(name), detail.clone()));
            break;
        }
    }
    let Some((name, detail)) = chosen else {
        return;
    };
    let items: Vec<&Item> = std::iter::once(&name).chain(detail).collect();
    let widths: Vec<f64> = items.iter().map(|i| width(text, i)).collect();
    let total: f64 = widths.iter().sum();
    let bar = toolbar.bar;
    let mut x = (left + (room - total) / 2.0).round();
    let cy = bar.y + bar.h / 2.0;
    for (item, w) in items.into_iter().zip(widths) {
        let line = |size: f64, weight: Weight| Format {
            size: size as f32,
            family: STATUS_FAMILY,
            weight,
            align: Align::Left,
            center_y: true,
            wrap: false,
            line_height: None,
        };
        let rect = Rect {
            x,
            y: bar.y,
            w: w + 2.0 * scale,
            h: bar.h,
        };
        match item {
            Item::Name(name) => {
                text.formatted(canvas, name, rect, line(name_size, Weight::SEMIBOLD), PRIMARY)
            }
            Item::Label(label) => text.formatted(
                canvas,
                label,
                rect,
                line(detail_size, Weight::MEDIUM),
                SECONDARY,
            ),
            Item::Percent(p) => {
                text.formatted(canvas, p, rect, line(detail_size, Weight::MEDIUM), SECONDARY)
            }
            Item::Transport(wifi) => icon(
                canvas,
                if *wifi { Glyph::Wifi } else { Glyph::Connect },
                (x + w / 2.0, cy),
                0.7 * scale,
                1.3 * scale,
                SECONDARY,
            ),
            Item::Battery(level) => battery_glyph(canvas, x, cy, scale, *level),
            Item::Gap | Item::Space => {}
        }
        x += w;
    }
}

/// A 21x10 logical px battery outline with a fill for the level and a nub.
fn battery_glyph(canvas: &mut Canvas, x: f64, cy: f64, scale: f64, level: u8) {
    let (w, h) = (21.0 * scale, 10.0 * scale);
    let y = (cy - h / 2.0).round();
    let line = scale.max(1.0);
    let outline = Rect {
        x: x + line / 2.0,
        y: y + line / 2.0,
        w: w - line,
        h: h - line,
    };
    if let Some(path) = rounded_path(outline, 3.0 * scale) {
        canvas.pixmap.stroke_path(
            &path,
            &paint([255, 255, 255, 120]),
            &Stroke {
                width: line as f32,
                ..Stroke::default()
            },
            Transform::identity(),
            None,
        );
    }
    let inset = 2.0 * scale;
    let full = w - 2.0 * inset;
    let fill_w = (full * level as f64 / 100.0).max(if level > 0 { 1.5 * scale } else { 0.0 });
    let color = if level <= 20 {
        RED
    } else {
        [255, 255, 255, 200]
    };
    rounded(
        canvas,
        Rect {
            x: x + inset,
            y: y + inset,
            w: fill_w,
            h: h - 2.0 * inset,
        },
        1.5 * scale,
        color,
    );
    rounded(
        canvas,
        Rect {
            x: x + w + 0.75 * scale,
            y: cy - 2.0 * scale,
            w: 1.5 * scale,
            h: 4.0 * scale,
        },
        0.75 * scale,
        [255, 255, 255, 120],
    );
}

/// Cubic circular corners match D2D's rounded rectangle rather than quadratic
/// approximations. The lower half is squared off separately for the bar body.
pub(crate) fn rounded(canvas: &mut Canvas, r: Rect, radius: f64, color: [u8; 4]) {
    fill(
        canvas,
        rounded_path(r, radius),
        color,
        Transform::identity(),
    );
}

pub(crate) fn rounded_path(r: Rect, radius: f64) -> Option<Path> {
    if r.w <= 0.0 || r.h <= 0.0 {
        return None;
    }
    let mut p = PathBuilder::new();
    round_rect(
        &mut p,
        r.x as f32,
        r.y as f32,
        r.w as f32,
        r.h as f32,
        radius.max(0.0) as f32,
    );
    p.finish()
}

fn round_rect(p: &mut PathBuilder, x: f32, y: f32, w: f32, h: f32, radius: f32) {
    let rad = radius.min(w / 2.0).min(h / 2.0);
    let k = rad * 0.552_284_8;
    p.move_to(x + rad, y);
    p.line_to(x + w - rad, y);
    p.cubic_to(x + w - rad + k, y, x + w, y + rad - k, x + w, y + rad);
    p.line_to(x + w, y + h - rad);
    p.cubic_to(
        x + w,
        y + h - rad + k,
        x + w - rad + k,
        y + h,
        x + w - rad,
        y + h,
    );
    p.line_to(x + rad, y + h);
    p.cubic_to(x + rad - k, y + h, x, y + h - rad + k, x, y + h - rad);
    p.line_to(x, y + rad);
    p.cubic_to(x, y + rad - k, x + rad - k, y, x + rad, y);
    p.close();
}

/// A circular arc in degrees, clockwise on screen from +x. It continues the
/// current contour, or starts one when `start`.
#[allow(clippy::too_many_arguments)] // centre, radius, sweep and contour mode.
fn arc(p: &mut PathBuilder, cx: f32, cy: f32, r: f32, from: f32, to: f32, start: bool) {
    let point = |a: f32| (cx + r * a.cos(), cy + r * a.sin());
    let (from, to) = (from.to_radians(), to.to_radians());
    let segments = ((to - from).abs() / std::f32::consts::FRAC_PI_2).ceil().max(1.0) as usize;
    let step = (to - from) / segments as f32;
    let k = 4.0 / 3.0 * (step / 4.0).tan() * r;
    let (x, y) = point(from);
    if start {
        p.move_to(x, y);
    } else {
        p.line_to(x, y);
    }
    for i in 0..segments {
        let a0 = from + step * i as f32;
        let a1 = a0 + step;
        let (x0, y0) = point(a0);
        let (x1, y1) = point(a1);
        p.cubic_to(
            x0 - k * a0.sin(),
            y0 + k * a0.cos(),
            x1 + k * a1.sin(),
            y1 - k * a1.cos(),
            x1,
            y1,
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Glyph {
    Home,
    Switcher,
    Rotate,
    Power,
    Connect,
    Display,
    Screenshot,
    Record,
    Stop,
    Volume,
    Mute,
    Photo,
    Document,
    Wifi,
}

pub(super) fn glyph(control: Control, state: &BarState) -> Glyph {
    match control {
        Control::Home => Glyph::Home,
        Control::AppSwitcher => Glyph::Switcher,
        Control::Power if state.disconnected => Glyph::Connect,
        Control::Power => Glyph::Power,
        Control::Display => Glyph::Display,
        Control::Screenshot => Glyph::Screenshot,
        Control::Record if state.recording => Glyph::Stop,
        Control::Record => Glyph::Record,
        Control::Sound if state.muted == Some(true) => Glyph::Mute,
        Control::Sound => Glyph::Volume,
        _ => Glyph::Rotate,
    }
}

fn fill(canvas: &mut Canvas, path: Option<Path>, color: [u8; 4], transform: Transform) {
    if let Some(path) = path {
        canvas
            .pixmap
            .fill_path(&path, &paint(color), FillRule::Winding, transform, None);
    }
}

fn paint(color: [u8; 4]) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(color[0], color[1], color[2], color[3]);
    paint
}

fn lines(path: &mut PathBuilder, points: &[(f32, f32)]) {
    let Some(&(x, y)) = points.first() else {
        return;
    };
    path.move_to(x, y);
    for &(x, y) in &points[1..] {
        path.line_to(x, y);
    }
}

fn speaker(p: &mut PathBuilder) {
    p.move_to(6.25, 7.5);
    p.line_to(10.0, 4.25);
    p.line_to(10.0, 15.75);
    p.line_to(6.25, 12.5);
    p.line_to(3.5, 12.5);
    p.quad_to(2.25, 12.5, 2.25, 11.25);
    p.line_to(2.25, 8.75);
    p.quad_to(2.25, 7.5, 3.5, 7.5);
    p.close();
}

/// Draw `glyph` centred on `at`. `unit` is physical px per grid unit and
/// `stroke` the physical stroke width.
fn icon(canvas: &mut Canvas, glyph: Glyph, at: (f64, f64), unit: f64, stroke: f64, color: [u8; 4]) {
    let half = ICON_SIZE / 2.0 * unit;
    let u = unit as f32;
    let transform = Transform::from_row(u, 0.0, 0.0, u, (at.0 - half) as f32, (at.1 - half) as f32);
    let mut p = PathBuilder::new();
    let mut solid = PathBuilder::new();
    let mut fill_color = color;
    match glyph {
        Glyph::Home => {
            lines(&mut p, &[(2.5, 9.75), (10.0, 3.25), (17.5, 9.75)]);
            p.move_to(4.75, 8.0);
            p.line_to(4.75, 15.25);
            p.quad_to(4.75, 16.75, 6.25, 16.75);
            p.line_to(8.25, 16.75);
            p.line_to(8.25, 12.75);
            p.quad_to(8.25, 12.0, 9.0, 12.0);
            p.line_to(11.0, 12.0);
            p.quad_to(11.75, 12.0, 11.75, 12.75);
            p.line_to(11.75, 16.75);
            p.line_to(13.75, 16.75);
            p.quad_to(15.25, 16.75, 15.25, 15.25);
            p.line_to(15.25, 8.0);
        }
        Glyph::Switcher => {
            round_rect(&mut p, 2.75, 7.25, 10.0, 10.0, 2.25);
            p.move_to(7.25, 5.0);
            p.quad_to(7.25, 2.75, 9.5, 2.75);
            p.line_to(15.0, 2.75);
            p.quad_to(17.25, 2.75, 17.25, 5.0);
            p.line_to(17.25, 10.5);
            p.quad_to(17.25, 12.75, 15.0, 12.75);
        }
        Glyph::Rotate => {
            round_rect(&mut p, 2.5, 7.0, 8.0, 10.5, 1.75);
            arc(&mut p, 10.0, 10.25, 6.25, -115.0, 0.0, true);
            lines(&mut p, &[(14.0, 8.5), (16.25, 10.75), (18.5, 8.5)]);
        }
        Glyph::Power => {
            arc(&mut p, 10.0, 10.5, 6.75, -52.0, 232.0, true);
            lines(&mut p, &[(10.0, 2.75), (10.0, 9.25)]);
        }
        Glyph::Connect => {
            lines(&mut p, &[(7.75, 2.75), (7.75, 6.25)]);
            lines(&mut p, &[(12.25, 2.75), (12.25, 6.25)]);
            p.move_to(4.75, 6.5);
            p.line_to(15.25, 6.5);
            p.line_to(15.25, 9.0);
            p.quad_to(15.25, 13.25, 11.0, 13.25);
            p.line_to(9.0, 13.25);
            p.quad_to(4.75, 13.25, 4.75, 9.0);
            p.close();
            lines(&mut p, &[(10.0, 13.25), (10.0, 17.25)]);
        }
        Glyph::Display => {
            round_rect(&mut p, 2.25, 3.25, 15.5, 10.5, 2.0);
            lines(&mut p, &[(10.0, 13.75), (10.0, 16.75)]);
            lines(&mut p, &[(6.5, 16.75), (13.5, 16.75)]);
        }
        Glyph::Screenshot => {
            p.move_to(2.25, 8.25);
            p.quad_to(2.25, 5.75, 4.75, 5.75);
            p.line_to(6.25, 5.75);
            p.line_to(7.5, 3.75);
            p.line_to(12.5, 3.75);
            p.line_to(13.75, 5.75);
            p.line_to(15.25, 5.75);
            p.quad_to(17.75, 5.75, 17.75, 8.25);
            p.line_to(17.75, 13.75);
            p.quad_to(17.75, 16.25, 15.25, 16.25);
            p.line_to(4.75, 16.25);
            p.quad_to(2.25, 16.25, 2.25, 13.75);
            p.close();
            p.push_circle(10.0, 10.75, 3.0);
        }
        Glyph::Record => {
            p.push_circle(10.0, 10.0, 7.5);
            solid.push_circle(10.0, 10.0, 3.75);
        }
        Glyph::Stop => {
            solid.push_circle(10.0, 10.0, 8.25);
            fill_color = RED;
        }
        Glyph::Volume => {
            speaker(&mut p);
            arc(&mut p, 10.5, 10.0, 3.5, -50.0, 50.0, true);
            arc(&mut p, 10.5, 10.0, 7.0, -55.0, 55.0, true);
        }
        Glyph::Mute => {
            speaker(&mut p);
            lines(&mut p, &[(13.25, 7.5), (18.25, 12.5)]);
            lines(&mut p, &[(18.25, 7.5), (13.25, 12.5)]);
        }
        Glyph::Photo => {
            round_rect(&mut p, 2.25, 3.75, 15.5, 12.5, 2.5);
            lines(
                &mut p,
                &[(2.5, 14.75), (7.0, 10.25), (11.0, 14.25), (13.25, 12.0), (17.5, 16.0)],
            );
            solid.push_circle(13.25, 7.75, 1.6);
        }
        Glyph::Document => {
            p.move_to(11.25, 2.75);
            p.line_to(6.25, 2.75);
            p.quad_to(4.25, 2.75, 4.25, 4.75);
            p.line_to(4.25, 15.25);
            p.quad_to(4.25, 17.25, 6.25, 17.25);
            p.line_to(13.75, 17.25);
            p.quad_to(15.75, 17.25, 15.75, 15.25);
            p.line_to(15.75, 7.25);
            p.close();
            p.move_to(11.25, 2.75);
            p.line_to(11.25, 6.25);
            p.quad_to(11.25, 7.25, 12.25, 7.25);
            p.line_to(15.75, 7.25);
        }
        Glyph::Wifi => {
            arc(&mut p, 10.0, 14.25, 5.0, -135.0, -45.0, true);
            arc(&mut p, 10.0, 14.25, 9.5, -135.0, -45.0, true);
            solid.push_circle(10.0, 14.25, 1.75);
        }
    }
    if let Some(path) = p.finish() {
        canvas.pixmap.stroke_path(
            &path,
            &paint(color),
            &Stroke {
                width: (stroke / unit) as f32,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Stroke::default()
            },
            transform,
            None,
        );
    }
    fill(canvas, solid.finish(), fill_color, transform);
    if glyph == Glyph::Stop {
        let mut square = PathBuilder::new();
        round_rect(&mut square, 7.25, 7.25, 5.5, 5.5, 1.25);
        fill(canvas, square.finish(), WHITE, transform);
    }
}
