//! SpringBoard interface orientation over USB lockdown or an isolated RSD tunnel.

use std::{io, time::Duration};

use anyhow::{Context, Result, bail};
use idevice::{
    springboardservices::{InterfaceOrientation, SpringBoardServicesClient},
};
use tokio::sync::{oneshot, watch};

use crate::{conn::NoDelayUsbmux, services::{self, Services}};

const POLL: Duration = Duration::from_millis(750);
const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Orientation {
    Portrait,
    PortraitUpsideDown,
    LandscapeLeft,
    LandscapeRight,
    Unknown,
}

impl Orientation {
    /// Clockwise rotation of the portrait panel image; unknown leaves it alone.
    /// Landscape signs still need verification against a real iPhone stream.
    pub fn clockwise_degrees(self) -> Option<u32> {
        match self {
            Self::Portrait => Some(0),
            Self::PortraitUpsideDown => Some(180),
            Self::LandscapeLeft => Some(90),
            Self::LandscapeRight => Some(270),
            Self::Unknown => None,
        }
    }
}

impl From<InterfaceOrientation> for Orientation {
    fn from(value: InterfaceOrientation) -> Self {
        match value {
            InterfaceOrientation::Portrait => Self::Portrait,
            InterfaceOrientation::PortraitUpsideDown => Self::PortraitUpsideDown,
            InterfaceOrientation::LandscapeLeft => Self::LandscapeLeft,
            InterfaceOrientation::LandscapeRight => Self::LandscapeRight,
            InterfaceOrientation::Unknown => Self::Unknown,
        }
    }
}

/// Follows the active phone, including USB/Wi-Fi reconnects. Clone from
/// `DeviceHandle::orientation`; it owns no tunnel while disconnected.
#[derive(Clone)]
pub struct Source {
    connection: watch::Receiver<Option<Connection>>,
}

#[derive(Clone)]
pub(crate) struct Connection {
    usb: Option<NoDelayUsbmux>,
    services: Services,
}

struct Client {
    springboard: SpringBoardServicesClient,
    // The watcher owns its transport and runtime; never cache it in the session.
    _connection: Option<services::Connection>,
}

impl Connection {
    pub(crate) fn new(services: &Services, usb: Option<NoDelayUsbmux>) -> Self {
        Self { usb, services: services.orientation() }
    }

    async fn connect(&mut self) -> Result<Client> {
        if self.usb.is_some() {
            // USB must never fall back to a second tunnel or a media SYN wait.
            let client = Box::pin(self.services.connect_lockdown()).await?;
            return Ok(Client { springboard: client, _connection: None });
        }
        tokio::time::timeout(
            TIMEOUT,
            async {
                let mut lease = Box::pin(self.services.acquire()).await?;
                let tunnel = lease.tunnel();
                let springboard = tunnel.connect_rsd()
                    .await.context("SpringBoard RSD service")?;
                Ok(Client { springboard, _connection: Some(lease.into_connection()) })
            },
        )
        .await
        .context("SpringBoard connection timed out")?
    }
}

pub(crate) fn channel() -> (watch::Sender<Option<Connection>>, Source) {
    let (tx, connection) = watch::channel(None);
    (tx, Source { connection })
}

/// One bounded query. Returns an error when disconnected, when the session
/// changes during the query, or when SpringBoard is unavailable.
/// Run on a Tokio runtime, away from the window thread.
pub async fn read(source: &Source) -> Result<Orientation> {
    let mut source = source.clone();
    let Some(mut connection) = source.connection.borrow_and_update().clone() else {
        bail!("no active phone session");
    };
    tokio::select! {
        biased;
        _ = source.connection.changed() => bail!("phone session ended or changed"),
        result = async {
            let mut client = connection.connect().await?;
            query(&mut client.springboard).await
        } => result,
    }
}

async fn query(client: &mut SpringBoardServicesClient) -> Result<Orientation> {
    Ok(tokio::time::timeout(TIMEOUT, client.get_interface_orientation())
        .await
        .context("SpringBoard orientation query timed out")??
        .into())
}

/// Dropping the watcher requests cancellation without blocking the caller.
/// An already running callback may finish; callbacks should only queue events.
#[must_use = "keep the watcher alive to receive orientation changes"]
pub struct Watch {
    stop: Option<oneshot::Sender<()>>,
}

impl Watch {
    pub fn stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Poll every 750 ms on a dedicated thread, keeping the service open. Reports
/// the first reading of each session, then only changes (including Unknown).
/// Pauses while disconnected and resumes on the next session. An unavailable
/// service disables polling for that session, with at most one warning.
pub fn spawn_watch(source: Source, on_change: impl Fn(Orientation) + Send + 'static) -> io::Result<Watch> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let (stop, stopped) = oneshot::channel();
    std::thread::Builder::new().name("orientation".into()).spawn(move || {
        rt.block_on(async move {
            tokio::select! {
                biased;
                _ = stopped => {}
                _ = watch_sessions(source, on_change) => {}
            }
        });
    })?;
    Ok(Watch { stop: Some(stop) })
}

async fn watch_sessions(mut source: Source, on_change: impl Fn(Orientation)) {
    loop {
        let connection = source.connection.borrow_and_update().clone();
        if let Some(connection) = connection {
            tokio::select! {
                biased;
                result = source.connection.changed() => {
                    if result.is_err() {
                        return;
                    }
                    continue;
                }
                _ = watch_connection(connection, &on_change) => {}
            }
        }
        if source.connection.changed().await.is_err() {
            return;
        }
    }
}

async fn watch_connection(mut connection: Connection, on_change: &impl Fn(Orientation)) {
    let mut client = None;
    let mut last = None;
    let mut retrying = false;
    let mut logged = false;
    loop {
        let result = async {
            if client.is_none() {
                client = Some(connection.connect().await?);
            }
            query(&mut client.as_mut().unwrap().springboard).await
        }
        .await;
        match result {
            Ok(orientation) => {
                retrying = false;
                if last != Some(orientation) {
                    on_change(orientation);
                    last = Some(orientation);
                }
            }
            Err(e) => {
                if !logged {
                    tracing::warn!("orientation unavailable: {e:#}; disabling until the next session if reconnect fails");
                    logged = true;
                }
                // Discard partial replies too; never reuse a timed-out stream.
                client = None;
                if last.is_none() || retrying {
                    return;
                }
                retrying = true;
            }
        }
        tokio::time::sleep(POLL).await;
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    fn stalled_connection() -> (Connection, Services, tokio::io::DuplexStream) {
        let (mut tunnel, peer) = crate::conn::tests::fake_media_tunnel();
        tunnel.handshake.services.insert("com.apple.springboardservices.shim.remote".into(), idevice::rsd::RsdService {
            entitlement: String::new(), port: 12345, uses_remote_xpc: false, features: None, service_version: None,
        });
        let services = Services::with_orientation_tunnel(tunnel);
        (Connection::new(&services, None), services, peer)
    }

    #[tokio::test]
    async fn stalled_orientation_times_out_without_blocking_media() {
        let (mut connection, services, mut peer) = stalled_connection();
        let (media, media_peer) = crate::conn::tests::fake_media_tunnel();
        let mut sender = idevice::tcp::adapter::Adapter::new(
            Box::new(media_peer), "fd00::2".parse().unwrap(), "fd00::1".parse().unwrap(),
        ).to_async_handle();
        let task = tokio::spawn(async move { connection.connect().await });
        tokio::time::timeout(Duration::from_secs(1), peer.read_exact(&mut [0; 60])).await.unwrap().unwrap();
        // The service SYN stays unanswered; media datagrams still arrive.
        tokio::time::timeout(Duration::from_secs(1), async {
            let udp = media.adapter.bind_udp(5000).await.unwrap();
            let remote = sender.bind_udp(6000).await.unwrap();
            for _ in 0..3 {
                remote.send_to(5000, b"video".to_vec()).await.unwrap();
                assert_eq!(udp.recv().await.unwrap().data, b"video");
            }
        }).await.unwrap();
        assert!(!task.is_finished());
        let error = match tokio::time::timeout(TIMEOUT + Duration::from_secs(1), task).await.unwrap().unwrap() {
            Ok(_) => panic!("unanswered SpringBoard SYN connected"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("SpringBoard connection timed out"));
        tokio::time::timeout(Duration::from_secs(1), peer.read_to_end(&mut Vec::new())).await.unwrap().unwrap();
        tokio::time::timeout(Duration::from_secs(1), services.close()).await.unwrap();
        sender.close().await.unwrap();
    }

    #[tokio::test]
    async fn session_end_cancels_stalled_orientation_and_releases_lane() {
        let (connection, services, mut peer) = stalled_connection();
        let (tx, source) = channel();
        tx.send_replace(Some(connection));
        let task = tokio::spawn(async move { read(&source).await });
        tokio::time::timeout(Duration::from_secs(1), peer.read_exact(&mut [0; 60])).await.unwrap().unwrap();
        tx.send_replace(None);
        let error = tokio::time::timeout(Duration::from_secs(1), task).await.unwrap().unwrap().unwrap_err();
        assert_eq!(error.to_string(), "phone session ended or changed");
        tokio::time::timeout(Duration::from_secs(1), services.close()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), peer.read_to_end(&mut Vec::new())).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn stopping_watcher_cancels_stalled_springboard_syn() {
        let (connection, services, mut peer) = stalled_connection();
        let (tx, source) = channel();
        tx.send_replace(Some(connection));
        let watcher = spawn_watch(source, |_| panic!("unanswered SYN reported an orientation")).unwrap();
        tokio::time::timeout(Duration::from_secs(1), peer.read_exact(&mut [0; 60])).await.unwrap().unwrap();
        drop(watcher);
        tokio::time::timeout(Duration::from_secs(1), services.close()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), peer.read_to_end(&mut Vec::new())).await.unwrap().unwrap();
    }

    async fn query_reply(reply: plist::Dictionary) -> Result<Orientation> {
        let (client, mut server) = tokio::io::duplex(2048);
        let mut client = SpringBoardServicesClient::new(idevice::Idevice::new(Box::new(client), "orientation-test"));
        let serve = async {
            let len = server.read_u32().await.unwrap() as usize;
            let mut bytes = vec![0; len];
            server.read_exact(&mut bytes).await.unwrap();
            let request = plist::Value::from_reader(std::io::Cursor::new(bytes)).unwrap();
            let request = request.as_dictionary().unwrap();
            assert_eq!(
                request.get("command").and_then(plist::Value::as_string),
                Some("getInterfaceOrientation")
            );

            let mut bytes = Vec::new();
            plist::Value::Dictionary(reply).to_writer_xml(&mut bytes).unwrap();
            server.write_u32(bytes.len() as u32).await.unwrap();
            server.write_all(&bytes).await.unwrap();
        };
        let (result, ()) = tokio::join!(query(&mut client), serve);
        result
    }

    #[tokio::test]
    async fn springboard_wire_values_preserve_interface_direction() {
        for (wire, orientation) in [
            (1u64, Orientation::Portrait),
            (2, Orientation::PortraitUpsideDown),
            (3, Orientation::LandscapeRight),
            (4, Orientation::LandscapeLeft),
            (0, Orientation::Unknown),
            (5, Orientation::Unknown),
            (u64::MAX, Orientation::Unknown),
        ] {
            let mut reply = plist::Dictionary::new();
            reply.insert("interfaceOrientation".into(), wire.into());
            assert_eq!(query_reply(reply).await.unwrap(), orientation);
        }
    }

    #[tokio::test]
    async fn malformed_replies_do_not_become_portrait() {
        assert!(query_reply(plist::Dictionary::new()).await.is_err());
        for value in [plist::Value::from(-1i64), "3".into(), true.into(), plist::Value::Real(3.0)] {
            let mut reply = plist::Dictionary::new();
            reply.insert("interfaceOrientation".into(), value);
            assert!(query_reply(reply).await.is_err());
        }
    }

    #[test]
    fn clockwise_panel_rotation() {
        assert_eq!(Orientation::Portrait.clockwise_degrees(), Some(0));
        assert_eq!(Orientation::PortraitUpsideDown.clockwise_degrees(), Some(180));
        // SpringBoard names the side of the home button, not the turn direction.
        assert_eq!(Orientation::LandscapeLeft.clockwise_degrees(), Some(90));
        assert_eq!(Orientation::LandscapeRight.clockwise_degrees(), Some(270));
        assert_eq!(Orientation::Unknown.clockwise_degrees(), None);
    }

    #[tokio::test]
    async fn read_without_session_fails() {
        let (_tx, source) = channel();
        let result = tokio::spawn(async move { read(&source).await }).await.unwrap();
        assert_eq!(result.unwrap_err().to_string(), "no active phone session");
    }

    #[tokio::test]
    async fn watcher_exits_when_session_owner_is_gone() {
        let (tx, source) = channel();
        drop(tx);
        tokio::time::timeout(Duration::from_secs(1), watch_sessions(source, |_| panic!("no active session")))
            .await
            .unwrap();
    }

    #[test]
    fn stop_and_drop_release_the_watcher_thread() {
        for stop_explicitly in [true, false] {
            let (_owner, source) = channel();
            let (tx, rx) = std::sync::mpsc::channel();
            let mut watcher = spawn_watch(source, move |orientation| {
                let _ = tx.send(orientation);
            })
            .unwrap();
            if stop_explicitly {
                watcher.stop();
                watcher.stop();
                assert_eq!(
                    rx.recv_timeout(Duration::from_secs(2)),
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
                );
            } else {
                drop(watcher);
                assert_eq!(
                    rx.recv_timeout(Duration::from_secs(2)),
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
                );
            }
        }
    }
}
