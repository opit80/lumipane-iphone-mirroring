//! Bounded ICCCM selection conversions and INCR transfers, shared with XDND.
use anyhow::{Result, bail, ensure};
use std::{
    os::fd::AsRawFd,
    sync::Arc,
    time::{Duration, Instant},
};
use x11rb::{
    connection::{Connection, RequestConnection},
    protocol::{
        Event,
        xfixes::{ConnectionExt as _, SelectionEventMask},
        xproto::{
            AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, CreateWindowAux, EventMask,
            PropMode, Property, SelectionNotifyEvent, SelectionRequestEvent, WindowClass,
        },
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

pub struct Atoms {
    pub clipboard: u32,
    pub targets: u32,
    pub timestamp: u32,
    multiple: u32,
    atom_pair: u32,
    incr: u32,
    property: u32,
}

pub struct Endpoint {
    pub conn: RustConnection,
    pub window: u32,
    pub root: u32,
    pub atoms: Atoms,
    reject_selection_changes: bool,
}

impl Endpoint {
    pub fn new() -> Result<Self> {
        let (conn, screen) = x11rb::connect(None)?;
        let root = conn.setup().roots[screen].root;
        let window = conn.generate_id()?;
        conn.create_window(
            0,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?
        .check()?;
        let atom =
            |name: &[u8]| -> Result<u32> { Ok(conn.intern_atom(false, name)?.reply()?.atom) };
        let atoms = Atoms {
            clipboard: atom(b"CLIPBOARD")?,
            targets: atom(b"TARGETS")?,
            timestamp: atom(b"TIMESTAMP")?,
            multiple: atom(b"MULTIPLE")?,
            atom_pair: atom(b"ATOM_PAIR")?,
            incr: atom(b"INCR")?,
            property: atom(b"_LUMIPANE_SELECTION")?,
        };
        Ok(Self {
            conn,
            root,
            window,
            atoms,
            reject_selection_changes: false,
        })
    }

    /// A reader never combines formats from different selection revisions,
    /// including owners that reuse the same XID for every copy.
    pub fn watch(&mut self, selection: u32) -> Result<()> {
        self.conn.xfixes_query_version(5, 0)?.reply()?;
        self.conn
            .xfixes_select_selection_input(
                self.window,
                selection,
                SelectionEventMask::SET_SELECTION_OWNER
                    | SelectionEventMask::SELECTION_WINDOW_DESTROY
                    | SelectionEventMask::SELECTION_CLIENT_CLOSE,
            )?
            .check()?;
        self.reject_selection_changes = true;
        Ok(())
    }

    fn check_event(&self, event: &Event) -> Result<()> {
        ensure!(
            !self.reject_selection_changes || !matches!(event, Event::XfixesSelectionNotify(_)),
            "clipboard changed during conversion"
        );
        Ok(())
    }

    pub fn verify_owner(&self, selection: u32, owner: u32) -> Result<()> {
        ensure!(
            self.conn.get_selection_owner(selection)?.reply()?.owner == owner,
            "clipboard owner changed"
        );
        while let Some(event) = self.conn.poll_for_event()? {
            self.check_event(&event)?;
        }
        Ok(())
    }

    pub fn atom(&self, name: &str) -> Result<u32> {
        Ok(self.conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
    }

    /// The connection has one event consumer. poll(2) sleeps until an X event
    /// or a transfer deadline; it never samples selection ownership.
    pub fn event(&self, deadline: Option<Instant>) -> Result<Option<Event>> {
        loop {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Ok(None);
            }
            if let Some(e) = self.conn.poll_for_event()? {
                self.check_event(&e)?;
                return Ok(Some(e));
            }
            let timeout = match deadline {
                Some(d) => {
                    let Some(left) = d.checked_duration_since(Instant::now()) else {
                        return Ok(None);
                    };
                    left.as_millis().max(1).min(i32::MAX as u128) as i32
                }
                None => -1,
            };
            self.conn.flush()?;
            if let Some(e) = self.conn.poll_for_event()? {
                self.check_event(&e)?;
                return Ok(Some(e));
            }
            #[repr(C)]
            struct PollFd {
                fd: i32,
                events: i16,
                revents: i16,
            }
            unsafe extern "C" {
                fn poll(fds: *mut PollFd, nfds: usize, timeout: i32) -> i32;
            }
            let mut fd = PollFd {
                fd: self.conn.stream().as_raw_fd(),
                events: 1,
                revents: 0,
            };
            // SAFETY: Linux pollfd layout, one live descriptor, valid mutable
            // storage for the duration of this synchronous call.
            let ready = unsafe { poll(&mut fd, 1, timeout) };
            if ready < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::Interrupted {
                    return Err(e.into());
                }
            } else if ready == 0 {
                return Ok(None);
            } else if fd.revents & (8 | 16 | 32) != 0 {
                bail!("X11 connection closed");
            }
        }
    }

    pub fn server_time(&self) -> Result<u32> {
        self.conn.change_property8(
            PropMode::REPLACE,
            self.window,
            self.atoms.property,
            AtomEnum::INTEGER,
            &[0],
        )?;
        let deadline = Instant::now() + Duration::from_secs(2);
        while let Some(event) = self.event(Some(deadline))? {
            if let Event::PropertyNotify(e) = event
                && e.window == self.window
                && e.atom == self.atoms.property
            {
                return Ok(e.time);
            }
        }
        bail!("X11 timestamp timed out")
    }

    pub fn convert(&self, selection: u32, target: u32, limit: usize) -> Result<Option<Vec<u8>>> {
        let property = self.atoms.property;
        self.conn.delete_property(self.window, property)?;
        self.conn.convert_selection(
            self.window,
            selection,
            target,
            property,
            x11rb::CURRENT_TIME,
        )?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let Some(event) = self.event(Some(deadline))? else {
                bail!("selection conversion timed out");
            };
            if let Event::SelectionNotify(e) = event
                && e.requestor == self.window
                && e.selection == selection
                && e.target == target
            {
                if e.property == 0 {
                    return Ok(None);
                }
                ensure!(e.property == property, "unexpected selection property");
                break;
            }
        }
        // The INCR header is four bytes even for an empty selection/zero limit.
        let initial = self.property(self.window, property, limit.max(4))?;
        if initial.type_ != self.atoms.incr {
            ensure!(initial.value.len() <= limit, "selection exceeds size limit");
            ensure!(
                initial.format == if target == self.atoms.targets { 32 } else { 8 },
                "invalid selection format"
            );
            self.conn.delete_property(self.window, property)?;
            return Ok(Some(initial.value));
        }
        let mut transfer = Incr::new(initial.format, &initial.value, target == self.atoms.targets, limit)?;
        self.conn.delete_property(self.window, property)?;
        loop {
            let Some(event) = self.event(Some(deadline))? else {
                bail!("INCR conversion timed out");
            };
            if let Event::PropertyNotify(e) = event
                && e.window == self.window
                && e.atom == property
                && e.state == Property::NEW_VALUE
            {
                let chunk =
                    self.property(self.window, property, limit.saturating_sub(transfer.data.len()))?;
                let done = transfer.push(chunk.format, chunk.type_, &chunk.value)?;
                self.conn.delete_property(self.window, property)?;
                if done {
                    return Ok(Some(transfer.data));
                }
            }
        }
    }

    fn property(
        &self,
        window: u32,
        atom: u32,
        limit: usize,
    ) -> Result<x11rb::protocol::xproto::GetPropertyReply> {
        let reply = self
            .conn
            .get_property(
                false,
                window,
                atom,
                AtomEnum::ANY,
                0,
                limit.div_ceil(4).min(u32::MAX as usize) as u32,
            )?
            .reply()?;
        ensure!(
            reply.bytes_after == 0 && reply.value.len() <= limit,
            "selection exceeds size limit"
        );
        Ok(reply)
    }
}

/// Pure INCR validation, shared by real X properties and malformed-input tests.
struct Incr {
    data: Vec<u8>,
    data_type: Option<u32>,
    format: u8,
    limit: usize,
}

impl Incr {
    fn new(format: u8, header: &[u8], atoms: bool, limit: usize) -> Result<Self> {
        ensure!(format == 32 && header.len() == 4, "invalid INCR header");
        let advertised = u32::from_ne_bytes(header.try_into().expect("four bytes")) as usize;
        ensure!(advertised <= limit, "selection too large");
        // The advertised size is only a lower bound; never reserve from it.
        Ok(Self { data: Vec::new(), data_type: None, format: if atoms { 32 } else { 8 }, limit })
    }

    fn push(&mut self, format: u8, data_type: u32, bytes: &[u8]) -> Result<bool> {
        ensure!(format == self.format && bytes.len().is_multiple_of(usize::from(format) / 8),
            "invalid INCR format");
        ensure!(self.data_type.is_none_or(|t| t == data_type), "INCR type changed");
        ensure!(bytes.len() <= self.limit.saturating_sub(self.data.len()), "selection exceeds size limit");
        self.data_type = Some(data_type);
        self.data.extend_from_slice(bytes);
        Ok(bytes.is_empty())
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = self.conn.destroy_window(self.window);
        let _ = self.conn.flush();
    }
}

pub fn atom_list(bytes: &[u8]) -> Vec<u32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_ne_bytes(*b))
        .collect()
}

struct Transfer {
    window: u32,
    property: u32,
    target: u32,
    data: Arc<Vec<u8>>,
    offset: usize,
    deadline: Instant,
}

pub struct SelectionOwner {
    selection: u32,
    pub timestamp: u32,
    items: Vec<(u32, Arc<Vec<u8>>)>,
    transfers: Vec<Transfer>,
}

impl SelectionOwner {
    pub fn new(selection: u32) -> Self {
        Self {
            selection,
            timestamp: 0,
            items: Vec::new(),
            transfers: Vec::new(),
        }
    }

    pub fn publish(&mut self, ep: &Endpoint, items: Vec<(u32, Vec<u8>)>, time: u32) -> Result<()> {
        ep.conn
            .set_selection_owner(ep.window, self.selection, time)?
            .check()?;
        ensure!(
            ep.conn.get_selection_owner(self.selection)?.reply()?.owner == ep.window,
            "selection ownership refused"
        );
        self.items = items.into_iter().map(|(a, b)| (a, Arc::new(b))).collect();
        self.timestamp = time;
        Ok(())
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.transfers.iter().map(|t| t.deadline).min()
    }

    pub fn expire(&mut self, ep: &Endpoint) {
        let now = Instant::now();
        let expired: Vec<_> = self
            .transfers
            .iter()
            .filter(|t| t.deadline <= now)
            .map(|t| t.window)
            .collect();
        self.transfers.retain(|t| t.deadline > now);
        for window in expired {
            self.unwatch(ep, window);
        }
    }

    fn unwatch(&self, ep: &Endpoint, window: u32) {
        if !self.transfers.iter().any(|t| t.window == window) {
            let _ = ep.conn.change_window_attributes(
                window,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
            );
        }
    }

    pub fn event(&mut self, ep: &Endpoint, event: &Event) -> Result<bool> {
        match event {
            Event::SelectionRequest(e) if e.selection == self.selection => {
                // A disappearing requestor must not tear down the owner thread.
                if let Err(error) = self.request(ep, e) {
                    tracing::debug!("selection request: {error:#}");
                }
                Ok(true)
            }
            Event::SelectionClear(e) if e.selection == self.selection => {
                // A queued clear can precede a newer publish on this same
                // connection. Do not erase the newly acquired selection.
                if ep.conn.get_selection_owner(self.selection)?.reply()?.owner != ep.window {
                    self.items.clear();
                }
                // ICCCM requires already-started INCR transfers to finish.
                Ok(true)
            }
            Event::PropertyNotify(e) if e.state == Property::DELETE => {
                if let Some(index) = self
                    .transfers
                    .iter()
                    .position(|t| t.window == e.window && t.property == e.atom)
                {
                    let t = &mut self.transfers[index];
                    let end = (t.offset + Self::chunk_size(ep)).min(t.data.len());
                    let cookie = ep.conn.change_property8(
                        PropMode::REPLACE,
                        t.window,
                        t.property,
                        t.target,
                        &t.data[t.offset..end],
                    )?;
                    let finished = t.offset == t.data.len();
                    t.offset = end;
                    t.deadline = Instant::now() + Duration::from_secs(15);
                    if cookie.check().is_err() || finished {
                        let t = self.transfers.swap_remove(index);
                        self.unwatch(ep, t.window);
                    }
                    ep.conn.flush()?;
                    return Ok(true);
                }
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    fn chunk_size(ep: &Endpoint) -> usize {
        ep.conn
            .maximum_request_bytes()
            .saturating_sub(64)
            .min(64 << 10)
    }

    fn offer(&mut self, ep: &Endpoint, target: u32, window: u32, property: u32) -> Result<bool> {
        if target == ep.atoms.targets {
            let mut atoms: Vec<_> = self.items.iter().map(|(a, _)| *a).collect();
            atoms.extend([ep.atoms.targets, ep.atoms.timestamp, ep.atoms.multiple]);
            ep.conn
                .change_property32(PropMode::REPLACE, window, property, AtomEnum::ATOM, &atoms)?
                .check()?;
        } else if target == ep.atoms.timestamp {
            ep.conn
                .change_property32(
                    PropMode::REPLACE,
                    window,
                    property,
                    AtomEnum::INTEGER,
                    &[self.timestamp],
                )?
                .check()?;
        } else if let Some((_, data)) = self.items.iter().find(|(a, _)| *a == target) {
            if data.len() <= Self::chunk_size(ep) {
                ep.conn
                    .change_property8(PropMode::REPLACE, window, property, target, data)?
                    .check()?;
            } else {
                ensure!(self.transfers.len() < 128, "too many INCR transfers");
                ensure!(
                    !self
                        .transfers
                        .iter()
                        .any(|t| t.window == window && t.property == property),
                    "duplicate INCR property"
                );
                ep.conn
                    .change_window_attributes(
                        window,
                        &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
                    )?
                    .check()?;
                ep.conn
                    .change_property32(
                        PropMode::REPLACE,
                        window,
                        property,
                        ep.atoms.incr,
                        &[data.len() as u32],
                    )?
                    .check()?;
                self.transfers.push(Transfer {
                    window,
                    property,
                    target,
                    data: data.clone(),
                    offset: 0,
                    deadline: Instant::now() + Duration::from_secs(15),
                });
            }
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    fn request(&mut self, ep: &Endpoint, e: &SelectionRequestEvent) -> Result<()> {
        let property = if e.property == 0 {
            e.target
        } else {
            e.property
        };
        let mut accepted = false;
        if !self.items.is_empty() {
            if e.target == ep.atoms.multiple && e.property != 0 {
                let pairs = ep.property(e.requestor, property, 4096)?;
                if pairs.format == 32
                    && pairs.type_ == ep.atoms.atom_pair
                    && pairs.value.len() % 8 == 0
                {
                    let mut pairs = atom_list(&pairs.value);
                    for pair in pairs.as_chunks_mut::<2>().0 {
                        if pair[0] == ep.atoms.multiple
                            || pair[1] == 0
                            || pair[1] == property
                            || !self
                                .offer(ep, pair[0], e.requestor, pair[1])
                                .unwrap_or(false)
                        {
                            pair[1] = 0;
                        }
                    }
                    ep.conn
                        .change_property32(
                            PropMode::REPLACE,
                            e.requestor,
                            property,
                            ep.atoms.atom_pair,
                            &pairs,
                        )?
                        .check()?;
                    accepted = true;
                }
            } else {
                accepted = self
                    .offer(ep, e.target, e.requestor, property)
                    .unwrap_or(false);
            }
        }
        let notify = SelectionNotifyEvent {
            response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: e.time,
            requestor: e.requestor,
            selection: e.selection,
            target: e.target,
            property: if accepted { property } else { 0 },
        };
        ep.conn
            .send_event(false, e.requestor, EventMask::NO_EVENT, notify)?;
        ep.conn.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(payload: Vec<u8>, limit: usize) -> Result<Option<Vec<u8>>> {
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || -> Result<()> {
            let ep = Endpoint::new()?;
            let selection = ep.atom(&format!("_LUMIPANE_TEST_{}", ep.window))?;
            let target = ep.atom("application/x-lumipane-test")?;
            let mut owner = SelectionOwner::new(selection);
            owner.publish(&ep, vec![(target, payload)], x11rb::CURRENT_TIME)?;
            ready_tx.send((selection, target))?;
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut requested = false;
            loop {
                let event = ep
                    .event(Some(deadline))?
                    .ok_or_else(|| anyhow::anyhow!("test owner timed out"))?;
                requested |= matches!(event, Event::SelectionRequest(_));
                owner.event(&ep, &event)?;
                if requested && owner.deadline().is_none() {
                    return Ok(());
                }
            }
        });
        let result = (|| {
            let (selection, target) = ready_rx.recv_timeout(Duration::from_secs(3))?;
            let ep = Endpoint::new()?;
            ep.convert(selection, target, limit)
        })();
        // Join even when the requestor fails, before releasing X11_TEST_LOCK.
        worker.join().expect("selection worker panicked")?;
        result
    }

    #[test]
    fn atom_words_use_connection_byte_order_and_ignore_incomplete_word() {
        let mut data = 0x0123_4567u32.to_ne_bytes().to_vec();
        data.extend_from_slice(&99u32.to_ne_bytes());
        data.push(1);
        assert_eq!(atom_list(&data), [0x0123_4567, 99]);
    }

    #[test]
    #[ignore = "requires an X11/XWayland DISPLAY"]
    fn x11_queued_clear_does_not_erase_reacquired_selection() {
        let _guard = crate::winclip::x11_test_lock();
        let ep = Endpoint::new().unwrap();
        let other = Endpoint::new().unwrap();
        let selection = ep
            .atom(&format!("_LUMIPANE_CLEAR_TEST_{}", ep.window))
            .unwrap();
        let target = ep.atom("UTF8_STRING").unwrap();
        let mut owner = SelectionOwner::new(selection);
        owner
            .publish(&ep, vec![(target, b"old".to_vec())], x11rb::CURRENT_TIME)
            .unwrap();
        other
            .conn
            .set_selection_owner(other.window, selection, x11rb::CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
        owner
            .publish(&ep, vec![(target, b"new".to_vec())], x11rb::CURRENT_TIME)
            .unwrap();
        ep.conn.get_input_focus().unwrap().reply().unwrap();
        let mut cleared = false;
        while let Some(event) = ep.conn.poll_for_event().unwrap() {
            cleared |= matches!(event, Event::SelectionClear(_));
            owner.event(&ep, &event).unwrap();
        }
        assert!(cleared);
        assert_eq!(owner.items[0].1.as_slice(), b"new");
    }

    #[test]
    #[ignore = "requires an X11/XWayland DISPLAY"]
    fn x11_direct_selection_round_trip() {
        let _guard = crate::winclip::x11_test_lock();
        let bytes = b"hello \xc4\xb1 \xf0\x9f\x93\xb1".to_vec();
        assert_eq!(round_trip(bytes.clone(), 1024).unwrap(), Some(bytes));
    }

    #[test]
    #[ignore = "requires an X11/XWayland DISPLAY"]
    fn x11_incr_selection_round_trip() {
        let _guard = crate::winclip::x11_test_lock();
        let bytes: Vec<_> = (0..512 * 1024).map(|i| (i % 251) as u8).collect();
        assert_eq!(round_trip(bytes.clone(), bytes.len()).unwrap(), Some(bytes));
    }
}
