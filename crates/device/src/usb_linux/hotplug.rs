//! One process-wide Listen connection, on its own current-thread runtime:
//! idevice's borrowed Listen stream is not Send. Consumers only hold watch
//! receivers, so cancelled setup/media futures never own or leak the listener.

use std::{future::Future, sync::OnceLock, time::Duration};

use anyhow::{Context, Result, anyhow, ensure};
use idevice::usbmuxd::{Connection, UsbmuxdDevice, UsbmuxdListenEvent};
use tokio::io::AsyncWriteExt;
use tokio::{sync::watch, time::Instant};

const LISTEN_LIMIT: Duration = Duration::from_secs(3);
const RECONNECT: Duration = Duration::from_millis(250);
const MAX_RECONNECT: Duration = Duration::from_secs(4);
const RETRY: Duration = Duration::from_secs(1);
const FALLBACK: Duration = Duration::from_secs(2);
const SETUP_LIMIT: Duration = Duration::from_secs(20);

static FIRST_FRAME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static ATTACH_TIME: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

pub(crate) fn media_ready(info: &crate::DeviceInfo) {
    let events = watch();
    let at = events.0.borrow().attached.as_ref().and_then(|(id, at)| {
        (info.transport == crate::Transport::Usb && crate::conn::same_udid(id, &info.udid))
            .then_some(*at)
    });
    *ATTACH_TIME.lock().unwrap() = at;
    FIRST_FRAME.store(at.is_some(), std::sync::atomic::Ordering::Release);
    if let Some(at) = at {
        tracing::info!(
            elapsed_ms = at.elapsed().as_millis() as u64,
            "USB attachment -> media ready"
        );
    }
}

/// First RTP marker is a receive milestone, before decode/presentation.
pub(crate) fn first_video_frame() {
    if FIRST_FRAME.swap(false, std::sync::atomic::Ordering::Acquire)
        && let Some(at) = *ATTACH_TIME.lock().unwrap()
    {
        tracing::info!(
            elapsed_ms = at.elapsed().as_millis() as u64,
            "USB attachment -> first video RTP marker"
        );
    }
}

#[derive(Clone, Default)]
struct State {
    live: bool,
    // Retain attach time across detach/ready notifications for retry wakeups.
    attached: Option<(String, Instant)>,
}

pub(crate) struct Events(watch::Receiver<State>, Option<Instant>);

pub(crate) fn watch() -> Events {
    static EVENTS: OnceLock<watch::Receiver<State>> = OnceLock::new();
    Events(EVENTS.get_or_init(|| {
        let (tx, rx) = watch::channel(State::default());
        if let Err(error) = std::thread::Builder::new().name("usbmux-listen".into()).spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
            match runtime {
                Ok(runtime) => runtime.block_on(monitor(tx)),
                Err(error) => tracing::warn!(%error, "USB Listen runtime unavailable; using inventory fallback"),
            }
        }) {
            tracing::warn!(%error, "USB Listen thread unavailable; using inventory fallback");
        }
        rx
    }).clone(), None)
}

async fn monitor(tx: watch::Sender<State>) {
    let mut backoff = RECONNECT;
    loop {
        let connection = tokio::time::timeout(LISTEN_LIMIT, crate::conn::usbmuxd_socket()).await;
        let result = match connection {
            Ok(Ok(mut socket)) => listen(socket.as_mut(), &tx, &mut backoff).await,
            Ok(Err(error)) => Err(anyhow!(error)),
            Err(error) => Err(anyhow!(error)),
        };
        tx.send_modify(|state| state.live = false);
        tracing::debug!(error = ?result.err(), backoff_ms = backoff.as_millis() as u64,
            "USB Listen unavailable; inventory fallback active");
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(MAX_RECONNECT);
    }
}

async fn listen(
    socket: &mut dyn idevice::ReadWrite,
    tx: &watch::Sender<State>,
    backoff: &mut Duration,
) -> Result<()> {
    let handshake = async {
        let request: plist::Dictionary = [(String::from("MessageType"), plist::Value::from("Listen"))]
            .into_iter().collect();
        let packet: Vec<u8> = idevice::usbmuxd::RawPacket::new(request, 1, 8, 0).into();
        socket.write_all(&packet).await?;
        let response = super::read_plist_frame(socket).await?;
        ensure!(response.get("Number").and_then(plist::Value::as_unsigned_integer) == Some(0),
            "usbmuxd Listen request did not return success");
        anyhow::Ok(())
    };
    tokio::time::timeout(LISTEN_LIMIT, handshake).await??;
    tx.send_modify(|state| state.live = true);
    loop {
        let message = super::read_plist_frame(socket).await.context("usbmuxd Listen frame")?;
        match listen_event(&message)? {
            Some(UsbmuxdListenEvent::Connected(device)) => {
                *backoff = RECONNECT;
                tracing::info!(device_id = device.device_id, "USB Attached received");
                tx.send_modify(|state| state.attached = Some((device.udid, Instant::now())));
            }
            Some(UsbmuxdListenEvent::Disconnected(id)) => {
                *backoff = RECONNECT;
                tracing::debug!(device_id = id, "USB Detached received");
                tx.send_modify(|_| {});
            }
            _ => {}
        }
        // A burst of irrelevant messages must still allow cancellation/timers.
        tokio::task::yield_now().await;
    }
}

fn listen_event(message: &plist::Dictionary) -> Result<Option<UsbmuxdListenEvent>> {
    let kind = message.get("MessageType").and_then(plist::Value::as_string)
        .context("usbmuxd Listen missing MessageType")?;
    if !matches!(kind, "Attached" | "Detached") {
        return Ok(None);
    }
    let id = message.get("DeviceID").and_then(plist::Value::as_unsigned_integer)
        .and_then(|id| u32::try_from(id).ok()).context("usbmuxd Listen invalid DeviceID")?;
    if kind == "Detached" {
        return Ok(Some(UsbmuxdListenEvent::Disconnected(id)));
    }
    let properties = message.get("Properties").and_then(plist::Value::as_dictionary)
        .context("usbmuxd Attached missing Properties")?;
    let connection = properties.get("ConnectionType").and_then(plist::Value::as_string)
        .context("usbmuxd Attached missing ConnectionType")?;
    if connection != "USB" {
        return Ok(None);
    }
    let udid = properties.get("SerialNumber").and_then(plist::Value::as_string)
        .filter(|id| !id.is_empty() && !id.contains('\0'))
        .context("usbmuxd Attached invalid SerialNumber")?;
    Ok(Some(UsbmuxdListenEvent::Connected(UsbmuxdDevice {
        connection_type: Connection::Usb, udid: udid.into(), device_id: id,
    })))
}

impl Events {
    fn live(&self) -> bool {
        self.0.borrow().live
    }

    async fn changed(&mut self) {
        if self.0.changed().await.is_err() {
            // Failed thread startup must not turn any consumer into a busy loop.
            std::future::pending::<()>().await;
        }
    }

    /// Phone-list reconciliation also discovers changed on-disk Wi-Fi metadata.
    pub(crate) async fn refresh(&mut self, interval: Duration) {
        let _ = tokio::time::timeout(interval, self.changed()).await;
    }

    /// An attachment interrupts the session's existing one-second retry delay.
    /// Consume each revision once, including events received during live Wi-Fi.
    pub(crate) async fn retry(&mut self, target: Option<&str>) {
        let wait = async {
            loop {
                let state = self.0.borrow_and_update().clone();
                if let Some((id, at)) = state.attached {
                    let fresh = self.1 != Some(at);
                    self.1 = Some(at);
                    if fresh && target.is_none_or(|t| crate::conn::same_udid(t, &id)) {
                        tracing::info!("USB Attached interrupted connection retry delay");
                        return;
                    }
                }
                self.changed().await;
            }
        };
        let _ = tokio::time::timeout(RETRY, wait).await;
    }
}

/// No periodic inventory requests with a healthy listener. Subscribe before
/// querying inventory so an attachment racing that request cannot be lost.
async fn wait_for_device<F, Fut>(events: &mut Events, mut inventory: F) -> Result<UsbmuxdDevice>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<UsbmuxdDevice>>,
{
    loop {
        let transient_failure = match tokio::time::timeout(LISTEN_LIMIT, inventory())
            .await
            .unwrap_or_else(|error| Err(error.into()))
        {
            Ok(device) => {
                let attached = events.0.borrow().attached.clone();
                if let Some((id, at)) = attached
                    && crate::conn::same_udid(&id, &device.udid)
                {
                    tracing::info!(
                        elapsed_ms = at.elapsed().as_millis() as u64,
                        device_id = device.device_id,
                        "USB attachment selected; connection attempt ready"
                    );
                }
                return Ok(device);
            }
            Err(error) if error.to_string().contains(crate::conn::SEVERAL_ON_USB) => {
                return Err(error);
            }
            Err(error) => error.chain().any(|cause| {
                cause.is::<std::io::Error>()
                    || cause.is::<idevice::IdeviceError>()
                    || cause.is::<tokio::time::error::Elapsed>()
            }),
        };
        if events.live() && !transient_failure {
            events.changed().await;
        } else {
            events.refresh(FALLBACK).await;
        }
    }
}

pub(crate) async fn appears<F, Fut>(_: Option<&str>, mut inventory: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<UsbmuxdDevice>>,
{
    let mut events = watch();
    // Ambiguity must leave Wi-Fi streaming until a selection/event changes.
    loop {
        if wait_for_device(&mut events, &mut inventory).await.is_ok() {
            return;
        }
        events.refresh(FALLBACK).await;
    }
}

/// Preserve U2's bounded legacy recovery as fallback when Listen is rejected,
/// disconnected or still starting. Suspend its polling while Listen is healthy.
pub(crate) async fn wait_for_setup(
    target: Option<&str>,
    fallback: impl Future<Output = Result<UsbmuxdDevice>>,
) -> Result<UsbmuxdDevice> {
    let mut events = watch();
    setup_with(
        &mut events,
        || {
            crate::setup::step(
                "usbmuxd event inventory",
                LISTEN_LIMIT,
                crate::conn::usb_device_for(target),
            )
        },
        fallback,
    )
    .await
}

async fn setup_with<F, Fut>(
    events: &mut Events,
    inventory: F,
    fallback: impl Future<Output = Result<UsbmuxdDevice>>,
) -> Result<UsbmuxdDevice>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<UsbmuxdDevice>>,
{
    let status = events.0.clone();
    tokio::pin!(fallback);
    let fallback = std::future::poll_fn(|cx| {
        if status.borrow().live {
            std::task::Poll::Pending
        } else {
            fallback.as_mut().poll(cx)
        }
    });
    let operation = async {
        tokio::select! {
            result = wait_for_device(events, inventory) => result,
            result = fallback => result,
        }
    };
    tokio::time::timeout(SETUP_LIMIT, operation)
        .await
        .map_err(|error| {
            crate::conn::usb_recovery_error(
                anyhow!(error).context("waiting for USB Listen inventory"),
            )
        })?
}

#[cfg(test)]
mod tests {
    use super::*;
    use idevice::usbmuxd::UsbmuxdConnection;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    type Socket = Box<dyn idevice::ReadWrite>;

    async fn read(socket: &mut Socket) -> plist::Dictionary {
        let size = socket.read_u32_le().await.unwrap() as usize;
        let mut packet = vec![0; size];
        packet[..4].copy_from_slice(&(size as u32).to_le_bytes());
        socket.read_exact(&mut packet[4..]).await.unwrap();
        idevice::usbmuxd::RawPacket::try_from(packet.as_slice())
            .unwrap()
            .plist
    }

    async fn write(socket: &mut Socket, value: plist::Dictionary) {
        let bytes: Vec<u8> = idevice::usbmuxd::RawPacket::new(value, 1, 8, 0).into();
        socket.write_all(&bytes).await.unwrap();
    }

    fn entry() -> plist::Dictionary {
        let properties: plist::Dictionary = [
            ("ConnectionType".to_owned(), plist::Value::from("USB")),
            ("SerialNumber".to_owned(), plist::Value::from("chosen")),
        ]
        .into_iter()
        .collect();
        [
            ("DeviceID".to_owned(), plist::Value::from(7)),
            (
                "Properties".to_owned(),
                plist::Value::Dictionary(properties),
            ),
        ]
        .into_iter()
        .collect()
    }

    async fn pair(unix: bool) -> (Socket, Socket) {
        if !unix {
            let (client, server) = tokio::io::duplex(16384);
            return (Box::new(client), Box::new(server));
        }
        let path = std::env::temp_dir().join(format!("lumipane-f6-{}.sock", uuid::Uuid::new_v4()));
        let listener =
            tokio::net::UnixListener::bind(&path).expect("UNIX socket permission required");
        let (client, server) =
            tokio::join!(tokio::net::UnixStream::connect(&path), listener.accept());
        std::fs::remove_file(path).unwrap();
        (Box::new(client.unwrap()), Box::new(server.unwrap().0))
    }

    /// Actual plist Listen -> Attached -> ListDevices -> Connect(62078).
    /// The old path reproduces usb_appears' two-second sleep before inventory.
    async fn latency(unix: bool, event_driven: bool) -> Duration {
        let (listener_client, mut listener_server) = pair(unix).await;
        let (command_client, mut command_server) = pair(unix).await;
        let attached = Arc::new(Mutex::new(None::<Instant>));
        let server_time = attached.clone();
        let listener = tokio::spawn(async move {
            assert_eq!(
                read(&mut listener_server).await["MessageType"].as_string(),
                Some("Listen")
            );
            write(
                &mut listener_server,
                [("Number".to_owned(), plist::Value::from(0))]
                    .into_iter()
                    .collect(),
            )
            .await;
            tokio::time::sleep(Duration::from_millis(10)).await;
            *server_time.lock().unwrap() = Some(Instant::now());
            let mut event = entry();
            event.insert("MessageType".to_owned(), "Attached".into());
            write(&mut listener_server, event).await;
            std::future::pending::<()>().await;
        });
        let commands = tokio::spawn(async move {
            loop {
                let request = read(&mut command_server).await;
                match request["MessageType"].as_string().unwrap() {
                    "ListDevices" => {
                        let devices = if attached.lock().unwrap().is_some() {
                            vec![entry().into()]
                        } else {
                            vec![]
                        };
                        write(
                            &mut command_server,
                            [("DeviceList".to_owned(), plist::Value::Array(devices))]
                                .into_iter()
                                .collect(),
                        )
                        .await;
                    }
                    "Connect" => {
                        assert_eq!(request["DeviceID"].as_unsigned_integer(), Some(7));
                        assert_eq!(
                            request["PortNumber"].as_unsigned_integer(),
                            Some(62078u16.to_be().into())
                        );
                        let elapsed = attached.lock().unwrap().unwrap().elapsed();
                        write(
                            &mut command_server,
                            [("Number".to_owned(), plist::Value::from(0))]
                                .into_iter()
                                .collect(),
                        )
                        .await;
                        return elapsed;
                    }
                    other => panic!("unexpected request {other}"),
                }
            }
        });
        let (tx, rx) = watch::channel(State::default());
        let mut events = Events(rx, None);
        let mux = Arc::new(tokio::sync::Mutex::new(UsbmuxdConnection::new(
            command_client,
            0,
        )));
        let inventory_mux = mux.clone();
        let inventory = move || {
            let mux = inventory_mux.clone();
            async move {
                mux.lock()
                    .await
                    .get_devices()
                    .await?
                    .into_iter()
                    .find(|d| d.udid == "chosen" && d.connection_type == Connection::Usb)
                    .context("chosen not attached")
            }
        };
        let client = async {
            let device = if event_driven {
                wait_for_device(&mut events, &inventory).await.unwrap()
            } else {
                loop {
                    tokio::time::sleep(FALLBACK).await;
                    if let Ok(device) = inventory().await {
                        break device;
                    }
                }
            };
            drop(inventory);
            let mux = Arc::try_unwrap(mux).unwrap().into_inner();
            mux.connect_to_device(device.device_id, 62078, "F6 fake")
                .await
                .unwrap();
        };
        let run = async {
            let mut listener_socket = listener_client;
            let mut backoff = MAX_RECONNECT;
            tokio::select! {
                () = client => {},
                result = listen(listener_socket.as_mut(), &tx, &mut backoff) => panic!("listener ended: {result:?}"),
            }
            assert_eq!(
                backoff, RECONNECT,
                "Attached must reset daemon retry backoff"
            );
            commands.await.unwrap()
        };
        let result = tokio::time::timeout(Duration::from_secs(6), run)
            .await
            .unwrap();
        listener.abort();
        let _ = listener.await;
        result
    }

    async fn compare(unix: bool) {
        let before = latency(unix, false).await;
        let after = latency(unix, true).await;
        eprintln!(
            "F6 {} Attached -> Connect: before={:.3} ms after={:.3} ms",
            if unix { "UNIX" } else { "duplex" },
            before.as_secs_f64() * 1000.,
            after.as_secs_f64() * 1000.
        );
        assert!(before >= Duration::from_millis(1800));
        assert!(
            after < Duration::from_millis(500),
            "event-driven attempt too slow: {after:?}"
        );
    }

    #[tokio::test]
    async fn fake_mux_plist_attached_to_connect_latency() {
        compare(false).await;
    }

    #[tokio::test]
    #[ignore = "requires UNIX socket bind; sandbox denies AF_UNIX with EPERM"]
    async fn fake_mux_unix_attached_to_connect_latency() {
        compare(true).await;
    }

    #[tokio::test]
    async fn healthy_listen_avoids_polling_and_daemon_loss_resumes_inventory() {
        let (tx, rx) = watch::channel(State {
            live: true,
            attached: None,
        });
        let mut events = Events(rx, None);
        let calls = AtomicUsize::new(0);
        let inventory = || {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            std::future::ready(if n == 0 {
                Err(anyhow!("empty"))
            } else {
                Ok(UsbmuxdDevice {
                    udid: "chosen".to_owned(),
                    device_id: 7,
                    connection_type: Connection::Usb,
                })
            })
        };
        let wait = wait_for_device(&mut events, inventory);
        tokio::pin!(wait);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut wait)
                .await
                .is_err()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        tx.send_modify(|s| s.live = false);
        assert_eq!(
            tokio::time::timeout(Duration::from_millis(200), wait)
                .await
                .unwrap()
                .unwrap()
                .device_id,
            7
        );
    }

    #[tokio::test]
    async fn setup_suspends_legacy_polling_until_listen_is_unavailable() {
        let (tx, rx) = watch::channel(State {
            live: true,
            attached: None,
        });
        let mut events = Events(rx, None);
        let polls = AtomicUsize::new(0);
        let fallback = std::future::poll_fn(|_| {
            polls.fetch_add(1, Ordering::SeqCst);
            std::task::Poll::Ready(Ok(UsbmuxdDevice {
                udid: "chosen".into(),
                device_id: 9,
                connection_type: Connection::Usb,
            }))
        });
        let setup = setup_with(
            &mut events,
            || std::future::ready(Err(anyhow!("empty"))),
            fallback,
        );
        tokio::pin!(setup);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut setup)
                .await
                .is_err()
        );
        assert_eq!(polls.load(Ordering::SeqCst), 0);
        tx.send_modify(|state| state.live = false);
        assert_eq!(
            tokio::time::timeout(Duration::from_millis(200), setup)
                .await
                .unwrap()
                .unwrap()
                .device_id,
            9
        );
        assert_eq!(polls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn attached_interrupts_retry_once_and_respects_target() {
        let (tx, rx) = watch::channel(State::default());
        let mut events = Events(rx, None);
        tx.send_modify(|s| s.attached = Some(("other".to_owned(), Instant::now())));
        assert!(
            tokio::time::timeout(Duration::from_millis(30), events.retry(Some("chosen")))
                .await
                .is_err()
        );
        tx.send_modify(|s| s.attached = Some(("chosen".to_owned(), Instant::now())));
        tokio::time::timeout(Duration::from_millis(100), events.retry(Some("chosen")))
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(30), events.retry(Some("chosen")))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn rejected_listen_and_eof_are_recoverable_errors() {
        for reject in [true, false] {
            let (mut client, mut server) = pair(false).await;
            let peer = tokio::spawn(async move {
                read(&mut server).await;
                write(
                    &mut server,
                    [(
                        "Number".to_owned(),
                        plist::Value::from(if reject { 1 } else { 0 }),
                    )]
                    .into_iter()
                    .collect(),
                )
                .await;
            });
            let (tx, _rx) = watch::channel(State::default());
            let mut backoff = RECONNECT;
            assert!(listen(client.as_mut(), &tx, &mut backoff).await.is_err());
            peer.await.unwrap();
        }
    }
}
