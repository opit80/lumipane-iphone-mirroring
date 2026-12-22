//! Latest-frame Vulkan presentation; no decoded-frame queue.
use crate::{
    layout,
    metrics::{FrameRecord, Metrics, Quality, QualityMeter, TapResult},
    models::{self, Key, Margin, Profile, Surface},
    render::{Body, Renderer, Scene},
    state::{Indicator, Shared, View},
    ui::{Ui, UiFrame},
};
use input::geom::Rect;
use std::{
    collections::VecDeque,
    sync::{Arc, atomic::Ordering::Relaxed, mpsc},
};
use video::{D3dLock, FrameSlot, VideoFrame};
#[path = "present/timing.rs"]
mod timing;
const MIN_RESPONSE_US: u64 = 30_000;
const INDICATOR_FALLBACK_US: u64 = 400_000;
pub struct PresentOpts {
    /// Linux receives app-clock microseconds through this shared API.
    pub qpc_to_us: fn(i64) -> u64,
    pub vsync: bool,
    pub dot_radius: f64,
    pub dpi_scale: f32,
    pub csv: Option<mpsc::Sender<FrameRecord>>,
}
pub struct SendRenderer(pub Renderer);
pub fn spawn(
    renderer: SendRenderer,
    slot: Arc<FrameSlot>,
    shared: Arc<Shared>,
    _: Arc<D3dLock>,
    opts: PresentOpts,
    now_us: fn() -> u64,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("present".into())
        .spawn(move || {
            let mut r = renderer.0;
            r.set_vsync(opts.vsync);
            let mut ui = match Ui::new(&r.context, opts.dpi_scale) {
                Ok(u) => u,
                Err(e) => {
                    tracing::error!("UI initialization: {e:#}");
                    return;
                }
            };
            let mut uploaded = None;
            let mut metrics = Metrics::default();
            let mut timing = timing::Timing::new(&r, now_us, opts.qpc_to_us);
            let mut last_summary = now_us();
            let mut last_seq = 0;
            let mut sizes = VecDeque::new();
            let mut quality = QualityMeter::default();
            let mut last_level = None;
            let mut had_frame = false;
            slot.request_redraw();
            loop {
                let (frame, is_new, quit) = slot.wait(last_seq);
                let wake = now_us();
                if quit {
                    return;
                }
                timing.poll(now_us(), &mut metrics);
                if frame.is_none() && had_frame {
                    r.forget_surfaces();
                }
                had_frame = frame.is_some();
                if let Some(f) = &frame
                    && is_new
                {
                    last_seq = f.seq;
                    let level =
                        quality.on_frame(f.timing.rtp_ts, f.timing.last_pkt_us, &shared.counters);
                    if last_level != Some(level) {
                        tracing::info!(
                            "connection quality: {level:?} (jitter {:.1} ms)",
                            quality.jitter_ms()
                        );
                        last_level = Some(level);
                    }
                }
                let mut responded_tap = None;
                let scale = match shared.chrome.lock().unwrap().scale {
                    s if s > 0.0 => s,
                    _ => opts.dpi_scale as f64,
                };
                let (window, scene_view, uv_max, rotation, dots, body) = {
                    let mut v = shared.view.lock().unwrap();
                    sync_bezel(&mut v, scale);
                    if let Some(f) = &frame {
                        let (width, height, tex_width, tex_height) = f.picture.dimensions();
                        let tex = Some((tex_width, tex_height));
                        if v.tex != tex {
                            tracing::info!(
                                "picture: coded {}x{} in a {}x{} texture; panel {}x{}",
                                width,
                                height,
                                tex_width,
                                tex_height,
                                v.screen.0,
                                v.screen.1
                            );
                        }
                        v.tex = tex;
                        if is_new {
                            responded_tap = update_indicator(&mut v.indicator, f, &mut sizes, wake);
                        }
                    }
                    let m = v.mapper();
                    let mut dots = Vec::with_capacity(2);
                    if let Some(ind) = v.indicator {
                        let (x, y) = m.to_window(ind.panel.0, ind.panel.1);
                        dots.push((x, y, opts.dot_radius, [1.0, 1.0, 1.0, 0.85]));
                    }
                    if frame.is_some() && quality.level != Quality::Good {
                        // Connection-quality light, shown only when the link
                        // degrades: at the top centre (where the phone's notch is).
                        let r = opts.dot_radius * 0.4;
                        let (cx, cy) = (m.view.x + m.view.w / 2.0, m.view.y + opts.dot_radius);
                        dots.push((cx, cy, r, quality.level.color()));
                    }
                    (
                        v.window,
                        m.view,
                        v.uv_max(),
                        v.rotation,
                        dots,
                        phone_body(&v, m.view),
                    )
                };

                if window.0 == 0 || window.1 == 0 {
                    continue;
                }
                if r.size != window {
                    ui.release_target();
                    uploaded = None;
                    if let Err(e) = r.resize(window.0, window.1) {
                        tracing::error!("Vulkan resize: {e:#}");
                        return;
                    }
                }
                let ready = now_us();
                let show_overlay = shared.overlay.load(Relaxed);
                let overlay_text = show_overlay.then(|| {
                    let q = shared
                        .hid_stats
                        .lock()
                        .unwrap()
                        .as_ref()
                        .map(|s| s.last_queue_us.load(Relaxed))
                        .unwrap_or(0);
                    let link = shared.transport.lock().unwrap().unwrap_or("-");
                    format!(
                        "{link}  link {:?}  jitter {:.1} ms\n{}\n{}\n{}",
                        quality.level,
                        quality.jitter_ms(),
                        crate::metrics::audio_text(&video::audio::latency(now_us())),
                        timing.label(),
                        metrics.text(&shared.counters, q, rotation.degrees())
                            .replace("   0% immediate", "   immediate unknown")
                            .replace("(no DXGI frame statistics)", "(waiting for estimate)")
                    )
                });
                let scene = Scene {
                    picture: frame.as_ref().map(|f| &f.picture),
                    view: scene_view,
                    uv_max,
                    rotation,
                    corner_radius: body.map_or_else(|| layout::corner_radius(scene_view), |b| b.1),
                    dots,
                    body: body.map(|b| b.0),
                };
                // Window chrome: status or welcome page (no video), drop target,
                // messages, stats. (The hover bar is its own window: bar.rs.)
                let (status, welcome, drop_hover, toast, disconnected, hover, phones, display) = {
                    let c = shared.chrome.lock().unwrap();
                    let status = frame.is_none().then(|| c.status.clone());
                    let welcome = if frame.is_none() {
                        c.welcome.clone()
                    } else {
                        None
                    };
                    let phones = if c.disconnected {
                        c.phones.clone()
                    } else {
                        Vec::new()
                    };
                    (
                        status,
                        welcome,
                        c.drop_hover,
                        c.toast.clone(),
                        c.disconnected,
                        c.hover,
                        phones,
                        c.display.clone(),
                    )
                };
                let ui_frame = UiFrame {
                    view: scene_view,
                    status: status.as_ref().map(|(t, d)| (t.as_str(), d.as_str())),
                    welcome: welcome.as_ref(),
                    drop_hover,
                    toast: toast.as_deref(),
                    disconnected,
                    hover,
                    phones: &phones,
                    display: display.as_deref(),
                    stats: overlay_text.as_deref(),
                };

                ui.set_scale(scale as f32);
                if let Err(e) = ui.draw(&r.swapchain, &ui_frame) {
                    tracing::error!("UI draw: {e:#}");
                    return;
                }
                if uploaded != Some(ui.revision) {
                    r.upload_ui(&ui.canvas);
                    uploaded = Some(ui.revision);
                }
                match r.draw(&scene, frame.as_ref().map(|f| f.seq)) {
                    Ok(()) if !r.retry_needed() => {}
                    Ok(()) => {
                        uploaded = None;
                        std::thread::sleep(std::time::Duration::from_millis(16));
                        slot.request_redraw();
                        continue;
                    }
                    Err(e) => {
                        tracing::error!("Vulkan draw: {e:#}");
                        return;
                    }
                }
                let presented = now_us();
                if let Some(f) = &frame
                    && is_new
                {
                    let t = f.timing;
                    let rec = FrameRecord {
                        seq: f.seq,
                        rx_first: t.first_pkt_us,
                        rx_last: t.last_pkt_us,
                        dec_start: t.decode_start_us,
                        dec_end: t.decode_end_us,
                        wake,
                        ready,
                        presented,
                        bytes: t.bytes,
                        key: t.key,
                    };
                    metrics.push(rec);
                    if let Some(tx) = &opts.csv {
                        let _ = tx.send(rec);
                    }
                    if let Some(down) = responded_tap {
                        let tap = TapResult {
                            down_us: down,
                            to_wire_us: t.first_pkt_us.saturating_sub(down),
                            to_present_us: presented.saturating_sub(down),
                            to_screen_us: None,
                        };
                        metrics.push_tap(tap);
                    }
                    timing.submitted(rec, responded_tap, &r);
                }
                timing.poll(now_us(), &mut metrics);
                if now_us().saturating_sub(last_summary) >= 5_000_000 {
                    last_summary = now_us();
                    let ((d50, d95), (r50, r95), n) = metrics.display_stats();
                    tracing::info!(
                        "{:.1} fps | {} | Present->scanout estimate p50 {d50:.2} p95 {d95:.2} ms | last packet->scanout estimate p50 {r50:.2} p95 {r95:.2} ms (n={n}); immediate flips unknown",
                        metrics.fps(), timing.label()
                    );
                }
            }
        })
}

/// Hide the local touch indicator when the phone's own response shows up:
/// the first frame that started arriving after touch-down (plus a minimum
/// plausible delay) and is clearly bigger than the recent idle frames.
/// Returns the touch-down time when this frame is that response.
fn update_indicator(
    ind: &mut Option<Indicator>,
    f: &VideoFrame,
    sizes: &mut VecDeque<usize>,
    now: u64,
) -> Option<u64> {
    let bytes = f.timing.bytes;
    let mut sorted: Vec<usize> = sizes.iter().copied().collect();
    sorted.sort_unstable();
    let median = sorted.get(sorted.len() / 2).copied().unwrap_or(bytes);
    if !f.timing.key {
        if sizes.len() == 30 {
            sizes.pop_front();
        }
        sizes.push_back(bytes);
    }
    let i = (*ind)?;
    let changed = !f.timing.key && bytes > (median * 3 / 2).max(median + 600);
    let responded = changed && f.timing.first_pkt_us >= i.down_us + MIN_RESPONSE_US;
    let expired = i
        .released_us
        .is_some_and(|r| now.saturating_sub(r) > INDICATOR_FALLBACK_US);
    if responded || expired {
        *ind = None;
    }
    responded.then_some(i.down_us)
}

/// Local patch: the window's margin around the screen. An iPhone's is its
/// body (models.rs: real proportions, so it scales with the window); an
/// iPad's is BEZEL logical px.
pub fn margin(v: &View, scale: f64) -> Margin {
    crate::bezel::margin(v, scale)
}

/// Bring `v.bezel` up to date with the window, picture and model.
pub fn sync_bezel(v: &mut View, scale: f64) {
    crate::bezel::sync_bezel(v, scale);
}

/// Local patch: the iPhone body around the screen, and the screen's corner
/// radius in px. No Dynamic Island or notch: the phone streams its own.
fn phone_body(v: &View, view: Rect) -> Option<(Body, f64)> {
    let d = models::device(v.screen)?;
    let s = d.spec;
    if view.w <= 0.0 || view.h <= 0.0 {
        return None;
    }
    let p = models::place(s, v.screen, view, v.rotation);
    // Toward the light: above the window, a little to the left.
    let light = p.direction(-0.35, -1.0);
    let down = p.direction(0.0, 1.0);
    let m = p
        .to_mm
        .map(|r| [r[0] as f32, r[1] as f32, r[2] as f32, 0.0]);
    let surface = match s.surface {
        Surface::Matte => 0.0,
        Surface::Polished => 1.0,
        Surface::Brushed => 2.0,
    };
    let mut keys = [[0.0f32; 4]; 6];
    for (k, b) in keys.iter_mut().zip(s.buttons) {
        let side =
            if b.right() { 1.0 } else { -1.0 } * if b.key == Key::Camera { 2.0 } else { 1.0 };
        *k = [side, b.top as f32, b.len as f32, b.protrusion() as f32];
    }
    let [r, g, b] = d.finish.rgb.map(|c| c as f32 / 255.0);
    let body = Body {
        to_mm: [[m[0][0], m[0][1], m[0][2], p.mm_per_px as f32], m[1]],
        body: [
            p.body.0 as f32,
            p.body.1 as f32,
            s.body_radius() as f32,
            s.frame_width() as f32,
        ],
        screen: [
            p.screen.0 as f32,
            p.screen.1 as f32,
            p.screen.2 as f32,
            p.screen.3 as f32,
        ],
        style: [
            s.screen_radius() as f32,
            surface,
            if s.profile == Profile::Flat { 1.0 } else { 0.0 },
            if s.home_button { 1.0 } else { 0.0 },
        ],
        tint: [r, g, b, 1.0],
        light: [light.0 as f32, light.1 as f32, down.0 as f32, down.1 as f32],
        keys,
    };
    Some((body, s.screen_radius() / p.mm_per_px))
}
