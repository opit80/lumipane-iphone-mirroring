//! Linux integration for the shared services module.

use super::*;

pub(super) async fn connect_lockdown<T: IdeviceService>(
    provider: &NoDelayUsbmux,
) -> Result<Result<T, IdeviceError>> {
    tokio::time::timeout(
        Duration::from_secs(3),
        crate::usb_linux::connect_service::<T>(provider),
    )
    .await
    .context("USB lockdown service connection timed out")
}
#[cfg(test)]
pub(super) fn assert_usb_provider(provider: &NoDelayUsbmux) {
    // Linux's explicit lifecycle bypasses the probe's IdeviceService::connect.
    // usb_linux's duplex and phone tests cover wire behavior and cleanup.
    assert_eq!(
        idevice::provider::IdeviceProvider::label(provider),
        "iphone-mirror"
    );
}
#[cfg(test)]
pub(super) fn wifi_test_services(addr: std::net::SocketAddr) -> Services {
    Services::new(Connector::Wifi {
        ip: addr.ip().to_string().parse().unwrap(),
        port: addr.port(),
        record: Box::new(crate::wifi::verifiable_for_test(RpPairingFile::generate("wifi-lanes-test"))),
    })
}
