//! Experimental endpoint hints for CoreDevice system audio, not a mute API.
//!
//! `MIRROR_AUDIO_ROUTE`: both (default), speaker-uid, named-mac, mac-speaker,
//! or features:<u64> (decimal or 0x hexadecimal). Invalid values warn and use
//! both. UID/name hints go into BOTH offers; a feature mask goes into BOTH
//! start requests. Every choice needs a new audio/video session.
//!
//! idevice 0.1.68 encodes VCCallInfoBlob fields 6/7 as device name/audio UID.
//! These are the strongest local routing candidates, but neither is proven to
//! suppress the phone speaker. The name-only and UID-only profiles isolate them.
//! Feature bits in 140 (0x8c) have no documented routing meaning; custom masks
//! are lower-confidence probes, not supported capability claims.
//!
//! The shipped offer has only call ID, endpoint info, media blob and mode.
//! Audio mode 6, video mode 5, output direction, transport 2, network 1 and the
//! shared clientSessionID stay unchanged. No mute/route/isScreenSharing key was
//! found. The audio blob uses field 3 for six AudioSettings scalars (SSRC, 0,
//! 0, 24191, 0, 0); do not reinterpret it as the generic CodecFeatures message
//! in media_negotiation.proto. Its other scalars, Viceroy identity, bitrate
//! ladder and the video FLS strings offer no verified routing switch.
//!
//! Cross-checks (2026-10-28): pymobiledevice3's media_stream_offer.py and
//! display_service.py use the same four offer keys, modes and mask 140, without
//! UID/name or a speaker-mute option. Apple's iPhone Mirroring user-facing audio
//! behavior does not establish parity with the CoreDevice Device Hub protocol.
//!
//! UI integration: call set_audio_route(Some(profile)) from any thread, then
//! request a normal session teardown/reconnect on the network thread. This only
//! changes the next start; MediaSession.audio_route records what was sent.
//! None clears the override and returns to the environment. Do not mutate the
//! process environment at runtime. A verified PC-only profile can later map to
//! the UI's PC-only choice; Both restores today's offers, not a confirmed route.

use std::{fmt, str::FromStr, sync::Mutex};

use anyhow::{Result, bail};
use idevice::core_device::CallInfoBlob;

use super::CLIENT_SUPPORTED_FEATURES;

static AUDIO_ROUTE: Mutex<Option<AudioRoute>> = Mutex::new(None);

/// Negotiation experiments. No variant guarantees that the phone is muted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AudioRoute {
    /// Unmodified offers and feature mask (the existing both-speakers behavior).
    #[default]
    Both,
    SpeakerUid,
    NamedMac,
    MacSpeaker,
    /// Replace the host capability mask without changing endpoint metadata.
    Features(u64),
}

impl AudioRoute {
    /// Parse an optional environment value without accessing process state.
    pub fn from_env_value(value: Option<&str>) -> Result<Self> {
        value.unwrap_or("both").parse()
    }

    pub const fn supported_features(self) -> u64 {
        match self {
            Self::Features(mask) => mask,
            _ => CLIENT_SUPPORTED_FEATURES,
        }
    }

    pub(super) fn call_info(self) -> CallInfoBlob {
        CallInfoBlob {
            call_id: 0,
            client_version: 1,
            device_type: "Mac17,7".into(),
            framework_version: "2205.3.1".into(),
            os_version: "25F71".into(),
            device_name: matches!(self, Self::NamedMac | Self::MacSpeaker).then(|| "Lumipane Mac".into()),
            audio_device_uid: matches!(self, Self::SpeakerUid | Self::MacSpeaker)
                .then(|| "BuiltInSpeakerDevice".into()),
        }
    }
}

impl FromStr for AudioRoute {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let value = value.trim().to_ascii_lowercase();
        match value.as_str() {
            "" | "both" => Ok(Self::Both),
            "speaker-uid" => Ok(Self::SpeakerUid),
            "named-mac" => Ok(Self::NamedMac),
            "mac-speaker" => Ok(Self::MacSpeaker),
            _ => {
                if let Some(mask) = value.strip_prefix("features:") {
                    let mask = if let Some(hex) = mask.strip_prefix("0x") {
                        (!hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
                            .then(|| u64::from_str_radix(hex, 16).ok())
                            .flatten()
                    } else {
                        (!mask.is_empty() && mask.bytes().all(|b| b.is_ascii_digit()))
                            .then(|| mask.parse::<u64>().ok())
                            .flatten()
                    };
                    if let Some(mask) = mask {
                        return Ok(Self::Features(mask));
                    }
                }
                bail!("expected both, speaker-uid, named-mac, mac-speaker or features:<u64 decimal/0xhex>")
            }
        }
    }
}

impl fmt::Display for AudioRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Both => f.write_str("both"),
            Self::SpeakerUid => f.write_str("speaker-uid"),
            Self::NamedMac => f.write_str("named-mac"),
            Self::MacSpeaker => f.write_str("mac-speaker"),
            Self::Features(mask) => write!(f, "features:{mask}"),
        }
    }
}

/// Thread-safe selection for the NEXT session. Does not restart or mute audio.
/// Some overrides MIRROR_AUDIO_ROUTE; None restores environment selection.
pub fn set_audio_route(route: Option<AudioRoute>) {
    *AUDIO_ROUTE.lock().unwrap() = route;
}

/// Configured route for the next start; the active session may use another.
pub fn audio_route() -> AudioRoute {
    if let Some(route) = *AUDIO_ROUTE.lock().unwrap() {
        return route;
    }
    let route = match std::env::var("MIRROR_AUDIO_ROUTE") {
        Ok(value) => AudioRoute::from_env_value(Some(&value)),
        Err(std::env::VarError::NotPresent) => AudioRoute::from_env_value(None),
        Err(std::env::VarError::NotUnicode(_)) => {
            tracing::warn!("MIRROR_AUDIO_ROUTE is not Unicode; using both");
            return AudioRoute::Both;
        }
    };
    route.unwrap_or_else(|e| {
        tracing::warn!("invalid MIRROR_AUDIO_ROUTE: {e}; using both");
        AudioRoute::Both
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use idevice::core_device::{build_screen_audio_offer, build_screen_video_offer};

    const BASE_ENDPOINT: &[u8] = b"\x08\x00\x10\x01\x1a\x07Mac17,7\x22\x082205.3.1\x2a\x0525F71";
    const NAME_FIELD: &[u8] = b"\x32\x0cLumipane Mac";
    const UID_FIELD: &[u8] = b"\x3a\x14BuiltInSpeakerDevice";

    #[test]
    fn optional_env_and_profiles() {
        assert_eq!(AudioRoute::from_env_value(None).unwrap(), AudioRoute::Both);
        for (value, expected) in [
            ("", AudioRoute::Both),
            ("  ", AudioRoute::Both),
            ("both", AudioRoute::Both),
            (" SPEAKER-UID ", AudioRoute::SpeakerUid),
            ("named-mac", AudioRoute::NamedMac),
            ("mac-speaker", AudioRoute::MacSpeaker),
            ("features:140", AudioRoute::Features(140)),
            ("FEATURES:0X8C", AudioRoute::Features(140)),
            ("features:0", AudioRoute::Features(0)),
            ("features:18446744073709551615", AudioRoute::Features(u64::MAX)),
            ("features:0xffffffffffffffff", AudioRoute::Features(u64::MAX)),
        ] {
            assert_eq!(AudioRoute::from_env_value(Some(value)).unwrap(), expected, "{value}");
            assert_eq!(expected.to_string().parse::<AudioRoute>().unwrap(), expected);
        }
    }

    #[test]
    fn malformed_routes_and_overflow_are_rejected() {
        for value in [
            "pc-only",
            "speaker",
            "features:",
            "features:0x",
            "features:-1",
            "features:+1",
            "features: 140",
            "features:1_40",
            "features:0xgg",
            "features:18446744073709551616",
            "features:0x10000000000000000",
            "features:140:extra",
            "both\0",
            "özellikler",
        ] {
            assert!(value.parse::<AudioRoute>().is_err(), "{value}");
        }
    }

    #[test]
    fn endpoint_fields_match_wire_tags_and_preserve_baseline() {
        for (route, name, uid) in [
            (AudioRoute::Both, false, false),
            (AudioRoute::SpeakerUid, false, true),
            (AudioRoute::NamedMac, true, false),
            (AudioRoute::MacSpeaker, true, true),
            (AudioRoute::Features(128), false, false),
        ] {
            let mut expected = BASE_ENDPOINT.to_vec();
            if name {
                expected.extend_from_slice(NAME_FIELD);
            }
            if uid {
                expected.extend_from_slice(UID_FIELD);
            }
            assert_eq!(route.call_info().encode(), expected, "{route}");
            assert_eq!(
                route.supported_features(),
                if let AudioRoute::Features(mask) = route {
                    mask
                } else {
                    140
                }
            );
        }
    }

    #[test]
    fn both_offers_carry_endpoint_hints_without_changing_modes() {
        for route in [
            AudioRoute::Both,
            AudioRoute::SpeakerUid,
            AudioRoute::NamedMac,
            AudioRoute::MacSpeaker,
            AudioRoute::Features(128),
        ] {
            let info = route.call_info();
            for (offer, mode) in [
                (build_screen_audio_offer("audio-call", &info).unwrap(), 6),
                (build_screen_video_offer("video-call", &info, 123).unwrap(), 5),
            ] {
                let decoded: plist::Value = plist::from_bytes(&offer).unwrap();
                let dict = decoded.as_dictionary().unwrap();
                assert_eq!(dict.len(), 4);
                assert_eq!(
                    dict["avcMediaStreamOptionRemoteEndpointInfo"].as_data().unwrap(),
                    info.encode()
                );
                assert_eq!(dict["avcMediaStreamNegotiatorMode"].as_signed_integer(), Some(mode));
                assert!(!dict["avcMediaStreamNegotiatorMediaBlob"].as_data().unwrap().is_empty());
                assert_eq!(
                    dict["avcMediaStreamOptionCallID"].as_string(),
                    Some(if mode == 6 { "audio-call" } else { "video-call" })
                );
            }
        }
    }
}
