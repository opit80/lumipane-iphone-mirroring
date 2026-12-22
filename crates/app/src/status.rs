//! Plain-language status pages for connection events.

#[cfg(target_os = "linux")]
#[path = "linux/status.rs"]
mod linux;

use device::DeviceEvent;

pub type Page = (String, String);

fn page(title: &str, detail: &str) -> Page {
    (title.to_string(), detail.to_string())
}

pub fn starting() -> Page {
    page("Starting Lumipane…", "")
}

/// What to show for a connection event, if it changes the page.
pub fn describe(ev: &DeviceEvent) -> Option<Page> {
    match ev {
        DeviceEvent::Connected(_) | DeviceEvent::Clipboard(_) => None,
        DeviceEvent::Status(s) => Some(progress(s)),
        DeviceEvent::Disconnected(reason) if reason == device::USER_DISCONNECT => Some(page(
            "Disconnected",
            "Lumipane has let go of your iPhone. It stays disconnected, even over USB or Wi-Fi, until you connect again.",
        )),
        DeviceEvent::Disconnected(reason) if reason.contains(device::conn::SEVERAL_ON_USB) => {
            Some(page("Choose an iPhone", "More than one iPhone is plugged in. Pick the one to mirror."))
        }
        DeviceEvent::Disconnected(reason) => Some(problem(reason)),
    }
}

/// The page for a progress message (used when connecting by hand).
pub fn progress_page(s: &str) -> Page {
    progress(s)
}

fn progress(s: &str) -> Page {
    if let Some(rest) = s.strip_prefix("Waiting for Trust on the ") {
        let class = rest.trim_end_matches('…');
        page(
            "Trust this computer",
            &format!("Unlock your {class}. When it asks \"Trust This Computer?\", tap Trust and enter its passcode."),
        )
    } else if s.starts_with("Looking for the iPhone on Wi-Fi") {
        page("Looking for your iPhone…", "Keep your iPhone unlocked and on the same Wi-Fi network as this PC.")
    } else if let Some(rest) = s.strip_prefix("Connecting over Wi-Fi") {
        page("Connecting over Wi-Fi…", rest.trim_matches(|c: char| c == ' ' || c == '(' || c == ')' || c == '…'))
    } else if s.starts_with("Installing the Developer Disk Image") {
        page("Preparing your iPhone…", "Setting up developer services on your iPhone. The first time takes a little longer.")
    } else if s.starts_with("Setting up Wi-Fi") {
        page("Setting up Wi-Fi…", "One-time pairing, so Lumipane can also connect without a cable.")
    } else if s.starts_with("Allow Wi-Fi pairing") {
        page(
            "Allow this PC on your iPhone",
            "Your iPhone asks whether to allow this computer, so Lumipane can also connect over Wi-Fi. Unlock it and tap Allow (enter the passcode if asked).",
        )
    } else if s.starts_with("Checking Wi-Fi pairing") {
        page("Checking Wi-Fi pairing…", "Lumipane will renew the pairing over USB if needed.")
    } else {
        page("Connecting to iPhone…", "Plug in your iPhone with a USB cable and unlock it.")
    }
}

fn problem(reason: &str) -> Page {
    #[cfg(target_os = "linux")]
    if let Some(page) = linux::problem(reason) { return page; }
    #[cfg(target_os = "linux")]
    let reason = &linux::normalize_reason(reason);
    let r = reason.to_ascii_lowercase();
    if reason == device::wifi::PAIRING_REJECTED {
        page(
            "Connect once over USB",
            "Connect your iPhone with a data cable and unlock it. Tap Trust if asked. Lumipane will renew Wi-Fi pairing automatically when USB is available.",
        )
    } else if cfg!(windows) && r.contains("usb service is not running") {
        // Installed; only its service is down (startup entry turned off).
        page(
            "Open Apple Devices",
            "Apple Devices is installed, but its iPhone USB service isn't running. Open the Apple Devices app once, or turn it on in Task Manager › Startup apps, then plug your iPhone in again.",
        )
    } else if cfg!(windows) && r.contains("not apple's usb service") {
        // Another program holds the port; Lumipane refuses to talk to it.
        page(
            "Another program holds Apple's USB port",
            "Something other than Apple Devices is listening on 127.0.0.1:27015, where Lumipane expects Apple's iPhone USB service, so Lumipane won't talk to it. Restart the PC, or close that program (Resource Monitor › Network › Listening Ports shows it), then plug your iPhone in again.",
        )
    } else if r.contains("apple mobile device service") || r.contains("27015") {
        page(
            "Apple Devices is required",
            "Install the Apple Devices app from the Microsoft Store (it provides the iPhone USB driver), then plug your iPhone in again.",
        )
    } else if let Some(rest) = reason.strip_prefix(device::NEEDS_27) {
        // ": this iPad has iPadOS 26.1"
        let what = rest.trim_start_matches([':', ' ']);
        let class = if what.contains("iPad") { "iPad" } else { "iPhone" };
        let os = if class == "iPad" { "iPadOS" } else { "iOS" };
        page(
            &format!("Update to {os} 27"),
            &format!("Apple's screen sharing and control need {os} 27 or later, and {what}. Update in Settings › General › Software Update."),
        )
    } else if r.contains("requires ios 27") {
        // The device's own refusal (over Wi-Fi, where the version isn't fresh).
        page(
            "Update to iOS 27",
            "Apple's screen sharing and control need iOS or iPadOS 27 or later on this device. Update in Settings › General › Software Update.",
        )
    } else if r.contains("developer mode is off") {
        page(
            "Turn on Developer Mode",
            "On your iPhone: Settings › Privacy & Security › Developer Mode › On. The iPhone restarts. Unlock it and tap Turn On.",
        )
    } else if let Some((_, why)) = reason.split_once(device::wifi::LAST_PAIRING_FAILED) {
        // Connected over USB before, but Wi-Fi pairing never finished.
        page(
            "Wi-Fi pairing didn't finish",
            &format!(
                "Plug your iPhone in with a USB cable and keep it unlocked for a minute. If it asks to allow this computer, tap Allow. Last attempt: {}",
                why.trim_end_matches(')')
            ),
        )
    } else if r.contains("no iphone on usb") || r.contains("no wi-fi pairing") {
        // Before the Trust rule: this message also says "tap Trust".
        page(
            "Connect your iPhone",
            "Plug it in with a USB cable and unlock it. After the first USB connection, Lumipane also finds it on the same Wi-Fi.",
        )
    } else if r.contains("pairing record") || r.contains("trust") || r.contains("lockdown session") {
        page("Trust this computer", "Unlock your iPhone and tap Trust when it asks, then enter your passcode.")
    } else if r.contains("phone locked") || r.contains("no video for") {
        page("Unlock your iPhone", "Mirroring continues as soon as your iPhone is unlocked.")
    } else if r.contains("camera or microphone") || r.contains("9022") {
        page("iPhone is busy", "Close Camera or any app using the camera or microphone, then try again.")
    } else if r.contains("switching to usb") {
        page("Switching to USB…", "")
    } else if r.contains("disk image installed") {
        page("Preparing your iPhone…", "Almost ready.")
    } else {
        page("Reconnecting…", reason)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn title(ev: DeviceEvent) -> String {
        describe(&ev).unwrap().0
    }

    #[test]
    fn too_old_ios_says_which_update() {
        let ev = |s: String| DeviceEvent::Disconnected(s);
        let ipad = describe(&ev(format!("{}: this iPad has iPadOS 26.1", device::NEEDS_27))).unwrap();
        assert_eq!(ipad.0, "Update to iPadOS 27");
        assert!(ipad.1.contains("this iPad has iPadOS 26.1"));
        assert_eq!(title(ev(format!("{}: this iPhone has iOS 18.2", device::NEEDS_27))), "Update to iOS 27");
    }

    #[test]
    fn user_disconnect_is_not_a_problem() {
        let ev = DeviceEvent::Disconnected(device::USER_DISCONNECT.into());
        assert_eq!(title(ev.clone()), "Disconnected");
        // The first-run checklist does not move backwards for it.
        let mut w = crate::onboarding::Welcome::default();
        let before = w.states();
        w.on_event(&ev);
        assert_eq!(w.states(), before);
    }

    #[test]
    fn maps_known_problems() {
        let d = |s: &str| DeviceEvent::Disconnected(s.into());
        #[cfg(target_os = "linux")]
        assert_eq!(title(d("cannot reach Apple Mobile Device Service on 127.0.0.1:27015")), "Start usbmuxd");
        #[cfg(windows)]
        assert_eq!(title(d("cannot reach Apple Mobile Device Service on 127.0.0.1:27015")), "Apple Devices is required");
        #[cfg(windows)]
        assert_eq!(title(d("Apple Devices is not installed (nothing listens on 127.0.0.1:27015)")), "Apple Devices is required");
        #[cfg(windows)]
        assert_eq!(
            title(d(&format!("{} (nothing listens on 127.0.0.1:27015)", device::apple_service::NOT_RUNNING))),
            "Open Apple Devices"
        );
        #[cfg(windows)]
        assert_eq!(
            title(d(&format!(
                "cannot reach Apple Mobile Device Service on 127.0.0.1:27015: 127.0.0.1:27015 {} (process 4242)",
                device::amds::NOT_APPLE
            ))),
            "Another program holds Apple's USB port"
        );
        assert_eq!(title(d("Developer Mode is off: Settings > Privacy & Security > Developer Mode")), "Turn on Developer Mode");
        // As the session reports it: connection step, then the cause.
        assert_eq!(
            title(d("USB device details failed: Developer Mode is off: Settings > Privacy & Security > Developer Mode")),
            "Turn on Developer Mode"
        );
        assert_eq!(title(d("no video for 5 s (is the phone locked?)")), "Unlock your iPhone");
        assert_eq!(title(d("no iPhone on USB: plug it in, unlock it and tap Trust")), "Connect your iPhone");
        assert_eq!(title(d("no Wi-Fi pairing yet: connect the iPhone by USB once")), "Connect your iPhone");
        assert_eq!(
            title(d(&format!("no Wi-Fi pairing yet: connect the iPhone by USB once ({}timed out)", device::wifi::LAST_PAIRING_FAILED))),
            "Wi-Fi pairing didn't finish"
        );
        assert_eq!(
            title(d("no iPhone on USB, and none found on Wi-Fi (same network? phone unlocked? Windows network set to Private?)")),
            "Connect your iPhone"
        );
        assert_eq!(title(d("something unexpected")), "Reconnecting…");
    }

    #[test]
    fn maps_progress() {
        let s = |s: &str| DeviceEvent::Status(s.into());
        assert_eq!(title(s("Connecting…")), "Connecting to iPhone…");
        assert_eq!(title(s("Looking for the iPhone on Wi-Fi…")), "Looking for your iPhone…");
        assert_eq!(title(s("Allow Wi-Fi pairing on the iPhone…")), "Allow this PC on your iPhone");
        let p = describe(&s("Connecting over Wi-Fi (192.168.1.5)…")).unwrap();
        assert_eq!(p, ("Connecting over Wi-Fi…".to_string(), "192.168.1.5".to_string()));
    }

    #[test]
    fn rejected_wifi_pairing_explains_usb_recovery() {
        let ev = DeviceEvent::Disconnected(device::wifi::PAIRING_REJECTED.into());
        let (title, detail) = describe(&ev).unwrap();
        assert_eq!(title, "Connect once over USB");
        assert!(detail.contains("data cable"));
        assert!(detail.contains("automatically"));
        assert_eq!(progress_page("Checking Wi-Fi pairing…").0, "Checking Wi-Fi pairing…");
    }

}
