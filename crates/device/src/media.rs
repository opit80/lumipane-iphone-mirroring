//! Start the displayservice screen-sharing session (audio first, then video on
//! the same clientSessionID, as Device Hub does) and pull the RTCP parameters
//! out of the device's answer.

use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use idevice::{
    ReadWrite, RsdService,
    core_device::{
        DisplayServiceClient, build_screen_audio_offer,
        build_start_audio_parameters, build_start_video_parameters,
    },
    tcp::handle::UdpSocketHandle,
};

use crate::{conn::{Tunnel, ms}, setup::step};

#[path = "audio_route.rs"]
mod audio_route;
pub use audio_route::{AudioRoute, audio_route, set_audio_route};

mod bitrate;

/// What *we* support, not the device's mask (value from Device Hub captures,
/// via idevice's tools).
const CLIENT_SUPPORTED_FEATURES: u64 = 140;

pub struct MediaSession {
    pub client: DisplayServiceClient<Box<dyn ReadWrite>>,
    pub video: Arc<UdpSocketHandle>,
    _audio_drain: tokio::task::JoinHandle<()>,
    /// SSRC we put in the offer; the answer's `RemoteSSRC` overrides it.
    pub our_ssrc: u32,
    /// The device's media SSRC (`LocalSSRC` in its answer).
    pub device_ssrc: Option<u32>,
    /// Device UDP port that receives our RTCP (`SourcePort`).
    pub rtcp_port: Option<u16>,
    pub answer: plist::Value,
    pub start_ms: f64,
    /// Experiment sent at session start, not confirmation of the phone's route.
    pub audio_route: AudioRoute,
}

pub async fn start(t: &mut Tunnel, display_id: i64) -> Result<MediaSession> {
    start_with_audio_route(t, display_id, audio_route()).await
}

/// Start on the network thread after the previous session has been stopped.
/// Route changes require a new audio/video pair; no live switch is known.
pub async fn start_with_audio_route(t: &mut Tunnel, display_id: i64, route: AudioRoute) -> Result<MediaSession> {
    let started = Instant::now();
    let call_info = route.call_info();
    let features = route.supported_features();
    tracing::info!(
        audio_route = %route,
        audio_device_uid = ?call_info.audio_device_uid,
        device_name = ?call_info.device_name,
        client_supported_features = features,
        audio_mode = 6,
        video_mode = 5,
        "audio route parameters; phone speaker state unverified"
    );
    let port = t.handshake.services.get("com.apple.coredevice.displayservice")
        .context("displayservice absent (is the DDI installed?)")?.port;
    tracing::info!(port, host_ip = %t.host_ip, device_ip = %t.device_ip, "displayservice endpoint");
    let stream = step("displayservice TCP", Duration::from_secs(5), t.adapter.connect(port)).await?;
    let mut client = step("displayservice RemoteXPC", Duration::from_secs(5),
        DisplayServiceClient::from_stream(Box::new(stream))).await?;

    let audio_udp = step("audio UDP bind", Duration::from_secs(2), t.adapter.bind_udp(0)).await?;
    let video_udp = step("video UDP bind", Duration::from_secs(2), t.adapter.bind_udp(0)).await?;

    let session_id = uuid::Uuid::new_v4();

    let audio_call = uuid::Uuid::new_v4().to_string().to_uppercase();
    let audio_offer = build_screen_audio_offer(&audio_call, &call_info)?;
    let audio_answer = step("audio startmediastream", Duration::from_secs(8), async {
        client.start_media_stream(build_start_audio_parameters(
            &t.host_ip,
            audio_udp.local_port(),
            &t.device_ip,
            50000,
            audio_offer,
            features,
            session_id,
        ))
        .await
        .map_err(readable)
    }).await?;
    tracing::info!(
        audio_route = %route,
        audio_stream_mode = ?find_int(&audio_answer, "AudioStreamMode"),
        rx_payload_type = ?find_int(&audio_answer, "RxPayloadType"),
        "audio stream accepted; phone speaker state unverified"
    );

    let video_call = uuid::Uuid::new_v4().to_string().to_uppercase();
    let our_ssrc = uuid::Uuid::new_v4().as_u128() as u32;
    let bitrate_cap = bitrate::from_env();
    let video_offer = bitrate::video_offer(&video_call, &call_info, our_ssrc, bitrate_cap)?;
    tracing::info!(
        bitrate_cap_bps = bitrate_cap.unwrap_or(bitrate::DEFAULT_CAP),
        bitrate_override = bitrate_cap.is_some(),
        parameter_id = 0,
        parameter_flags = "0x20000",
        hevc_features = idevice::core_device::display_stream::negotiation::SCREEN_HEVC_FLS,
        "media offer: bitrate cap (video); resolution/framerate/quality unchanged"
    );
    let answer = step("video startmediastream", Duration::from_secs(8), async {
        client.start_media_stream(build_start_video_parameters(
            &t.host_ip,
            video_udp.local_port(),
            &t.device_ip,
            50001,
            video_offer,
            features,
            display_id,
            session_id,
        ))
        .await
        .map_err(readable)
    }).await?;
    bitrate::log_answer(&answer);

    // Names in streamConfig are from the device's point of view.
    let our_ssrc = find_int(&answer, "RemoteSSRC").map(|v| v as u32).unwrap_or(our_ssrc);
    let device_ssrc = find_int(&answer, "LocalSSRC").map(|v| v as u32);
    let rtcp_port = find_int(&answer, "SourcePort").map(|v| v as u16);

    // Audio is AAC-ELD RTP on the payload type the answer names; it goes
    // to the app hook, or is drained so jktcp's unbounded queue can't grow.
    let audio_pt = find_int(&audio_answer, "RxPayloadType").unwrap_or(101) as u8;
    let audio_drain = tokio::spawn(async move {
        while let Ok(dg) = audio_udp.recv().await {
            if let (Some(out), Some((seq, ts, payload))) = (AUDIO_OUT.get(), rtp_payload(&dg.data, audio_pt)) {
                out(seq, ts, payload);
            }
        }
    });

    Ok(MediaSession {
        client,
        video: Arc::new(video_udp),
        _audio_drain: audio_drain,
        our_ssrc,
        device_ssrc,
        rtcp_port,
        answer,
        start_ms: ms(started),
        audio_route: route,
    })
}

/// Where phone audio goes: (RTP sequence number, timestamp, AAC-ELD payload). Set once
/// by the app; unset means audio is dropped.
pub static AUDIO_OUT: OnceLock<AudioSink> = OnceLock::new();

pub type AudioSink = Box<dyn Fn(u16, u32, &[u8]) + Send + Sync>;

/// Sequence number and payload of an RTP packet with payload type `pt`
/// (RTCP on the same port is skipped).
fn rtp_payload(p: &[u8], pt: u8) -> Option<(u16, u32, &[u8])> {
    if p.len() < 12 || p[0] >> 6 != 2 || p[1] & 0x7f != pt {
        return None;
    }
    let mut off = 12 + 4 * (p[0] & 0x0f) as usize;
    if p[0] & 0x10 != 0 {
        let ext = p.get(off + 2..off + 4)?;
        off += 4 + 4 * u16::from_be_bytes([ext[0], ext[1]]) as usize;
    }
    let mut end = p.len();
    if p[0] & 0x20 != 0 {
        end = end.checked_sub(*p.last()? as usize)?;
    }
    Some((u16::from_be_bytes([p[2], p[3]]), u32::from_be_bytes(p[4..8].try_into().ok()?), p.get(off..end)?))
}

/// Depth-first search for an integer under `key`, accepting plain integers and
/// Swift-codable `{"int": n}` / `{"uint": n}` wrappers.
pub fn find_int(v: &plist::Value, key: &str) -> Option<i64> {
    match v {
        plist::Value::Dictionary(d) => {
            if let Some(found) = d.get(key).and_then(as_int) {
                return Some(found);
            }
            d.values().find_map(|c| find_int(c, key))
        }
        plist::Value::Array(a) => a.iter().find_map(|c| find_int(c, key)),
        _ => None,
    }
}

fn as_int(v: &plist::Value) -> Option<i64> {
    match v {
        plist::Value::Integer(i) => i.as_signed().or(i.as_unsigned().map(|u| u as i64)),
        plist::Value::String(s) => s.parse().ok(),
        plist::Value::Dictionary(d) => d.get("int").or(d.get("uint")).and_then(as_int),
        _ => None,
    }
}

/// A CoreDevice error as its message ("Remote control requires iOS 27.0 or
/// later on this device.") instead of the whole reply with its archived
/// user info.
fn readable(e: idevice::IdeviceError) -> anyhow::Error {
    let text = e.to_string();
    let key = "\"NSLocalizedDescription\": String(\"";
    match text.find(key).map(|i| &text[i + key.len()..]).and_then(|rest| rest.split_once("\")")) {
        Some((msg, _)) => anyhow::anyhow!("{msg}"),
        None => anyhow::Error::new(e),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn device_errors_read_as_their_message() {
        // Shape of the iPadOS 26.1 reply (archive bytes trimmed).
        let mut info = plist::Dictionary::new();
        info.insert("NSLocalizedDescription".into(), "Remote control requires iOS 27.0 or later on this device.".into());
        let mut d = plist::Dictionary::new();
        d.insert("code".into(), 9021.into());
        d.insert("userInfo".into(), plist::Value::Dictionary(info));
        let e = idevice::IdeviceError::UnexpectedResponse(format!("{:?}", plist::Value::Dictionary(d)));
        assert_eq!(super::readable(e).to_string(), "Remote control requires iOS 27.0 or later on this device.");
        let plain = super::readable(idevice::IdeviceError::UnexpectedResponse("odd".into()));
        assert!(plain.to_string().contains("odd"));
    }

    /// RTP header: version 2, payload type 101, sequence 0x1234.
    fn rtp(first: u8, tail: &[u8]) -> Vec<u8> {
        let mut p = vec![first, 101, 0x12, 0x34, 0, 0, 0, 0, 0, 0, 0, 0];
        p.extend_from_slice(tail);
        p
    }

    #[test]
    fn rtp_payload_plain() {
        let mut p = rtp(0x80, &[1, 2, 3]);
        p[4..8].copy_from_slice(&0x1234_5678u32.to_be_bytes());
        assert_eq!(super::rtp_payload(&p, 101), Some((0x1234, 0x1234_5678, &[1u8, 2, 3][..])));
    }

    #[test]
    fn rtp_payload_skips_csrc_extension_and_padding() {
        // 1 CSRC, a one-word extension, 2 bytes of padding.
        let tail = [0, 0, 0, 9, 0xBE, 0xDE, 0, 1, 7, 7, 7, 7, 5, 6, 0, 2];
        let p = rtp(0x80 | 0x20 | 0x10 | 1, &tail);
        assert_eq!(super::rtp_payload(&p, 101), Some((0x1234, 0, &[5u8, 6][..])));
    }

    #[test]
    fn rtp_payload_rejects_other_packets() {
        assert_eq!(super::rtp_payload(&rtp(0x80, &[1]), 96), None, "other payload type");
        assert_eq!(super::rtp_payload(&rtp(0x40, &[1]), 101), None, "not version 2");
        assert_eq!(super::rtp_payload(&[0x80, 101, 0, 1], 101), None, "short");
        // Padding longer than the packet, extension running past the end.
        assert_eq!(super::rtp_payload(&rtp(0xA0, &[200]), 101), None);
        assert_eq!(super::rtp_payload(&rtp(0x90, &[0xBE]), 101), None);
    }
}
