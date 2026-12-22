//! Session-start bitrate experiment. MIRROR_BITRATE applies to USB and Wi-Fi.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use idevice::core_device::{
    CallInfoBlob, build_screen_video_offer,
    display_stream::negotiation::build_screen_media_blob,
};

pub(super) const DEFAULT_CAP: u32 = 6_000_000;
const MIN_MBPS: u64 = 1;
const MAX_MBPS: u64 = 100;
const MEDIA_BLOB: &str = "avcMediaStreamNegotiatorMediaBlob";

fn parse_cap(value: Option<&str>) -> Result<Option<u32>> {
    let Some(value) = value else { return Ok(None) };
    let value = value.trim();
    ensure!(!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()), "expected integer Mbit/s");
    let mbps = value.parse::<u64>().context("expected integer Mbit/s")?;
    Ok(Some((mbps.clamp(MIN_MBPS, MAX_MBPS) * 1_000_000) as u32))
}

pub(super) fn from_env() -> Option<u32> {
    match std::env::var("MIRROR_BITRATE") {
        Ok(value) => match parse_cap(Some(&value)) {
            Ok(cap) => cap,
            Err(_) => {
                tracing::warn!("invalid MIRROR_BITRATE; expected integer Mbit/s (clamped to 1..100); using 6 Mbit/s");
                None
            }
        },
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            tracing::warn!("MIRROR_BITRATE is not Unicode; using 6 Mbit/s");
            None
        }
    }
}

pub(super) fn video_offer(call_id: &str, call_info: &CallInfoBlob, ssrc: u32, cap: Option<u32>) -> Result<Vec<u8>> {
    let offer = build_screen_video_offer(call_id, call_info, ssrc)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let ntp = ((now.as_secs() + 2_208_988_800) << 32) | (((now.subsec_nanos() as u64) << 32) / 1_000_000_000);
    configure_offer(offer, ssrc, ntp, cap)
}

fn configure_offer(offer: Vec<u8>, ssrc: u32, ntp: u64, cap: Option<u32>) -> Result<Vec<u8>> {
    if cap.is_none_or(|cap| cap == DEFAULT_CAP) {
        return Ok(offer);
    }
    let blob = screen_blob(ssrc, ntp, cap)?;
    replace_media_blob(&offer, &blob)
}

fn screen_blob(ssrc: u32, ntp: u64, cap: Option<u32>) -> Result<Vec<u8>> {
    let mut blob = build_screen_media_blob(ssrc, ntp);
    if let Some(cap) = cap.filter(|cap| *cap != DEFAULT_CAP) {
        patch_cap(&mut blob, cap)?;
    }
    Ok(blob)
}

fn patch_cap(blob: &mut Vec<u8>, cap: u32) -> Result<()> {
    // idevice =0.1.68, display_stream/negotiation.rs::write_blob_tail:
    // field 9 contains (id=0, value=6_000_000, flags=0x20000). Match the
    // whole parameter, including its length; leave every other byte intact.
    const PARAM: &[u8] = &[0x4a, 11, 8, 0, 16, 0x80, 0x9b, 0xee, 2, 24, 0x80, 0x80, 8];
    let mut matches = blob.windows(PARAM.len()).enumerate().filter(|(_, bytes)| *bytes == PARAM);
    let (offset, _) = matches.next().context("idevice bitrate parameter missing")?;
    ensure!(matches.next().is_none(), "idevice bitrate parameter is ambiguous");

    let mut param = vec![0x4a, 0, 8, 0, 16];
    let mut value = cap;
    while value >= 128 {
        param.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    param.push(value as u8);
    param.extend_from_slice(&[24, 0x80, 0x80, 8]);
    param[1] = (param.len() - 2) as u8;
    blob.splice(offset..offset + PARAM.len(), param);
    Ok(())
}

fn replace_media_blob(offer: &[u8], blob: &[u8]) -> Result<Vec<u8>> {
    let mut value: plist::Value = plist::from_bytes(offer).context("decode video offer")?;
    let data = value.as_dictionary_mut().and_then(|d| d.get_mut(MEDIA_BLOB)).context("video offer media blob missing")?;
    ensure!(data.as_data().is_some(), "video offer media blob is not data");
    *data = plist::Value::Data(zlib_stored(blob));
    let mut out = Vec::new();
    plist::to_writer_binary(&mut out, &value).context("encode video offer")?;
    Ok(out)
}

/// RFC 1950/1951: zlib with stored DEFLATE blocks, for this tiny startup blob.
/// Avoids a new compression dependency; the receiver sees the same protobuf.
fn zlib_stored(raw: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let mut chunks = raw.chunks(u16::MAX as usize).peekable();
    loop {
        let chunk = chunks.next().unwrap_or_default();
        out.push(u8::from(chunks.peek().is_none()));
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
        if chunks.peek().is_none() { break; }
    }
    let (mut a, mut b) = (1u32, 0u32);
    for byte in raw {
        a = (a + u32::from(*byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    out.extend_from_slice(&((b << 16) | a).to_be_bytes());
    out
}

fn scalar(value: &plist::Value) -> Option<&plist::Value> {
    match value {
        plist::Value::Boolean(_) | plist::Value::Integer(_) | plist::Value::Real(_) | plist::Value::String(_) => Some(value),
        plist::Value::Dictionary(d) => ["int", "uint", "bool", "double", "string"].iter().find_map(|key| d.get(key).and_then(scalar)),
        _ => None,
    }
}

fn quality_fields(value: &plist::Value, path: &str, out: &mut Vec<(String, plist::Value)>) {
    match value {
        plist::Value::Dictionary(d) => for (key, value) in d {
            let path = if path.is_empty() { key.clone() } else { format!("{path}.{key}") };
            let lower = key.to_ascii_lowercase();
            if ["bitrate", "width", "height", "framerate", "rateadaptation", "quality", "resolution", "codec"]
                .iter().any(|name| lower.contains(name))
                && let Some(value) = scalar(value) {
                out.push((path, value.clone()));
            } else {
                quality_fields(value, &path, out);
            }
        },
        plist::Value::Array(values) => for (index, value) in values.iter().enumerate() {
            quality_fields(value, &format!("{path}[{index}]"), out);
        },
        _ => {}
    }
}

pub(super) fn log_answer(answer: &plist::Value) {
    let mut fields = Vec::new();
    quality_fields(answer, "", &mut fields);
    // Keep bool/real Swift-codable values too; find_int alone loses them.
    tracing::info!(quality_fields = ?fields, "media answer: bitrate/resolution/framerate/rate adaptation/quality (present fields)");
}

#[cfg(test)]
mod tests {
    use super::*;
    use idevice::core_device::MediaNegotiationBlob;

    #[test]
    fn env_caps_parse_and_clamp_before_multiplication() {
        assert_eq!(parse_cap(None).unwrap(), None);
        for (input, mbps) in [("6", 6), ("12", 12), ("20", 20), ("40", 40), (" 20 ", 20), ("0", 1), ("1", 1), ("100", 100), ("101", 100), ("18446744073709551615", 100)] {
            assert_eq!(parse_cap(Some(input)).unwrap(), Some(mbps * 1_000_000), "{input}");
        }
        for input in ["", " ", "-1", "+20", "1.5", "20Mbps", "NaN", "inf", "18446744073709551616"] {
            assert!(parse_cap(Some(input)).is_err(), "{input}");
        }
    }

    #[test]
    fn absent_env_and_explicit_six_match_upstream_blob_byte_for_byte() {
        for (ssrc, ntp) in [(0, 0), (0xdead_beef, 0x1234_5678_9abc_def0), (u32::MAX, u64::MAX)] {
            let upstream = build_screen_media_blob(ssrc, ntp);
            assert_eq!(screen_blob(ssrc, ntp, parse_cap(None).unwrap()).unwrap(), upstream);
            assert_eq!(screen_blob(ssrc, ntp, parse_cap(Some("6")).unwrap()).unwrap(), upstream);
        }
    }

    // Read top-level parameter messages independently of the patch's byte match.
    fn varint(bytes: &mut &[u8]) -> u64 {
        let mut value = 0;
        for shift in (0..64).step_by(7) {
            let byte = bytes[0];
            *bytes = &bytes[1..];
            value |= u64::from(byte & 127) << shift;
            if byte < 128 { return value; }
        }
        panic!("invalid varint")
    }

    struct Parameter {
        values: (u64, u64, Option<u64>),
        span: std::ops::Range<usize>,
    }

    fn parameters(mut bytes: &[u8]) -> Vec<Parameter> {
        let total = bytes.len();
        let mut params = Vec::new();
        while !bytes.is_empty() {
            let start = total - bytes.len();
            let tag = varint(&mut bytes);
            match tag & 7 {
                0 => { varint(&mut bytes); }
                2 => {
                    let len = varint(&mut bytes) as usize;
                    let (mut body, rest) = bytes.split_at(len);
                    bytes = rest;
                    if tag >> 3 == 9 {
                        assert_eq!(varint(&mut body), 8);
                        let id = varint(&mut body);
                        assert_eq!(varint(&mut body), 16);
                        let value = varint(&mut body);
                        let flags = if body.is_empty() { None } else {
                            assert_eq!(varint(&mut body), 24);
                            Some(varint(&mut body))
                        };
                        assert!(body.is_empty());
                        params.push(Parameter { values: (id, value, flags), span: start..total - bytes.len() });
                    }
                }
                _ => panic!("unexpected wire type"),
            }
        }
        params
    }

    #[test]
    fn override_changes_only_the_flagged_bitrate_parameter() {
        let upstream = build_screen_media_blob(123, 456);
        let original = parameters(&upstream);
        assert_eq!(original.len(), 10);
        for mbps in [1, 6, 12, 20, 40, 100] {
            let cap = mbps * 1_000_000;
            let blob = screen_blob(123, 456, Some(cap)).unwrap();
            let actual = parameters(&blob);
            let mut expected: Vec<_> = original.iter().map(|p| p.values).collect();
            expected[5] = (0, u64::from(cap), Some(0x20000));
            assert_eq!(actual.iter().map(|p| p.values).collect::<Vec<_>>(), expected);
            assert_eq!(&blob[..actual[5].span.start], &upstream[..original[5].span.start]);
            assert_eq!(&blob[actual[5].span.end..], &upstream[original[5].span.end..]);
        }
    }

    #[test]
    fn unexpected_or_duplicate_upstream_parameter_fails_closed() {
        assert!(patch_cap(&mut vec![1, 2, 3], 20_000_000).is_err());
        let mut duplicate = build_screen_media_blob(1, 2);
        duplicate.extend_from_slice(&duplicate.clone());
        let before = duplicate.clone();
        assert!(patch_cap(&mut duplicate, 20_000_000).is_err());
        assert_eq!(duplicate, before);
    }

    #[test]
    fn stored_zlib_decodes_with_upstreams_inflater_including_multiple_blocks() {
        for length in [0, 1, 65_535, 65_536, 131_070] {
            let blob = MediaNegotiationBlob {
                codec_features: Some(idevice::core_device::display_stream::negotiation::CodecFeatures {
                    audio_features: 42,
                    video_features: vec![b'x'; length],
                }),
                ..Default::default()
            };
            let raw = blob.encode();
            let decoded = MediaNegotiationBlob::from_negotiator_offer(&zlib_stored(&raw)).unwrap();
            assert_eq!(decoded.encode(), raw);
        }
        assert_eq!(zlib_stored(&[]), [0x78, 1, 1, 0, 0, 255, 255, 0, 0, 0, 1]);
        MediaNegotiationBlob::from_negotiator_offer(&zlib_stored(&[])).unwrap();
    }

    #[test]
    fn offer_replacement_preserves_all_metadata_and_carries_modified_blob() {
        let offer = build_screen_video_offer("fixed-call", &CallInfoBlob::default(), 123).unwrap();
        for cap in [parse_cap(None).unwrap(), parse_cap(Some("6")).unwrap()] {
            assert_eq!(configure_offer(offer.clone(), 123, 456, cap).unwrap(), offer);
        }
        let raw = screen_blob(123, 456, Some(20_000_000)).unwrap();
        let replaced = configure_offer(offer.clone(), 123, 456, Some(20_000_000)).unwrap();
        let mut original: plist::Value = plist::from_bytes(&offer).unwrap();
        let mut modified: plist::Value = plist::from_bytes(&replaced).unwrap();
        let data = modified.as_dictionary_mut().unwrap().remove(MEDIA_BLOB).unwrap();
        assert_eq!(data.as_data().unwrap(), zlib_stored(&raw));
        original.as_dictionary_mut().unwrap().remove(MEDIA_BLOB);
        assert_eq!(original, modified);
        // Validate the actual wrapped data using idevice's zlib decoder.
        let decoded = MediaNegotiationBlob::from_negotiator_offer(data.as_data().unwrap()).unwrap();
        assert_eq!(decoded.encode(), MediaNegotiationBlob::decode(&raw).encode());
    }

    #[test]
    fn answer_logs_unwrap_quality_scalars_and_skip_unrelated_data() {
        let answer = plist::Value::from_reader_xml(br#"<?xml version="1.0"?><plist version="1.0"><dict><key>streamConfig</key><dict>
            <key>RXMaxBitrate</key><dict><key>uint</key><integer>20000000</integer></dict>
            <key>CustomWidth</key><dict><key>int</key><integer>1170</integer></dict>
            <key>CustomHeight</key><integer>2532</integer>
            <key>Framerate</key><dict><key>double</key><real>59.94</real></dict>
            <key>RateAdaptationEnabled</key><dict><key>bool</key><true/></dict>
            <key>QualityIndex</key><integer>7</integer><key>VideoCodec</key><string>HEVC</string>
            <key>DeviceName</key><string>private</string><key>OtherBlob</key><data>AQID</data>
        </dict></dict></plist>"#.as_slice()).unwrap();
        let mut fields = Vec::new();
        quality_fields(&answer, "", &mut fields);
        assert_eq!(fields.len(), 7);
        assert!(fields.contains(&("streamConfig.RXMaxBitrate".into(), 20_000_000.into())));
        assert!(fields.contains(&("streamConfig.Framerate".into(), plist::Value::Real(59.94))));
        assert!(fields.contains(&("streamConfig.RateAdaptationEnabled".into(), true.into())));
        assert!(fields.iter().all(|(_, value)| scalar(value) == Some(value)));
    }
}
