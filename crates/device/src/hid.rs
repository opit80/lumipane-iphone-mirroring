//! Executes [`HidEvent`]s on the phone's HID services.
//!
//! Runs as its own task so input never waits behind video work. Sends are
//! fire-and-forget XPC messages (Phase 0: ~0.1 ms each). Anything with a
//! duration (button holds, the App Switcher swipe) is put on a deadline
//! scheduler instead of sleeping, so live input keeps flowing meanwhile.

use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Duration,
};

use anyhow::Result;
use idevice::{
    ReadWrite,
    core_device::{
        ButtonState, DigitizerEdge, DigitizerEventType, DigitizerTarget, IndigoHidClient,
        TOUCHSCREEN_STATE_CONTACT, TOUCHSCREEN_STATE_RELEASE, UniversalHidServiceClient,
    },
};
use input::{EdgePhase, HidEvent, Side};
use tokio::{sync::mpsc, time::Instant};

#[cfg(target_os = "linux")]
#[path = "linux/hid.rs"]
mod linux;

pub type Uhs = UniversalHidServiceClient<Box<dyn ReadWrite>>;
pub type Indigo = IndigoHidClient<Box<dyn ReadWrite>>;

/// An input event and when the window received it (µs on the app epoch).
pub type Stamped = (u64, HidEvent);

#[derive(Debug, Default)]
pub struct HidStats {
    pub sent: AtomicU64,
    pub coalesced: AtomicU64,
    /// Last window-event -> send-start delay, µs.
    pub last_queue_us: AtomicU64,
    pub(crate) brightness_issued: AtomicU64,
    /// Highest completed brightness sequence ID, not a completion count.
    pub brightness_completed: AtomicU64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Touch { contact: bool, x: u16, y: u16 },
    /// Indigo digitizer event: bottom-edge gestures, and touches on the
    /// Indigo path (`edge = None`).
    Edge { phase: DigitizerEventType, x: f64, y: f64, edge: DigitizerEdge },
    Button { page: u64, usage: u64, down: bool },
    Key { usage: u16, down: bool },
    BrightnessComplete { sequence: u64 },
}

/// Scheduler entry; ordered by due time, then insertion order.
#[derive(Debug, PartialEq)]
struct Due(Instant, u64, Op);
impl Eq for Due {}
impl PartialOrd for Due {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Due {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        (self.0, self.1).cmp(&(o.0, o.1))
    }
}

/// Which service carries ordinary touches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchPath {
    /// 58-byte touchscreen reports on `universalhidservice` (verified over USB).
    Uhs,
    /// `IndigoDigitizerEvent` with `edge = none` on `hid.indigo`.
    Indigo,
}

pub(crate) async fn run(
    mut uhs: Uhs,
    mut indigo: Indigo,
    rx: &mut mpsc::UnboundedReceiver<Stamped>,
    now_us: fn() -> u64,
    stats: Arc<HidStats>,
    touch_path: TouchPath,
) -> Result<()> {
    let mut indigo_touch_down = false;
    let mut sched: BinaryHeap<Reverse<Due>> = BinaryHeap::new();
    let mut seq = 0u64;
    let mut batch = Vec::new();
    let mut touching = false;
    loop {
        let next = sched.peek().map(|Reverse(d)| d.0);
        tokio::select! {
            biased;
            first = rx.recv() => {
                let Some(first) = first else { return Ok(()) };
                batch.clear();
                batch.push(first);
                while let Ok(e) = rx.try_recv() {
                    batch.push(e);
                }
                for i in 0..batch.len() {
                    let (t, ev) = batch[i];
                    if superseded(touching, &ev, batch.get(i + 1).map(|b| &b.1)) {
                        stats.coalesced.fetch_add(1, Relaxed);
                        continue;
                    }
                    match ev {
                        HidEvent::Touch { .. } => touching = true,
                        HidEvent::Release { .. } => touching = false,
                        _ => {}
                    }
                    stats.last_queue_us.store(now_us().saturating_sub(t), Relaxed);
                    let now = Instant::now();
                    for (delay, op) in expand(ev) {
                        let op = route_touch(op, touch_path, &mut indigo_touch_down);
                        if delay.is_zero() {
                            exec(&mut uhs, &mut indigo, op).await?;
                            stats.sent.fetch_add(1, Relaxed);
                        } else {
                            seq += 1;
                            sched.push(Reverse(Due(now + delay, seq, op)));
                        }
                    }
                }
            }
            _ = tokio::time::sleep_until(next.unwrap_or_else(Instant::now)), if next.is_some() => {
                let now = Instant::now();
                while sched.peek().is_some_and(|Reverse(d)| d.0 <= now) {
                    let Reverse(Due(_, _, op)) = sched.pop().unwrap();
                    exec(&mut uhs, &mut indigo, op).await?;
                    if let Op::BrightnessComplete { sequence } = op {
                        stats.brightness_completed.fetch_max(sequence, Relaxed);
                    }
                    stats.sent.fetch_add(1, Relaxed);
                }
            }
        }
    }
}

/// On the Indigo path, turn touchscreen samples into digitizer events:
/// first contact = Start, later contacts = Position, release = End.
fn route_touch(op: Op, path: TouchPath, down: &mut bool) -> Op {
    let Op::Touch { contact, x, y } = op else { return op };
    if path == TouchPath::Uhs {
        return op;
    }
    let phase = match (contact, *down) {
        (true, false) => DigitizerEventType::Start,
        (true, true) => DigitizerEventType::Position,
        (false, _) => DigitizerEventType::End,
    };
    *down = contact;
    Op::Edge { phase, x: x as f64 / 65535.0, y: y as f64 / 65535.0, edge: DigitizerEdge::None }
}

/// A move is dropped only when a newer sample of the same contact is already
/// queued right behind it (coalesce under backlog, never otherwise). A Touch
/// is a move only while a contact is already down (`touching`); the
/// touch-down sample itself is never dropped.
fn superseded(touching: bool, ev: &HidEvent, next: Option<&HidEvent>) -> bool {
    match (ev, next) {
        (HidEvent::Touch { .. }, Some(HidEvent::Touch { .. })) => touching,
        (
            HidEvent::Edge { phase: EdgePhase::Move, .. },
            Some(HidEvent::Edge { phase: EdgePhase::Move | EdgePhase::End, .. }),
        ) => true,
        _ => false,
    }
}

/// Turn one event into wire ops, each with a delay from now.
fn expand(ev: HidEvent) -> Vec<(Duration, Op)> {
    let now = Duration::ZERO;
    match ev {
        HidEvent::Touch { x, y } => vec![(now, Op::Touch { contact: true, x, y })],
        HidEvent::Release { x, y } => vec![(now, Op::Touch { contact: false, x, y })],
        HidEvent::Edge { phase, x, y, side } => {
            let phase = match phase {
                EdgePhase::Start => DigitizerEventType::Start,
                EdgePhase::Move => DigitizerEventType::Position,
                EdgePhase::End => DigitizerEventType::End,
            };
            vec![(now, Op::Edge { phase, x, y, edge: digitizer_edge(side) })]
        }
        HidEvent::Key { usage, down } => vec![(now, Op::Key { usage, down })],
        HidEvent::Button { button } => {
            let (page, usage, hold) = button.usage();
            vec![
                (now, Op::Button { page, usage, down: true }),
                (Duration::from_millis(hold), Op::Button { page, usage, down: false }),
            ]
        }
        HidEvent::AppSwitcher { side, travel } => app_switcher_script(side, travel),
        HidEvent::Brightness { restore, sequence } => {
            // Restore must start raising immediately, including after an interrupted dim.
            let steps = if restore { 8 } else { 32 };
            let mut ops = brightness_script(restore, steps);
            ops.push((Duration::from_millis(u64::from(steps) * BRIGHTNESS_STEP_MS), Op::BrightnessComplete { sequence }));
            ops
        }
        HidEvent::Scroll { x, y, dx, dy } => scroll_script(x, y, dx, dy),
    }
}

pub(crate) const BRIGHTNESS_STEP_MS: u64 = 240;

fn brightness_script(increase: bool, steps: u8) -> Vec<(Duration, Op)> {
    let button = if increase { input::Button::BrightnessUp } else { input::Button::BrightnessDown };
    let (page, usage, hold) = button.usage();
    (0..steps.min(32)).flat_map(|i| {
        let at = u64::from(i) * BRIGHTNESS_STEP_MS;
        [
            (Duration::from_millis(at), Op::Button { page, usage, down: true }),
            (Duration::from_millis(at + hold), Op::Button { page, usage, down: false }),
        ]
    }).collect()
}

/// Wheel scroll: finger down, slide over 64 ms, rest 40 ms (kills the
/// fling), lift.
fn scroll_script(x: u16, y: u16, dx: f64, dy: f64) -> Vec<(Duration, Op)> {
    const STEP_MS: u64 = 8;
    const SLIDE_MS: u64 = 64;
    const REST_MS: u64 = 40;
    let at = |f: f64| {
        let px = (x as f64 / 65535.0 + dx * f).clamp(0.0, 1.0);
        let py = (y as f64 / 65535.0 + dy * f).clamp(0.0, 1.0);
        ((px * 65535.0).round() as u16, (py * 65535.0).round() as u16)
    };
    let mut ops = vec![(Duration::ZERO, Op::Touch { contact: true, x, y })];
    let mut t = STEP_MS;
    while t <= SLIDE_MS {
        let (px, py) = at(t as f64 / SLIDE_MS as f64);
        ops.push((Duration::from_millis(t), Op::Touch { contact: true, x: px, y: py }));
        t += STEP_MS;
    }
    let (ex, ey) = at(1.0);
    ops.push((Duration::from_millis(SLIDE_MS + REST_MS), Op::Touch { contact: true, x: ex, y: ey }));
    ops.push((Duration::from_millis(SLIDE_MS + REST_MS + STEP_MS), Op::Touch { contact: false, x: ex, y: ey }));
    ops
}

/// Bottom-edge swipe to 30 % of the height over 400 ms, hold 800 ms,
/// release: the timing that opened the App Switcher in Phase 0 (Test C).
/// The Indigo edge flag for a panel edge: it names the panel edge the
/// swipe starts on (an iPad in landscape takes Home from its left side,
/// flagged left; 2026-10-19).
fn digitizer_edge(side: Side) -> DigitizerEdge {
    match side {
        Side::Top => DigitizerEdge::Top,
        Side::Bottom => DigitizerEdge::Bottom,
        Side::Left => DigitizerEdge::Left,
        Side::Right => DigitizerEdge::Right,
    }
}

/// Swipe in from `side` by `travel`, then hold: the App Switcher. Measured:
/// iPhone 11 upright 0.30 (to y = 0.70); iPad 10th generation in landscape
/// 0.45 (a 0.85 flick goes Home instead).
fn app_switcher_script(side: Side, travel: f64) -> Vec<(Duration, Op)> {
    const STEP_MS: u64 = 8;
    const SWIPE_MS: u64 = 400;
    const HOLD_MS: u64 = 800;
    let edge = digitizer_edge(side);
    let (x0, y0) = side.at(0.5);
    let (x1, y1) = side.inward(0.5, travel);
    let mut ops = vec![(Duration::ZERO, Op::Edge { phase: DigitizerEventType::Start, x: x0, y: y0, edge })];
    let mut t = STEP_MS;
    while t <= SWIPE_MS + HOLD_MS {
        let f = (t as f64 / SWIPE_MS as f64).min(1.0);
        let (x, y) = (x0 + (x1 - x0) * f, y0 + (y1 - y0) * f);
        ops.push((Duration::from_millis(t), Op::Edge { phase: DigitizerEventType::Position, x, y, edge }));
        t += STEP_MS;
    }
    ops.push((Duration::from_millis(t), Op::Edge { phase: DigitizerEventType::End, x: x1, y: y1, edge }));
    ops
}

async fn exec(uhs: &mut Uhs, indigo: &mut Indigo, op: Op) -> Result<()> {
    #[cfg(target_os = "linux")]
    return linux::send(exec_inner(uhs, indigo, op)).await;
    #[cfg(not(target_os = "linux"))]
    exec_inner(uhs, indigo, op).await
}

async fn exec_inner(uhs: &mut Uhs, indigo: &mut Indigo, op: Op) -> Result<()> {
    match op {
        Op::BrightnessComplete { .. } => {}
        Op::Touch { contact, x, y } => {
            let state = if contact { TOUCHSCREEN_STATE_CONTACT } else { TOUCHSCREEN_STATE_RELEASE };
            uhs.send_touchscreen(state, x, y, None).await?;
        }
        Op::Edge { phase, x, y, edge } => {
            indigo
                .send_digitizer((x, y), None, phase, edge, DigitizerTarget::MainScreen)
                .await?;
        }
        Op::Button { page, usage, down } => {
            let st = if down { ButtonState::Down } else { ButtonState::Up };
            indigo.send_button(page, usage, st).await?;
        }
        Op::Key { usage, down } => {
            let st = if down { ButtonState::Down } else { ButtonState::Up };
            indigo.send_keyboard(usage as u64, st).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use input::Button;

    #[test]
    fn brightness_keys_are_spaced_and_bounded() {
        for (increase, usage) in [(true, 0x6F), (false, 0x70)] {
            let ops = brightness_script(increase, 255);
            assert_eq!(ops.len(), 64);
            assert!(ops.windows(2).all(|w| w[0].0 < w[1].0));
            for pair in ops.as_chunks::<2>().0 {
                assert_eq!(pair[1].0 - pair[0].0, Duration::from_millis(80));
                assert_eq!(pair[0].1, Op::Button { page: 0x0C, usage, down: true });
                assert_eq!(pair[1].1, Op::Button { page: 0x0C, usage, down: false });
            }
            for pair in ops.windows(3).step_by(2) {
                assert_eq!(pair[2].0 - pair[1].0, Duration::from_millis(160));
            }
        }
        assert!(brightness_script(false, 0).is_empty());
    }

    #[test]
    fn brightness_only_sends_the_requested_direction_and_completes_after_release() {
        for restore in [false, true] {
            let sequence = if restore { 42 } else { 41 };
            let ops = expand(HidEvent::Brightness { restore, sequence });
            assert!(ops.windows(2).all(|w| w[0].0 < w[1].0));
            assert_eq!(ops.last().unwrap().1, Op::BrightnessComplete { sequence });
            let usages: Vec<_> = ops.iter().filter_map(|(_, op)| match op {
                Op::Button { usage, down: true, .. } => Some(*usage),
                _ => None,
            }).collect();
            assert_eq!(ops[0].0, Duration::ZERO);
            assert_eq!(usages, if restore { vec![0x6F; 8] } else { vec![0x70; 32] });
            assert!(matches!(ops[ops.len() - 2].1, Op::Button { down: false, .. }));
            assert_eq!(ops.last().unwrap().0 - ops[ops.len() - 2].0, Duration::from_millis(160));
            assert!(ops.last().unwrap().0 < Duration::from_secs(15));
        }
    }

    #[test]
    fn moves_coalesce_only_behind_newer_samples() {
        let t = HidEvent::Touch { x: 1, y: 1 };
        let t2 = HidEvent::Touch { x: 2, y: 2 };
        let r = HidEvent::Release { x: 1, y: 1 };
        assert!(superseded(true, &t, Some(&t2)), "move behind a newer move");
        assert!(!superseded(false, &t, Some(&t2)), "touch-down is never dropped");
        assert!(!superseded(true, &t, Some(&r)), "last sample before release is kept");
        assert!(!superseded(true, &t, None));
        assert!(!superseded(true, &r, Some(&t)));
        let m = HidEvent::Edge { phase: EdgePhase::Move, x: 0.5, y: 0.9, side: Side::Bottom };
        let end = HidEvent::Edge { phase: EdgePhase::End, x: 0.5, y: 0.8, side: Side::Bottom };
        assert!(superseded(false, &m, Some(&end)));
        assert!(!superseded(false, &end, None));
    }

    #[test]
    fn button_is_down_then_up_after_hold() {
        let ops = expand(HidEvent::Button { button: Button::Home });
        assert_eq!(ops.len(), 2);
        assert_eq!(ops[0].0, Duration::ZERO);
        assert_eq!(ops[1].0, Duration::from_millis(80));
        assert!(matches!(ops[1].1, Op::Button { down: false, usage: 0x40, .. }));
    }

    #[test]
    fn app_switcher_script_shape() {
        let ops = app_switcher_script(Side::Bottom, 0.30);
        assert!(matches!(ops.first().unwrap().1, Op::Edge { phase: DigitizerEventType::Start, y, .. } if y == 1.0));
        assert!(matches!(ops.last().unwrap().1, Op::Edge { phase: DigitizerEventType::End, y, .. } if (y - 0.70).abs() < 1e-9));
        assert!(ops.last().unwrap().0 >= Duration::from_millis(1200));
        assert!(ops.windows(2).all(|w| w[0].0 <= w[1].0));
    }

    #[test]
    fn app_switcher_from_the_side_in_landscape() {
        // iPad in landscape: from the panel's left side, 0.45 in, flagged left.
        let ops = app_switcher_script(Side::Left, 0.45);
        assert!(matches!(ops.first().unwrap().1, Op::Edge { x, y, edge: DigitizerEdge::Left, .. } if x == 0.0 && y == 0.5));
        assert!(matches!(ops.last().unwrap().1, Op::Edge { x, edge: DigitizerEdge::Left, .. } if (x - 0.45).abs() < 1e-9));
    }
}
