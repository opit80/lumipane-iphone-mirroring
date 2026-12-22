//! Linux integration for the shared conn module.

use super::*;

#[path = "packet_io.rs"]
pub(super) mod packet_io;

pub const USBMUXD_ADDR: &str = "UNIX:/var/run/usbmuxd";
pub(crate) const USBMUXD_HELP: &str = "cannot reach usbmuxd (default UNIX:/var/run/usbmuxd): install usbmuxd, then connect iPhone for udev or run systemctl start usbmuxd";

pub async fn usbmuxd() -> Result<UsbmuxdConnection, IdeviceError> {
    Ok(UsbmuxdConnection::new(usbmuxd_socket().await?, 0))
}

pub(crate) async fn usbmuxd_socket() -> Result<Box<dyn idevice::ReadWrite>, IdeviceError> {
    let address = mux_address(std::env::var("USBMUXD_SOCKET_ADDRESS").ok().as_deref()).to_owned();
    if let Some(path) = address.strip_prefix("UNIX:") {
        let socket = tokio::net::UnixStream::connect(path).await?;
        return Ok(Box::new(socket));
    }
    let socket = tokio::net::TcpStream::connect(address).await?;
    // MIRROR_NAGLE=1 leaves Nagle on, only to measure what NODELAY buys.
    socket.set_nodelay(std::env::var_os("MIRROR_NAGLE").is_none())?;
    Ok(Box::new(socket))
}

pub(super) fn mux_address(override_address: Option<&str>) -> &str {
    override_address.unwrap_or(USBMUXD_ADDR)
}

#[derive(Debug)]
pub(crate) struct UsbRecoveryError(anyhow::Error);

impl std::fmt::Display for UsbRecoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("USB unavailable: reconnect cable, unlock iPhone and tap Trust. If it persists, run idevicepair pair and check usbmuxd")
    }
}

impl std::error::Error for UsbRecoveryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

pub(crate) fn usb_recovery_error(error: anyhow::Error) -> anyhow::Error {
    UsbRecoveryError(error).into()
}

pub(super) async fn wait_for_usb<F, Fut>(
    target: Option<&str>,
    limit: Duration,
    interval: Duration,
    mut inventory: F,
) -> Result<UsbmuxdDevice>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Vec<UsbmuxdDevice>>>,
{
    let deadline = tokio::time::Instant::now() + limit;
    let mut attempt = 0;
    loop {
        attempt += 1;
        let error = match tokio::time::timeout_at(deadline, inventory()).await {
            Ok(Ok(devices)) => {
                let listed: Vec<_> = devices
                    .iter()
                    .map(|d| (&d.udid, d.device_id, &d.connection_type))
                    .collect();
                tracing::info!(attempt, target, count = devices.len(), devices = ?listed, "USB device inventory");
                match select_usb_device(&devices, target) {
                    Ok(device) => return Ok(device),
                    Err(error) if error.to_string().contains(SEVERAL_ON_USB) => return Err(error),
                    Err(error) => error,
                }
            }
            Ok(Err(error)) => error,
            Err(error) => anyhow!(error).context("waiting for usbmuxd device inventory"),
        };
        tracing::warn!(attempt, target, error = %format!("{error:#}"), "waiting for USB enumeration or Trust in usbmuxd");
        if tokio::time::Instant::now() >= deadline {
            return Err(usb_recovery_error(error));
        }
        tokio::time::sleep_until((tokio::time::Instant::now() + interval).min(deadline)).await;
    }
}

pub(super) async fn pairing_file(
    udid: &str,
    last_read: &Mutex<Option<Vec<u8>>>,
) -> Result<PairingFile, IdeviceError> {
    let bytes = crate::usb_linux::read_record(udid).await?;
    let record = PairingFile::from_bytes(&bytes)?;
    *last_read.lock().unwrap() = Some(bytes);
    Ok(record)
}

pub(super) async fn wait_for_setup(target: Option<&str>) -> Result<UsbmuxdDevice> {
    // udev restarts and lockdownd preflight can delay inventory for seconds.
    wait_for_usb(
        target,
        Duration::from_secs(20),
        Duration::from_secs(1),
        || crate::setup::step("usbmuxd device list", Duration::from_secs(3), mux_devices()),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    fn device(udid: &str, id: u32, connection_type: Connection) -> UsbmuxdDevice {
        UsbmuxdDevice {
            udid: udid.into(),
            device_id: id,
            connection_type,
        }
    }
    #[test]
    fn native_usbmuxd_endpoint_and_overrides() {
        assert_eq!(super::mux_address(None), "UNIX:/var/run/usbmuxd");
        assert_eq!(
            super::mux_address(Some("UNIX:/tmp/mux.sock")),
            "UNIX:/tmp/mux.sock"
        );
        assert_eq!(
            super::mux_address(Some("127.0.0.1:27015")),
            "127.0.0.1:27015"
        );
        assert_eq!(super::mux_address(Some("[::1]:27015")), "[::1]:27015");
    }

    #[tokio::test]
    async fn usb_recovery_waits_through_daemon_restart_and_selects_only_the_target() {
        let mut inventories = std::collections::VecDeque::from([
            Err(anyhow!("daemon restarting")),
            Ok(vec![]),
            Ok(vec![device("other", 2, Connection::Usb)]),
            Ok(vec![device("chosen", 7, Connection::Usb)]),
        ]);
        let selected = wait_for_usb(
            Some("chosen"),
            Duration::from_secs(1),
            Duration::from_millis(1),
            || {
                std::future::ready(
                    inventories
                        .pop_front()
                        .expect("unexpected inventory request"),
                )
            },
        )
        .await
        .unwrap();
        assert_eq!(selected.device_id, 7);
        assert!(inventories.is_empty());
    }

    #[tokio::test]
    async fn usb_recovery_bounds_empty_failing_and_stalled_inventories_and_keeps_the_hint() {
        for stalled in [false, true] {
            let error = wait_for_usb(
                Some("chosen"),
                Duration::from_millis(10),
                Duration::from_millis(1),
                || async {
                    if stalled {
                        std::future::pending::<()>().await;
                    }
                    Ok(vec![])
                },
            )
            .await
            .unwrap_err();
            let summary = crate::setup::summary(&error);
            assert!(summary.contains("unlock iPhone and tap Trust"));
            assert!(summary.contains("idevicepair pair"));
            assert!(error.downcast_ref::<UsbRecoveryError>().is_some());
        }
        let error = wait_for_usb(
            None,
            Duration::from_millis(10),
            Duration::from_millis(1),
            || {
                crate::setup::step("usbmuxd device list", Duration::from_secs(1), async {
                    Err::<Vec<UsbmuxdDevice>, _>(anyhow!("daemon unavailable"))
                })
            },
        )
        .await
        .unwrap_err();
        assert!(crate::setup::summary(&error).contains("unlock iPhone"));
        assert!(format!("{error:#}").contains("daemon unavailable"));
    }

    #[tokio::test]
    async fn usb_recovery_does_not_retry_an_ambiguous_selection() {
        let mut calls = 0;
        let error = wait_for_usb(
            None,
            Duration::from_secs(1),
            Duration::from_millis(1),
            || {
                calls += 1;
                std::future::ready(Ok(vec![
                    device("a", 1, Connection::Usb),
                    device("b", 2, Connection::Usb),
                ]))
            },
        )
        .await
        .unwrap_err();
        assert_eq!(calls, 1);
        assert!(error.to_string().contains(SEVERAL_ON_USB));
    }
}
