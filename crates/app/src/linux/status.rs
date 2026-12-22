use super::*;

pub(super) fn normalize_reason(reason: &str) -> String {
    reason.replace(
        "Windows network set to Private?",
        "local network discovery allowed by the firewall?",
    )
}
pub(super) fn problem(reason: &str) -> Option<Page> {
    let r = reason.to_ascii_lowercase();
    if r.contains("cannot reach usbmuxd")
        || r.contains("apple mobile device service")
        || r.contains("27015")
    {
        Some(page(
            "Start usbmuxd",
            "Install the usbmuxd package and start its service with systemctl/udev. Reconnect and unlock your iPhone, then tap Trust.",
        ))
    } else if r.contains("no iphone on usb, and none found on wi-fi")
        && !reason.starts_with(device::NEEDS_27)
        && !r.contains("requires ios 27")
        && !r.contains("developer mode is off")
    {
        Some(page(
            "Connect your iPhone",
            "Keep your iPhone unlocked and on the same network. Allow mDNS (UDP 5353) through firewalld/ufw, or connect with USB.",
        ))
    } else {
        None
    }
}
#[cfg(test)]
mod tests {
    use super::super::*;
    #[test]
    fn linux_recovery_uses_native_services_and_network_help() {
        let (title, detail) = problem("cannot reach usbmuxd at UNIX:/var/run/usbmuxd");
        assert_eq!(title, "Start usbmuxd");
        assert!(detail.contains("usbmuxd"));
        assert!(!detail.contains("Microsoft Store"));
        let (_, detail) = problem("Wi-Fi connection failed (Windows network set to Private?)");
        assert!(detail.contains("firewall"));
        assert!(!detail.contains("Windows"));
    }

    #[test]
    fn linux_device_errors_map_to_their_recovery_pages() {
        // conn.rs / pairing.rs / session.rs, including setup.rs summaries.
        for (reason, expected_title, detail_fragment) in [
            (
                "cannot reach usbmuxd (default UNIX:/var/run/usbmuxd): install usbmuxd, then connect iPhone for udev or run systemctl start usbmuxd",
                "Start usbmuxd",
                "systemctl/udev",
            ),
            ("cannot reach usbmuxd", "Start usbmuxd", "systemctl/udev"),
            (
                "USB Trust repair failed: cannot reach usbmuxd: Connection refused",
                "Start usbmuxd",
                "systemctl/udev",
            ),
            (
                "no iPhone on USB, and none found on Wi-Fi (same network? phone unlocked? mDNS/UDP 5353 allowed through firewalld/ufw?)",
                "Connect your iPhone",
                "mDNS (UDP 5353) through firewalld/ufw",
            ),
            (
                "no iPhone on USB: plug it in, unlock it and tap Trust",
                "Connect your iPhone",
                "USB cable",
            ),
            (
                "USB unavailable: reconnect cable, unlock iPhone and tap Trust. If it persists, run idevicepair pair and check usbmuxd",
                "Trust this computer",
                "tap Trust",
            ),
            (
                "chosen iPhone not detected on USB",
                "Reconnecting…",
                "chosen iPhone not detected on USB",
            ),
            (
                "chosen iPhone has no USB entry in usbmuxd",
                "Reconnecting…",
                "chosen iPhone has no USB entry in usbmuxd",
            ),
            (
                "usbmuxd ListDevices",
                "Reconnecting…",
                "usbmuxd ListDevices",
            ),
            (
                "usbmuxd device list timed out",
                "Reconnecting…",
                "usbmuxd device list timed out",
            ),
            (
                "waiting for usbmuxd device inventory",
                "Reconnecting…",
                "waiting for usbmuxd device inventory",
            ),
        ] {
            let (title, detail) = describe(&DeviceEvent::Disconnected(reason.into())).unwrap();
            assert_eq!(title, expected_title, "{reason}");
            assert!(detail.contains(detail_fragment), "{reason}: {detail}");
        }

        // A mention of Wi-Fi in USB-only help must not select the mDNS page.
        let (_, detail) = problem("no iPhone on USB: plug it in and tap Trust before using Wi-Fi");
        assert!(detail.contains("USB cable"));
        assert!(!detail.contains("mDNS"));
    }
}
