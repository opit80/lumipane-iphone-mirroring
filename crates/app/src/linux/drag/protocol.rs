//! XDND target discovery and the pure status/position state machine.
use crate::winclip::x11::Endpoint;
use anyhow::{Result, ensure};
use x11rb::{
    connection::Connection,
    protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask},
};

pub struct Atoms {
    pub selection: u32,
    pub uri: u32,
    pub copy: u32,
    pub enter: u32,
    pub leave: u32,
    pub position: u32,
    pub status: u32,
    pub drop: u32,
    pub finished: u32,
    aware: u32,
    proxy: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub window: u32,
    pub receiver: u32,
    pub version: u8,
}

impl Atoms {
    pub fn new(ep: &Endpoint) -> Result<Self> {
        Ok(Self {
            selection: ep.atom("XdndSelection")?,
            uri: ep.atom("text/uri-list")?,
            copy: ep.atom("XdndActionCopy")?,
            enter: ep.atom("XdndEnter")?,
            leave: ep.atom("XdndLeave")?,
            position: ep.atom("XdndPosition")?,
            status: ep.atom("XdndStatus")?,
            drop: ep.atom("XdndDrop")?,
            finished: ep.atom("XdndFinished")?,
            aware: ep.atom("XdndAware")?,
            proxy: ep.atom("XdndProxy")?,
        })
    }

    pub fn send(&self, ep: &Endpoint, target: Target, kind: u32, data: [u32; 5]) -> Result<()> {
        // With a proxy, event.window still names the logical target.
        let event = ClientMessageEvent::new(32, target.window, kind, data);
        ep.conn
            .send_event(false, target.receiver, EventMask::NO_EVENT, event)?
            .check()?;
        ep.conn.flush()?;
        Ok(())
    }

    fn word(&self, ep: &Endpoint, window: u32, atom: u32, type_: AtomEnum) -> Option<u32> {
        let reply = ep
            .conn
            .get_property(false, window, atom, type_, 0, 1)
            .ok()?
            .reply()
            .ok()?;
        if reply.format != 32 || reply.bytes_after != 0 {
            return None;
        }
        reply.value32()?.next()
    }

    fn aware_target(&self, ep: &Endpoint, window: u32) -> Option<Target> {
        // XDND requires the proxy to point to itself as well. Invalid proxies
        // are ignored, rather than redirecting messages to an arbitrary XID.
        let receiver = self
            .word(ep, window, self.proxy, AtomEnum::WINDOW)
            .filter(|p| *p != 0 && self.word(ep, *p, self.proxy, AtomEnum::WINDOW) == Some(*p))
            .unwrap_or(window);
        let version = self.word(ep, receiver, self.aware, AtomEnum::ATOM)?;
        (version >= 3).then_some(Target {
            window,
            receiver,
            version: version.min(5) as u8,
        })
    }

    pub fn target(&self, ep: &Endpoint) -> Result<Option<Target>> {
        let mut window = ep.root;
        // QueryPointer traverses real and virtual roots as well as WM frames.
        // Use the deepest aware ancestor, never a sibling behind the pointer.
        let mut path = Vec::new();
        for _ in 0..128 {
            ensure!(!path.contains(&window), "cyclic X11 window tree");
            path.push(window);
            let pointer = match ep.conn.query_pointer(window)?.reply() {
                Ok(p) => p,
                Err(_) => return Ok(None), // the window disappeared mid-move
            };
            if !pointer.same_screen {
                return Ok(None);
            }
            if pointer.child == 0 {
                break;
            }
            window = pointer.child;
        }
        // Reparenting can happen between QueryPointer replies. Walk QueryTree
        // from the actual leaf too, including any newly inserted parent.
        let mut seen = Vec::new();
        for _ in 0..128 {
            if seen.contains(&window) {
                break;
            }
            seen.push(window);
            if let Some(target) = self.aware_target(ep, window) {
                return Ok(Some(target));
            }
            let tree = match ep.conn.query_tree(window)?.reply() {
                Ok(t) => t,
                Err(_) => break,
            };
            if tree.parent == 0 {
                break;
            }
            window = tree.parent;
        }
        Ok(None)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub x: i16,
    pub y: i16,
    pub time: u32,
}
impl Position {
    pub fn packed(self) -> u32 {
        ((self.x as u16 as u32) << 16) | self.y as u16 as u32
    }
    fn same_location(self, other: Self) -> bool {
        self.x == other.x && self.y == other.y
    }
}

#[derive(Default)]
pub struct Negotiation {
    pub waiting: bool,
    pub accepted: bool,
    last: Option<Position>,
    rectangle: Option<(i32, i32, i32, i32)>,
}
impl Negotiation {
    pub fn sent(&mut self, p: Position) {
        self.last = Some(p);
        self.waiting = true;
    }
    pub fn timeout(&mut self) {
        self.waiting = false;
        self.accepted = false;
        self.last = None;
        self.rectangle = None;
    }
    pub fn needs_position(&self, p: Position) -> bool {
        if self.last.is_some_and(|last| last.same_location(p)) {
            return false;
        }
        !self.rectangle.is_some_and(|(x, y, w, h)| {
            i32::from(p.x) >= x
                && i32::from(p.x) < x + w
                && i32::from(p.y) >= y
                && i32::from(p.y) < y + h
        })
    }
    pub fn status(&mut self, data: [u32; 5], copy: u32, _version: u8) {
        self.waiting = false;
        self.accepted = data[1] & 1 != 0 && data[4] == copy;
        let (x, y) = ((data[2] >> 16) as i16 as i32, data[2] as i16 as i32);
        let (w, h) = ((data[3] >> 16) as i32, (data[3] & 0xffff) as i32);
        self.rectangle = (data[1] & 2 == 0 && w != 0 && h != 0).then_some((x, y, w, h));
    }
}

pub fn finished(data: [u32; 5], version: u8, copy: u32) -> bool {
    // Before v5 the receipt itself was the success indication.
    version < 5 || (data[1] & 1 != 0 && data[2] == copy)
}

/// Core cursor-font feedback works without an Xcursor/theme dependency.
pub struct Feedback<'a> {
    ep: &'a Endpoint,
    copy: u32,
    pub reject: u32,
}
impl<'a> Feedback<'a> {
    pub fn new(ep: &'a Endpoint) -> Result<Self> {
        let c = &ep.conn;
        let font = c.generate_id()?;
        c.open_font(font, b"cursor")?.check()?;
        let copy = c.generate_id()?;
        let reject = c.generate_id()?;
        // XC_plus / XC_X_cursor, with their adjacent mask glyphs.
        c.create_glyph_cursor(copy, font, font, 90, 91, 0, 0, 0, 65535, 65535, 65535)?
            .check()?;
        c.create_glyph_cursor(reject, font, font, 0, 1, 0, 0, 0, 65535, 65535, 65535)?
            .check()?;
        c.close_font(font)?;
        Ok(Self { ep, copy, reject })
    }

    pub fn show(&self, accepted: bool) -> Result<()> {
        self.ep
            .conn
            .change_active_pointer_grab(
                if accepted { self.copy } else { self.reject },
                x11rb::CURRENT_TIME,
                EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION,
            )?
            .check()?;
        self.ep.conn.flush()?;
        Ok(())
    }
}
impl Drop for Feedback<'_> {
    fn drop(&mut self) {
        let _ = self.ep.conn.free_cursor(self.copy);
        let _ = self.ep.conn.free_cursor(self.reject);
        let _ = self.ep.conn.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires an X11/XWayland DISPLAY"]
    fn x11_proxy_routes_enter_with_original_target_window() {
        let _guard = crate::winclip::x11_test_lock();
        use std::time::{Duration, Instant};
        use x11rb::{
            protocol::{Event, xproto::PropMode},
            wrapper::ConnectionExt as _,
        };
        let source = Endpoint::new().unwrap();
        let target = Endpoint::new().unwrap();
        let proxy = Endpoint::new().unwrap();
        let atoms = Atoms::new(&source).unwrap();
        assert!(atoms.aware_target(&source, target.window).is_none());
        for (window, atom, value, type_) in [
            (target.window, atoms.aware, 5, AtomEnum::ATOM),
            (target.window, atoms.proxy, proxy.window, AtomEnum::WINDOW),
            (proxy.window, atoms.proxy, proxy.window, AtomEnum::WINDOW),
            (proxy.window, atoms.aware, 4, AtomEnum::ATOM),
        ] {
            source
                .conn
                .change_property32(PropMode::REPLACE, window, atom, type_, &[value])
                .unwrap()
                .check()
                .unwrap();
        }
        let destination = atoms.aware_target(&source, target.window).unwrap();
        assert_eq!(
            destination,
            Target {
                window: target.window,
                receiver: proxy.window,
                version: 4
            }
        );
        let data = [source.window, 4 << 24, atoms.uri, 0, 0];
        atoms.send(&source, destination, atoms.enter, data).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Event::ClientMessage(e) =
                proxy.event(Some(deadline)).unwrap().expect("missing Enter")
            {
                assert_eq!(e.window, target.window);
                assert_eq!(e.type_, atoms.enter);
                assert_eq!(e.data.as_data32(), data);
                break;
            }
        }
    }

    #[test]
    fn coordinates_preserve_negative_monitor_origins() {
        assert_eq!(
            Position {
                x: -1920,
                y: -10,
                time: 0
            }
            .packed(),
            0xf880_fff6
        );
    }
    #[test]
    fn status_coalesces_moves_and_honours_target_rectangle() {
        let mut n = Negotiation::default();
        let a = Position {
            x: -100,
            y: 20,
            time: 1,
        };
        assert!(n.needs_position(a));
        n.sent(a);
        assert!(n.waiting);
        n.status(
            [
                1,
                1,
                Position {
                    x: -200,
                    y: 0,
                    time: 0,
                }
                .packed(),
                (200 << 16) | 100,
                42,
            ],
            42,
            5,
        );
        assert!(n.accepted);
        assert!(!n.waiting);
        assert!(!n.needs_position(Position { x: -50, ..a }));
        assert!(n.needs_position(Position { x: 0, ..a }));
        n.status([1, 3, 0, 0, 42], 42, 5);
        assert!(n.needs_position(Position { x: -50, ..a }));
        assert!(!n.needs_position(a));
    }
    #[test]
    fn rejection_move_and_timeout_never_become_copy() {
        let mut n = Negotiation::default();
        n.status([1, 1, 0, 0, 99], 42, 5);
        assert!(!n.accepted);
        n.status([1, 0, 0, 0, 42], 42, 5);
        assert!(!n.accepted);
        n.timeout();
        assert!(!n.waiting);
        assert!(!n.accepted);
        assert!(!finished([1, 0, 42, 0, 0], 5, 42));
        assert!(!finished([1, 1, 99, 0, 0], 5, 42));
        assert!(finished([1, 1, 42, 0, 0], 5, 42));
        assert!(finished([1, 0, 0, 0, 0], 4, 42));
    }
}
