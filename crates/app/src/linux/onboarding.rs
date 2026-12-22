#[cfg(test)]
use super::*;

pub const STEPS: [(&str, &str); 4] = [
    (
        "Install usbmuxd",
        "Install the usbmuxd package. systemd/udev starts the USB service.",
    ),
    (
        "Plug in and tap Trust",
        "Connect with USB, unlock your iPhone and tap Trust.",
    ),
    (
        "Turn on Developer Mode",
        "Settings › Privacy & Security › Developer Mode › On, then restart.",
    ),
    (
        "Start mirroring",
        "Lumipane connects by itself. After USB setup, Wi-Fi works too.",
    ),
];

pub(super) fn step_for(reason: &str) -> Option<usize> {
    reason
        .to_ascii_lowercase()
        .contains("cannot reach usbmuxd")
        .then_some(0)
}
#[cfg(test)]
pub(super) fn check_prerequisite() {
    assert_eq!(STEPS[0].0, "Install usbmuxd");
    let mut welcome = Welcome { active: 2 };
    welcome.on_event(&DeviceEvent::Disconnected(
        "cannot reach usbmuxd: install/start the usbmuxd service".into(),
    ));
    assert_eq!(welcome.active, 0);
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linux_device_errors_select_only_the_relevant_prerequisite() {
        for (reason, expected_step) in [
            (
                "cannot reach usbmuxd (default UNIX:/var/run/usbmuxd): install usbmuxd, then connect iPhone for udev or run systemctl start usbmuxd",
                0,
            ),
            ("cannot reach usbmuxd", 0),
            (
                "USB Trust repair failed: cannot reach usbmuxd: Connection refused",
                0,
            ),
            (
                "no iPhone on USB, and none found on Wi-Fi (same network? phone unlocked? mDNS/UDP 5353 allowed through firewalld/ufw?)",
                1,
            ),
            ("no iPhone on USB: plug it in, unlock it and tap Trust", 1),
            (
                "USB unavailable: reconnect cable, unlock iPhone and tap Trust. If it persists, run idevicepair pair and check usbmuxd",
                1,
            ),
            ("chosen iPhone not detected on USB", 3),
            ("chosen iPhone has no USB entry in usbmuxd", 3),
            ("usbmuxd ListDevices", 3),
            ("usbmuxd device list timed out", 3),
            ("waiting for usbmuxd device inventory", 3),
        ] {
            // Start elsewhere so a no-op cannot pass a prerequisite assertion.
            let mut welcome = Welcome { active: 2 };
            welcome.on_event(&DeviceEvent::Disconnected(reason.into()));
            assert_eq!(welcome.active, expected_step, "{reason}");
        }
    }
}
