//! Per-session USB diagnostics. Wi-Fi always keeps its existing behavior.

use anyhow::{Result, bail};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Extra { Orientation, Clipboard, Panel, Battery, Apps, AudioRoute, WifiPair }

impl Extra {
    fn name(self) -> &'static str {
        match self {
            Self::Orientation => "orientation", Self::Clipboard => "clipboard", Self::Panel => "panel",
            Self::Battery => "battery", Self::Apps => "apps", Self::AudioRoute => "audio_route", Self::WifiPair => "wifi_pair",
        }
    }
}

const ALL: [Extra; 7] = [Extra::Orientation, Extra::Clipboard, Extra::Panel, Extra::Battery, Extra::Apps, Extra::AudioRoute, Extra::WifiPair];

#[derive(Clone, Copy, Debug)]
pub(crate) struct UsbExtras { mask: u8, usb: bool }

impl UsbExtras {
    pub(crate) fn parse(value: Option<&str>) -> Result<Self> {
        let mut result = Self { mask: 0, usb: true };
        let Some(value) = value else { result.mask = 0x7f; return Ok(result) };
        let value = value.trim().to_ascii_lowercase();
        match value.as_str() {
            "all" => result.mask = 0x7f,
            "none" => {}
            _ => for name in value.split(',').map(str::trim) {
                let Some(extra) = ALL.iter().find(|extra| extra.name() == name) else {
                    bail!("expected none, all, or a comma-separated list of orientation,clipboard,panel,battery,apps,audio_route,wifi_pair");
                };
                result.mask |= 1 << *extra as u8;
            },
        }
        Ok(result)
    }

    pub(crate) fn from_env() -> Self {
        let value = std::env::var("MIRROR_USB_EXTRAS");
        let parsed = match value {
            Ok(value) => Self::parse(Some(&value)),
            Err(std::env::VarError::NotPresent) => Self::parse(None),
            Err(std::env::VarError::NotUnicode(_)) => Err(anyhow::anyhow!("value is not Unicode")),
        };
        parsed.unwrap_or_else(|error| {
            tracing::warn!(%error, "invalid MIRROR_USB_EXTRAS; using none");
            Self { mask: 0, usb: true }
        })
    }

    pub(crate) fn for_usb(self, usb: bool) -> Self { Self { usb, ..self } }

    pub(crate) fn enabled(self, extra: Extra) -> bool { !self.usb || self.mask & (1 << extra as u8) != 0 }

    pub(crate) fn start(self, extra: Extra) -> bool {
        let enabled = self.enabled(extra);
        if self.usb && enabled { tracing::info!(name = extra.name(), "usb extra started"); }
        enabled
    }

    pub(crate) fn log(self) {
        if self.usb {
            let enabled: Vec<_> = ALL.into_iter().filter(|extra| self.enabled(*extra)).map(Extra::name).collect();
            tracing::info!(?enabled, "USB extras policy");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_all_none_and_independent_list() {
        for value in [None, Some("all"), Some(" ALL ")] {
            let extras = UsbExtras::parse(value).unwrap();
            assert!(ALL.into_iter().all(|extra| extras.enabled(extra)));
        }
        let extras = UsbExtras::parse(Some(" Orientation, battery,orientation ")).unwrap();
        for extra in ALL {
            assert_eq!(extras.enabled(extra), matches!(extra, Extra::Orientation | Extra::Battery));
        }
        // Battery is independent of the panel's USB/Wi-Fi inventory polling.
        assert!(!extras.enabled(Extra::Panel));
    }

    #[test]
    fn none_starts_no_usb_extras_and_does_not_change_wifi() {
        let extras = UsbExtras::parse(Some("none")).unwrap();
        for extra in ALL {
            assert!(!extras.start(extra));
            assert!(extras.for_usb(false).start(extra));
        }
    }

    #[test]
    fn ambiguous_and_invalid_lists_are_rejected() {
        for value in ["", " ", "all,apps", "none,battery", "battery,", ",apps", "batteries", "apps\0"] {
            assert!(UsbExtras::parse(Some(value)).is_err(), "{value:?}");
        }
    }
}
