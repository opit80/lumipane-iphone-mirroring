//! Linux integration for the shared session module.

use super::*;

pub(super) fn input_setup<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(input) => Ok(Some(input)),
        Err(error) if matches!(error.to_string().as_str(), USER_DISCONNECT | REQUEST_CHANGED) => Err(error),
        Err(error) => {
            tracing::warn!(%error, "HID setup failed; preserving media, input disabled until reconnect");
            Ok(None)
        }
    }
}

/// HID clients have already been dropped on failure. Do not reopen a service
/// on the shared adapter: jktcp's SYN wait could itself block healthy media.
/// Drain input until the session owner cancels this task, without replaying it.
pub(super) async fn input_ended(result: Result<()>, rx: &mut mpsc::UnboundedReceiver<Stamped>) -> Result<()> {
    if let Err(error) = result {
        tracing::warn!(%error, "HID channel failed; preserving media, dropping input until reconnect");
        while rx.recv().await.is_some() {}
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct RxTiming {
    datagram: Option<std::time::Instant>,
    video: Option<std::time::Instant>,
}

impl RxTiming {
    pub(super) fn datagram(&mut self) { self.datagram = Some(std::time::Instant::now()); }
    pub(super) fn video(&mut self) { self.video = Some(std::time::Instant::now()); }
    pub(super) fn stalled(&self, state: &crate::feedback::RxState) {
        use std::sync::atomic::Ordering::Relaxed;
        tracing::warn!(
            last_datagram_ms = self.datagram.map(|at| at.elapsed().as_millis() as u64),
            last_video_ms = self.video.map(|at| at.elapsed().as_millis() as u64),
            video_packets = state.packets.load(Relaxed), video_frames = state.frames.load(Relaxed),
            "media receive watchdog expired; inspect USB tunnel writer and HID warnings"
        );
    }
}

pub(super) fn shutdown_network(
    want: watch::Sender<bool>,
    worker: std::thread::JoinHandle<()>,
    timeout: Duration,
) -> bool {
    want.send_replace(false);
    // Closing the last sender makes the disconnected session loop return.
    drop(want);
    wait_for_shutdown(worker, timeout)
}

pub(super) fn wait_for_shutdown(worker: std::thread::JoinHandle<()>, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while !worker.is_finished() {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            tracing::warn!("network shutdown timed out; detaching with session resources retained");
            return false;
        }
        std::thread::sleep(left.min(Duration::from_millis(2)));
    }
    if worker.join().is_err() {
        tracing::error!("network shutdown worker panicked");
        return false;
    }
    true
}

pub(super) fn needs_pairing(e: &anyhow::Error) -> bool {
    // Classify explicit trust failures for the final recovery hint. Linux's
    // setup never rotates certificates with Pair; only usb_linux may restore
    // a previously validated record when ReadPairRecord confirms it is absent.
    e.chain().any(
        |cause| match cause.downcast_ref::<idevice::IdeviceError>() {
            Some(idevice::IdeviceError::InvalidHostID) => true,
            Some(idevice::IdeviceError::UnknownErrorType(name)) => {
                matches!(
                    name.as_str(),
                    "InvalidPairRecord" | "MissingPairRecord" | "MissingHostID"
                )
            }
            Some(idevice::IdeviceError::UnexpectedResponse(message)) => {
                message == "missing PairRecordData in pair record response"
            }
            _ => false,
        },
    )
}

impl DeviceHandle {
    /// Stop reconnecting and wait for the network runtime, including lockdown
    /// StopSession/TLS cleanup. A timeout detaches the still-owning worker.
    pub fn shutdown(self, timeout: Duration) -> bool {
        shutdown_network(self.want, self._thread, timeout)
    }
}

pub(super) async fn run_network<F: std::future::Future<Output = ()>>(session: F) {
    session.await;
    crate::usb_linux::drain().await;
}

pub(super) fn setup_limit(transport: Option<Transport>) -> u64 {
    match transport {
        Some(Transport::Usb) => 120,
        Some(Transport::Wifi) => 45,
        // A failed Wi-Fi attempt must not eat into the USB fallback's budget.
        None => 45 + (WIFI_DISCOVERY + WIFI_FIRST_TUNNEL).as_secs(),
    }
}

pub(super) async fn before_inventory(
    on_event: &impl Fn(DeviceEvent),
    transport: Option<Transport>,
    target: Option<&str>,
) -> bool {
    if transport == Some(Transport::Usb) {
        on_event(DeviceEvent::Status(
            "Waiting for USB: connect cable, unlock iPhone and tap Trust…".into(),
        ));
    }
    if transport == Some(Transport::Usb)
        && let Some(udid) = target
    {
        crate::usb_linux::before_inventory(udid).await
    } else {
        false
    }
}

pub(super) fn device_details(details: Result<DeviceInfo>) -> Result<DeviceInfo> {
    match details {
        Err(e)
            if needs_pairing(&e)
                || e.chain().any(|cause| {
                    cause.is::<idevice::IdeviceError>() || cause.is::<std::io::Error>()
                }) =>
        {
            Err(crate::conn::usb_recovery_error(e))
        }
        result => result,
    }
}

pub(super) fn wifi_connector(
    ip: &wifi::Address,
    port: u16,
    record: &idevice::remote_pairing::RpPairingFile,
) -> Connector {
    Connector::Wifi {
        ip: ip.clone(),
        port,
        record: Box::new(record.clone()),
    }
}

pub(super) async fn lockdown(
    provider: &NoDelayUsbmux,
    pairing: &idevice::pairing_file::PairingFile,
) -> Result<crate::usb_linux::Session> {
    crate::pairing::log_usb_identity(pairing).await;
    crate::usb_linux::Session::start(provider, pairing)
        .await
        .context("lockdown session (is the phone trusted?)")
}

pub(super) fn remember_validated(
    provider: &NoDelayUsbmux,
    pairing: &idevice::pairing_file::PairingFile,
) {
    if let Err(error) = crate::usb_linux::remember_validated(provider, pairing) {
        tracing::warn!(%error, "could not cache validated USB record; automatic restore unavailable");
    }
}

pub(super) async fn reveal_developer_mode(provider: &NoDelayUsbmux) {
    if let Ok(mut amfi) =
        crate::usb_linux::connect_service::<idevice::amfi::AmfiClient>(provider).await
    {
        let _ = amfi.reveal_developer_mode_option_in_ui().await;
    }
}
pub(super) async fn read_details(
    provider: &NoDelayUsbmux,
    udid: &str,
    restore_budget_spent: bool,
) -> Result<DeviceInfo> {
    device_details(
        crate::usb_linux::with_recovery(provider, restore_budget_spent, || {
            crate::usb_linux::with_budget(Duration::from_secs(8), setup::step(
                "USB device details",
                Duration::from_secs(8),
                read_info(provider, udid),
            ))
        })
        .await,
    )
}

#[cfg(test)]
#[path = "session_input_tests.rs"]
mod input_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shutdown_waits_for_disconnect_and_session_destructors() {
        use std::sync::mpsc as channel;
        let (want, mut receiver) = watch::channel(true);
        let (closing, closed) = channel::channel();
        let (release, wait) = channel::channel();
        let worker = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                turned_off(receiver.clone()).await;
                assert!(!*receiver.borrow_and_update());
                assert!(receiver.changed().await.is_err(), "reconnect sender closed");
            });
            struct Cleanup(channel::Sender<()>, channel::Receiver<()>);
            impl Drop for Cleanup {
                fn drop(&mut self) {
                    self.0.send(()).unwrap();
                    self.1.recv().unwrap();
                }
            }
            // Stand in for the runtime's StopSession/TLS destructors.
            let _cleanup = Cleanup(closing, wait);
        });
        let (send, done) = channel::channel();
        let shutdown = std::thread::spawn(move || {
            send.send(shutdown_network(want, worker, Duration::from_secs(2)))
                .unwrap();
        });
        closed.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(done.recv_timeout(Duration::from_millis(20)).is_err());
        release.send(()).unwrap();
        assert!(done.recv_timeout(Duration::from_secs(1)).unwrap());
        shutdown.join().unwrap();
    }

    #[test]
    fn shutdown_timeout_retains_session_on_detached_worker() {
        use std::sync::mpsc as channel;
        let (want, _) = watch::channel(true);
        let session = Arc::new(());
        let retained = Arc::downgrade(&session);
        let (release, wait) = channel::channel();
        let (send, done) = channel::channel();
        let worker = std::thread::spawn(move || {
            wait.recv().unwrap();
            drop(session);
            send.send(()).unwrap();
        });
        let start = std::time::Instant::now();
        assert!(!shutdown_network(want, worker, Duration::from_millis(10)));
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(retained.upgrade().is_some());
        release.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(retained.upgrade().is_none());
    }

    #[test]
    fn automatic_setup_keeps_the_usb_budget_after_a_bounded_wifi_attempt() {
        assert_eq!(setup_limit(Some(Transport::Usb)), 120);
        assert_eq!(setup_limit(Some(Transport::Wifi)), 45);
        assert_eq!(setup_limit(None), 45 + 4 + 15);
    }

    #[test]
    fn linux_repairs_only_explicit_pairing_failures_not_transport_errors() {
        for error in [
            idevice::IdeviceError::InvalidHostID,
            idevice::IdeviceError::UnknownErrorType("InvalidPairRecord".into()),
            idevice::IdeviceError::UnknownErrorType("MissingPairRecord".into()),
            idevice::IdeviceError::UnknownErrorType("MissingHostID".into()),
            idevice::IdeviceError::UnexpectedResponse(
                "missing PairRecordData in pair record response".into(),
            ),
        ] {
            assert!(needs_pairing(&anyhow!(error).context("USB device details")));
        }
        for error in [
            anyhow!(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "tls handshake EOF"
            )),
            anyhow!(idevice::IdeviceError::Timeout),
            anyhow!(idevice::IdeviceError::PasswordProtected),
            anyhow!(idevice::IdeviceError::UnknownErrorType("MuxError".into())),
            anyhow!(idevice::IdeviceError::UnexpectedResponse(
                "failed to parse raw pairing file from bytes".into()
            )),
        ] {
            assert!(!needs_pairing(
                &error.context("no pairing record: unlock the phone and tap Trust")
            ));
        }
    }
}
