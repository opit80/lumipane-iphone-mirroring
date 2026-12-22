//! CPU replay boundary: receipt of a physical coordinate -> shared mapping /
//! gesture -> a fake HID queue. This does not call App's shortcuts, view locks,
//! wheel scheduler or the private Tokio transport, and does not time wire HID.
use super::*;
use input::{
    HidEvent,
    geom::{Mapper, Rect, Rotation, to_u16},
    gesture::Gesture,
};
use std::{
    hint::black_box,
    sync::mpsc,
    time::{Duration, Instant},
};

fn keyboard() -> Keyboard {
    Keyboard {
        min: 38,
        stride: 2,
        symbols: vec![u32::from('a'), u32::from('A')],
        altgr: 0,
        numlock: 0,
        compose: Compose::default(),
    }
}

pub(super) fn percentiles(label: &str, samples: &mut [Duration]) {
    samples.sort_unstable();
    eprintln!(
        "{label}: n={} p50={:.3} p95={:.3} p99={:.3} us",
        samples.len(),
        samples[samples.len() / 2].as_secs_f64() * 1e6,
        samples[samples.len() * 95 / 100].as_secs_f64() * 1e6,
        samples[samples.len() * 99 / 100].as_secs_f64() * 1e6
    );
}

#[test]
fn i1_unicode_case_matches_legacy_without_temporary_strings() {
    // Includes Turkish dotted I and Unicode multi-scalar expansions.
    for value in 0..=0x10ffff {
        if let Some(c) = char::from_u32(value) {
            for upper in [false, true] {
                assert_eq!(
                    single_case(c, upper),
                    legacy_case(c, upper),
                    "{c:?}, {upper}"
                );
            }
        }
    }
}

fn legacy_case(c: char, upper: bool) -> Option<char> {
    let text = if upper {
        c.to_uppercase().collect::<String>()
    } else {
        c.to_lowercase().collect::<String>()
    };
    let mut chars = text.chars();
    let first = chars.next()?;
    chars.next().is_none().then_some(first)
}

#[test]
fn i1_key_iterator_preserves_empty_and_multi_scalar_compose() {
    let mut k = keyboard();
    let events: Vec<_> =
        super::super::key_events(&mut k, 38, KeyButMask::default(), false).collect();
    assert!(matches!(
        events.as_slice(),
        [super::super::LayeredEvent::Key {
            text: None,
            pressed: false,
            ..
        }]
    ));
    // Unsupported accent composition emits base + combining mark, in order.
    k.compose = Compose::Dead(0xfe50);
    k.symbols[0] = u32::from('q');
    let text: String = super::super::key_events(&mut k, 38, KeyButMask::default(), true)
        .filter_map(|e| match e {
            super::super::LayeredEvent::Key { text, .. } => text,
            _ => None,
        })
        .collect();
    assert_eq!(text, "q\u{300}");
}

#[test]
fn i1_replay_4k_fractional_drag_enqueues_each_new_position_immediately() {
    let (tx, rx) = mpsc::channel();
    for rotation in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
        let m = Mapper {
            view: Rect {
                x: 320.0,
                y: 140.0,
                w: 1750.0,
                h: 1750.0,
            },
            rotation,
        };
        let mut gesture = Gesture::default();
        let center = m.to_panel(1195.0, 1015.0, false).unwrap();
        tx.send(gesture.down(center, rotation.bottom_side()))
            .unwrap();
        assert_eq!(
            rx.try_recv().unwrap(),
            HidEvent::Touch { x: 32768, y: 32768 }
        );
        for i in 1..=1000 {
            // Quarter physical pixels on a 4K desktop; never divide by 1.75.
            let x = 1195.0 + f64::from(i) * 0.25;
            let p = m.to_panel(x, 1015.0, true).unwrap();
            tx.send(gesture.moved(p).unwrap()).unwrap();
            let expected = rotation.picture_to_panel(0.5 + f64::from(i) / 7000.0, 0.5);
            assert_eq!(
                rx.try_recv().unwrap(),
                HidEvent::Touch {
                    x: to_u16(expected.0),
                    y: to_u16(expected.1)
                }
            );
            assert!(
                gesture.moved(p).is_none(),
                "only identical positions suppressed"
            );
        }
        tx.send(gesture.up(None).unwrap()).unwrap();
        assert!(matches!(rx.try_recv().unwrap(), HidEvent::Release { .. }));
    }
}

#[test]
fn i1_benchmark_cpu_input_to_fake_hid_queue() {
    const N: usize = 20_000;
    const BATCH: usize = 128;
    let mut before = vec![Duration::ZERO; N / BATCH];
    let mut after = before.clone();
    // Paired batches reduce clock overhead; black_box retains the allocations
    // in the legacy reference. These are CPU stages, not end-to-end App timing.
    for i in 0..before.len() {
        for legacy in [i % 2 == 0, i % 2 != 0] {
            let start = Instant::now();
            for _ in 0..BATCH {
                black_box(if legacy {
                    legacy_case(black_box('a'), true)
                } else {
                    single_case(black_box('a'), true)
                });
            }
            let elapsed = start.elapsed() / BATCH as u32;
            if legacy {
                before[i] = elapsed
            } else {
                after[i] = elapsed
            }
        }
    }
    percentiles("case before (legacy String)", &mut before);
    percentiles("case after (inline Unicode iterator)", &mut after);

    // Isolate the removed event Vec: identical already-translated text and
    // fake queue on both sides, with a receive after every event (no backlog).
    let (tx, rx) = mpsc::channel();
    for legacy in [true, false] {
        let mut times = Vec::with_capacity(N);
        for _ in 0..N {
            let received = Instant::now();
            let event = HidEvent::Key {
                usage: 0x04,
                down: true,
            };
            if legacy {
                for event in black_box(vec![event]) {
                    tx.send(event).unwrap();
                }
            } else {
                tx.send(black_box(event)).unwrap();
            }
            times.push(received.elapsed());
            black_box(rx.try_recv().unwrap());
        }
        percentiles(
            if legacy {
                "event Vec -> fake queue (before reference)"
            } else {
                "direct event -> fake queue (after reference)"
            },
            &mut times,
        );
    }

    let mut k = keyboard();
    let (tx, rx) = mpsc::channel();
    let mut samples = Vec::with_capacity(N);
    for _ in 0..N {
        let received = Instant::now();
        for event in super::super::key_events(&mut k, 38, KeyButMask::default(), true) {
            if let super::super::LayeredEvent::Key { keycode: 38, .. } = event {
                tx.send(HidEvent::Key {
                    usage: 0x04,
                    down: true,
                })
                .unwrap();
            }
        }
        samples.push(received.elapsed());
        assert_eq!(
            rx.try_recv().unwrap(),
            HidEvent::Key {
                usage: 0x04,
                down: true
            }
        );
    }
    percentiles("core key receipt -> fake queue (after)", &mut samples);

    let m = Mapper {
        view: Rect {
            x: 0.0,
            y: 0.0,
            w: 3840.0,
            h: 2160.0,
        },
        rotation: Rotation::R0,
    };
    let mut gesture = Gesture::default();
    gesture.down((0.5, 0.5), input::Side::Bottom);
    samples.clear();
    for i in 0..N {
        let received = Instant::now();
        let p = m
            .to_panel(1920.0 + (i % 1000) as f64 * 0.25, 1080.0, true)
            .unwrap();
        if let Some(event) = gesture.moved(p) {
            tx.send(event).unwrap();
            samples.push(received.elapsed());
            black_box(rx.try_recv().unwrap());
        }
    }
    percentiles("4K drag receipt -> fake queue (unchanged)", &mut samples);
}

#[test]
#[ignore = "real X11/XWayland display required; creates a winit event loop"]
fn i1_real_x_winit_proxy_wake_to_fake_hid() {
    use winit::{
        application::ApplicationHandler,
        event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
        platform::{run_on_demand::EventLoopExtRunOnDemand, x11::EventLoopBuilderExtX11},
    };
    struct Capture {
        ready: Option<mpsc::Sender<()>>,
        hid: mpsc::Sender<HidEvent>,
        samples: Vec<Duration>,
        gesture: Gesture,
        mapper: Mapper,
    }
    impl ApplicationHandler<(u32, Instant)> for Capture {
        fn resumed(&mut self, el: &ActiveEventLoop) {
            el.set_control_flow(ControlFlow::Wait);
            if let Some(ready) = self.ready.take() {
                ready.send(()).unwrap();
            }
        }
        fn window_event(
            &mut self,
            _: &ActiveEventLoop,
            _: winit::window::WindowId,
            _: winit::event::WindowEvent,
        ) {
        }
        fn user_event(&mut self, el: &ActiveEventLoop, (id, injected): (u32, Instant)) {
            let p = self
                .mapper
                .to_panel(1920.0 + f64::from(id), 1080.0, true)
                .unwrap();
            self.hid.send(self.gesture.moved(p).unwrap()).unwrap();
            self.samples.push(injected.elapsed());
            if id == 100 {
                el.exit();
            }
        }
    }
    let mut builder = EventLoop::<(u32, Instant)>::with_user_event();
    builder.with_x11().with_any_thread(true);
    let mut event_loop = builder.build().expect("X11 event loop");
    let proxy = event_loop.create_proxy();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (hid, rx) = mpsc::channel();
    let injector = std::thread::spawn(move || {
        ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        for id in 1..=100 {
            std::thread::sleep(Duration::from_millis(10));
            proxy.send_event((id, Instant::now())).unwrap();
        }
    });
    let mut gesture = Gesture::default();
    gesture.down((0.5, 0.5), input::Side::Bottom);
    let mut app = Capture {
        ready: Some(ready_tx),
        hid,
        samples: Vec::with_capacity(100),
        gesture,
        mapper: Mapper {
            view: Rect {
                x: 0.0,
                y: 0.0,
                w: 3840.0,
                h: 2160.0,
            },
            rotation: Rotation::R0,
        },
    };
    event_loop.run_app_on_demand(&mut app).unwrap();
    injector.join().unwrap();
    assert_eq!(rx.try_iter().count(), 100);
    percentiles(
        "winit proxy send -> Wait wake -> shared mapping -> fake HID enqueue",
        &mut app.samples,
    );
}
