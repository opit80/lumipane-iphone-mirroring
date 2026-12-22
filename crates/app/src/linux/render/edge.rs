//! Cached CPU rim around an opaque Vulkan window. No video pixels, GPU readback,
//! per-frame X requests, or extra video submissions. Owner events move/hide the
//! click-through transient independently of the present loop.
use super::Body;
use crate::linux::{layered::Layered, platform};
use anyhow::{Context, Result, ensure};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xproto::{
            ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt, CreateWindowAux,
            EventMask, MapState, Rectangle, WindowClass,
        },
    },
};

struct Placement {
    window: Layered,
    size: (u32, u32),
    ready: bool,
    mapped: bool,
    origin: Option<(i32, i32)>,
}
pub(super) struct Edge {
    state: Arc<Mutex<Placement>>,
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
    owner: isize,
    wake: u32,
}
impl Edge {
    pub(super) fn new(owner: isize) -> Result<Self> {
        let (conn, screen) = x11rb::connect(None)?;
        let atom = conn
            .intern_atom(false, format!("_NET_WM_CM_S{screen}").as_bytes())?
            .reply()?
            .atom;
        ensure!(
            conn.get_selection_owner(atom)?.reply()?.owner != 0,
            "ARGB edges require an X11 compositor"
        );
        conn.change_window_attributes(
            owner as u32,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
        )?
        .check()?;
        let window = Layered::new(owner, |_| {})?;
        window.set_input_region(Some(&[]))?;
        let mapped =
            conn.get_window_attributes(owner as u32)?.reply()?.map_state == MapState::VIEWABLE;
        let state = Arc::new(Mutex::new(Placement {
            window,
            size: (1, 1),
            ready: false,
            mapped,
            origin: None,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_state = state.clone();
        let thread_stop = stop.clone();
        // Watch the frame too: reparenting WMs can move the frame without a real
        // ConfigureNotify on the client (synthetic ICCCM events also work).
        let watch_parent = || -> Result<()> {
            let tree = conn.query_tree(owner as u32)?.reply()?;
            if tree.parent != tree.root {
                conn.change_window_attributes(
                    tree.parent,
                    &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY),
                )?
                .check()?;
            }
            conn.flush()?;
            Ok(())
        };
        watch_parent()?;
        let wake = conn.generate_id()?;
        conn.create_window(
            0,
            wake,
            conn.setup().roots[screen].root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new(),
        )?
        .check()?;
        let worker = std::thread::Builder::new()
            .name("phone-edge-x11".into())
            .spawn(move || {
                let result = || -> Result<()> {
                    while !thread_stop.load(Ordering::Acquire) {
                        let mut moved = false;
                        let mut next = Some(conn.wait_for_event()?);
                        while let Some(event) = next {
                            if thread_stop.load(Ordering::Acquire) {
                                return Ok(());
                            }
                            match event {
                                Event::ConfigureNotify(_) => moved = true,
                                Event::ReparentNotify(_) => {
                                    let tree = conn.query_tree(owner as u32)?.reply()?;
                                    if tree.parent != tree.root {
                                        conn.change_window_attributes(
                                            tree.parent,
                                            &ChangeWindowAttributesAux::new()
                                                .event_mask(EventMask::STRUCTURE_NOTIFY),
                                        )?
                                        .check()?;
                                    }
                                    moved = true;
                                }
                                Event::MapNotify(e) if e.window == owner as u32 => {
                                    thread_state.lock().unwrap().mapped = true;
                                    moved = true;
                                }
                                Event::UnmapNotify(e) if e.window == owner as u32 => {
                                    let mut s = thread_state.lock().unwrap();
                                    s.mapped = false;
                                    s.window.hide()?;
                                }
                                Event::DestroyNotify(e) if e.window == owner as u32 => {
                                    return Ok(());
                                }
                                _ => {}
                            }
                            next = conn.poll_for_event()?;
                        }
                        if moved {
                            let root = conn.get_geometry(owner as u32)?.reply()?.root;
                            let p = conn
                                .translate_coordinates(owner as u32, root, 0, 0)?
                                .reply()?;
                            let mut s = thread_state.lock().unwrap();
                            place(&mut s, (p.dst_x as i32, p.dst_y as i32))?;
                        }
                    }
                    Ok(())
                };
                if let Err(e) = result() {
                    tracing::warn!("ARGB edge tracking: {e:#}");
                }
                let _ = thread_state.lock().unwrap().window.hide();
            })?;
        Ok(Self {
            state,
            stop,
            worker: Some(worker),
            owner,
            wake,
        })
    }
    pub(super) fn update(&self, body: Body, size: (u32, u32)) -> Result<Vec<Rectangle>> {
        let start = std::time::Instant::now();
        let (pixmap, core) = rasterize(body, size)?;
        let rim_shape = visible_strips(&pixmap);
        let r = platform::client_screen_rect(self.owner).context("edge owner position")?;
        let mut s = self.state.lock().unwrap();
        s.size = size;
        s.ready = false;
        s.origin = None;
        place(&mut s, (r.left, r.top))?;
        s.window.present(&pixmap)?;
        // Bound only the nonzero-alpha strips. Shape does not quantize their
        // ARGB coverage, and KWin need not blend a transparent video-sized quad.
        platform::set_shape(s.window.xid(), &rim_shape)?;
        s.ready = true;
        place(&mut s, (r.left, r.top))?;
        tracing::debug!(
            "ARGB edge geometry: {}x{}, {} bytes/upload, {:.2} ms CPU+X11 (not per-frame)",
            size.0,
            size.1,
            pixmap.data().len(),
            start.elapsed().as_secs_f64() * 1000.0
        );
        Ok(core)
    }
    pub(super) fn hide(&self) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        s.ready = false;
        s.window.hide()
    }
}

fn visible_strips(pixmap: &tiny_skia::Pixmap) -> Vec<Rectangle> {
    let width = pixmap.width() as usize;
    let mut strips = Vec::new();
    for (y, row) in pixmap.data().chunks(width * 4).enumerate() {
        let mut start = None;
        for x in 0..=width {
            if x < width && row[x * 4 + 3] > 0 {
                start.get_or_insert(x);
            } else if let Some(first) = start.take() {
                strips.push(Rectangle {
                    x: first as i16,
                    y: y as i16,
                    width: (x - first) as u16,
                    height: 1,
                });
            }
        }
    }
    strips
}
fn place(s: &mut Placement, origin: (i32, i32)) -> Result<()> {
    if s.origin != Some(origin) {
        s.window.set_rect(origin.0, origin.1, s.size.0, s.size.1)?;
        s.origin = Some(origin);
    }
    if s.ready && s.mapped {
        s.window.show()?;
    }
    Ok(())
}
impl Drop for Edge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // A private, unmapped InputOnly window wakes wait_for_event without
        // polling, video-thread waits, or injecting events into the owner.
        if let Ok((conn, _)) = platform::x11() {
            let event = ClientMessageEvent::new(32, self.wake, 0u32, [0u32; 5]);
            if let Ok(cookie) = conn.send_event(false, self.wake, EventMask::NO_EVENT, event) {
                let _ = cookie.check();
            }
            let _ = conn.flush();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Partition at *fully opaque* coverage. A center-threshold Shape would leave
/// an opaque dark fringe under half-transparent rim pixels. The two windows
/// have disjoint pixel ownership, including the side buttons.
pub(super) fn rasterize(b: Body, size: (u32, u32)) -> Result<(tiny_skia::Pixmap, Vec<Rectangle>)> {
    ensure!(
        size.0 <= i16::MAX as u32 && size.1 <= i16::MAX as u32,
        "edge dimensions exceed X11 range"
    );
    ensure!(b.to_mm[0][3] > 0.0, "invalid phone pixel scale");
    let mut pixmap = tiny_skia::Pixmap::new(size.0, size.1).context("edge pixmap")?;
    let mut core = Vec::new();
    for y in 0..size.1 {
        let mut first = None;
        for x in 0..size.0 {
            let q = b
                .to_mm
                .map(|r| r[0] * (x as f32 + 0.5) + r[1] * (y as f32 + 0.5) + r[2]);
            if opaque(&b, q) {
                first.get_or_insert(x);
            } else {
                // A button's rounded shoulder can leave a fractional-coverage
                // pixel between two opaque runs. Never bridge that gap.
                if let Some(start) = first.take() {
                    core.push(Rectangle {
                        x: start as i16,
                        y: y as i16,
                        width: (x - start) as u16,
                        height: 1,
                    });
                }
                let rgba = pixel(&b, q);
                let offset = ((y * size.0 + x) * 4) as usize;
                for (dst, v) in pixmap.data_mut()[offset..offset + 4].iter_mut().zip(rgba) {
                    *dst = (v.clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
        }
        if let Some(x) = first {
            core.push(Rectangle {
                x: x as i16,
                y: y as i16,
                width: (size.0 - x) as u16,
                height: 1,
            });
        }
    }
    Ok((pixmap, core))
}
fn distance(q: [f32; 2], r: [f32; 4], radius: f32) -> f32 {
    // Same bounded phone-space f32 arithmetic as WGSL. hypot() adds general
    // overflow/underflow handling and a libm call to every pixel unnecessarily.
    let x = (q[0] - r[0] - r[2] * 0.5).abs() - (r[2] * 0.5 - radius);
    let y = (q[1] - r[1] - r[3] * 0.5).abs() - (r[3] * 0.5 - radius);
    let a = x.max(0.0);
    let b = y.max(0.0);
    (a * a + b * b).sqrt() + x.max(y).min(0.0) - radius
}
fn key_rect(b: &Body, k: [f32; 4]) -> [f32; 4] {
    [
        if k[0] > 0.0 { b.body[0] - 1.0 } else { -k[3] },
        k[1],
        k[3] + 1.0,
        k[2],
    ]
}
fn opaque(b: &Body, q: [f32; 2]) -> bool {
    let inset = -0.5 * b.to_mm[0][3];
    distance(q, [0.0, 0.0, b.body[0], b.body[1]], b.body[2]) <= inset
        || b.keys
            .iter()
            .filter(|k| k[0] != 0.0)
            .any(|&k| distance(q, key_rect(b, k), (k[3] * 0.9).min(k[2] * 0.5)) <= inset)
}
fn sat(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}
fn smooth(a: f32, b: f32, v: f32) -> f32 {
    let t = sat((v - a) / (b - a));
    t * t * (3.0 - 2.0 * t)
}
fn mix(a: f32, b: f32, t: f32) -> f32 {
    a * (1.0 - t) + b * t
}
fn norm(v: [f32; 3]) -> [f32; 3] {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.map(|x| x / n)
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a.into_iter().zip(b).map(|(x, y)| x * y).sum()
}
fn normal(q: [f32; 2], r: [f32; 4], radius: f32) -> [f32; 2] {
    let q = [q[0] - r[0] - r[2] * 0.5, q[1] - r[1] - r[3] * 0.5];
    let d = [
        q[0].abs() - (r[2] * 0.5 - radius),
        q[1].abs() - (r[3] * 0.5 - radius),
    ];
    let n = if d[0] > 0.0 && d[1] > 0.0 {
        let len = d[0].hypot(d[1]);
        [d[0] / len, d[1] / len]
    } else if d[0] > d[1] {
        [1.0, 0.0]
    } else {
        [0.0, 1.0]
    };
    [
        n[0] * if q[0] >= 0.0 { 1.0 } else { -1.0 },
        n[1] * if q[1] >= 0.0 { 1.0 } else { -1.0 },
    ]
}
fn metal(b: &Body, base: [f32; 3], n: [f32; 3], surface: f32) -> [f32; 3] {
    let l = norm([b.light[0] * 0.8, b.light[1] * 0.8, 0.6]);
    let h = norm([l[0], l[1], l[2] + 1.0]);
    let diff = sat(dot(n, l));
    let nh = sat(dot(n, h));
    if surface > 1.5 {
        return std::array::from_fn(|i| {
            base[i] * (0.45 + 0.5 * diff) + 0.28 * nh.powf(16.0) * mix(1.0, base[i], 0.4)
        });
    }
    if surface > 0.5 {
        let env = 0.3
            + 0.7
                * smooth(
                    -0.2,
                    0.8,
                    2.0 * n[2] * (n[0] * b.light[0] + n[1] * b.light[1]),
                );
        return base.map(|v| v * (0.15 + 0.75 * env) + 0.08 * env + 0.7 * nh.powf(70.0));
    }
    std::array::from_fn(|i| {
        base[i] * (0.5 + 0.45 * diff) + 0.22 * nh.powf(10.0) * mix(1.0, base[i], 0.5)
    })
}
/// Only called outside the opaque body/key core: no video or home-button work.
/// Equations and premultiplied source-over order match render.wgsl::phone.
fn pixel(b: &Body, q: [f32; 2]) -> [f32; 4] {
    let bounds = [0.0, 0.0, b.body[0], b.body[1]];
    let px = b.to_mm[0][3];
    let d = distance(q, bounds, b.body[2]);
    let drop = distance(
        [q[0] - b.light[2] * 0.35, q[1] - b.light[3] * 0.35],
        bounds,
        b.body[2],
    );
    let mut alpha =
        sat(0.55 * (1.0 - smooth(-0.5, 1.1, drop)) + 0.25 * (1.0 - smooth(0.0, 0.3, d)));
    let mut col = [0.0; 3];
    if d > -1.0 && (q[0] < 0.5 || q[0] > b.body[0] - 0.5) {
        for k in b.keys.iter().copied().filter(|k| k[0] != 0.0) {
            let r = key_rect(b, k);
            let kr = (k[3] * 0.9).min(k[2] * 0.5);
            let dk = distance(q, r, kr);
            let cover = sat(0.5 - dk / px);
            if cover <= 0.0 {
                continue;
            }
            let tilt = mix(1.5, 0.35, sat(-dk / k[3]));
            let n = normal(q, r, kr);
            let base = if k[0].abs() > 1.5 {
                [0.10, 0.10, 0.11]
            } else {
                [b.tint[0] * 0.94, b.tint[1] * 0.94, b.tint[2] * 0.94]
            };
            let kc = metal(
                b,
                base,
                [n[0] * tilt.sin(), n[1] * tilt.sin(), tilt.cos()],
                if k[0].abs() > 1.5 { 1.0 } else { b.style[1] },
            );
            let rise = if k[0] > 0.0 { q[0] - b.body[0] } else { -q[0] };
            let factor = mix(0.55, 1.0, sat(rise / (k[3] * 0.4).max(px)));
            col = std::array::from_fn(|i| mix(col[i], kc[i] * factor, cover));
            alpha = cover + alpha * (1.0 - cover);
        }
    }
    let cover = sat(0.5 - d / px);
    if cover > 0.0 {
        let band = b.body[3];
        let n = normal(q, bounds, b.body[2]);
        let mut face = if -d < band {
            let t = sat(-d / band);
            let tilt = if b.style[2] > 0.5 {
                mix(1.4, 0.06, sat(t / 0.4))
            } else {
                mix(1.5, 0.3, t)
            };
            let mut face = metal(
                b,
                [b.tint[0], b.tint[1], b.tint[2]],
                [n[0] * tilt.sin(), n[1] * tilt.sin(), tilt.cos()],
                b.style[1],
            );
            if b.style[1] > 1.5 {
                let h = ((-d / px * 1.5).floor() * 12.9898).sin() * 43_758.547;
                face = face.map(|v| v * (1.0 + 0.06 * (h - h.floor() - 0.5)));
            }
            face
        } else {
            let edge =
                (1.0 - smooth(0.0, 0.45, -d - band)) * sat(n[0] * b.light[0] + n[1] * b.light[1]);
            let sheen = 0.014
                * sat(((q[0] / b.body[0] - 0.5) * b.light[0]
                    + (q[1] / b.body[1] - 0.5) * b.light[1])
                    * 1.4
                    + 0.35);
            [0.012, 0.012, 0.014].map(|v| v + 0.09 * edge * edge + sheen)
        };
        face = face.map(|v| v * mix(1.0, 0.3, sat(1.0 - (-d - band).abs() / px.max(0.08))));
        col = std::array::from_fn(|i| mix(col[i], face[i], cover));
        alpha = cover + alpha * (1.0 - cover);
    }
    // Clamp *before* quantization: bright metal highlights can exceed alpha.
    [
        col[0].min(alpha),
        col[1].min(alpha),
        col[2].min(alpha),
        alpha,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) fn body() -> Body {
        Body {
            to_mm: [[1.0, 0.0, -22.25, 1.0], [0.0, 1.0, -12.25, 0.0]],
            body: [20.0, 40.0, 4.0, 1.0],
            screen: [3.0, 4.0, 14.0, 32.0],
            style: [3.0, 1.0, 1.0, 0.0],
            tint: [0.6, 0.5, 0.4, 1.0],
            light: [-0.33, -0.94, 0.0, 1.0],
            keys: [
                [1.0, 15.0, 10.0, 2.0],
                [-1.0, 10.0, 5.0, 1.0],
                [0.0; 4],
                [0.0; 4],
                [0.0; 4],
                [0.0; 4],
            ],
        }
    }
    #[test]
    fn rim_and_opaque_core_partition_rotated_phone_and_keys() {
        let mut body = body();
        for transform in [
            body.to_mm,
            [[0.0, 1.0, -12.25, 1.0], [-1.0, 0.0, 42.25, 0.0]],
            [[-1.0, 0.0, 42.25, 1.0], [0.0, -1.0, 52.25, 0.0]],
            [[0.0, -1.0, 52.25, 1.0], [1.0, 0.0, -22.25, 0.0]],
        ] {
            body.to_mm = transform;
            let (rim, core) = rasterize(body, (64, 64)).unwrap();
            let strips = visible_strips(&rim);
            let mut partial = 0;
            let mut shadow = 0;
            for y in 0..64 {
                for x in 0..64 {
                    let q = body
                        .to_mm
                        .map(|r| r[0] * (x as f32 + 0.5) + r[1] * (y as f32 + 0.5) + r[2]);
                    let in_core = core
                        .iter()
                        .any(|r| r.y == y && x >= r.x && x < r.x + r.width as i16);
                    let offset = (y as usize * 64 + x as usize) * 4;
                    let rgba = &rim.data()[offset..offset + 4];
                    let in_strip = strips
                        .iter()
                        .any(|r| r.y == y && x >= r.x && x < r.x + r.width as i16);
                    assert_eq!(
                        in_strip,
                        rgba[3] != 0,
                        "strip shape preserves every fractional alpha pixel"
                    );
                    if in_core {
                        assert_eq!(rgba, [0, 0, 0, 0], "ring must never darken opaque video");
                        assert!(opaque(&body, q));
                        assert_eq!(
                            pixel(&body, q)[3],
                            1.0,
                            "Shape only includes fully covered pixels"
                        );
                    } else {
                        assert!(!opaque(&body, q), "no holes between core and rim");
                        assert!(
                            rgba[..3].iter().all(|c| *c <= rgba[3]),
                            "valid premultiplied color"
                        );
                        partial += usize::from(rgba[3] > 0 && rgba[3] < 255);
                        shadow += usize::from(rgba[3] > 0 && rgba[..3] == [0, 0, 0]);
                    }
                }
            }
            assert!(partial > 30, "fractional outer coverage survives");
            assert!(shadow > 5, "soft shadow survives");
        }
    }
    #[test]
    #[ignore = "CPU rim timing at real window size; run --release --ignored --nocapture"]
    fn benchmark_cached_argb_rim() {
        let mut b = body();
        b.to_mm = [[0.04, 0.0, -4.0, 0.04], [0.0, 0.04, -4.0, 0.0]];
        let mut samples = Vec::new();
        for _ in 0..12 {
            let start = std::time::Instant::now();
            let (pixmap, core) = rasterize(b, (700, 1200)).unwrap();
            std::hint::black_box((pixmap, core));
            samples.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        samples.sort_by(f64::total_cmp);
        eprintln!(
            "CPU rim 700x1200: p50={:.3} p95={:.3} ms/geometry change; upload={} bytes/change, 0 bytes/steady video frame",
            samples[6],
            samples[11],
            700 * 1200 * 4
        );
    }
    #[test]
    #[ignore = "requires real X11 compositor/WM; verifies ARGB readback, owner move/hide/show and click-through"]
    fn x11_cached_edge_tracks_owner() -> Result<()> {
        use x11rb::protocol::{shape, xproto::*};
        let (conn, screen) = x11rb::connect(None)?;
        let root = conn.setup().roots[screen].root;
        let owner = conn.generate_id()?;
        conn.create_window(
            0,
            owner,
            root,
            100,
            120,
            64,
            64,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().background_pixel(0),
        )?
        .check()?;
        conn.map_window(owner)?.check()?;
        conn.flush()?;
        let until = |condition: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !condition() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "X11 edge condition timed out"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let mapped = |id| {
            conn.get_window_attributes(id)
                .unwrap()
                .reply()
                .unwrap()
                .map_state
                == MapState::VIEWABLE
        };
        until(&|| mapped(owner));
        let edge = Edge::new(owner as isize)?;
        let b = body();
        let core = edge.update(b, (64, 64))?;
        platform::set_shape(owner as isize, &core)?;
        let id = edge.state.lock().unwrap().window.xid() as u32;
        until(&|| mapped(id));
        assert_eq!(conn.get_geometry(id)?.reply()?.depth, 32);
        assert!(
            shape::get_rectangles(&conn, id, shape::SK::INPUT)?
                .reply()?
                .rectangles
                .is_empty()
        );
        let (pixmap, _) = rasterize(b, (64, 64))?;
        let at = pixmap
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .position(|p| p[3] > 0 && p[3] < 255 && p[..3] == [0, 0, 0])
            .unwrap();
        let bytes = conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                id,
                (at % 64) as i16,
                (at / 64) as i16,
                1,
                1,
                u32::MAX,
            )?
            .reply()?
            .data;
        let alpha = if conn.setup().image_byte_order == ImageOrder::LSB_FIRST {
            bytes[3]
        } else {
            bytes[0]
        };
        assert_eq!(
            alpha,
            pixmap.data()[at * 4 + 3],
            "real ARGB backing preserves shadow alpha"
        );
        let position = |id| {
            let p = conn
                .translate_coordinates(id, root, 0, 0)
                .unwrap()
                .reply()
                .unwrap();
            (p.dst_x, p.dst_y)
        };
        until(&|| position(id) == position(owner));
        conn.configure_window(owner, &ConfigureWindowAux::new().x(210).y(230))?
            .check()?;
        conn.flush()?;
        until(&|| position(id) == position(owner));
        conn.unmap_window(owner)?.check()?;
        conn.flush()?;
        until(&|| !mapped(id));
        conn.map_window(owner)?.check()?;
        conn.flush()?;
        until(&|| mapped(id));
        let start = std::time::Instant::now();
        drop(edge);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(1),
            "event thread must wake and join on drop"
        );
        conn.destroy_window(owner)?.check()?;
        Ok(())
    }
}
