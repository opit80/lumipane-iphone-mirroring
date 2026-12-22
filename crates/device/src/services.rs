//! USB shares the video adapter; Wi-Fi isolates service lanes from media SYN waits.

#[cfg(target_os = "linux")]
#[path = "linux/services.rs"]
mod linux;

#[cfg(not(target_os = "linux"))]
use std::{net::IpAddr, sync::Arc, time::{Duration, Instant}};
#[cfg(target_os = "linux")]
use std::{sync::Arc, time::{Duration, Instant}};

use anyhow::{Context, Result, bail};
use idevice::{IdeviceService, IdeviceError, ReadWrite, RsdService, provider::RsdProvider,
    remote_pairing::RpPairingFile, rsd::RsdHandshake, tcp::handle::AdapterHandle};
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::conn::{NoDelayUsbmux, TransportGuard, Tunnel};

const USB_CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
const USB_CONNECT_WARN: Duration = Duration::from_millis(20);

#[derive(Clone)]
pub(crate) enum Connector {
    Usb { provider: NoDelayUsbmux, adapter: AdapterHandle, handshake: RsdHandshake },
    #[cfg(target_os = "linux")]
    Wifi { ip: crate::wifi::Address, port: u16, record: Box<RpPairingFile> },
    #[cfg(not(target_os = "linux"))]
    Wifi { ip: IpAddr, port: u16, record: Box<RpPairingFile> },
}

impl Connector {
    async fn open(&self) -> Result<Connection> {
        match self {
            Self::Usb { adapter, handshake, .. } => Ok(Connection {
                adapter: adapter.clone(), handshake: handshake.clone(), shared: true, _owner: None,
            }),
            Self::Wifi { ip, port, record } => {
                #[cfg(target_os = "linux")]
                let (tunnel, transport) = Box::pin(crate::wifi::open_service_tunnel(ip.clone(), *port, &mut record.as_ref().clone())).await?;
                #[cfg(not(target_os = "linux"))]
                let (tunnel, transport) = Box::pin(crate::wifi::open_service_tunnel(*ip, *port, &mut record.as_ref().clone())).await?;
                Ok(Connection::isolated(tunnel, transport))
            }
        }
    }

    pub(crate) fn usb(provider: NoDelayUsbmux, video: &Tunnel) -> Self {
        Self::Usb { provider, adapter: video.adapter.clone(), handshake: video.handshake.clone() }
    }
}

pub(crate) struct Connection {
    adapter: AdapterHandle,
    handshake: RsdHandshake,
    shared: bool,
    // Shared USB leases never own or close the video adapter/transport.
    _owner: Option<(Tunnel, TransportGuard)>,
}

impl Connection {
    fn isolated(tunnel: Tunnel, transport: TransportGuard) -> Self {
        Self { adapter: tunnel.adapter.clone(), handshake: tunnel.handshake.clone(), shared: false, _owner: Some((tunnel, transport)) }
    }

    pub(crate) async fn connect_rsd<T: RsdService>(&mut self) -> Result<T> {
        let mut provider = ServiceAdapter { adapter: &mut self.adapter, shared: self.shared };
        let connect = T::connect_rsd(&mut provider, &mut self.handshake);
        if self.shared {
            tokio::time::timeout(Duration::from_secs(2), connect).await.context("USB service handshake timed out")?
                .context("USB RSD service on video tunnel")
        } else {
            connect.await.context("Wi-Fi RSD service")
        }
    }
}

#[derive(Debug)]
struct ServiceAdapter<'a> {
    adapter: &'a mut AdapterHandle,
    shared: bool,
}

impl RsdProvider for ServiceAdapter<'_> {
    async fn connect_to_service_port(&mut self, port: u16) -> Result<Box<dyn ReadWrite>, IdeviceError> {
        if !self.shared { return Ok(Box::new(self.adapter.connect(port).await?)); }
        let started = Instant::now();
        let result = tokio::time::timeout(USB_CONNECT_TIMEOUT, self.adapter.connect(port)).await;
        let elapsed_ms = started.elapsed().as_millis() as u64;
        let timed_out = result.is_err();
        if started.elapsed() >= USB_CONNECT_WARN || !matches!(&result, Ok(Ok(_))) {
            tracing::warn!(port, elapsed_ms, timed_out, timeout_ms = USB_CONNECT_TIMEOUT.as_millis() as u64,
                "service connect on video tunnel slow or failed; caller timeout cannot cancel jktcp's internal SYN wait");
        } else {
            tracing::info!(port, elapsed_ms, "service connect on video tunnel");
        }
        let stream = result.map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "USB service TCP connect timed out"))??;
        Ok(Box::new(stream))
    }
}

struct Slot<T> {
    value: Option<T>,
    generation: u64,
    closed: bool,
}

impl<T> Default for Slot<T> {
    fn default() -> Self { Self { value: None, generation: 0, closed: false } }
}

impl<T> Slot<T> {
    fn close(&mut self) {
        self.closed = true;
        self.value.take();
    }
}

/// Cancellation discards a lane; only dedicated Wi-Fi lanes close a transport.
struct Lease<T> {
    value: Option<T>,
    slot: OwnedMutexGuard<Slot<T>>,
}

impl<T> Lease<T> {
    async fn acquire(
        slot: Arc<Mutex<Slot<T>>>,
        open: impl std::future::Future<Output = Result<T>>,
    ) -> Result<Self> {
        let mut slot = slot.lock_owned().await;
        if slot.closed { bail!("device services session ended"); }
        let value = match slot.value.take() {
            Some(value) => value,
            None => {
                let value = open.await?;
                slot.generation += 1;
                value
            }
        };
        Ok(Self { slot, value: Some(value) })
    }

    fn keep(mut self) { self.slot.value = self.value.take(); }
}

#[derive(Clone)]
pub(crate) struct Services {
    connector: Connector,
    slots: Arc<Slots<Connection>>,
    lane: Lane,
}

#[derive(Clone, Copy)]
enum Lane { Api, Clipboard, Transfer, Orientation }

impl Lane {
    fn name(self) -> &'static str {
        match self { Self::Api => "api", Self::Clipboard => "clipboard", Self::Transfer => "transfer", Self::Orientation => "orientation" }
    }
}

struct Slots<T> {
    api: Arc<Mutex<Slot<T>>>,
    clipboard: Arc<Mutex<Slot<T>>>,
    transfer: Arc<Mutex<Slot<T>>>,
    orientation: Arc<Mutex<Slot<T>>>,
}

impl<T> Default for Slots<T> {
    fn default() -> Self {
        Self {
            api: Arc::new(Mutex::new(Slot::default())),
            clipboard: Arc::new(Mutex::new(Slot::default())),
            transfer: Arc::new(Mutex::new(Slot::default())),
            orientation: Arc::new(Mutex::new(Slot::default())),
        }
    }
}

impl<T> Slots<T> {
    fn get(&self, lane: Lane) -> Arc<Mutex<Slot<T>>> {
        match lane { Lane::Api => &self.api, Lane::Clipboard => &self.clipboard, Lane::Transfer => &self.transfer, Lane::Orientation => &self.orientation }.clone()
    }

    async fn close(&self) {
        for slot in [&self.api, &self.clipboard, &self.transfer, &self.orientation] { slot.lock().await.close(); }
    }
}

pub(crate) struct ServiceLease(Lease<Connection>);

impl ServiceLease {
    pub(crate) fn tunnel(&mut self) -> &mut Connection { self.0.value.as_mut().unwrap() }
    pub(crate) fn generation(&self) -> u64 { self.0.slot.generation }
    pub(crate) fn keep(self) { self.0.keep(); }
    pub(crate) fn into_connection(mut self) -> Connection { self.0.value.take().unwrap() }
}

impl Services {
    pub(crate) fn new(connector: Connector) -> Self {
        Self { connector, slots: Arc::new(Slots::default()), lane: Lane::Api }
    }

    pub(crate) fn clipboard(&self) -> Self {
        Self { lane: Lane::Clipboard, ..self.clone() }
    }

    pub(crate) fn transfer(&self) -> Self {
        Self { lane: Lane::Transfer, ..self.clone() }
    }

    pub(crate) fn orientation(&self) -> Self {
        Self { lane: Lane::Orientation, ..self.clone() }
    }

    pub(crate) fn usb(&self) -> Option<&NoDelayUsbmux> {
        match &self.connector { Connector::Usb { provider, .. } => Some(provider), Connector::Wifi { .. } => None }
    }

    pub(crate) async fn connect_lockdown<T: IdeviceService>(&self) -> Result<T> {
        let provider = self.usb().context("USB lockdown service requires USB")?;
        let started = Instant::now();
        #[cfg(target_os = "linux")]
        let result = linux::connect_lockdown::<T>(provider).await?;
        #[cfg(not(target_os = "linux"))]
        let result = tokio::time::timeout(Duration::from_secs(3), T::connect(provider)).await
            .context("USB lockdown service connection timed out")?;
        tracing::info!(lane = self.lane.name(), service = %T::service_name(), elapsed_ms = started.elapsed().as_millis() as u64,
            "device service connect via usbmuxd lockdown (independent of video)");
        result.context("USB lockdown service")
    }

    #[cfg(test)]
    pub(crate) fn with_orientation_tunnel(mut tunnel: Tunnel) -> Self {
        let services = Self::new(Connector::Wifi {
            ip: "127.0.0.1".parse().unwrap(), port: 0, record: Box::new(RpPairingFile::generate("orientation-test")),
        });
        let transport = tunnel.transport.take().unwrap();
        services.slots.orientation.try_lock().unwrap().value = Some(Connection::isolated(tunnel, transport));
        services
    }

    pub(crate) async fn acquire(&self) -> Result<ServiceLease> {
        let lane = self.lane.name();
        let lease = Lease::acquire(self.slots.get(self.lane), async {
            let started = Instant::now();
            let route = if self.usb().is_some() { "shared video adapter" } else { "independent Wi-Fi tunnel" };
            tracing::info!(lane, route, "device services lane opening");
            let connection = self.connector.open().await.context("device services connection")?;
            tracing::info!(lane, route, elapsed_ms = started.elapsed().as_millis() as u64,
                "device services lane ready");
            Ok(connection)
        }).await?;
        Ok(ServiceLease(lease))
    }

    // Cancel orientation and join API/clipboard tasks before closing the slots.
    pub(crate) async fn close(&self) {
        self.slots.close().await;
        tracing::info!("device services lanes closed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::AsyncReadExt;

    struct LockdownProbe;

    impl IdeviceService for LockdownProbe {
        fn service_name() -> std::borrow::Cow<'static, str> { "test.lockdown".into() }
        async fn connect(provider: &dyn idevice::provider::IdeviceProvider) -> Result<Self, IdeviceError> {
            assert_eq!(provider.label(), "iphone-mirror");
            Ok(Self)
        }
        async fn from_stream(_: idevice::Idevice) -> Result<Self, IdeviceError> { panic!("probe uses the USB provider") }
    }

    #[tokio::test]
    async fn usb_lanes_share_media_and_cancellation_never_closes_video() {
        let (video, peer) = crate::conn::tests::fake_media_tunnel();
        let services = Services::new(Connector::usb(NoDelayUsbmux::test_device("shared-usb-test", 0), &video));
        let mut sender = idevice::tcp::adapter::Adapter::new(
            Box::new(peer), "fd00::2".parse().unwrap(), "fd00::1".parse().unwrap(),
        ).to_async_handle();
        tokio::time::timeout(Duration::from_secs(2), async {
            let media = video.adapter.bind_udp(5000).await.unwrap();
            let remote = sender.bind_udp(6000).await.unwrap();
            for lane in [services.clone(), services.clipboard(), services.transfer(), services.orientation()] {
                assert!(lane.usb().is_some());
                #[cfg(not(target_os = "linux"))]
                lane.connect_lockdown::<LockdownProbe>().await.unwrap();
                #[cfg(target_os = "linux")]
                linux::assert_usb_provider(lane.usb().unwrap());
                let mut lease = lane.acquire().await.unwrap();
                assert!(lease.tunnel().shared);
                assert!(lease.tunnel()._owner.is_none());
                // Datagrams sent using the service handle reach the same video transport.
                let outgoing = lease.tunnel().adapter.bind_udp(5001).await.unwrap();
                outgoing.send_to(6000, b"service".to_vec()).await.unwrap();
                assert_eq!(remote.recv().await.unwrap().data, b"service");
                drop(outgoing);
                drop(lease);
                let lease = lane.acquire().await.unwrap();
                assert_eq!(lease.generation(), 2);
                lease.keep();
            }
            services.close().await;
            remote.send_to(5000, b"video".to_vec()).await.unwrap();
            assert_eq!(media.recv().await.unwrap().data, b"video");
        }).await.unwrap();
        sender.close().await.unwrap();
    }

    #[tokio::test]
    async fn wifi_lanes_open_separate_remote_pairing_connections() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        #[cfg(target_os = "linux")]
        let services = linux::wifi_test_services(addr);
        #[cfg(not(target_os = "linux"))]
        let services = Services::new(Connector::Wifi {
            ip: addr.ip(), port: addr.port(),
            record: Box::new(crate::wifi::verifiable_for_test(RpPairingFile::generate("wifi-lanes-test"))),
        });
        let mut tasks = tokio::task::JoinSet::new();
        for lane in [services.clone(), services.clipboard(), services.transfer(), services.orientation()] {
            assert!(lane.usb().is_none());
            assert!(lane.connect_lockdown::<LockdownProbe>().await.is_err());
            tasks.spawn(async move { lane.acquire().await });
        }
        let mut peers = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), async {
            for _ in 0..4 {
                let (mut peer, _) = listener.accept().await.unwrap();
                peer.read_u8().await.unwrap();
                peers.push(peer);
            }
        }).await.expect("Wi-Fi service lanes did not each open an independent tunnel");
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        services.close().await;
    }

    #[tokio::test]
    async fn usb_service_syn_timeout_preserves_the_media_transport() {
        let (video, mut peer) = crate::conn::tests::fake_media_tunnel();
        let services = Services::new(Connector::usb(NoDelayUsbmux::test_device("syn-timeout-test", 0), &video));
        let mut lease = services.clipboard().acquire().await.unwrap();
        let task = tokio::spawn(async move {
            let connection = lease.tunnel();
            let mut adapter = ServiceAdapter { adapter: &mut connection.adapter, shared: connection.shared };
            adapter.connect_to_service_port(12345).await
        });
        tokio::time::timeout(Duration::from_secs(1), peer.read_exact(&mut [0; 60])).await.unwrap().unwrap();
        let result = tokio::time::timeout(Duration::from_secs(1), task).await.unwrap().unwrap();
        assert!(matches!(result, Err(IdeviceError::Socket(error)) if error.kind() == std::io::ErrorKind::TimedOut));
        // The caller deadline cannot cancel jktcp's internal SYN wait. It must
        // neither interrupt the shared socket nor close the video adapter.
        assert!(tokio::time::timeout(Duration::from_millis(20), peer.read_to_end(&mut Vec::new())).await.is_err());
        services.close().await;
        drop(video);
        tokio::time::timeout(Duration::from_secs(1), peer.read_to_end(&mut Vec::new())).await.unwrap().unwrap();
    }

    struct Resource(Arc<AtomicUsize>);
    impl Drop for Resource {
        fn drop(&mut self) { self.0.fetch_add(1, Ordering::SeqCst); }
    }

    #[tokio::test]
    async fn successful_requests_reuse_transport_and_close_releases_it() {
        let slot = Arc::new(Mutex::new(Slot::default()));
        let drops = Arc::new(AtomicUsize::new(0));
        let first = Lease::acquire(slot.clone(), async { Ok(Resource(drops.clone())) }).await.unwrap();
        assert_eq!(first.slot.generation, 1);
        first.keep();
        let second = Lease::acquire(slot.clone(), async { panic!("transport reopened") }).await.unwrap();
        assert_eq!(second.slot.generation, 1);
        second.keep();
        let mut state = slot.lock().await;
        state.close();
        drop(state);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(Lease::acquire(slot, async { panic!("closed session reopened") }).await.is_err());
    }

    #[tokio::test]
    async fn cancelled_request_discards_transport_and_next_request_reopens() {
        let slot = Arc::new(Mutex::new(Slot::default()));
        let drops = Arc::new(AtomicUsize::new(0));
        let result = tokio::time::timeout(std::time::Duration::from_millis(10), async {
            let _lease = Lease::acquire(slot.clone(), async { Ok(Resource(drops.clone())) }).await.unwrap();
            std::future::pending::<()>().await;
        }).await;
        assert!(result.is_err());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        let next = Lease::acquire(slot, async { Ok(Resource(drops.clone())) }).await.unwrap();
        assert_eq!(next.slot.generation, 2);
        drop(next);
        assert_eq!(drops.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn clipboard_progresses_while_other_service_lanes_are_blocked() {
        let slots = Arc::new(Slots::default());
        let drops = Arc::new(AtomicUsize::new(0));
        let mut jobs = tokio::task::JoinSet::new();
        let mut releases = Vec::new();
        for lane in [Lane::Api, Lane::Transfer, Lane::Orientation] {
            let slots = slots.clone();
            let drops = drops.clone();
            let (started, ready) = tokio::sync::oneshot::channel();
            let (release, blocked) = tokio::sync::oneshot::channel();
            jobs.spawn(async move {
                let lease = Lease::acquire(slots.get(lane), async { Ok(Resource(drops)) }).await.unwrap();
                started.send(()).unwrap();
                blocked.await.unwrap();
                lease.keep();
            });
            ready.await.unwrap();
            releases.push(release);
        }

        // Long requests hold their real production lease until explicitly released.
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            for _ in 0..2 {
                let lease = Lease::acquire(slots.get(Lane::Clipboard), async { Ok(Resource(drops.clone())) }).await.unwrap();
                assert_eq!(lease.slot.generation, 1, "clipboard transport was not reused");
                lease.keep();
            }
        }).await.expect("clipboard request waited for another service lane");
        assert!(jobs.try_join_next().is_none(), "a long request finished before the clipboard");
        for release in releases { release.send(()).unwrap(); }
        while let Some(result) = jobs.join_next().await { result.unwrap(); }
        slots.close().await;
        assert_eq!(drops.load(Ordering::SeqCst), 4);
        for lane in [Lane::Api, Lane::Clipboard, Lane::Transfer, Lane::Orientation] {
            assert!(Lease::acquire(slots.get(lane), async { panic!("closed lane reopened") }).await.is_err());
        }
    }

    #[tokio::test]
    async fn cancelled_transfer_does_not_discard_clipboard_transport() {
        let slots = Slots::default();
        let drops = Arc::new(AtomicUsize::new(0));
        let clipboard = Lease::acquire(slots.get(Lane::Clipboard), async { Ok(Resource(drops.clone())) }).await.unwrap();
        clipboard.keep();
        let transfer = Lease::acquire(slots.get(Lane::Transfer), async { Ok(Resource(drops.clone())) }).await.unwrap();
        drop(transfer);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        let clipboard = Lease::acquire(slots.get(Lane::Clipboard), async { panic!("clipboard transport discarded") }).await.unwrap();
        assert_eq!(clipboard.slot.generation, 1);
        clipboard.keep();
        slots.close().await;
        assert_eq!(drops.load(Ordering::SeqCst), 2);
    }
}
