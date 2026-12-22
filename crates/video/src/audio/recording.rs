//! Shared AAC decode and MP4 audio conversion, independent of playback.
use super::{ASC, AudioPacket, CH, FRAME, RATE, clock::PacketClock};
use anyhow::{Result, bail};
use ffmpeg_sys_next as ff;
use std::{collections::VecDeque, ptr};

const AVERROR_EAGAIN: i32 = -11;
const AVERROR_EOF: i32 =
    -((b'E' as i32) | (b'O' as i32) << 8 | (b'F' as i32) << 16 | (b' ' as i32) << 24);

/// AAC-LC recording encoder. Used only on the recorder thread.
struct Encoder {
    ctx: *mut ff::AVCodecContext,
    pkt: *mut ff::AVPacket,
    frame: *mut ff::AVFrame,
    pts: i64,
}

impl Encoder {
    fn new() -> Result<Option<Self>> {
        unsafe {
            let codec = ff::avcodec_find_encoder(ff::AVCodecID::AV_CODEC_ID_AAC);
            if codec.is_null() {
                return Ok(None);
            }
            let e = Self {
                ctx: ff::avcodec_alloc_context3(codec),
                pkt: ff::av_packet_alloc(),
                frame: ff::av_frame_alloc(),
                pts: 0,
            };
            if e.ctx.is_null() || e.pkt.is_null() || e.frame.is_null() {
                bail!("allocate AAC encoder");
            }
            (*e.ctx).sample_rate = RATE as i32;
            (*e.ctx).sample_fmt = ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP;
            (*e.ctx).bit_rate = 192_000;
            (*e.ctx).time_base = ff::AVRational {
                num: 1,
                den: RATE as i32,
            };
            ff::av_channel_layout_default(&mut (*e.ctx).ch_layout, CH as i32);
            // AAC-LC (AV_PROFILE_AAC_LOW); do not enable HE or ELD tools.
            (*e.ctx).profile = 1;
            let r = ff::avcodec_open2(e.ctx, codec, ptr::null_mut());
            if r < 0 {
                bail!("open AAC-LC encoder = {r}");
            }
            if (*e.ctx).frame_size <= 0
                || (*e.ctx).extradata_size <= 0
                || (*e.ctx).extradata.is_null()
            {
                bail!("invalid AAC-LC encoder configuration");
            }
            (*e.frame).nb_samples = (*e.ctx).frame_size;
            (*e.frame).format = (*e.ctx).sample_fmt as i32;
            (*e.frame).sample_rate = RATE as i32;
            if ff::av_channel_layout_copy(&mut (*e.frame).ch_layout, &(*e.ctx).ch_layout) < 0
                || ff::av_frame_get_buffer(e.frame, 0) < 0
            {
                bail!("allocate AAC-LC frame");
            }
            Ok(Some(e))
        }
    }

    fn frame_size(&self) -> usize {
        unsafe { (*self.ctx).frame_size as usize }
    }

    fn configure(&self, writer: &mut crate::mp4::Mp4Writer) {
        unsafe {
            writer.configure_audio(
                std::slice::from_raw_parts(
                    (*self.ctx).extradata,
                    (*self.ctx).extradata_size as usize,
                ),
                (*self.ctx).initial_padding.max(0) as u32,
            );
        }
    }

    fn encode(
        &mut self,
        pcm: Option<&[f32]>,
        mut write: impl FnMut(&[u8], u32) -> Result<()>,
    ) -> Result<()> {
        unsafe {
            let frame = if let Some(pcm) = pcm {
                if pcm.len() != self.frame_size() * CH || ff::av_frame_make_writable(self.frame) < 0
                {
                    bail!("invalid AAC-LC input frame");
                }
                for c in 0..CH {
                    let plane = std::slice::from_raw_parts_mut(
                        (*self.frame).data[c] as *mut f32,
                        self.frame_size(),
                    );
                    for (i, s) in plane.iter_mut().enumerate() {
                        *s = pcm[i * CH + c];
                    }
                }
                (*self.frame).pts = self.pts;
                self.pts += self.frame_size() as i64;
                self.frame
            } else {
                ptr::null_mut()
            };
            let r = ff::avcodec_send_frame(self.ctx, frame);
            if r < 0 {
                bail!("send AAC-LC frame = {r}");
            }
            loop {
                let r = ff::avcodec_receive_packet(self.ctx, self.pkt);
                if r == AVERROR_EAGAIN || r == AVERROR_EOF {
                    break;
                }
                if r < 0 {
                    bail!("receive AAC-LC packet = {r}");
                }
                let p = &*self.pkt;
                let result = write(
                    std::slice::from_raw_parts(p.data, p.size as usize),
                    p.duration.max(1) as u32,
                );
                ff::av_packet_unref(self.pkt);
                result?;
            }
            Ok(())
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            ff::av_frame_free(&mut self.frame);
            ff::av_packet_free(&mut self.pkt);
            ff::avcodec_free_context(&mut self.ctx);
        }
    }
}

/// Decode and re-encode away from playback. Packet loss becomes silence on
/// the 48 kHz RTP timeline; the first video keyframe is time zero.
pub struct Recorder {
    decoder: Aac,
    encoder: Option<Encoder>,
    clock: PacketClock,
    pending: VecDeque<f32>,
    next: u64,
    seen: bool,
    eld: Option<(Vec<u8>, u64)>,
    eld_start: Option<u64>,
}

impl Recorder {
    pub fn new(writer: &mut crate::mp4::Mp4Writer) -> Result<Self> {
        Self::with_encoder(Encoder::new()?, writer)
    }

    fn with_encoder(encoder: Option<Encoder>, writer: &mut crate::mp4::Mp4Writer) -> Result<Self> {
        if let Some(e) = &encoder {
            e.configure(writer);
            tracing::info!("recording audio: AAC-LC 48 kHz stereo");
        } else {
            writer.configure_audio(&ASC, 0);
            tracing::warn!(
                "recording audio: AAC encoder unavailable; copying AAC-ELD (limited player support)"
            );
        }
        Ok(Self {
            decoder: Aac::new()?,
            encoder,
            clock: PacketClock::default(),
            pending: VecDeque::new(),
            next: 0,
            seen: false,
            eld: None,
            eld_start: None,
        })
    }

    pub fn push(
        &mut self,
        p: AudioPacket,
        start_us: u64,
        writer: &mut crate::mp4::Mp4Writer,
    ) -> Result<()> {
        let Some((position, restart)) = self.clock.position(&p, start_us) else {
            return Ok(());
        };
        if restart {
            self.decoder.flush();
        }
        if self.encoder.is_none() {
            if position < 0 {
                return Ok(());
            }
            let position = position as u64;
            if self.eld.as_ref().is_some_and(|(_, at)| position <= *at) {
                return Ok(());
            }
            if let Some((data, at)) = self.eld.take() {
                writer.write_audio(
                    &data,
                    position.saturating_sub(at).clamp(1, u32::MAX as u64) as u32,
                )?;
            }
            self.eld_start.get_or_insert(position);
            self.eld = Some((p.data, position));
            return Ok(());
        }
        let mut pcm = Vec::with_capacity(FRAME * CH);
        if self.decoder.decode(&p.data, &mut pcm).is_err() || pcm.is_empty() {
            pcm.resize(FRAME * CH, 0.0);
        }
        let skip = (self.next as i128 - position as i128)
            .max(0)
            .min((pcm.len() / CH) as i128) as usize;
        if skip * CH == pcm.len() {
            return Ok(());
        }
        self.seen = true;
        if position > self.next as i64 {
            self.silence(position as u64 - self.next, writer)?;
        }
        self.feed(&pcm[skip * CH..], writer)
    }

    fn feed(&mut self, pcm: &[f32], writer: &mut crate::mp4::Mp4Writer) -> Result<()> {
        let size = self.encoder.as_ref().unwrap().frame_size() * CH;
        for chunk in pcm.chunks(size) {
            self.pending.extend(chunk);
            self.next += (chunk.len() / CH) as u64;
            while self.pending.len() >= size {
                let frame: Vec<f32> = self.pending.drain(..size).collect();
                self.encoder
                    .as_mut()
                    .unwrap()
                    .encode(Some(&frame), |d, n| writer.write_audio(d, n))?;
            }
        }
        Ok(())
    }

    fn silence(&mut self, mut frames: u64, writer: &mut crate::mp4::Mp4Writer) -> Result<()> {
        let silence = [0.0; 1024 * CH];
        while frames > 0 {
            let n = frames.min(1024);
            self.feed(&silence[..n as usize * CH], writer)?;
            frames -= n;
        }
        Ok(())
    }

    pub fn finish(mut self, writer: &mut crate::mp4::Mp4Writer) -> Result<()> {
        if self.encoder.is_some() && self.seen {
            let frames = (writer.duration_us() * RATE as u64 / 1_000_000).max(self.next);
            self.silence(frames.saturating_sub(self.next), writer)?;
            if !self.pending.is_empty() {
                let size = self.encoder.as_ref().unwrap().frame_size() * CH;
                self.pending.resize(size, 0.0);
                let frame: Vec<f32> = self.pending.drain(..).collect();
                self.encoder
                    .as_mut()
                    .unwrap()
                    .encode(Some(&frame), |d, n| writer.write_audio(d, n))?;
            }
            self.encoder
                .as_mut()
                .unwrap()
                .encode(None, |d, n| writer.write_audio(d, n))?;
            writer.set_audio_timing(0, frames);
        } else if let Some((data, at)) = self.eld {
            writer.write_audio(&data, FRAME as u32)?;
            let start = self.eld_start.unwrap_or(at);
            writer.set_audio_timing(
                start * 1_000_000 / RATE as u64,
                at.saturating_sub(start) + FRAME as u64,
            );
        }
        Ok(())
    }
}

pub(super) struct Aac {
    ctx: *mut ff::AVCodecContext,
    pkt: *mut ff::AVPacket,
    frame: *mut ff::AVFrame,
}

impl Aac {
    pub(super) fn new() -> Result<Self> {
        Self::with_config(&ASC)
    }

    fn with_config(config: &[u8]) -> Result<Self> {
        unsafe {
            let codec = ff::avcodec_find_decoder(ff::AVCodecID::AV_CODEC_ID_AAC);
            if codec.is_null() {
                bail!("FFmpeg has no AAC decoder");
            }
            let mut ctx = ff::avcodec_alloc_context3(codec);
            if ctx.is_null() {
                bail!("allocate AAC decoder");
            }
            let ex =
                ff::av_mallocz(config.len() + ff::AV_INPUT_BUFFER_PADDING_SIZE as usize) as *mut u8;
            if ex.is_null() {
                ff::avcodec_free_context(&mut ctx);
                bail!("allocate AAC config");
            }
            ptr::copy_nonoverlapping(config.as_ptr(), ex, config.len());
            (*ctx).extradata = ex; // freed with the context
            (*ctx).extradata_size = config.len() as i32;
            (*ctx).sample_rate = RATE as i32;
            ff::av_channel_layout_default(&mut (*ctx).ch_layout, CH as i32);
            let r = ff::avcodec_open2(ctx, codec, ptr::null_mut());
            if r < 0 {
                ff::avcodec_free_context(&mut ctx);
                bail!("avcodec_open2(aac) = {r}");
            }
            let decoder = Self {
                ctx,
                pkt: ff::av_packet_alloc(),
                frame: ff::av_frame_alloc(),
            };
            if decoder.pkt.is_null() || decoder.frame.is_null() {
                bail!("allocate AAC decoder buffers");
            }
            Ok(decoder)
        }
    }

    /// Decode one packet, appending interleaved stereo f32 to `out`.
    pub(super) fn decode(&mut self, data: &[u8], out: &mut Vec<f32>) -> Result<()> {
        unsafe {
            if ff::av_new_packet(self.pkt, data.len() as i32) < 0 {
                bail!("av_new_packet failed");
            }
            ptr::copy_nonoverlapping(data.as_ptr(), (*self.pkt).data, data.len());
            let r = ff::avcodec_send_packet(self.ctx, self.pkt);
            ff::av_packet_unref(self.pkt);
            if r < 0 && r != AVERROR_EAGAIN {
                bail!("avcodec_send_packet = {r}");
            }
            loop {
                let r = ff::avcodec_receive_frame(self.ctx, self.frame);
                if r == AVERROR_EAGAIN || r == AVERROR_EOF {
                    return Ok(());
                }
                if r < 0 {
                    bail!("avcodec_receive_frame = {r}");
                }
                let f = &*self.frame;
                let (n, ch) = (
                    f.nb_samples as usize,
                    (f.ch_layout.nb_channels as usize).max(1),
                );
                if f.format == ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP as i32 {
                    let planes =
                        std::slice::from_raw_parts(f.extended_data as *const *const f32, ch);
                    for i in 0..n {
                        for c in 0..CH {
                            out.push(*planes[c.min(ch - 1)].add(i));
                        }
                    }
                } else if f.format == ff::AVSampleFormat::AV_SAMPLE_FMT_FLT as i32 {
                    let s = std::slice::from_raw_parts(f.data[0] as *const f32, n * ch);
                    for i in 0..n {
                        for c in 0..CH {
                            out.push(s[i * ch + c.min(ch - 1)]);
                        }
                    }
                }
                ff::av_frame_unref(self.frame);
            }
        }
    }

    pub(super) fn flush(&mut self) {
        unsafe { ff::avcodec_flush_buffers(self.ctx) };
    }
}

impl Drop for Aac {
    fn drop(&mut self) {
        unsafe {
            ff::av_frame_free(&mut self.frame);
            ff::av_packet_free(&mut self.pkt);
            ff::avcodec_free_context(&mut self.ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn packet(seq: u16, rtp_ts: u32, arrival_us: u64) -> AudioPacket {
        AudioPacket {
            seq,
            rtp_ts,
            arrival_us,
            data: vec![1, 2],
        }
    }

    #[test]
    fn synthetic_eld_silence_decodes_to_480_stereo_samples() {
        // ELD CPE: max_sfb=0 (6 bits), ms_mask_present=0 (2 bits),
        // then global_gain=0 (8 bits), tns_data_present=0 (1 bit) per channel.
        // No element tag/common_window bit in ELD; pad the 26 bits to 4 bytes.
        // Syntax: FFmpeg libavcodec/aac/aacdec.c decode_cpe/decode_ics_info.
        // https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/aac/aacdec.c
        let mut decoder = Aac::new().unwrap();
        for _ in 0..4 {
            let mut pcm = Vec::new();
            decoder.decode(&[0; 4], &mut pcm).unwrap();
            assert_eq!(pcm.len(), FRAME * CH);
            assert!(
                pcm.iter()
                    .all(|sample| sample.is_finite() && sample.abs() < 1e-6)
            );
        }
    }

    #[test]
    fn bundled_aac_encoder_produces_decodable_lc_and_flushes() {
        let mut encoder = Encoder::new().unwrap().expect("bundled FFmpeg AAC encoder");
        let config = unsafe {
            std::slice::from_raw_parts(
                (*encoder.ctx).extradata,
                (*encoder.ctx).extradata_size as usize,
            )
        };
        assert_eq!(config[0] >> 3, 2, "AAC-LC object type");
        let mut decoder = Aac::with_config(config).unwrap();
        let n = encoder.frame_size();
        let pcm: Vec<f32> = (0..n)
            .flat_map(|i| {
                [((i as f32 * 440.0 * std::f32::consts::TAU) / RATE as f32).sin() * 0.1; CH]
            })
            .collect();
        let mut packets = Vec::new();
        let mut save = |data: &[u8], duration| {
            packets.push((data.to_vec(), duration));
            Ok(())
        };
        for _ in 0..4 {
            encoder.encode(Some(&pcm), &mut save).unwrap();
        }
        encoder.encode(None, &mut save).unwrap();
        assert_eq!(
            packets.len(),
            5,
            "priming plus input frames, including flush"
        );
        let mut decoded = Vec::new();
        for (data, duration) in packets {
            assert_eq!(duration, n as u32);
            decoder.decode(&data, &mut decoded).unwrap();
        }
        assert_eq!(decoded.len(), 5 * n * CH);
        assert!(decoded.iter().all(|v| v.is_finite()));
        assert!(decoded.iter().any(|v| v.abs() > 0.05));
    }

    #[test]
    fn eld_fallback_copies_packets_and_flushes_the_tail() {
        let path = std::env::temp_dir().join(format!("lumipane-eld-{}.mp4", std::process::id()));
        let mut writer = crate::mp4::Mp4Writer::create(&path, 16, 16, 0).unwrap();
        let mut recorder = Recorder::with_encoder(None, &mut writer).unwrap();
        recorder
            .push(packet(0, 0, 999_000), 1_000_000, &mut writer)
            .unwrap();
        recorder
            .push(packet(1, 480, 1_009_000), 1_000_000, &mut writer)
            .unwrap();
        recorder
            .push(packet(3, 1440, 1_029_000), 1_000_000, &mut writer)
            .unwrap();
        assert_eq!(recorder.eld_start, Some(432));
        assert_eq!(recorder.eld.as_ref().unwrap().1, 1392);
        recorder.finish(&mut writer).unwrap();
        drop(writer);
        let data = std::fs::read(&path).unwrap();
        assert!(
            data.ends_with(&[1, 2, 1, 2]),
            "pre-keyframe packet excluded, both later packets copied"
        );
        std::fs::remove_file(path).unwrap();
    }
}
