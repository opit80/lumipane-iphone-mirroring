//! Linux panel I/O; Wi-Fi polling never opens a USB lockdown session.
use super::*;

pub(super) async fn read_battery(_udid: &str, provider: Option<&NoDelayUsbmux>) -> Option<u8> {
    let provider = match provider {
        Some(provider) => provider,
        None => {
            // Wi-Fi's panel must not create USB lockdown TLS sessions in the
            // background (or race usbmuxd's preflight after cable reattach).
            return None;
        }
    };
    let pairing = provider.get_pairing_file().await.ok()?;
    let mut client = crate::usb_linux::Session::start(provider, &pairing)
        .await
        .ok()?;
    let value = client
        .get_value(
            Some("BatteryCurrentCapacity"),
            Some("com.apple.mobile.battery"),
        )
        .await;
    client.finish().await;
    percent(&value.ok()?)
}

pub(super) fn battery_enabled(extras: UsbExtras, provider: Option<&NoDelayUsbmux>) -> bool {
    extras.enabled(Extra::Battery) && provider.is_some()
}
pub(super) async fn probe(ip: &wifi::Address, port: u16) -> Option<bool> {
    tokio::time::timeout(Duration::from_secs(1), wifi::probe(ip, port))
        .await
        .ok()
        .map(|r| r.is_ok())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn wifi_battery_never_opens_usb_lockdown() {
        assert_eq!(read_battery("no-usb-side-effects", None).await, None);
        let state = Shared::default();
        let extras = UsbExtras::parse(Some("battery")).unwrap();
        tokio::time::timeout(
            Duration::from_millis(100),
            poll(
                state.clone(),
                "wifi-battery-test".into(),
                Transport::Wifi,
                || 1_000_000,
                extras,
                None,
            ),
        )
        .await
        .unwrap();
        assert!(state.lock().unwrap().snapshot.battery_sampled_us.is_none());
    }
}
