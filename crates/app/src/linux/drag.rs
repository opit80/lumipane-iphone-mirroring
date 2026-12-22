//! Modal XDND v5 copy source for X11 and the compositor's XWayland bridge.
#[path = "drag/protocol.rs"]
mod protocol;

use crate::winclip::{
    file_uris,
    x11::{Endpoint, SelectionOwner},
};
use anyhow::{Result, ensure};
use protocol::{Atoms, Feedback, Negotiation, Position, Target};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xproto::{ConnectionExt as _, EventMask, GrabMode, GrabStatus, KeyButMask},
    },
};

/// Call while Button1 is down, after the originating connection releases its
/// implicit grab. Returns true only after the destination confirms a copy.
pub fn drag_files(owner: isize, files: &[PathBuf]) -> Result<bool> {
    if crate::shutdown::requested() {
        return Ok(false);
    }
    ensure!(!files.is_empty(), "nothing to drag");
    ensure!(files.iter().all(|f| f.exists()), "a copied file is missing");
    let data = file_uris(files)?;
    let ep = Endpoint::new()?;
    let atoms = Atoms::new(&ep)?;
    let mut selection = SelectionOwner::new(atoms.selection);
    let time = ep.server_time()?;
    selection.publish(&ep, vec![(atoms.uri, data)], time)?;
    let feedback = Feedback::new(&ep)?;
    let mut grabs = Grabs {
        ep: &ep,
        pointer: false,
        keyboard: false,
    };
    let c = &ep.conn;
    let pointer = c.query_pointer(ep.root)?.reply()?;
    if !pointer.mask.contains(KeyButMask::BUTTON1) {
        return Ok(false);
    }
    let grab = c
        .grab_pointer(
            false,
            owner as u32,
            EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
            x11rb::NONE,
            feedback.reject,
            x11rb::CURRENT_TIME,
        )?
        .reply()?;
    ensure!(
        grab.status == GrabStatus::SUCCESS,
        "XDND pointer grab refused ({:?}); the source connection must release its implicit grab",
        grab.status
    );
    grabs.pointer = true;
    let keyboard = c
        .grab_keyboard(
            false,
            owner as u32,
            x11rb::CURRENT_TIME,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
        )?
        .reply()?;
    ensure!(
        keyboard.status == GrabStatus::SUCCESS,
        "XDND keyboard grab refused ({:?})",
        keyboard.status
    );
    grabs.keyboard = true;
    let setup = c.setup();
    let keymap = c
        .get_keyboard_mapping(setup.min_keycode, setup.max_keycode - setup.min_keycode + 1)?
        .reply()?;
    let escape: Vec<_> = keymap
        .keysyms
        .chunks(keymap.keysyms_per_keycode as usize)
        .enumerate()
        .filter(|(_, symbols)| symbols.contains(&0xff1b))
        .map(|(i, _)| setup.min_keycode + i as u8)
        .collect();
    let mut drag = Drag {
        ep: &ep,
        atoms: &atoms,
        feedback: &feedback,
        target: None,
        negotiation: Negotiation::default(),
        position: Position {
            x: pointer.root_x,
            y: pointer.root_y,
            time,
        },
        released: None,
        dropped: false,
        status_deadline: None,
    };
    let lifetime = Instant::now() + Duration::from_secs(120);
    let result = (|| -> Result<bool> {
        drag.motion(drag.position)?;
        loop {
            if crate::shutdown::requested() {
                return Ok(false); // Grabs::drop releases both grabs on this path.
            }
            let deadline = [Some(lifetime), drag.status_deadline, selection.deadline()]
                .into_iter()
                .flatten()
                .min();
            let Some(event) = interruptible_event(deadline, crate::shutdown::requested, |until| {
                ep.event(Some(until))
            })?
            else {
                if crate::shutdown::requested() {
                    return Ok(false);
                }
                selection.expire(&ep);
                if Instant::now() >= lifetime {
                    return Ok(false);
                }
                if drag.status_deadline.is_some_and(|d| Instant::now() >= d) {
                    if drag.released.is_some() || drag.dropped {
                        return Ok(false);
                    }
                    drag.status_deadline = None;
                    drag.negotiation.timeout();
                    drag.feedback.show(false)?;
                }
                continue;
            };
            if let Event::SelectionClear(e) = &event
                && e.selection == atoms.selection
            {
                return Ok(false);
            }
            // Selection requests remain serviceable after release until Finished.
            if selection.event(&ep, &event)? {
                continue;
            }
            match event {
                Event::MotionNotify(e) if drag.released.is_none() => {
                    drag.motion(Position {
                        x: e.root_x,
                        y: e.root_y,
                        time: e.time,
                    })?;
                }
                Event::ButtonRelease(e) if e.detail == 1 && drag.released.is_none() => {
                    drag.motion(Position {
                        x: e.root_x,
                        y: e.root_y,
                        time: e.time,
                    })?;
                    drag.released = Some(e.time);
                    if !drag.negotiation.waiting {
                        if !drag.negotiation.accepted || drag.target.is_none() {
                            return Ok(false);
                        }
                        drag.drop(&mut grabs)?;
                    }
                }
                Event::KeyPress(e) if escape.contains(&e.detail) => return Ok(false),
                Event::ClientMessage(e) if e.format == 32 && e.window == ep.window => {
                    let data = e.data.as_data32();
                    if let Some(target) = drag.target
                        && data[0] == target.window
                    {
                        if e.type_ == atoms.status && !drag.dropped && drag.negotiation.waiting {
                            drag.negotiation.status(data, atoms.copy, target.version);
                            drag.feedback.show(drag.negotiation.accepted)?;
                            drag.status_deadline = None;
                            if drag.negotiation.needs_position(drag.position) {
                                drag.position_message()?;
                            } else if drag.released.is_some() {
                                if !drag.negotiation.accepted {
                                    return Ok(false);
                                }
                                drag.drop(&mut grabs)?;
                            }
                        } else if e.type_ == atoms.finished && drag.dropped {
                            return Ok(protocol::finished(data, target.version, atoms.copy));
                        }
                    }
                }
                _ => {}
            }
            selection.expire(&ep);
        }
    })();
    // Release input before notifying the destination, which may need an X reply.
    grabs.release();
    if !drag.dropped {
        drag.leave();
    }
    result
}

/// Limit each poll even before the event-loop proxy can deliver Terminate.
/// Check between events too, so a continuous motion stream cannot starve exit.
fn interruptible_event<T>(
    deadline: Option<Instant>,
    stopping: impl Fn() -> bool,
    mut event: impl FnMut(Instant) -> Result<Option<T>>,
) -> Result<Option<T>> {
    loop {
        if stopping() || deadline.is_some_and(|until| Instant::now() >= until) {
            return Ok(None);
        }
        let slice = Instant::now() + Duration::from_millis(20);
        if let Some(event) = event(deadline.map_or(slice, |until| until.min(slice)))? {
            return if stopping() {
                Ok(None)
            } else {
                Ok(Some(event))
            };
        }
    }
}

struct Grabs<'a> {
    ep: &'a Endpoint,
    pointer: bool,
    keyboard: bool,
}
impl Grabs<'_> {
    fn release(&mut self) {
        if self.pointer {
            let _ = self.ep.conn.ungrab_pointer(x11rb::CURRENT_TIME);
            self.pointer = false;
        }
        if self.keyboard {
            let _ = self.ep.conn.ungrab_keyboard(x11rb::CURRENT_TIME);
            self.keyboard = false;
        }
        let _ = self.ep.conn.flush();
    }
}
impl Drop for Grabs<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

struct Drag<'a> {
    ep: &'a Endpoint,
    atoms: &'a Atoms,
    feedback: &'a Feedback<'a>,
    target: Option<Target>,
    negotiation: Negotiation,
    position: Position,
    released: Option<u32>,
    dropped: bool,
    status_deadline: Option<Instant>,
}

impl Drag<'_> {
    fn motion(&mut self, position: Position) -> Result<()> {
        self.position = position;
        let target = self.atoms.target(self.ep)?;
        if target != self.target {
            self.leave();
            self.target = target;
            self.feedback.show(false)?;
            self.negotiation = Negotiation::default();
            self.status_deadline = None;
            if let Some(target) = target {
                self.atoms.send(
                    self.ep,
                    target,
                    self.atoms.enter,
                    [
                        self.ep.window,
                        u32::from(target.version) << 24,
                        self.atoms.uri,
                        0,
                        0,
                    ],
                )?;
            }
        }
        if self.target.is_some()
            && !self.negotiation.waiting
            && self.negotiation.needs_position(position)
        {
            self.position_message()?;
        }
        Ok(())
    }

    fn position_message(&mut self) -> Result<()> {
        if let Some(target) = self.target {
            self.atoms.send(
                self.ep,
                target,
                self.atoms.position,
                [
                    self.ep.window,
                    0,
                    self.position.packed(),
                    self.position.time,
                    self.atoms.copy,
                ],
            )?;
            self.negotiation.sent(self.position);
            self.status_deadline = Some(Instant::now() + Duration::from_secs(2));
        }
        Ok(())
    }

    fn drop(&mut self, grabs: &mut Grabs<'_>) -> Result<()> {
        if let Some(target) = self.target {
            self.atoms.send(
                self.ep,
                target,
                self.atoms.drop,
                [
                    self.ep.window,
                    0,
                    self.released.unwrap_or(self.position.time),
                    0,
                    0,
                ],
            )?;
            self.dropped = true;
            self.status_deadline = Some(Instant::now() + Duration::from_secs(15));
            // The target may need a pointer grab to handle its drop. Keep only
            // the selection window/connection alive during its file requests.
            grabs.release();
        }
        Ok(())
    }

    fn leave(&self) {
        if let Some(target) = self.target {
            let _ = self.atoms.send(
                self.ep,
                target,
                self.atoms.leave,
                [self.ep.window, 0, 0, 0, 0],
            );
        }
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };

    #[test]
    fn shutdown_interrupts_modal_drag_without_x_events() {
        let stopping = Arc::new(AtomicBool::new(false));
        let flag = stopping.clone();
        let (send, poll_started) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut first = Some(send);
            interruptible_event::<()>(
                Some(Instant::now() + Duration::from_secs(120)),
                || flag.load(Ordering::Acquire),
                |deadline| {
                    if let Some(send) = first.take() {
                        send.send(()).unwrap();
                    }
                    std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                    Ok(None)
                },
            )
            .unwrap()
        });
        poll_started.recv_timeout(Duration::from_secs(1)).unwrap();
        let start = Instant::now();
        stopping.store(true, Ordering::Release);
        assert!(worker.join().unwrap().is_none());
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn shutdown_wins_over_ready_drag_event_and_preserves_deadlines() {
        let stopping = AtomicBool::new(false);
        let event = interruptible_event(
            Some(Instant::now() + Duration::from_secs(120)),
            || stopping.load(Ordering::Relaxed),
            |_| {
                stopping.store(true, Ordering::Relaxed);
                Ok(Some(()))
            },
        )
        .unwrap();
        assert!(event.is_none());
        let expired = interruptible_event::<()>(
            Some(Instant::now()),
            || false,
            |_| panic!("expired transfer must not poll"),
        )
        .unwrap();
        assert!(expired.is_none());
    }
}
