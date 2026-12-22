//! Real-server tests: no SendEvent or keyboard-map writes. XTest releases stale
//! keys before injection; an unreleaseable compositor key explicitly skips.
//! Uses the existing x11rb XKB/XTest features; no map or manifest changes.
//! Run this module alone, serially: winit permits one event loop per process.
//!
//! Boundary: the raw fixture exercises Keyboard/key_events; the winit fixture
//! exercises actual backend events -> shared hid_usage/Mapper/Gesture. App's
//! shortcut dispatch, clipboard interception and device transport are outside
//! this fixture. In particular, XTest cannot generate fractional XI2 scrolling.

use super::*;
use std::{
    io::Write,
    thread,
    time::{Duration, Instant},
};
use x11rb::protocol::{Event, xkb, xkb::ConnectionExt as _, xproto::*, xtest::ConnectionExt as _};

const TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Debug, Default)]
struct XkbState {
    base: u8,
    latched: u8,
    locked: u8,
    group: u8,
    locked_group: u8,
    latched_group: i16,
}

fn xkb_state(c: &RustConnection) -> Result<XkbState> {
    ensure!(
        c.xkb_use_extension(1, 0)?.reply()?.supported,
        "XKB 1.0 unsupported"
    );
    let reply = c.xkb_get_state(xkb::ID::USE_CORE_KBD.into())?.reply()?;
    Ok(XkbState {
        base: u16::from(reply.base_mods) as u8,
        latched: u16::from(reply.latched_mods) as u8,
        locked: u16::from(reply.locked_mods) as u8,
        group: reply.group.into(),
        locked_group: reply.locked_group.into(),
        latched_group: reply.latched_group,
    })
}

fn held_keys(map: &[u8; 32]) -> Vec<u8> {
    (0..=255u8)
        .filter(|&code| map[code as usize / 8] & (1 << (code % 8)) != 0)
        .collect()
}

fn keyboard_blocker(state: &XkbState, map: &[u8; 32], k: &Keyboard) -> Option<String> {
    let held = held_keys(map);
    if !held.is_empty() {
        let names: Vec<_> = held
            .iter()
            .map(|&code| {
                let name = if k.row(code).contains(&0xffeb) {
                    "Super_L"
                } else if k.row(code).contains(&0xffec) {
                    "Super_R"
                } else {
                    "key"
                };
                format!("{name} (keycode {code})")
            })
            .collect();
        return Some(format!(
            "{} held by the compositor or keyboard after XTest KeyRelease; release it and rerun; XKB={state:?}",
            names.join(", ")
        ));
    }
    (state.base != 0 || state.latched != 0 || state.locked != 0 || state.latched_group != 0).then(
        || format!("XKB modifiers remain active after cleanup: {state:?}; release them and rerun"),
    )
}

fn skip(reason: &str) -> Result<()> {
    // eprintln! is captured for a passing libtest test. Direct stderr stays
    // visible even in the orchestrator's invocation without --nocapture.
    writeln!(std::io::stderr().lock(), "SKIP: {reason}")?;
    Ok(())
}

/// Restores injected keys/buttons, lock LEDs, pointer and focus even on panic.
/// Install this guard before changing any desktop state, including preflight.
struct Desktop {
    c: RustConnection,
    root: u32,
    window: u32,
    owned_window: Option<u32>,
    cleaned: bool,
    focus: GetInputFocusReply,
    pointer: QueryPointerReply,
    locked: u16,
    group: u8,
    locked_group: u8,
    keys: Vec<u8>,
    buttons: Vec<u8>,
    caps: Option<u8>,
    num: Option<u8>,
    map: Vec<u32>,
}

impl Desktop {
    fn new() -> Result<Option<Self>> {
        let (c, screen) =
            x11rb::connect(None).context("real X: DISPLAY/XAUTHORITY must be accessible")?;
        let xtest = c.query_extension(b"XTEST")?.reply()?;
        ensure!(xtest.present, "XTEST extension unavailable");
        let state = xkb_state(&c)?;
        let keymap = c.query_keymap()?.reply()?.keys;
        let root = c.setup().roots[screen].root;
        let pointer = c.query_pointer(root)?.reply()?;
        ensure!(
            u16::from(pointer.mask) & 0x1f00 == 0,
            "release mouse buttons before running tests"
        );
        let focus = c.get_input_focus()?.reply()?;
        let k = Keyboard::load(&c)?;
        let find = |sym| (10..=c.setup().max_keycode).find(|&code| k.row(code).contains(&sym));
        let caps = find(0xffe5);
        let num = find(0xff7f);
        let locked = u16::from(state.locked);
        let names = c.intern_atom(true, b"_XKB_RULES_NAMES")?.reply()?.atom;
        if names != 0 {
            let value = c
                .get_property(false, root, names, AtomEnum::STRING, 0, 1024)?
                .reply()?;
            eprintln!(
                "real X: rules/model/layout/variant/options={:?}, active group={}, locked={locked:#x}",
                String::from_utf8_lossy(&value.value),
                state.group
            );
        }
        let desktop = Self {
            c,
            root,
            window: 0,
            owned_window: None,
            cleaned: false,
            focus,
            pointer,
            locked,
            group: state.group,
            locked_group: state.locked_group,
            keys: vec![],
            buttons: vec![],
            caps,
            num,
            map: k.symbols.clone(),
        };
        eprintln!(
            "real X preflight (before window creation): XKB={state:?}, held keycodes={:?}",
            held_keys(&keymap)
        );
        for code in held_keys(&keymap) {
            desktop.inject(KEY_RELEASE_EVENT, code)?;
        }
        desktop.set_locks(0, desktop.group)?;
        // XWayland can reassert a physical/compositor-held key asynchronously.
        // Require two clean snapshots, not just an acknowledgement of FakeInput.
        for _ in 0..2 {
            thread::sleep(Duration::from_millis(30));
            let state = xkb_state(&desktop.c)?;
            let map = desktop.c.query_keymap()?.reply()?.keys;
            if let Some(reason) = keyboard_blocker(&state, &map, &k) {
                skip(&reason)?;
                return Ok(None); // Desktop::drop restores locks on this path too.
            }
        }
        Ok(Some(desktop))
    }

    fn inject(&self, kind: u8, code: u8) -> Result<()> {
        self.c
            .xtest_fake_input(kind, code, x11rb::CURRENT_TIME, x11rb::NONE, 0, 0, 0)?
            .check()?;
        Ok(())
    }

    fn set_locks(&self, locks: u8, group: u8) -> Result<()> {
        self.c
            .xkb_latch_lock_state(
                xkb::ID::USE_CORE_KBD.into(),
                ModMask::from(0xffu8),
                ModMask::from(locks),
                true,
                xkb::Group::from(group),
                ModMask::from(0xffu8),
                true,
                0,
            )?
            .check()?;
        Ok(())
    }

    fn create_window(&mut self) -> Result<()> {
        self.window = self.c.generate_id()?;
        self.owned_window = Some(self.window);
        self.c
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                self.window,
                self.root,
                40,
                40,
                350,
                350,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new().override_redirect(1).event_mask(
                    EventMask::KEY_PRESS | EventMask::KEY_RELEASE | EventMask::STRUCTURE_NOTIFY,
                ),
            )?
            .check()?;
        self.c.map_window(self.window)?.check()?;
        crate::linux::platform::tests::trace_window(
            &self.c,
            self.window,
            "created raw keyboard fixture",
        );
        self.focus_window()?;
        // The raw fixture owns this connection/window. Never grab a winit or
        // Layered window from this auxiliary connection: it would divert their
        // keyboard events away from the production event reader.
        self.grab_keys()
    }

    fn focus_window(&self) -> Result<()> {
        self.c
            .set_input_focus(InputFocus::PARENT, self.window, x11rb::CURRENT_TIME)?
            .check()?;
        self.c.flush()?;
        ensure!(
            self.c.get_input_focus()?.reply()?.focus == self.window,
            "test window did not get focus"
        );
        Ok(())
    }

    fn grab_keys(&self) -> Result<()> {
        ensure!(
            self.c
                .grab_keyboard(
                    false,
                    self.window,
                    x11rb::CURRENT_TIME,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC
                )?
                .reply()?
                .status
                == GrabStatus::SUCCESS,
            "could not isolate raw test keyboard from desktop shortcuts"
        );
        Ok(())
    }

    fn key(&mut self, code: u8, down: bool) -> Result<()> {
        if down && !self.keys.contains(&code) {
            self.keys.push(code);
        }
        // Check immediately before injection; fail if the desktop stole focus.
        ensure!(
            self.c.get_input_focus()?.reply()?.focus == self.window,
            "focus left test window; stopping injection"
        );
        self.inject(
            if down {
                KEY_PRESS_EVENT
            } else {
                KEY_RELEASE_EVENT
            },
            code,
        )?;
        if !down {
            self.keys.retain(|&k| k != code);
        }
        Ok(())
    }

    fn button(&mut self, code: u8, down: bool) -> Result<()> {
        if down && !self.buttons.contains(&code) {
            self.buttons.push(code);
        }
        self.inject(
            if down {
                BUTTON_PRESS_EVENT
            } else {
                BUTTON_RELEASE_EVENT
            },
            code,
        )?;
        if !down {
            self.buttons.retain(|&b| b != code);
        }
        Ok(())
    }

    fn move_to(&self, x: i32, y: i32) -> Result<()> {
        let p = self
            .c
            .translate_coordinates(self.window, self.root, x as i16, y as i16)?
            .reply()?;
        self.c
            .warp_pointer(x11rb::NONE, self.root, 0, 0, 0, 0, p.dst_x, p.dst_y)?
            .check()?;
        Ok(())
    }

    fn assert_map_unchanged(&self) -> Result<()> {
        ensure!(
            Keyboard::load(&self.c)?.symbols == self.map,
            "desktop keymap changed during test"
        );
        let state = xkb_state(&self.c)?;
        ensure!(
            state.group == self.group,
            "desktop layout group changed during test"
        );
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        self.assert_map_unchanged()?;
        self.cleanup();
        let focus = self.c.get_input_focus()?.reply()?;
        ensure!(
            focus.focus == self.focus.focus,
            "failed to restore previous X focus"
        );
        let pointer = self.c.query_pointer(self.root)?.reply()?;
        ensure!(
            (pointer.root_x, pointer.root_y) == (self.pointer.root_x, self.pointer.root_y),
            "failed to restore pointer"
        );
        ensure!(
            u16::from(xkb_state(&self.c)?.locked) == self.locked,
            "failed to restore lock keys"
        );
        ensure!(
            self.c.query_keymap()?.reply()?.keys.iter().all(|&b| b == 0),
            "test left a key held"
        );
        Ok(())
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.cleanup();
    }
}

impl Desktop {
    fn cleanup(&mut self) {
        if self.cleaned {
            return;
        }
        self.cleaned = true;
        // Best effort only; cleanup must never double-panic:
        // release only the keys/buttons this fixture injected.
        for &code in self.keys.iter().rev() {
            let _ = self.inject(KEY_RELEASE_EVENT, code);
        }
        for &code in self.buttons.iter().rev() {
            let _ = self.inject(BUTTON_RELEASE_EVENT, code);
        }
        let _ = self.set_locks(self.locked as u8, self.locked_group);
        let _ = self.c.warp_pointer(
            x11rb::NONE,
            self.root,
            0,
            0,
            0,
            0,
            self.pointer.root_x,
            self.pointer.root_y,
        );
        let _ = self.c.ungrab_keyboard(x11rb::CURRENT_TIME);
        let _ = self
            .c
            .set_input_focus(self.focus.revert_to, self.focus.focus, x11rb::CURRENT_TIME);
        let _ = self.c.flush();
        if let Ok(cookie) = self.c.get_input_focus() {
            let _ = cookie.reply();
        }
        // Keep the target alive through restoration above. The connection also
        // owns the x11rb fixture window; release it on both success and panic.
        if let Some(window) = self.owned_window
            && let Ok(cookie) = self.c.destroy_window(window)
        {
            let result = cookie.check();
            let _ = self.c.flush();
            eprintln!(
                "X11 TEST raw keyboard fixture: destroy xid={window:#x} ({window}): {result:?}"
            );
        }
    }
}

struct Raw {
    desktop: Desktop,
    keyboard: Keyboard,
}

impl Raw {
    fn new() -> Result<Option<Self>> {
        let Some(mut desktop) = Desktop::new()? else {
            return Ok(None);
        };
        desktop.create_window()?;
        let keyboard = Keyboard::load(&desktop.c)?;
        let mut s = Self { desktop, keyboard };
        s.drain()?;
        Ok(Some(s))
    }

    fn drain(&mut self) -> Result<()> {
        while self.desktop.c.poll_for_event()?.is_some() {}
        self.keyboard.reset();
        Ok(())
    }

    fn event(&mut self, code: u8, down: bool) -> Result<(u32, String)> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(e) = self.desktop.c.poll_for_event()? {
                match e {
                    Event::KeyPress(e) | Event::KeyRelease(e) if e.event == self.desktop.window => {
                        ensure!(e.response_type & 0x80 == 0, "SendEvent is not XTest");
                        ensure!(
                            e.detail == code && (e.response_type == KEY_PRESS_EVENT) == down,
                            "unexpected key: {e:?}; expected code={code}, down={down}"
                        );
                        let events =
                            super::super::key_events(&mut self.keyboard, e.detail, e.state, down);
                        let mut text = String::new();
                        let mut sym = 0;
                        for e in events {
                            if let super::super::LayeredEvent::Key {
                                keysym,
                                text: scalar,
                                pressed,
                                ..
                            } = e
                            {
                                assert_eq!(pressed, down);
                                sym = keysym;
                                if let Some(c) = scalar {
                                    text.push(c);
                                }
                            }
                        }
                        return Ok((sym, text));
                    }
                    Event::Error(e) => anyhow::bail!("X11 error: {e:?}"),
                    _ => {}
                }
            } else {
                ensure!(
                    Instant::now() < deadline,
                    "timed out waiting for XTest key {code} down={down}"
                );
                thread::sleep(Duration::from_millis(2));
            }
        }
    }

    fn key(&mut self, code: u8, down: bool) -> Result<(u32, String)> {
        self.desktop.key(code, down)?;
        self.event(code, down)
    }

    fn tap(&mut self, code: u8, expected: &str) -> Result<()> {
        assert_eq!(self.key(code, true)?.1, expected, "keycode {code}");
        assert!(self.key(code, false)?.1.is_empty(), "release produced text");
        Ok(())
    }

    /// Select from the *server map*, not Keyboard::translate (the SUT).
    /// Supports both core groups and XKB's level-3 compatibility columns.
    fn locate(&self, sym: u32) -> Option<(u8, bool, bool)> {
        let group = self.desktop.group as usize;
        if group > 1 {
            return None;
        }
        for alt in [false, true] {
            if alt && self.keyboard.altgr == 0 {
                continue;
            }
            for shift in [false, true] {
                for code in 10..=self.desktop.c.setup().max_keycode {
                    let row = self.keyboard.row(code);
                    let base = if alt {
                        if row.len() > 4 { 4 + group * 2 } else { 2 }
                    } else {
                        group * 2
                    };
                    let candidate = row.get(base + usize::from(shift)).copied().unwrap_or(0);
                    if candidate == sym
                        || keysym_char(candidate).is_some_and(|c| char_keysym(c) == sym)
                    {
                        return Some((code, shift, alt));
                    }
                }
            }
        }
        None
    }

    fn modifier(&self, sym: u32) -> Result<u8> {
        (10..=self.desktop.c.setup().max_keycode)
            .find(|&code| self.keyboard.row(code).contains(&sym))
            .with_context(|| format!("modifier {sym:#x} is not mapped"))
    }

    fn symbol(&mut self, sym: u32, expected: &str) -> Result<bool> {
        let Some((code, shift, alt)) = self.locate(sym) else {
            eprintln!(
                "SKIP subcase: keysym {sym:#x} absent in active group {}",
                self.desktop.group
            );
            return Ok(false);
        };
        let shift_code = self.modifier(0xffe1)?;
        let alt_code = self.modifier(0xfe03).or_else(|_| self.modifier(0xff7e));
        let mut held = vec![];
        if alt {
            held.push(alt_code?);
        }
        if shift {
            held.push(shift_code);
        }
        for &modifier in &held {
            self.key(modifier, true)?;
        }
        self.tap(code, expected)?;
        for &modifier in held.iter().rev() {
            self.key(modifier, false)?;
        }
        Ok(true)
    }
}

#[test]
#[ignore = "real X"]
fn real_x_text_layout_dead_compose_caps_and_keypad() -> Result<()> {
    let Some(mut r) = Raw::new()? else {
        return Ok(());
    };
    for c in "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ".chars() {
        r.symbol(char_keysym(c), &c.to_string())?;
    }
    for c in "@#{[]}\\|~ğüşıöçİĞÜŞÖÇ".chars() {
        r.symbol(char_keysym(c), &c.to_string())?;
    }
    // A mapped dead key is different from the spacing ASCII circumflex.
    if r.locate(0xfe52).is_some() && r.locate(b'a' as u32).is_some() {
        r.symbol(0xfe52, "")?;
        r.symbol(b'a' as u32, "â")?;
    } else {
        eprintln!("SKIP subcase: dead_circumflex + a unavailable (no layout changes)");
    }
    if r.locate(0xff20).is_some()
        && r.locate(b'a' as u32).is_some()
        && r.locate(b'e' as u32).is_some()
    {
        r.symbol(0xff20, "")?;
        r.symbol(b'a' as u32, "")?;
        r.symbol(b'e' as u32, "æ")?;
    } else {
        eprintln!("SKIP subcase: Compose (Multi_key) / a / e not mapped");
    }
    let caps = r.desktop.caps.context("Caps Lock unmapped")?;
    let (a, _, _) = r.locate(b'a' as u32).context("a unavailable")?;
    r.tap(caps, "")?;
    r.tap(a, "A")?;
    let shift = r.modifier(0xffe1)?;
    r.key(shift, true)?;
    r.tap(a, "a")?;
    r.key(shift, false)?;
    // Explicit Turkish i/İ and ı/I server pairs, including Caps+Shift.
    for (lower, upper) in [
        ('i', 'İ'),
        ('ı', 'I'),
        ('ğ', 'Ğ'),
        ('ü', 'Ü'),
        ('ş', 'Ş'),
        ('ö', 'Ö'),
        ('ç', 'Ç'),
    ] {
        if let Some((code, false, false)) = r.locate(char_keysym(lower)) {
            let row = r.keyboard.row(code);
            if row
                .get(r.desktop.group as usize * 2 + 1)
                .and_then(|&s| keysym_char(s))
                != Some(upper)
            {
                continue;
            }
            r.tap(code, &upper.to_string())?;
            r.key(shift, true)?;
            r.tap(code, &lower.to_string())?;
            r.key(shift, false)?;
        }
    }
    r.tap(caps, "")?;
    let num = r.desktop.num.context("Num Lock unmapped")?;
    let kp = (10..=r.desktop.c.setup().max_keycode)
        .find(|&code| r.keyboard.row(code).contains(&0xffb1))
        .context("KP_1 unmapped")?;
    r.tap(kp, "")?;
    r.tap(num, "")?;
    r.tap(kp, "1")?;
    r.tap(num, "")?;
    for sym in 0xffbe..=0xffc9 {
        r.symbol(sym, "")?;
    }
    for modifier in [0xffe3, 0xffeb] {
        // Ctrl and Super suppress helper-window text.
        let code = r.modifier(modifier)?;
        r.key(code, true)?;
        for sym in *b"cva" {
            let (key, _, _) = r.locate(sym as u32).context("shortcut letter unmapped")?;
            r.tap(key, "")?;
        }
        r.key(code, false)?;
    }
    r.desktop.finish()
}

#[path = "winit_tests.rs"]
mod winit_tests;

fn fixture(rows: &[(u8, [u32; 4])]) -> Keyboard {
    let mut k = Keyboard {
        min: 8,
        stride: 6,
        symbols: vec![0; 248 * 6],
        altgr: u16::from(KeyButMask::MOD5),
        numlock: u16::from(KeyButMask::MOD2),
        compose: Compose::default(),
    };
    for &(code, [a, b, c, d]) in rows {
        let i = usize::from(code - k.min) * k.stride;
        k.symbols[i..i + 6].copy_from_slice(&[a, b, a, b, c, d]);
    }
    k
}

#[test]
fn preflight_checks_keymap_and_every_xkb_modifier_source() {
    let k = fixture(&[(133, [0xffeb, 0xffeb, 0, 0])]);
    let neutral = XkbState::default();
    let mut map = [0; 32];
    assert!(keyboard_blocker(&neutral, &map, &k).is_none());
    // QueryKeymap can reveal a stuck key even with a neutral XKB base mask.
    map[133 / 8] |= 1 << (133 % 8);
    let reason = keyboard_blocker(&neutral, &map, &k).unwrap();
    assert!(reason.contains("Super_L (keycode 133)"));
    assert!(reason.contains("release it and rerun"));
    assert_eq!(held_keys(&map), [133]);
    map[133 / 8] = 0;
    for state in [
        XkbState {
            base: 64,
            ..Default::default()
        },
        XkbState {
            latched: 64,
            ..Default::default()
        },
        XkbState {
            locked: 64,
            ..Default::default()
        },
        XkbState {
            latched_group: 1,
            ..Default::default()
        },
    ] {
        assert!(keyboard_blocker(&state, &map, &k).is_some(), "{state:?}");
    }
    // A selected/locked layout group is valid and must survive preflight.
    assert!(
        keyboard_blocker(
            &XkbState {
                group: 1,
                locked_group: 1,
                ..neutral
            },
            &map,
            &k
        )
        .is_none()
    );
    map[255 / 8] = 1 << (255 % 8);
    assert_eq!(held_keys(&map), [255]);
    assert!(keyboard_blocker(&neutral, &map, &k).is_some());
}

#[test]
fn super_suppresses_text_without_corrupting_keysym_hid_or_recovery() {
    use input::keys::hid_usage;
    use winit::keyboard::KeyCode;
    let mut k = fixture(&[
        (10, [0xfe52, 0xfe52, 0, 0]),
        (11, [0x65, 0x45, 0, 0]),
        (133, [0xffeb, 0xffeb, 0, 0]),
    ]);
    k.key(10, KeyButMask::default(), true); // unfinished dead key
    // Base symbols stay stable under Mod4; helper text is intentionally absent.
    assert_eq!(k.key(11, KeyButMask::MOD4, true), (0x65, String::new()));
    assert_eq!(hid_usage(KeyCode::KeyE), Some(0x08));
    assert_eq!(hid_usage(KeyCode::SuperLeft), None);
    assert_eq!(k.key(133, KeyButMask::MOD4, false).1, "");
    // Releasing Super recovers immediately, without stale compose output.
    assert_eq!(k.key(11, KeyButMask::default(), true).1, "e");
    assert_eq!(k.key(11, KeyButMask::default(), false).1, "");
    k.key(10, KeyButMask::default(), true);
    assert_eq!(k.key(11, KeyButMask::default(), true).1, "ê");
}

#[test]
#[ignore = "real X"]
fn real_x_layered_pointer_buttons_and_wheels() -> Result<()> {
    use super::super::{Layered, LayeredEvent};
    use std::sync::mpsc;
    let Some(mut desktop) = Desktop::new()? else {
        return Ok(());
    };
    desktop.create_window()?;
    // Layered owns another event connection. Release the raw fixture grab.
    desktop.c.ungrab_keyboard(x11rb::CURRENT_TIME)?.check()?;
    let (tx, rx) = mpsc::channel();
    let layered = Layered::new(desktop.window as isize, move |event| {
        let _ = tx.send(event);
    })?;
    // RAII desktop cleanup runs BEFORE Layered destroys its event window.
    let mut desktop = desktop;
    desktop.window = layered.xid() as u32;
    layered.set_rect(40, 40, 350, 350)?;
    layered.show()?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let attrs = desktop.c.get_window_attributes(desktop.window)?.reply()?;
        let size = desktop.c.get_geometry(desktop.window)?.reply()?;
        if attrs.map_state == MapState::VIEWABLE && size.width == 350 && size.height == 350 {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "Layered window did not become viewable at 350x350"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let receive = |predicate: &dyn Fn(&LayeredEvent) -> bool| -> Result<LayeredEvent> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let event = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))?;
            if predicate(&event) {
                return Ok(event);
            }
        }
    };
    desktop.move_to(175, 175)?;
    receive(&|e| {
        matches!(
            e,
            LayeredEvent::Move { x: 175, y: 175, .. } | LayeredEvent::Enter { x: 175, y: 175, .. }
        )
    })?;
    for (x, y) in [(175, 175), (280, 210)] {
        if x != 175 {
            // Move while button 1 is held: this must preserve the button mask
            // and physical coordinates across the actual Layered event reader.
            desktop.button(1, true)?;
            receive(&|e| {
                matches!(
                    e,
                    LayeredEvent::Button {
                        button: 1,
                        pressed: true,
                        ..
                    }
                )
            })?;
            desktop.move_to(x, y)?;
            receive(
                &|e| matches!(e, LayeredEvent::Move { x: 280, y: 210, modifiers } if modifiers.contains(KeyButMask::BUTTON1)),
            )?;
            desktop.button(1, false)?;
            receive(&|e| {
                matches!(
                    e,
                    LayeredEvent::Button {
                        button: 1,
                        pressed: false,
                        x: 280,
                        y: 210,
                        ..
                    }
                )
            })?;
        }
        for button in 1..=3 {
            for pressed in [true, false] {
                desktop.button(button, pressed)?;
                receive(&|e| {
                    matches!(e, LayeredEvent::Button { button: b, pressed: p, x: px, y: py, .. }
                    if *b == button && *p == pressed && *px == x && *py == y)
                })?;
            }
        }
    }
    for (button, dx, dy) in [(4, 0, 1), (5, 0, -1), (6, -1, 0), (7, 1, 0)] {
        desktop.button(button, true)?;
        desktop.button(button, false)?;
        let scroll = receive(&|e| matches!(e, LayeredEvent::Scroll { .. }))?;
        assert!(
            matches!(scroll, LayeredEvent::Scroll { x: 280, y: 210, dx: x, dy: y, .. } if x == dx && y == dy),
            "{scroll:?}"
        );
    }
    // Barrier on the SAME reader proves wheel releases create no extra scroll.
    desktop.move_to(281, 211)?;
    loop {
        let e = rx.recv_timeout(TIMEOUT)?;
        assert!(
            !matches!(e, LayeredEvent::Scroll { .. }),
            "wheel release produced {e:?}"
        );
        if matches!(e, LayeredEvent::Move { x: 281, y: 211, .. }) {
            break;
        }
    }
    desktop.finish()
}
