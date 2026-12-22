//! Minimal Present 1.0 wire operations, using x11rb's connection and cookies.
//! Layouts match x11rb-protocol 0.14's generated present.rs. Keeping this small
//! shim local avoids changing the shared manifest just to enable `present`.
//! This connection must never consume winit's or platform::x11()'s events.
use anyhow::{Result, ensure};
use std::{io::IoSlice, os::fd::{AsRawFd, RawFd}};
use x11rb::{
    connection::{Connection, RequestConnection},
    errors::ParseError,
    protocol::xproto::ConnectionExt,
    rust_connection::RustConnection,
    x11_utils::TryParse,
};

pub(super) struct Present {
    conn: RustConnection,
    opcode: u8,
    eid: u32,
    window: u32,
}

#[derive(Debug, PartialEq)]
pub(super) struct Complete {
    pub serial: u32,
    pub ust: u64,
    pub msc: u64,
}

impl Present {
    pub fn new(window: u32) -> Result<Self> {
        let (conn, _) = x11rb::connect(None)?;
        let ext = conn.query_extension(b"Present")?.reply()?;
        ensure!(ext.present, "X11 Present extension missing");
        let opcode = ext.major_opcode;
        let mut version = request(opcode, 0, 12);
        version[4..8].copy_from_slice(&1u32.to_ne_bytes());
        let reply = conn
            .send_request_with_reply::<Reply>(&[IoSlice::new(&version)], vec![])?
            .reply()?;
        ensure!(reply.word(8) >= 1, "X11 Present 1.0 required");
        // UST capability is optional (notably under XWayland). NotifyMSC can
        // still report an advancing MSC with UST = 0; timestamp receipt then.
        let eid = conn.generate_id()?;
        let mut select = request(opcode, 3, 16);
        select[4..8].copy_from_slice(&eid.to_ne_bytes());
        select[8..12].copy_from_slice(&window.to_ne_bytes());
        select[12..16].copy_from_slice(&2u32.to_ne_bytes()); // CompleteNotify
        conn.send_request_without_reply(&[IoSlice::new(&select)], vec![])?
            .check()?;
        Ok(Self {
            conn,
            opcode,
            eid,
            window,
        })
    }

    pub fn notify(&self, serial: u32, target_msc: u64) -> Result<()> {
        let bytes = notify_request(self.opcode, self.window, serial, target_msc);
        // Drop the cookie: protocol errors remain events on our own connection.
        drop(
            self.conn
                .send_request_without_reply(&[IoSlice::new(&bytes)], vec![])?,
        );
        self.conn.flush()?;
        Ok(())
    }

    /// None once nothing is buffered: the caller then sleeps on `fd`.
    pub fn poll(&self) -> Result<Option<Complete>> {
        // Also receiving other clients' Pixmap completions is normal. Their
        // serials cannot safely be matched to our Vulkan frames; ignore them.
        loop {
            let Some(raw) = self.conn.poll_for_raw_event()? else {
                return Ok(None);
            };
            ensure!(raw.first() != Some(&0), "X11 Present request failed");
            if let Some(event) = complete(&raw, self.opcode, self.eid, self.window) {
                return Ok(Some(event));
            }
        }
    }

    pub fn fd(&self) -> RawFd {
        self.conn.stream().as_raw_fd()
    }
}

fn request(opcode: u8, minor: u8, length: usize) -> Vec<u8> {
    let mut bytes = vec![0; length];
    bytes[0] = opcode;
    bytes[1] = minor;
    bytes[2..4].copy_from_slice(&((length / 4) as u16).to_ne_bytes());
    bytes
}

fn notify_request(opcode: u8, window: u32, serial: u32, msc: u64) -> Vec<u8> {
    let mut bytes = request(opcode, 2, 40);
    bytes[4..8].copy_from_slice(&window.to_ne_bytes());
    bytes[8..12].copy_from_slice(&serial.to_ne_bytes());
    bytes[16..24].copy_from_slice(&msc.to_ne_bytes());
    bytes
}

fn complete(raw: &[u8], opcode: u8, eid: u32, window: u32) -> Option<Complete> {
    if raw.len() != 40 || raw[0] != 35 || raw[1] != opcode
        || u32::from_ne_bytes(raw[4..8].try_into().ok()?) != 2
        || u16::from_ne_bytes(raw[8..10].try_into().ok()?) != 1
        || raw[10] != 1 // NotifyMSC, never Pixmap
        || u32::from_ne_bytes(raw[12..16].try_into().ok()?) != eid
        || u32::from_ne_bytes(raw[16..20].try_into().ok()?) != window
    {
        return None;
    }
    Some(Complete {
        serial: u32::from_ne_bytes(raw[20..24].try_into().ok()?),
        ust: u64::from_ne_bytes(raw[24..32].try_into().ok()?),
        msc: u64::from_ne_bytes(raw[32..40].try_into().ok()?),
    })
}

struct Reply([u8; 32]);
impl Reply {
    fn word(&self, offset: usize) -> u32 {
        u32::from_ne_bytes(self.0[offset..offset + 4].try_into().unwrap())
    }
}
impl TryParse for Reply {
    fn try_parse(value: &[u8]) -> Result<(Self, &[u8]), ParseError> {
        let bytes = value.get(..32).ok_or(ParseError::InsufficientData)?;
        if bytes[0] != 1 || bytes[4..8] != [0; 4] {
            return Err(ParseError::InvalidValue);
        }
        Ok((Self(bytes.try_into().unwrap()), &value[32..]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[test]
    fn present_wire_rejects_unrelated_and_pixmap_events() {
        let mut raw = vec![0; 40];
        raw[0] = 35;
        raw[1] = 147;
        raw[4..8].copy_from_slice(&2u32.to_ne_bytes());
        raw[8..10].copy_from_slice(&1u16.to_ne_bytes());
        raw[10] = 1;
        raw[12..16].copy_from_slice(&42u32.to_ne_bytes());
        raw[16..20].copy_from_slice(&43u32.to_ne_bytes());
        raw[20..24].copy_from_slice(&7u32.to_ne_bytes());
        raw[24..32].copy_from_slice(&123_456u64.to_ne_bytes());
        raw[32..40].copy_from_slice(&987u64.to_ne_bytes());
        assert_eq!(
            complete(&raw, 147, 42, 43),
            Some(Complete {
                serial: 7,
                ust: 123_456,
                msc: 987
            })
        );
        assert!(complete(&raw[..39], 147, 42, 43).is_none());
        assert!(complete(&raw, 148, 42, 43).is_none());
        assert!(complete(&raw, 147, 44, 43).is_none());
        assert!(complete(&raw, 147, 42, 44).is_none());
        raw[10] = 0; // A real pixmap completion does not identify our frame.
        assert!(complete(&raw, 147, 42, 43).is_none());
    }

    #[test]
    fn notify_wire_keeps_padding_and_divisors_zero() {
        let raw = notify_request(147, 43, 7, 987);
        assert_eq!(&raw[..4], &[147, 2, 10, 0]);
        assert_eq!(&raw[12..16], &[0; 4]);
        assert_eq!(&raw[16..24], &987u64.to_ne_bytes());
        assert_eq!(&raw[24..], &[0; 16]);
    }

    #[test]
    #[ignore = "requires a real X11/XWayland server with Present; inactive displays may skip notifications"]
    fn x11_present_reports_advancing_msc_and_ust() -> Result<()> {
        use std::time::{Duration, Instant};
        use x11rb::protocol::xproto::{CreateWindowAux, WindowClass};
        let (owner, screen) = x11rb::connect(None)?;
        let root = &owner.setup().roots[screen];
        let window = owner.generate_id()?;
        owner
            .create_window(
                root.root_depth,
                window,
                root.root,
                0,
                0,
                64,
                64,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new(),
            )?
            .check()?;
        owner.map_window(window)?.check()?;
        let present = Present::new(window)?;
        present.notify(1, 0)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        let next = || -> Result<Option<(Complete, Instant)>> {
            while Instant::now() < deadline {
                if let Some(event) = present.poll()? {
                    return Ok(Some((event, Instant::now())));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(None)
        };
        let Some((first, first_received)) = next()? else {
            eprintln!("SKIP: no X11 Present notification; display may be off (DPMS)");
            owner.destroy_window(window)?.check()?;
            return Ok(());
        };
        ensure!(first.serial == 1, "invalid initial notification");
        present.notify(2, first.msc.checked_add(1).context("MSC overflow")?)?;
        let Some((second, second_received)) = next()? else {
            eprintln!("SKIP: X11 MSC stopped advancing; display may be off (DPMS)");
            owner.destroy_window(window)?.check()?;
            return Ok(());
        };
        ensure!(
            second.serial == 2,
            "invalid second notification: {second:?}"
        );
        ensure!(
            second.msc >= first.msc,
            "MSC regressed: {first:?} -> {second:?}"
        );
        if second.msc == first.msc {
            eprintln!(
                "SKIP: X11 MSC did not advance (display may be off/DPMS): {first:?} -> {second:?}"
            );
            owner.destroy_window(window)?.check()?;
            return Ok(());
        }
        if first.ust != 0 && second.ust != 0 {
            ensure!(second.ust > first.ust, "UST did not advance");
        } else {
            ensure!(
                second_received > first_received,
                "receipt clock did not advance"
            );
            eprintln!("UST unavailable: MSC advanced; using monotonic receipt time");
        }
        eprintln!("X11 Present: {first:?} -> {second:?}");
        owner.destroy_window(window)?.check()?;
        Ok(())
    }
}
