//! Real Layered thread/poll tests. SendEvent deliberately isolates X dispatch
//! from device acceleration/XI2; it is not a physical mouse benchmark.
use super::*;
use input::{
    HidEvent, Side,
    geom::{Mapper, Rect as InputRect, Rotation},
    gesture::Gesture,
};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

fn stats(label: &str, values: &mut [Duration]) {
    values.sort_unstable();
    eprintln!(
        "{label}: n={} p50={:.3} p95={:.3} p99={:.3} us",
        values.len(),
        values[values.len() / 2].as_secs_f64() * 1e6,
        values[values.len() * 95 / 100].as_secs_f64() * 1e6,
        values[values.len() * 99 / 100].as_secs_f64() * 1e6
    );
}

#[test]
#[ignore = "real X11/XWayland server with ARGB32 and Shape required"]
fn i1_real_x_layered_idle_wake_and_burst_to_fake_hid() -> Result<()> {
    let (c, screen) = x11rb::connect(None)?;
    let owner = c.generate_id()?;
    c.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        owner,
        c.setup().roots[screen].root,
        0,
        0,
        350,
        350,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )?
    .check()?;
    let _owner = crate::linux::platform::tests::TestWindow::new(&c, owner, "I1 input owner");
    let (tx, rx) = mpsc::channel();
    let (times_tx, times_rx) = mpsc::channel();
    let m = Mapper {
        view: InputRect {
            x: 0.0,
            y: 0.0,
            w: 350.0,
            h: 350.0,
        },
        rotation: Rotation::R0,
    };
    let mut gesture = Gesture::default();
    gesture.down((0.5, 0.5), Side::Bottom);
    let window = Layered::new(owner as isize, move |event| {
        let received = Instant::now();
        let (id, hid) = match event {
            LayeredEvent::Move { x, y, .. } => {
                let p = m.to_panel(f64::from(x), f64::from(y), true).unwrap();
                (x, gesture.moved(p))
            }
            LayeredEvent::Scroll { dy, .. } => (
                1000 + dy,
                Some(HidEvent::Scroll {
                    x: 32768,
                    y: 32768,
                    dx: 0.0,
                    dy: f64::from(dy) * 0.12,
                }),
            ),
            LayeredEvent::Button {
                pressed: false,
                button: 1,
                ..
            } => (2000, gesture.up(None)),
            _ => return,
        };
        if let Some(hid) = hid {
            tx.send((id, hid)).unwrap();
            times_tx.send((id, received, received.elapsed())).unwrap();
        }
    })?;
    let xid = window.xid() as u32;
    let motion = |x: i16| -> Result<()> {
        c.send_event(
            false,
            xid,
            EventMask::POINTER_MOTION,
            MotionNotifyEvent {
                response_type: MOTION_NOTIFY_EVENT,
                detail: Motion::NORMAL,
                sequence: 0,
                time: 0,
                root: c.setup().roots[screen].root,
                event: xid,
                child: 0,
                root_x: x,
                root_y: 150,
                event_x: x,
                event_y: 150,
                state: KeyButMask::BUTTON1,
                same_screen: true,
            },
        )?;
        Ok(())
    };
    let mut wake = Vec::new();
    let mut dispatch = Vec::new();
    for x in 1..=100i16 {
        // Ensure the real worker is idle in poll, with no frame clock involved.
        thread::sleep(Duration::from_millis(10));
        let injected = Instant::now();
        motion(x)?;
        c.flush()?;
        let (id, hid) = rx.recv_timeout(Duration::from_secs(3))?;
        assert_eq!(id, i32::from(x));
        assert!(matches!(hid, HidEvent::Touch { .. }));
        let (_, received, queued) = times_rx.recv_timeout(Duration::from_secs(3))?;
        wake.push((received + queued).duration_since(injected));
        dispatch.push(queued);
    }
    stats(
        "core SendEvent+flush -> idle poll -> fake HID enqueue",
        &mut wake,
    );
    stats(
        "Layered callback receipt -> fake HID enqueue",
        &mut dispatch,
    );

    // All coordinates are already queued before flushing: no timer/frame
    // coalescing and no lost intermediate positions or release/wheel barriers.
    for x in 101..=300 {
        motion(x)?;
    }
    for (detail, response_type, mask) in [
        (4, BUTTON_PRESS_EVENT, EventMask::BUTTON_PRESS),
        (4, BUTTON_RELEASE_EVENT, EventMask::BUTTON_RELEASE),
        (1, BUTTON_RELEASE_EVENT, EventMask::BUTTON_RELEASE),
    ] {
        c.send_event(
            false,
            xid,
            mask,
            ButtonPressEvent {
                response_type,
                detail,
                event: xid,
                event_x: 300,
                event_y: 150,
                ..Default::default()
            },
        )?;
    }
    c.flush()?;
    for x in 101..=300 {
        assert_eq!(rx.recv_timeout(Duration::from_secs(3))?.0, x);
    }
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(3))?,
        (1001, HidEvent::Scroll { .. })
    ));
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(3))?,
        (2000, HidEvent::Release { .. })
    ));
    assert!(
        rx.try_recv().is_err(),
        "wheel release must not enqueue a duplicate"
    );
    drop(window);
    Ok(())
}
