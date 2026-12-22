//! usbmuxd access with TCP_NODELAY, and the CoreDeviceProxy tunnel.
//!
//! idevice's own `UsbmuxdAddr::to_socket` connects to 127.0.0.1:27015 without
//! TCP_NODELAY. Every byte we exchange with the phone (video in, HID out) rides
//! that one loopback socket, so small HID writes must not wait on Nagle.

#[cfg(target_os = "linux")]
#[path = "linux/conn.rs"]
mod linux;

use std::{future::Future, pin::Pin, sync::{Arc, Mutex}, time::{Duration, Instant}};

use anyhow::{Context, Result, anyhow, bail};
#[cfg(not(target_os = "linux"))]
use idevice::{
    Idevice, IdeviceError, IdeviceService,
    core_device_proxy::CoreDeviceProxy,
    pairing_file::PairingFile,
    provider::IdeviceProvider,
    rsd::RsdHandshake,
    tcp::handle::AdapterHandle,
    usbmuxd::{Connection, UsbmuxdConnection, UsbmuxdDevice},
};
#[cfg(target_os = "linux")]
use idevice::{Idevice, IdeviceError, core_device_proxy::CoreDeviceProxy, pairing_file::PairingFile, provider::IdeviceProvider, rsd::RsdHandshake, tcp::handle::AdapterHandle, usbmuxd::{Connection, UsbmuxdConnection, UsbmuxdDevice}};

pub(crate) use crate::service_transport::TransportGuard;

#[cfg(not(target_os = "linux"))]
pub const USBMUXD_ADDR: &str = "127.0.0.1:27015";
const LABEL: &str = "iphone-mirror";

#[cfg(not(target_os = "linux"))]
pub async fn usbmuxd() -> Result<UsbmuxdConnection, IdeviceError> {
    let socket = tokio::net::TcpStream::connect(USBMUXD_ADDR).await?;
    // Only Apple's service may answer here (see amds). Checked once the
    // connection is made, so it is the listener this socket reached;
    // nothing has been sent yet.
    #[cfg(windows)]
    crate::amds::check_listener()?;
    // MIRROR_NAGLE=1 leaves Nagle on, only to measure what NODELAY buys.
    socket.set_nodelay(std::env::var_os("MIRROR_NAGLE").is_none())?;
    Ok(UsbmuxdConnection::new(Box::new(socket), 0))
}

#[cfg(target_os = "linux")]
pub use linux::{USBMUXD_ADDR, usbmuxd};
#[cfg(target_os = "linux")]
pub(crate) use linux::{USBMUXD_HELP, UsbRecoveryError, usb_recovery_error, usbmuxd_socket};

/// Said when more than one iPhone is plugged in and none was chosen.
pub const SEVERAL_ON_USB: &str = "iPhones are plugged in. Choose one";

/// Every USB-attached device.
pub async fn usb_devices() -> Result<Vec<UsbmuxdDevice>> {
    Ok(mux_devices().await?.into_iter().filter(|d| d.connection_type == Connection::Usb).collect())
}

async fn mux_devices() -> Result<Vec<UsbmuxdDevice>> {
    #[cfg(not(target_os = "linux"))]
    let mut mux = usbmuxd()
        .await
        .context("cannot reach Apple Mobile Device Service on 127.0.0.1:27015")?;
    #[cfg(target_os = "linux")]
    let mut mux = usbmuxd().await.context(USBMUXD_HELP)?;
    let devices = mux.get_devices().await.context("usbmuxd ListDevices")?;
    Ok(devices
        .into_iter()
        .filter(|d| {
            let ok = valid_udid(&d.udid);
            if !ok {
                tracing::warn!("ignoring a device with an unusual id ({} characters)", d.udid.len());
            }
            ok
        })
        .collect())
}

/// An id as iPhones and iPads report it: letters, digits and dashes. Ids
/// name Lumipane's pairing files, so anything else (a path, "..") is refused
/// rather than used.
pub fn valid_udid(udid: &str) -> bool {
    (1..=64).contains(&udid.len()) && udid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The USB-attached device to use: the chosen one (`target`), or the only
/// one plugged in.
pub async fn usb_device_for(target: Option<&str>) -> Result<UsbmuxdDevice> {
    select_usb_device(&mux_devices().await?, target)
}

fn select_usb_device(devices: &[UsbmuxdDevice], target: Option<&str>) -> Result<UsbmuxdDevice> {
    let usb: Vec<_> = devices.iter().filter(|d| d.connection_type == Connection::Usb).collect();
    match target {
        Some(udid) => usb
            .into_iter()
            .find(|d| same_udid(&d.udid, udid))
            .cloned()
            .ok_or_else(|| {
                if devices.iter().any(|d| same_udid(&d.udid, udid)) {
                    anyhow!("chosen iPhone has no USB entry in usbmuxd")
                } else {
                    anyhow!("chosen iPhone not detected on USB")
                }
            }),
        None => match usb.len() {
            0 => bail!("no iPhone on USB: plug it in, unlock it and tap Trust"),
            1 => Ok(usb[0].clone()),
            n => bail!("{n} {SEVERAL_ON_USB}"),
        },
    }
}

pub(crate) fn same_udid(a: &str, b: &str) -> bool {
    if a.eq_ignore_ascii_case(b) { return true; }
    // Modern UDIDs can be cached with or without the separator after byte 8.
    fn compact(value: &str) -> Option<String> {
        let value = match value.len() {
            24 => value.to_owned(),
            25 if value.as_bytes()[8] == b'-' => value.replacen('-', "", 1),
            _ => return None,
        };
        value.bytes().all(|b| b.is_ascii_hexdigit()).then_some(value)
    }
    match (compact(a), compact(b)) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(&b),
        _ => false,
    }
}

/// Log the unfiltered inventory only during setup, not on every panel poll.
pub(crate) async fn usb_device_for_setup(target: Option<&str>, retry: bool) -> Result<UsbmuxdDevice> {
    #[cfg(target_os = "linux")]
    if retry { return crate::usb_linux::wait_for_setup(target, linux::wait_for_setup(target)).await; }
    #[cfg(windows)]
    crate::apple_service::ensure().await?;
    let attempts = if retry { 3 } else { 1 };
    for attempt in 1..=attempts {
        let devices = crate::setup::step("usbmuxd device list", Duration::from_secs(3), mux_devices()).await?;
        let inventory: Vec<_> = devices.iter().map(|d| (&d.udid, d.device_id, &d.connection_type)).collect();
        tracing::info!(attempt, target, count = devices.len(), devices = ?inventory, "USB device inventory");
        match select_usb_device(&devices, target) {
            Ok(device) => return Ok(device),
            Err(error) => {
                tracing::warn!(attempt, target, count = devices.len(), devices = ?inventory,
                    error = %error, "USB device selection failed");
                if attempt == attempts || error.to_string().contains(SEVERAL_ON_USB) { return Err(error); }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
    unreachable!()
}

/// The single USB-attached device, or an error explaining what is wrong.
pub async fn usb_device() -> Result<UsbmuxdDevice> {
    usb_device_for(None).await
}

/// `IdeviceProvider` over usbmuxd whose sockets all have TCP_NODELAY set.
#[derive(Clone)]
pub struct NoDelayUsbmux {
    pub udid: String,
    pub device_id: u32,
    pairing_override: Arc<Mutex<Option<PairingFile>>>,
    #[cfg(target_os = "linux")]
    pub(crate) last_read_record: Arc<Mutex<Option<Vec<u8>>>>,
}

impl std::fmt::Debug for NoDelayUsbmux {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NoDelayUsbmux").field("udid", &self.udid).field("device_id", &self.device_id).finish_non_exhaustive()
    }
}

static USB_TUNNELS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Held until the underlying socket is closed, including cancelled setup.
#[derive(Debug)]
pub(crate) struct UsbTunnelPermit(String);

impl UsbTunnelPermit {
    fn acquire(udid: &str) -> Result<Self> {
        let mut active = USB_TUNNELS.lock().unwrap();
        if active.iter().any(|id| same_udid(id, udid)) {
            tracing::error!("second USB CoreDeviceProxy tunnel blocked; services must share the video tunnel or use usbmuxd lockdown");
            bail!("USB CoreDeviceProxy tunnel already active, a second tunnel is forbidden");
        }
        active.push(udid.to_owned());
        Ok(Self(udid.to_owned()))
    }
}

impl Drop for UsbTunnelPermit {
    fn drop(&mut self) {
        USB_TUNNELS.lock().unwrap().retain(|id| id != &self.0);
    }
}

impl NoDelayUsbmux {
    pub fn new(dev: &UsbmuxdDevice) -> Self {
        Self {
            udid: dev.udid.clone(),
            device_id: dev.device_id,
            pairing_override: Arc::default(),
            #[cfg(target_os = "linux")]
            last_read_record: Arc::default(),
        }
    }

    // Only setup may select a fallback after Apple's record was rejected.
    pub(crate) fn use_pairing(&self, record: Option<PairingFile>) {
        *self.pairing_override.lock().unwrap() = record;
    }

    #[cfg(test)]
    pub(crate) fn test_device(udid: &str, device_id: u32) -> Self {
        Self::new(&UsbmuxdDevice { udid: udid.into(), device_id, connection_type: Connection::Usb })
    }
}

impl IdeviceProvider for NoDelayUsbmux {
    fn connect(
        &self,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Idevice, IdeviceError>> + Send>> {
        let device_id = self.device_id;
        Box::pin(async move {
            usbmuxd()
                .await?
                .connect_to_device(device_id, port, LABEL)
                .await
        })
    }

    fn label(&self) -> &str {
        LABEL
    }

    /// Read Apple's current record; a setup-validated fallback is session-local.
    fn get_pairing_file(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<PairingFile, IdeviceError>> + Send>> {
        let udid = self.udid.clone();
        let record = self.pairing_override.lock().unwrap().clone();
        #[cfg(target_os = "linux")]
        let last_read = self.last_read_record.clone();
        Box::pin(async move {
            if let Some(record) = record {
                tracing::info!(source = "Lumipane fallback", "USB pairing record selected");
                return Ok(record);
            }
            tracing::info!(source = "usbmuxd ReadPairRecord", "USB pairing record selected");
            #[cfg(target_os = "linux")]
            { linux::pairing_file(&udid, &last_read).await }
            #[cfg(not(target_os = "linux"))]
            usbmuxd().await?.get_pair_record(&udid).await
        })
    }
}

/// An open CoreDeviceProxy tunnel with the userspace TCP/UDP stack running and
/// the RSD service list fetched.
pub struct Tunnel {
    pub adapter: AdapterHandle,
    pub handshake: RsdHandshake,
    pub host_ip: String,
    pub device_ip: String,
    pub mtu: u16,
    /// (stage, milliseconds) for the setup sequence.
    pub timings: Vec<(&'static str, f64)>,
    /// Media must close the socket even if jktcp is waiting for a SYN-ACK.
    pub(crate) transport: Option<TransportGuard>,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        TunnelGuard::new(&self.adapter);
    }
}

/// Closes even a partially constructed tunnel when setup is cancelled.
pub(crate) struct TunnelGuard(Option<AdapterHandle>);

impl TunnelGuard {
    pub(crate) fn new(adapter: &AdapterHandle) -> Self { Self(Some(adapter.clone())) }
    pub(crate) fn disarm(&mut self) { self.0 = None; }
}

impl Drop for TunnelGuard {
    fn drop(&mut self) {
        if let Some(mut adapter) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move { let _ = adapter.close().await; });
        }
    }
}

pub async fn open_tunnel(provider: &NoDelayUsbmux) -> Result<Tunnel> {
    // Reserve before any lockdown or CoreDeviceProxy side effect.
    let permit = UsbTunnelPermit::acquire(&provider.udid)?;
    let mut timings = Vec::new();
    let t = Instant::now();
    #[cfg(target_os = "linux")]
    let connect = crate::usb_linux::connect_service::<CoreDeviceProxy>(provider);
    #[cfg(target_os = "linux")]
    let proxy = crate::setup::step("USB lockdown + CoreDeviceProxy", Duration::from_secs(8), connect).await.context("CoreDeviceProxy failed (needs Trust, Developer Mode, unlocked)")?;
    #[cfg(not(target_os = "linux"))]
    let proxy = crate::setup::step("USB lockdown + CoreDeviceProxy", Duration::from_secs(8), CoreDeviceProxy::connect(provider))
        .await
        .context("CoreDeviceProxy failed (needs Trust, Developer Mode, unlocked)")?;
    timings.push(("lockdown + CoreDeviceProxy handshake", ms(t)));
    let info = proxy.tunnel_info().clone();

    let t = Instant::now();
    let (stream, mut transport) = crate::service_transport::interruptible(proxy.into_tunnel().into_inner());
    transport.hold_usb(permit);
    transport.monitor_media();
    #[cfg(target_os = "linux")]
    let stream = linux::packet_io::wrap(stream);
    let mut adapter = idevice::tcp::adapter::Adapter::new(
        Box::new(stream), info.client_address.parse()?, info.server_address.parse()?,
    );
    adapter.set_mss((info.mtu as usize).saturating_sub(60));
    let mut adapter = adapter.to_async_handle();
    let mut guard = TunnelGuard::new(&adapter);
    let rsd = crate::setup::step("USB RSD TCP", Duration::from_secs(5), adapter.connect(info.server_rsd_port))
        .await
        .context("TCP connect to RSD over the tunnel")?;
    timings.push(("userspace TCP connect to RSD", ms(t)));

    let t = Instant::now();
    let handshake = crate::setup::step("USB RSD handshake", Duration::from_secs(5), RsdHandshake::new(rsd)).await?;
    timings.push(("RSD handshake", ms(t)));

    guard.disarm();
    Ok(Tunnel {
        host_ip: adapter.host_ip().to_string(),
        device_ip: adapter.peer_ip().to_string(),
        adapter,
        handshake,
        mtu: info.mtu,
        timings,
        transport: Some(transport),
    })
}

pub fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

#[cfg(test)]
pub(crate) mod tests {

    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn private_pairing_fallback_is_shared_only_with_the_current_session() {
        let provider = NoDelayUsbmux::test_device("pairing-policy-test", 0);
        assert!(provider.pairing_override.lock().unwrap().is_none(), "fresh sessions must read usbmuxd first");
        let clone = provider.clone();
        provider.use_pairing(Some(PairingFile {
            device_certificate: Vec::new().into(), host_certificate: Vec::new().into(), root_certificate: Vec::new().into(),
            host_private_key: Vec::new(), root_private_key: Vec::new(),
            host_id: "private-host-sentinel".into(), system_buid: "private-buid-sentinel".into(),
            escrow_bag: None, wifi_mac_address: String::new(), udid: None,
        }));
        assert_eq!(clone.get_pairing_file().await.unwrap().host_id, "private-host-sentinel");
        assert!(!format!("{clone:?}").contains("private-host-sentinel"));
        assert!(NoDelayUsbmux::test_device("pairing-policy-test", 0).pairing_override.lock().unwrap().is_none());
        provider.use_pairing(None);
        assert!(clone.pairing_override.lock().unwrap().is_none());
    }

    pub(crate) fn fake_media_tunnel() -> (Tunnel, tokio::io::DuplexStream) {
        let (stream, peer) = tokio::io::duplex(4096);
        let (stream, transport) = crate::service_transport::interruptible(Box::new(stream));
        let adapter = idevice::tcp::adapter::Adapter::new(
            Box::new(stream), "fd00::1".parse().unwrap(), "fd00::2".parse().unwrap(),
        ).to_async_handle();
        (Tunnel {
            adapter,
            handshake: RsdHandshake {
                services: Default::default(), protocol_version: 0, properties: Default::default(), uuid: String::new(),
            },
            host_ip: "fd00::1".into(), device_ip: "fd00::2".into(), mtu: 1280, timings: Vec::new(),
            transport: Some(transport),
        }, peer)
    }

    fn device(udid: &str, id: u32, connection_type: Connection) -> UsbmuxdDevice {
        UsbmuxdDevice { udid: udid.into(), device_id: id, connection_type }
    }

    #[tokio::test]
    async fn second_usb_core_device_proxy_is_blocked_before_any_io() {
        let udid = "00009999-001A2B3C4D5E601E";
        let permit = UsbTunnelPermit::acquire(udid).unwrap();
        let (stream, mut peer) = tokio::io::duplex(16);
        let (_stream, mut transport) = crate::service_transport::interruptible(Box::new(stream));
        transport.hold_usb(permit);
        // A fresh provider and normalized UDID cannot bypass the reservation.
        let provider = NoDelayUsbmux::test_device("00009999001a2b3c4d5e601e", u32::MAX);
        let error = match open_tunnel(&provider).await {
            Ok(_) => panic!("second USB tunnel opened"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("second tunnel is forbidden"));
        assert!(UsbTunnelPermit::acquire(udid).is_err());
        // Other devices are independent; setup cancellation releases only its socket.
        let other = UsbTunnelPermit::acquire("other-usb-test-device").unwrap();
        drop(transport);
        assert_eq!(peer.read(&mut [0; 1]).await.unwrap(), 0);
        let next = UsbTunnelPermit::acquire(udid).unwrap();
        assert!(UsbTunnelPermit::acquire("other-usb-test-device").is_err());
        drop((next, other));
    }

    #[test]
    fn selection_prefers_the_usb_entry_of_the_chosen_phone() {
        let devices = [
            device("a", 1, Connection::Network("127.0.0.1".parse().unwrap())),
            device("b", 2, Connection::Usb),
            device("a", 3, Connection::Usb),
        ];
        assert_eq!(select_usb_device(&devices, Some("a")).unwrap().device_id, 3);
        assert!(select_usb_device(&devices, Some("c")).unwrap_err().to_string().contains("not detected"));
        assert!(select_usb_device(&devices, None).unwrap_err().to_string().contains(SEVERAL_ON_USB));
    }

    #[test]
    fn network_or_unknown_entries_are_never_reported_as_usb() {
        for kind in [Connection::Network("127.0.0.1".parse().unwrap()), Connection::Unknown("other".into())] {
            let devices = [device("a", 1, kind), device("b", 2, Connection::Usb)];
            assert!(select_usb_device(&devices, Some("a")).unwrap_err().to_string().contains("no USB entry"));
            assert_eq!(select_usb_device(&devices, None).unwrap().udid, "b");
        }
        assert!(select_usb_device(&[], None).unwrap_err().to_string().contains("no iPhone on USB"));
    }

    #[test]
    fn only_plain_device_ids_are_used() {
        assert!(valid_udid("00008030-001A35E22EF8802E"));
        assert!(valid_udid("4f1c2a0b9e8d7c6b5a4f3e2d1c0b9a8f7e6d5c4b"));
        let long = "a".repeat(65);
        for bad in ["", "..\\..\\canary", "C:\\Temp\\x", "\\\\host\\share\\x", "a/b", "id.plist", &long] {
            assert!(!valid_udid(bad), "{bad}");
        }
    }

    #[test]
    fn udid_format_variations_select_only_the_same_device() {
        let devices = [device("00008110-001A2B3C4D5E601E", 1, Connection::Usb)];
        for target in ["00008110-001a2b3c4d5e601e", "00008110001A2B3C4D5E601E"] {
            assert_eq!(select_usb_device(&devices, Some(target)).unwrap().device_id, 1);
        }
        for target in ["00008111-001A2B3C4D5E601E", "00008110--001A2B3C4D5E601E", "000081100-01A2B3C4D5E601E"] {
            assert!(select_usb_device(&devices, Some(target)).is_err());
        }
        assert!(same_udid("a12345678901234567890123456789012345678901", "A12345678901234567890123456789012345678901"));
    }

    #[tokio::test]
    async fn dropping_usb_media_tunnel_interrupts_a_stalled_syn() {
        let (stream, mut peer) = tokio::io::duplex(4096);
        let (stream, transport) = crate::service_transport::interruptible(Box::new(stream));
        let mut adapter = idevice::tcp::adapter::Adapter::new(
            Box::new(stream), "fd00::1".parse().unwrap(), "fd00::2".parse().unwrap(),
        ).to_async_handle();
        let tunnel = Tunnel {
            adapter: adapter.clone(),
            handshake: RsdHandshake {
                services: Default::default(), protocol_version: 0, properties: Default::default(), uuid: String::new(),
            },
            host_ip: "fd00::1".into(), device_ip: "fd00::2".into(), mtu: 1280, timings: Vec::new(),
            transport: Some(transport),
        };
        let mut connecting = adapter.clone();
        let mut task = tokio::spawn(async move { connecting.connect(12345).await });
        tokio::time::timeout(Duration::from_secs(1), peer.read_exact(&mut [0; 60])).await.unwrap().unwrap();
        assert!(!task.is_finished());
        // The old cleanup only queued Die behind the blocked connect handler.
        adapter.close().await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut task).await.is_err());
        drop(tunnel);
        assert!(tokio::time::timeout(Duration::from_secs(1), task).await.unwrap().unwrap().is_err());
        tokio::time::timeout(Duration::from_secs(1), peer.read_to_end(&mut Vec::new())).await.unwrap().unwrap();
    }
}
