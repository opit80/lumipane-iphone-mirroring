//! Cached panel data and commands. No calls from the window thread perform I/O.
//!
//! UI contract: call `DeviceHandle::switch_transport` or `set_brightness` on
//! the window thread and poll `Shared::status_snapshot` with the app's clock.
//! Acceptance means queued, not completed: inspect `switch_pending`,
//! `switch_error`, `info.transport`, and `brightness` for the result. Connection
//! events retain their existing semantics. Rates use bits/s, times use microseconds,
//! counters are process totals, and missing readings are `None`.
//!
//! USB is checked about every 2 s, battery every 30 s; bounded queries can
//! extend those intervals. On a USB session Wi-Fi is checked at most every 30 s
//! and only while the panel is read (`DeviceHandle::panel_view`); a Wi-Fi session
//! is reachable by definition and sends no probes over the link carrying the
//! video. Wi-Fi reachability is an advertisement and TCP probe, not a successful
//! session. Battery needs a USB lockdown path;
//! Wi-Fi identity/version/size come from the last USB session's cache.
//!
//! Brightness is unverified on hardware. Dim sends 32 decrement keys. Restore
//! sends only 8 increments, without dimming again. Keys are spaced 240 ms apart.
//! No current value reader was found in the enabled idevice services, so the
//! final level and previous value are unknown. State is per UDID for this process.
//! Completion acknowledges emitted HID keys, not a verified phone brightness.

#[cfg(target_os = "linux")]
#[path = "../linux/session_panel.rs"]
mod linux;
#[cfg(target_os = "linux")]
use linux::read_battery;

use std::{collections::HashMap, sync::{Arc, Mutex, atomic::{AtomicU64, Ordering::Relaxed}}, time::{Duration, Instant}};

use anyhow::{Result, bail};
#[cfg(target_os = "linux")]
use idevice::provider::IdeviceProvider;
#[cfg(not(target_os = "linux"))]
use idevice::{IdeviceService, lockdown::LockdownClient, provider::IdeviceProvider};
use tokio::sync::mpsc;

use super::{DeviceInfo, Request, Transport};
#[cfg(not(target_os = "linux"))]
use crate::{conn::{NoDelayUsbmux, usb_device_for}, hid, wifi, usb_extras::{Extra, UsbExtras}};
#[cfg(target_os = "linux")]
use crate::{conn::NoDelayUsbmux, hid, wifi, usb_extras::{Extra, UsbExtras}};

#[derive(Debug, Clone, Default)]
pub struct Availability {
    pub udid: String,
    pub sampled_us: u64,
    /// None means the probe failed, rather than that USB is absent.
    pub usb_attached: Option<bool>,
    pub wifi_paired: bool,
    /// Authenticated mDNS identity and a reachable TCP port; not a session guarantee.
    pub wifi_reachable: Option<bool>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Brightness {
    #[default]
    Unchanged,
    Busy,
    /// The previous value cannot be read. Restore sends eight increment keys.
    DimmedApproximate,
    RestoredApproximate,
    /// A sequence was interrupted; restore is still available.
    Interrupted,
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub info: Option<DeviceInfo>,
    pub connected_since_us: Option<u64>,
    pub availability: Availability,
    pub battery_percent: Option<u8>,
    pub battery_sampled_us: Option<u64>,
    pub brightness: Brightness,
    pub switch_pending: bool,
    /// The transport a pending switch is heading to. While pending, another
    /// `switch_transport` call redirects (or cancels) it.
    pub switch_target: Option<super::Transport>,
    /// Includes the failed requested transport even if rollback succeeds.
    pub switch_error: Option<String>,
    pub wifi_enabled: bool,
    /// Received video RTP payload rate; excludes RTP headers and audio.
    pub video_bitrate_bps: f64,
    pub video_sampled_us: Option<u64>,
}

#[derive(Default)]
pub(super) struct State {
    pub snapshot: Snapshot,
    dimmed: HashMap<String, Brightness>,
    pub bytes: Arc<AtomicU64>,
    /// The request a pending switch returns to when the user cancels it, and
    /// the transport that was live, so an automatic connection stays automatic.
    pub before_switch: Option<(super::Request, super::Transport)>,
    /// Last read by the open info panel.
    pub viewed: Option<Instant>,
}

/// Rounds (2 s each) between Wi-Fi checks on a USB session.
const WIFI_ROUNDS: u64 = 15;
/// The panel refreshes every 250 ms while open; this long without a read means closed.
const VIEW_GRACE: Duration = Duration::from_secs(3);

pub(super) type Shared = Arc<Mutex<State>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrightnessCommand { Dim, Restore }

impl Brightness {
    pub fn toggle_command(self) -> Option<BrightnessCommand> {
        match self {
            Self::Busy => None,
            Self::DimmedApproximate | Self::Interrupted => Some(BrightnessCommand::Restore),
            Self::Unchanged | Self::RestoredApproximate => Some(BrightnessCommand::Dim),
        }
    }
}

pub(super) struct Command {
    pub udid: String,
    pub action: BrightnessCommand,
}

pub(super) fn queue(state: &Shared, tx: &mpsc::Sender<Command>, action: BrightnessCommand) -> Result<()> {
    let mut s = state.lock().unwrap();
    let Some(info) = &s.snapshot.info else { bail!("no active phone session") };
    let udid = info.udid.clone();
    if s.snapshot.brightness == Brightness::Busy || s.snapshot.switch_pending {
        bail!("phone operation in progress");
    }
    match action {
        BrightnessCommand::Dim if s.dimmed.get(&udid) == Some(&Brightness::DimmedApproximate) => return Ok(()),
        BrightnessCommand::Restore if !s.dimmed.contains_key(&udid) => bail!("no saved brightness operation for this phone"),
        _ => {}
    }
    tx.try_send(Command { udid, action })?;
    s.snapshot.brightness = Brightness::Busy;
    Ok(())
}

pub(super) fn connected(state: &Shared, info: &DeviceInfo, now: u64) {
    let mut s = state.lock().unwrap();
    s.snapshot.info = Some(info.clone());
    s.snapshot.connected_since_us = Some(now);
    s.snapshot.battery_percent = None;
    s.snapshot.battery_sampled_us = None;
    s.snapshot.video_bitrate_bps = 0.0;
    s.snapshot.video_sampled_us = None;
    s.bytes.store(0, Relaxed);
    s.snapshot.availability = Availability { udid: info.udid.clone(), ..Availability::default() };
    s.snapshot.brightness = s.dimmed.get(&info.udid).copied().unwrap_or_default();
}

pub(super) fn disconnected(state: &Shared) {
    let mut s = state.lock().unwrap();
    let saved = s.snapshot.info.as_ref().and_then(|i| s.dimmed.get(&i.udid)).copied().unwrap_or_default();
    s.snapshot.info = None;
    s.snapshot.connected_since_us = None;
    s.snapshot.battery_percent = None;
    s.snapshot.battery_sampled_us = None;
    s.snapshot.video_bitrate_bps = 0.0;
    s.snapshot.video_sampled_us = None;
    if s.snapshot.brightness == Brightness::Busy {
        s.snapshot.brightness = saved;
    }
}

pub(super) fn switch_failed(state: &Shared, transport: Option<super::Transport>, reason: &str) {
    let name = match transport {
        Some(super::Transport::Usb) => "USB",
        Some(super::Transport::Wifi) => "Wi-Fi",
        None => "Connection",
    };
    let mut s = state.lock().unwrap();
    // Only a switch the user asked for can fail: a later drop of the session
    // it produced is an ordinary disconnect.
    if s.snapshot.switch_pending {
        s.snapshot.switch_error = Some(format!("{name}: {reason}"));
    }
    s.snapshot.switch_pending = false;
    s.snapshot.switch_target = None;
    s.before_switch = None;
}

pub(super) fn switch_done(state: &Shared) {
    let mut s = state.lock().unwrap();
    s.snapshot.switch_pending = false;
    s.snapshot.switch_target = None;
    s.before_switch = None;
}

pub(super) async fn commands(
    state: Shared,
    rx: Arc<tokio::sync::Mutex<mpsc::Receiver<Command>>>,
    tx: mpsc::UnboundedSender<hid::Stamped>,
    udid: String,
    now: fn() -> u64,
    stats: Arc<hid::HidStats>,
) {
    let mut rx = rx.lock().await;
    while let Some(command) = rx.recv().await {
        if command.udid != udid { continue; }
        let increase = matches!(command.action, BrightnessCommand::Restore);
        // Record before sending: an interrupted dim still needs a restore option.
        state.lock().unwrap().dimmed.insert(udid.clone(), Brightness::Interrupted);
        let sequence = stats.brightness_issued.fetch_add(1, Relaxed) + 1;
        tracing::info!(restore = increase, "brightness keys queued");
        if tx.send((now(), input::HidEvent::Brightness { restore: increase, sequence })).is_err() {
            state.lock().unwrap().snapshot.brightness = Brightness::Interrupted;
            tracing::warn!("brightness input channel closed");
            continue;
        }
        let result = tokio::time::timeout(Duration::from_secs(15), async {
            while stats.brightness_completed.load(Relaxed) != sequence {
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        }).await;
        let mut s = state.lock().unwrap();
        if result.is_err() {
            s.snapshot.brightness = Brightness::Interrupted;
            tracing::warn!("brightness keys timed out");
            continue;
        }
        if increase { s.dimmed.remove(&udid); }
        else { s.dimmed.insert(udid.clone(), Brightness::DimmedApproximate); }
        s.snapshot.brightness = if increase { Brightness::RestoredApproximate } else { Brightness::DimmedApproximate };
        tracing::info!(restore = increase, "brightness keys emitted; phone level unverified");
    }
}

pub(super) async fn poll(
    state: Shared, udid: String, transport: Transport, now: fn() -> u64, extras: UsbExtras, provider: Option<NoDelayUsbmux>,
) {
    let panel = extras.start(Extra::Panel);
    #[cfg(target_os = "linux")]
    let battery = linux::battery_enabled(extras, provider.as_ref());
    #[cfg(not(target_os = "linux"))]
    let battery = extras.enabled(Extra::Battery);
    if !panel && !battery { return; }
    let mut battery_started = false;
    let mut round = 0u64;
    let mut wifi_checked = None;
    let bytes = state.lock().unwrap().bytes.clone();
    if panel && transport == Transport::Wifi {
        let mut s = state.lock().unwrap();
        s.snapshot.availability.wifi_paired = true;
        s.snapshot.availability.wifi_reachable = Some(true);
        s.snapshot.availability.sampled_us = now();
    }
    let mut previous = (now(), bytes.load(Relaxed));
    loop {
        let attached = if panel {
            let usb = tokio::time::timeout(Duration::from_secs(2), crate::conn::usb_devices()).await;
            usb.ok().and_then(Result::ok).map(|ds| ds.iter().any(|d| crate::conn::same_udid(&d.udid, &udid)))
        } else { None };
        {
            let mut s = state.lock().unwrap();
            s.snapshot.availability.usb_attached = attached;
            let current = (now(), bytes.load(Relaxed));
            let elapsed = current.0.saturating_sub(previous.0);
            if elapsed >= 500_000 {
                s.snapshot.video_bitrate_bps = bitrate(current.1.saturating_sub(previous.1), elapsed);
                s.snapshot.video_sampled_us = Some(current.0);
                previous = current;
            }
        }
        let viewed = state.lock().unwrap().viewed.is_some_and(|t| t.elapsed() < VIEW_GRACE);
        if panel && transport == Transport::Usb && wifi_due(round, wifi_checked, viewed) {
            wifi_checked = Some(round);
            let mut paired = wifi::load_paired().await;
            paired.retain(|p| p.info.udid == udid);
            let remembered = !paired.is_empty();
            let reachable = if remembered {
                match tokio::task::spawn_blocking(move || wifi::discover(&paired, Duration::from_secs(2))).await {
                    #[cfg(target_os = "linux")]
                    Ok(Ok(Some((ip, port, _)))) => linux::probe(&ip, port).await,
                    #[cfg(not(target_os = "linux"))]
                    Ok(Ok(Some((ip, port, _)))) => tokio::time::timeout(
                        Duration::from_secs(1), tokio::net::TcpStream::connect((ip, port))
                    ).await.ok().map(|r| r.is_ok()),
                    Ok(Ok(None)) => Some(false),
                    _ => None,
                }
            } else { Some(false) };
            let mut s = state.lock().unwrap();
            s.snapshot.availability.wifi_paired = remembered;
            s.snapshot.availability.wifi_reachable = reachable;
            s.snapshot.availability.sampled_us = now();
        }
        if battery && round.is_multiple_of(15) {
            if !battery_started { extras.start(Extra::Battery); battery_started = true; }
            tracing::info!("USB battery query started");
            let result = tokio::time::timeout(Duration::from_secs(3), read_battery(&udid, provider.as_ref())).await;
            let timed_out = result.is_err();
            let battery = result.ok().flatten();
            tracing::info!(success = battery.is_some(), timed_out, "USB battery query finished");
            let mut s = state.lock().unwrap();
            s.snapshot.battery_percent = battery;
            s.snapshot.battery_sampled_us = battery.map(|_| now());
        }
        round += 1;
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

fn wifi_due(round: u64, last: Option<u64>, viewed: bool) -> bool {
    viewed && last.is_none_or(|l| round.saturating_sub(l) >= WIFI_ROUNDS)
}

fn bitrate(bytes: u64, elapsed_us: u64) -> f64 {
    if elapsed_us == 0 { 0.0 } else { bytes as f64 * 8_000_000.0 / elapsed_us as f64 }
}

#[cfg(not(target_os = "linux"))]
async fn read_battery(udid: &str, provider: Option<&NoDelayUsbmux>) -> Option<u8> {
    let fallback;
    let provider = match provider {
        Some(provider) => provider,
        None => {
            fallback = NoDelayUsbmux::new(&usb_device_for(Some(udid)).await.ok()?);
            &fallback
        }
    };
    let pairing = provider.get_pairing_file().await.ok()?;
    let mut client = LockdownClient::connect(provider).await.ok()?;
    client.start_session(&pairing).await.ok()?;
    let value = client.get_value(Some("BatteryCurrentCapacity"), Some("com.apple.mobile.battery")).await;
    let _ = client.stop_session().await;
    percent(&value.ok()?)
}

fn percent(value: &plist::Value) -> Option<u8> {
    value.as_unsigned_integer().filter(|v| *v <= 100).map(|v| v as u8)
}

#[derive(Default)]
pub(super) struct Route {
    pub last_good: Option<Request>,
    pub fallback: Option<Request>,
}

impl Route {
    pub fn requested(&mut self, request: &Request) {
        self.fallback = self.last_good.as_ref().filter(|old| {
            request.transport.is_some() && old.target == request.target && old.transport != request.transport
        }).cloned();
    }

    pub fn connected(&mut self, info: &DeviceInfo) {
        self.last_good = Some(Request { target: Some(info.udid.clone()), transport: Some(info.transport) });
        self.fallback = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn disabled_usb_poll_returns_without_querying_or_publishing_samples() {
        let state = Shared::default();
        let extras = UsbExtras::parse(Some("none")).unwrap();
        tokio::time::timeout(Duration::from_millis(100), poll(
            state.clone(), "disabled-usb-poll".into(), Transport::Usb, || 1_000_000, extras,
            Some(NoDelayUsbmux::test_device("disabled-usb-poll", u32::MAX)),
        )).await.unwrap();
        let snapshot = &state.lock().unwrap().snapshot;
        assert!(snapshot.availability.usb_attached.is_none());
        assert!(snapshot.battery_sampled_us.is_none());
        assert!(snapshot.video_sampled_us.is_none());
    }

    #[test]
    fn battery_values_are_percentages() {
        assert_eq!(percent(&100u64.into()), Some(100));
        assert_eq!(percent(&0u64.into()), Some(0));
        for value in [101u64.into(), (-1i64).into(), "50".into(), 0.5f64.into()] {
            assert_eq!(percent(&value), None);
        }
    }

    fn info(udid: &str, transport: Transport) -> DeviceInfo {
        DeviceInfo {
            udid: udid.into(), name: "Phone".into(), product_type: "iPhone".into(),
            ios_version: "27.0".into(), screen_w: 828, screen_h: 1792, transport,
            device_color: String::new(), enclosure_color: String::new(),
        }
    }

    async fn wait_brightness(state: &Shared, expected: Brightness) {
        tokio::time::timeout(Duration::from_secs(20), async {
            while state.lock().unwrap().snapshot.brightness != expected {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
    }

    #[test]
    fn usb_wifi_checks_wait_for_the_panel_and_space_out() {
        assert!(!wifi_due(0, None, false));
        assert!(wifi_due(7, None, true));
        assert!(!wifi_due(7 + WIFI_ROUNDS - 1, Some(7), true));
        assert!(!wifi_due(7 + WIFI_ROUNDS, Some(7), false));
        assert!(wifi_due(7 + WIFI_ROUNDS, Some(7), true));
    }

    #[tokio::test]
    async fn wifi_session_is_reachable_without_probing() {
        let state = Shared::default();
        state.lock().unwrap().viewed = Some(Instant::now());
        let extras = UsbExtras::parse(None).unwrap().for_usb(false);
        let _ = tokio::time::timeout(Duration::from_millis(100), poll(
            state.clone(), "wifi-session-poll".into(), Transport::Wifi, || 1_000_000, extras, None,
        )).await;
        let a = &state.lock().unwrap().snapshot.availability;
        assert!(a.wifi_paired);
        assert_eq!(a.wifi_reachable, Some(true));
        assert_eq!(a.sampled_us, 1_000_000);
    }

    #[test]
    fn bitrate_uses_bits_and_microseconds() {
        assert_eq!(bitrate(1_000_000, 2_000_000), 4_000_000.0);
        assert_eq!(bitrate(0, 1), 0.0);
        assert_eq!(bitrate(u64::MAX, 0), 0.0);
    }

    #[test]
    fn brightness_is_scoped_to_the_phone_and_survives_transport_changes() {
        let state = Shared::default();
        let (tx, mut rx) = mpsc::channel(1);
        assert!(queue(&state, &tx, BrightnessCommand::Dim).is_err());
        connected(&state, &info("a", Transport::Usb), 10);
        assert!(queue(&state, &tx, BrightnessCommand::Restore).is_err());
        queue(&state, &tx, BrightnessCommand::Dim).unwrap();
        assert!(queue(&state, &tx, BrightnessCommand::Dim).is_err());
        rx.try_recv().unwrap();
        state.lock().unwrap().dimmed.insert("a".into(), Brightness::DimmedApproximate);
        disconnected(&state);
        assert!(state.lock().unwrap().snapshot.info.is_none());
        connected(&state, &info("b", Transport::Usb), 20);
        assert_eq!(state.lock().unwrap().snapshot.brightness, Brightness::Unchanged);
        assert!(queue(&state, &tx, BrightnessCommand::Restore).is_err());
        connected(&state, &info("a", Transport::Wifi), 30);
        assert_eq!(state.lock().unwrap().snapshot.brightness, Brightness::DimmedApproximate);
        queue(&state, &tx, BrightnessCommand::Dim).unwrap();
        assert!(rx.try_recv().is_err(), "repeated dim does not replace the saved operation");
        queue(&state, &tx, BrightnessCommand::Restore).unwrap();
        assert_eq!(rx.try_recv().unwrap().udid, "a");
    }

    #[tokio::test]
    async fn brightness_waits_for_hid_completion() {
        let state = Shared::default();
        connected(&state, &info("a", Transport::Usb), 10);
        let (tx, rx) = mpsc::channel(1);
        let (hid_tx, mut hid_rx) = mpsc::unbounded_channel();
        let stats = Arc::new(hid::HidStats::default());
        let task = tokio::spawn(commands(state.clone(), Arc::new(tokio::sync::Mutex::new(rx)), hid_tx, "a".into(), || 10, stats.clone()));
        for (action, restore, expected) in [
            (BrightnessCommand::Dim, false, Brightness::DimmedApproximate),
            (BrightnessCommand::Restore, true, Brightness::RestoredApproximate),
        ] {
            queue(&state, &tx, action).unwrap();
            let (_, event) = hid_rx.recv().await.unwrap();
            let sequence = stats.brightness_issued.load(Relaxed);
            assert_eq!(event, input::HidEvent::Brightness { restore, sequence });
            assert_eq!(state.lock().unwrap().snapshot.brightness, Brightness::Busy);
            stats.brightness_completed.fetch_max(sequence, Relaxed);
            wait_brightness(&state, expected).await;
            assert_eq!(state.lock().unwrap().snapshot.brightness, expected);
        }
        assert!(state.lock().unwrap().dimmed.is_empty());
        assert!(queue(&state, &tx, BrightnessCommand::Restore).is_err());
        task.abort();
        let _ = task.await;
    }

    #[tokio::test]
    async fn failed_hid_handoff_keeps_restore_available_after_reconnect() {
        let state = Shared::default();
        connected(&state, &info("a", Transport::Usb), 10);
        let (tx, rx) = mpsc::channel(1);
        let rx = Arc::new(tokio::sync::Mutex::new(rx));
        let (hid_tx, hid_rx) = mpsc::unbounded_channel();
        drop(hid_rx);
        queue(&state, &tx, BrightnessCommand::Dim).unwrap();
        let task = tokio::spawn(commands(
            state.clone(), rx.clone(), hid_tx, "a".into(), || 10, Arc::new(hid::HidStats::default()),
        ));
        wait_brightness(&state, Brightness::Interrupted).await;
        task.abort();
        let _ = task.await;
        assert_eq!(state.lock().unwrap().snapshot.brightness, Brightness::Interrupted);
        for transport in [Transport::Wifi, Transport::Usb] {
            disconnected(&state);
            connected(&state, &info("a", transport), 20);
            assert_eq!(state.lock().unwrap().snapshot.brightness, Brightness::Interrupted);
            queue(&state, &tx, BrightnessCommand::Restore).unwrap();
            let command = rx.lock().await.try_recv().unwrap();
            assert_eq!(command.udid, "a");
            assert_eq!(command.action, BrightnessCommand::Restore);
        }
    }

    #[tokio::test]
    async fn failed_hid_handoff_processes_retries_in_the_same_session() {
        let state = Shared::default();
        connected(&state, &info("a", Transport::Usb), 10);
        let (tx, rx) = mpsc::channel(1);
        let (hid_tx, hid_rx) = mpsc::unbounded_channel();
        drop(hid_rx);
        let task = tokio::spawn(commands(
            state.clone(), Arc::new(tokio::sync::Mutex::new(rx)), hid_tx,
            "a".into(), || 10, Arc::new(hid::HidStats::default()),
        ));
        for action in [BrightnessCommand::Dim, BrightnessCommand::Restore, BrightnessCommand::Restore] {
            queue(&state, &tx, action).unwrap();
            wait_brightness(&state, Brightness::Interrupted).await;
            assert!(!task.is_finished());
            assert_eq!(state.lock().unwrap().dimmed.get("a"), Some(&Brightness::Interrupted));
        }
        drop(tx);
        tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn late_brightness_completion_does_not_complete_the_next_command() {
        let state = Shared::default();
        connected(&state, &info("a", Transport::Usb), 10);
        let (tx, rx) = mpsc::channel(1);
        let (hid_tx, mut hid_rx) = mpsc::unbounded_channel();
        let stats = Arc::new(hid::HidStats::default());
        let task = tokio::spawn(commands(
            state.clone(), Arc::new(tokio::sync::Mutex::new(rx)), hid_tx,
            "a".into(), || 10, stats.clone(),
        ));
        queue(&state, &tx, BrightnessCommand::Dim).unwrap();
        let input::HidEvent::Brightness { restore: false, sequence: old } = hid_rx.recv().await.unwrap().1 else {
            panic!("expected dim command");
        };
        wait_brightness(&state, Brightness::Interrupted).await;
        queue(&state, &tx, BrightnessCommand::Restore).unwrap();
        let input::HidEvent::Brightness { restore: true, sequence: current } = hid_rx.recv().await.unwrap().1 else {
            panic!("expected restore command");
        };
        assert!(current > old);
        stats.brightness_completed.fetch_max(old, Relaxed);
        tokio::time::sleep(Duration::from_millis(120)).await;
        {
            let s = state.lock().unwrap();
            assert_eq!(s.snapshot.brightness, Brightness::Busy);
            assert_eq!(s.dimmed.get("a"), Some(&Brightness::Interrupted));
        }
        stats.brightness_completed.fetch_max(current, Relaxed);
        wait_brightness(&state, Brightness::RestoredApproximate).await;
        assert!(state.lock().unwrap().dimmed.is_empty());
        drop(tx);
        tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn interrupted_dim_keeps_restore_available_after_transport_change() {
        let state = Shared::default();
        connected(&state, &info("a", Transport::Usb), 10);
        let (tx, rx) = mpsc::channel(1);
        let rx = Arc::new(tokio::sync::Mutex::new(rx));
        let (hid_tx, mut hid_rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(commands(
            state.clone(), rx.clone(), hid_tx, "a".into(), || 10, Arc::new(hid::HidStats::default()),
        ));
        queue(&state, &tx, BrightnessCommand::Dim).unwrap();
        assert_eq!(hid_rx.recv().await.unwrap().1, input::HidEvent::Brightness { restore: false, sequence: 1 });
        task.abort();
        let _ = task.await;
        disconnected(&state);
        connected(&state, &info("a", Transport::Wifi), 20);
        assert_eq!(state.lock().unwrap().snapshot.brightness, Brightness::Interrupted);
        queue(&state, &tx, BrightnessCommand::Restore).unwrap();
        assert_eq!(rx.lock().await.try_recv().unwrap().action, BrightnessCommand::Restore);
    }

    #[test]
    fn rollback_is_pinned_to_the_same_phone_and_previous_transport() {
        let usb = Request { target: Some("a".into()), transport: Some(Transport::Usb) };
        let wifi = Request { transport: Some(Transport::Wifi), ..usb.clone() };
        let mut route = Route { last_good: Some(usb.clone()), ..Route::default() };
        route.requested(&wifi);
        assert_eq!(route.fallback.take(), Some(usb.clone()));
        route.requested(&usb);
        assert!(route.fallback.is_none());
        route.requested(&Request { target: Some("b".into()), ..wifi });
        assert!(route.fallback.is_none());
    }

    #[test]
    fn successful_switch_commits_the_new_transport() {
        for (old, new) in [(Transport::Usb, Transport::Wifi), (Transport::Wifi, Transport::Usb)] {
            let mut route = Route::default();
            route.connected(&info("a", old));
            route.requested(&Request { target: Some("a".into()), transport: Some(new) });
            assert_eq!(route.fallback.as_ref().unwrap().transport, Some(old));
            route.connected(&info("a", new));
            assert!(route.fallback.is_none());
            assert_eq!(route.last_good.unwrap().transport, Some(new));
        }
    }

    #[test]
    fn a_drop_without_a_pending_switch_is_not_a_failed_switch() {
        let state = Shared::default();
        connected(&state, &info("a", Transport::Wifi), 10);
        disconnected(&state);
        switch_failed(&state, Some(Transport::Wifi), "no video for 5 s");
        assert_eq!(state.lock().unwrap().snapshot.switch_error, None);
    }

    #[test]
    fn rollback_keeps_the_requested_transport_and_reason_visible() {
        let state = Shared::default();
        connected(&state, &info("a", Transport::Wifi), 10);
        state.lock().unwrap().snapshot.switch_pending = true;
        disconnected(&state);
        switch_failed(&state, Some(Transport::Usb), "displayservice TCP timed out");
        connected(&state, &info("a", Transport::Wifi), 20);
        let s = state.lock().unwrap();
        assert!(!s.snapshot.switch_pending);
        assert_eq!(s.snapshot.info.as_ref().unwrap().transport, Transport::Wifi);
        assert_eq!(s.snapshot.switch_error.as_deref(), Some("USB: displayservice TCP timed out"));
    }
}
