//! Audio export (MP3, FLAC, Ogg Vorbis, AIFF, WAV) and AIFF import.
//!
//! All exporters take deinterleaved channels (`&[Vec<f32>]`, samples
//! nominally in `[-1.0, 1.0]`; out-of-range and non-finite samples are
//! clamped / treated as silence), a sample rate, [`Metadata`], and
//! [`ExportOptions`]. Shorter channels are padded with silence to the
//! longest channel's length.
//!
//! Format notes:
//!
//! - **MP3** via `mp3lame-encoder` (LAME), constant bitrate, mono or
//!   stereo. Our own ID3v2.3 tag (see [`Metadata::to_id3v23`]) is
//!   prepended when metadata is present.
//! - **FLAC** via `flacenc`, 16-bit, 1–8 channels. Metadata is embedded
//!   as a `VORBIS_COMMENT` block (type 4) after STREAMINFO.
//! - **Ogg Vorbis** via `rusty_vorbis` (pure Rust), mono or stereo. That
//!   crate emits raw Vorbis packets with an empty comment header, so this
//!   module replaces the comment header with one carrying the metadata
//!   and muxes the packets into Ogg pages itself.
//! - **AIFF** is written by hand here (16-bit PCM, big-endian); metadata
//!   is not embedded. [`import_aiff`] reads AIFF/AIFC PCM 8/16/24/32-bit,
//!   little-endian `sowt`, and `fl32`/`fl64` float.
//! - **WAV** delegates to [`crate::io::write_wav_channels`]; metadata is
//!   not embedded (no INFO chunk).
//!
//! **M4A/AAC import:** symphonia 0.5 does ship `aac` and `isomp4`
//! features, and they are enabled in `Cargo.toml` (along with `alac` and
//! `aiff`), so [`crate::io::load_audio_file`] can decode `.m4a` files
//! containing AAC or ALAC. There is no AAC *encoder* here, so M4A export
//! is not offered and [`export_audio`] rejects the extension.

use std::path::Path;

use crate::io::{write_wav_channels, WavBitDepth};
use crate::metadata::{Metadata, VORBIS_VENDOR};

/// Per-format export settings. Only the field matching the chosen format
/// is consulted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExportOptions {
    /// MP3 constant bitrate in kbps; snapped to the nearest bitrate LAME
    /// supports (8, 16, 24, …, 320).
    pub mp3_bitrate_kbps: u32,
    /// FLAC compression level 0 (fastest) to 8 (smallest). `flacenc` has
    /// no level presets, so this is mapped onto its encoder configuration
    /// (LPC use/order, stereo coding, order selection); the result is an
    /// approximation of the reference encoder's levels, not bit-identical.
    pub flac_compression_level: u8,
    /// Ogg Vorbis quality, `-1.0` (smallest) to `10.0` (best), fractional
    /// values allowed; clamped to that range.
    pub ogg_quality: f32,
    /// WAV sample format.
    pub wav_bit_depth: WavBitDepth,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            mp3_bitrate_kbps: 192,
            flac_compression_level: 5,
            ogg_quality: 3.0,
            wav_bit_depth: WavBitDepth::Int16,
        }
    }
}

/// Validate common inputs; returns the frame count (longest channel).
fn check_input(channels: &[Vec<f32>], sample_rate: u32) -> Result<usize, String> {
    if channels.is_empty() {
        return Err("No channels to export".to_string());
    }
    if sample_rate == 0 {
        return Err("Sample rate must not be zero".to_string());
    }
    let frames = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    if frames == 0 {
        return Err("No audio samples to export".to_string());
    }
    Ok(frames)
}

fn sample_at(channels: &[Vec<f32>], channel: usize, frame: usize) -> f32 {
    let s = channels[channel].get(frame).copied().unwrap_or(0.0);
    if s.is_finite() {
        s.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

fn to_i16(s: f32) -> i16 {
    (s * 32_767.0).round() as i16
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("Cannot write {}: {e}", path.display()))
}

// ---------------------------------------------------------------- MP3

fn mp3_bitrate(kbps: u32) -> mp3lame_encoder::Bitrate {
    use mp3lame_encoder::Bitrate::*;
    const TABLE: [(u32, mp3lame_encoder::Bitrate); 16] = [
        (8, Kbps8),
        (16, Kbps16),
        (24, Kbps24),
        (32, Kbps32),
        (40, Kbps40),
        (48, Kbps48),
        (64, Kbps64),
        (80, Kbps80),
        (96, Kbps96),
        (112, Kbps112),
        (128, Kbps128),
        (160, Kbps160),
        (192, Kbps192),
        (224, Kbps224),
        (256, Kbps256),
        (320, Kbps320),
    ];
    TABLE
        .iter()
        .min_by_key(|(rate, _)| rate.abs_diff(kbps))
        .map(|(_, bitrate)| *bitrate)
        .unwrap_or(Kbps192)
}

/// Encode MP3 bytes (with ID3v2.3 tag prepended when metadata is present).
/// Mono or stereo only.
pub fn encode_mp3_bytes(
    channels: &[Vec<f32>],
    sample_rate: u32,
    metadata: &Metadata,
    options: &ExportOptions,
) -> Result<Vec<u8>, String> {
    let frames = check_input(channels, sample_rate)?;
    if channels.len() > 2 {
        return Err(format!(
            "MP3 export supports mono or stereo, not {} channels",
            channels.len()
        ));
    }
    let mut builder =
        mp3lame_encoder::Builder::new().ok_or_else(|| "Cannot create MP3 encoder".to_string())?;
    builder
        .set_num_channels(channels.len() as u8)
        .map_err(|e| format!("MP3 encoder: {e}"))?;
    builder
        .set_sample_rate(sample_rate)
        .map_err(|e| format!("MP3 encoder: unsupported sample rate {sample_rate}: {e}"))?;
    builder
        .set_brate(mp3_bitrate(options.mp3_bitrate_kbps))
        .map_err(|e| format!("MP3 encoder: {e}"))?;
    // LAME quality 2 (NearBest), the same speed/quality point Audacity
    // uses by default. Quality 0 (Best) is several times slower for a
    // difference that is inaudible at constant bitrate; it made MP3
    // export roughly 4x realtime instead of far faster.
    builder
        .set_quality(mp3lame_encoder::Quality::NearBest)
        .map_err(|e| format!("MP3 encoder: {e}"))?;
    // Stereo MP3 always uses joint stereo (best quality per bit);
    // mono stays mono.
    builder
        .set_mode(if channels.len() == 1 {
            mp3lame_encoder::Mode::Mono
        } else {
            mp3lame_encoder::Mode::JointStereo
        })
        .map_err(|e| format!("MP3 encoder: {e}"))?;
    let mut encoder = builder
        .build()
        .map_err(|e| format!("Cannot initialise MP3 encoder: {e}"))?;

    // Convert f32 to i16 per chunk into reused buffers instead of
    // materialising i16 planes for the whole file first.
    let mut out = metadata.to_id3v23();
    const CHUNK: usize = 16_384;
    let mut plane_l: Vec<i16> = Vec::with_capacity(CHUNK);
    let mut plane_r: Vec<i16> = Vec::with_capacity(CHUNK);
    let mut start = 0;
    while start < frames {
        let end = (start + CHUNK).min(frames);
        plane_l.clear();
        plane_l.extend((start..end).map(|i| to_i16(sample_at(channels, 0, i))));
        out.reserve(mp3lame_encoder::max_required_buffer_size(end - start));
        let written = if channels.len() == 1 {
            encoder.encode_to_vec(mp3lame_encoder::MonoPcm(&plane_l), &mut out)
        } else {
            plane_r.clear();
            plane_r.extend((start..end).map(|i| to_i16(sample_at(channels, 1, i))));
            encoder.encode_to_vec(
                mp3lame_encoder::DualPcm {
                    left: &plane_l,
                    right: &plane_r,
                },
                &mut out,
            )
        };
        written.map_err(|e| format!("MP3 encoding failed: {e}"))?;
        start = end;
    }
    out.reserve(mp3lame_encoder::max_required_buffer_size(0));
    encoder
        .flush_to_vec::<mp3lame_encoder::FlushNoGap>(&mut out)
        .map_err(|e| format!("MP3 encoding failed while flushing: {e}"))?;
    Ok(out)
}

/// Export an MP3 file. See [`encode_mp3_bytes`].
pub fn export_mp3(
    path: &Path,
    channels: &[Vec<f32>],
    sample_rate: u32,
    metadata: &Metadata,
    options: &ExportOptions,
) -> Result<(), String> {
    write_file(
        path,
        &encode_mp3_bytes(channels, sample_rate, metadata, options)?,
    )
}

// ---------------------------------------------------------------- FLAC

fn flac_config(level: u8) -> Result<flacenc::error::Verified<flacenc::config::Encoder>, String> {
    use flacenc::config::OrderSel;
    use flacenc::error::Verify;
    let level = level.min(8);
    let mut config = flacenc::config::Encoder::default();
    config.multithread = false;
    // Level 0: fixed predictors only, no stereo decorrelation.
    // Levels 1+: stereo coding; 2+: LPC with growing order; 7+: exact
    // (bit-count) order selection instead of the entropy estimate.
    let stereo = level >= 1;
    config.stereo_coding.use_leftside = stereo;
    config.stereo_coding.use_rightside = stereo;
    config.stereo_coding.use_midside = stereo;
    config.subframe_coding.use_lpc = level >= 2;
    config.subframe_coding.qlpc.lpc_order = match level {
        0 | 1 => 4,
        2 => 4,
        3 => 6,
        4 => 8,
        5 => 10,
        6 => 12,
        7 => 14,
        _ => 16,
    };
    if level >= 7 {
        config.subframe_coding.fixed.order_sel = OrderSel::BitCount;
    }
    config
        .into_verified()
        .map_err(|(_, e)| format!("Invalid FLAC encoder configuration: {e}"))
}

/// Encode FLAC bytes (16-bit, 1–8 channels, Vorbis comment metadata block
/// embedded when metadata is present).
pub fn encode_flac_bytes(
    channels: &[Vec<f32>],
    sample_rate: u32,
    metadata: &Metadata,
    options: &ExportOptions,
) -> Result<Vec<u8>, String> {
    use flacenc::component::{BitRepr, MetadataBlockData};
    let frames = check_input(channels, sample_rate)?;
    if channels.len() > 8 {
        return Err(format!(
            "FLAC export supports at most 8 channels, not {}",
            channels.len()
        ));
    }
    let mut interleaved = Vec::with_capacity(frames * channels.len());
    for i in 0..frames {
        for ch in 0..channels.len() {
            interleaved.push(to_i16(sample_at(channels, ch, i)) as i32);
        }
    }
    let config = flac_config(options.flac_compression_level)?;
    let source = flacenc::source::MemSource::from_samples(
        &interleaved,
        channels.len(),
        16,
        sample_rate as usize,
    );
    let mut stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .map_err(|e| format!("FLAC encoding failed: {e}"))?;
    if !metadata.is_empty() {
        // Block type 4 is VORBIS_COMMENT; flacenc only exposes generic
        // ("unknown") metadata blocks, which is exactly the raw payload.
        let block = MetadataBlockData::new_unknown(4, &metadata.vorbis_comment_block())
            .map_err(|e| format!("FLAC metadata block: {e}"))?;
        stream.add_metadata_block(block);
    }
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream
        .write(&mut sink)
        .map_err(|e| format!("FLAC encoding failed while writing: {e}"))?;
    let mut bytes = sink.as_slice().to_vec();
    // flacenc records the last (partial) block in STREAMINFO's minimum
    // block size. With fixed-block-size encoding the nominal block size is
    // the maximum, and readers such as symphonia infer variable blocking
    // from min != max and then reject the fixed-blocking frames. Write
    // min = max, as the reference encoder does (the final block may still
    // be shorter). STREAMINFO is the first block: "fLaC", 4-byte block
    // header, then min (2 bytes) and max (2 bytes) block sizes.
    if bytes.len() >= 12 && &bytes[0..4] == b"fLaC" {
        let max_block = [bytes[10], bytes[11]];
        bytes[8..10].copy_from_slice(&max_block);
    }
    Ok(bytes)
}

/// Export a FLAC file. See [`encode_flac_bytes`].
pub fn export_flac(
    path: &Path,
    channels: &[Vec<f32>],
    sample_rate: u32,
    metadata: &Metadata,
    options: &ExportOptions,
) -> Result<(), String> {
    write_file(
        path,
        &encode_flac_bytes(channels, sample_rate, metadata, options)?,
    )
}

// ---------------------------------------------------------------- Ogg Vorbis

/// Ogg CRC-32: polynomial 0x04c11db7, init 0, unreflected, no final xor.
fn ogg_crc(data: &[u8]) -> u32 {
    let mut crc: u32 = 0;
    for &b in data {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04c1_1db7
            } else {
                crc << 1
            };
        }
    }
    crc
}

struct OggMuxer {
    out: Vec<u8>,
    serial: u32,
    sequence: u32,
}

impl OggMuxer {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            serial: 0x7275_4155, // "ruAU"
            sequence: 0,
        }
    }

    /// Write one packet, splitting it across pages with the continuation
    /// flag when it exceeds a page's 255 segments. `granule` is the
    /// granule position of the page the packet completes on; intermediate
    /// pages get -1. `flags` carries BOS (0x02) / EOS (0x04).
    fn write_packet(&mut self, packet: &[u8], granule: i64, flags: u8) {
        // Lacing values for the whole packet.
        let mut segments: Vec<u8> = Vec::with_capacity(packet.len() / 255 + 1);
        let mut remaining = packet.len();
        while remaining >= 255 {
            segments.push(255);
            remaining -= 255;
        }
        segments.push(remaining as u8);

        let mut data_at = 0usize;
        let mut seg_at = 0usize;
        let mut first_page = true;
        loop {
            let take = (segments.len() - seg_at).min(255);
            let page_segments = &segments[seg_at..seg_at + take];
            let page_data_len: usize = page_segments.iter().map(|s| *s as usize).sum();
            let last_page = seg_at + take == segments.len();
            let mut page_flags = if first_page { flags } else { 0x01 }; // continued
            if last_page && flags & 0x04 != 0 {
                page_flags |= 0x04;
            }
            let page_granule = if last_page { granule } else { -1 };

            let page_start = self.out.len();
            self.out.extend_from_slice(b"OggS");
            self.out.push(0); // stream structure version
            self.out.push(page_flags);
            self.out.extend_from_slice(&page_granule.to_le_bytes());
            self.out.extend_from_slice(&self.serial.to_le_bytes());
            self.out.extend_from_slice(&self.sequence.to_le_bytes());
            self.out.extend_from_slice(&[0, 0, 0, 0]); // CRC, filled below
            self.out.push(take as u8);
            self.out.extend_from_slice(page_segments);
            self.out
                .extend_from_slice(&packet[data_at..data_at + page_data_len]);
            let crc = ogg_crc(&self.out[page_start..]);
            self.out[page_start + 22..page_start + 26].copy_from_slice(&crc.to_le_bytes());

            self.sequence += 1;
            data_at += page_data_len;
            seg_at += take;
            first_page = false;
            if last_page {
                break;
            }
        }
    }
}

/// Encode Ogg Vorbis bytes (mono or stereo; metadata in the comment
/// header).
pub fn encode_ogg_vorbis_bytes(
    channels: &[Vec<f32>],
    sample_rate: u32,
    metadata: &Metadata,
    options: &ExportOptions,
) -> Result<Vec<u8>, String> {
    let frames = check_input(channels, sample_rate)?;
    if channels.len() > 2 {
        return Err(format!(
            "Ogg Vorbis export supports mono or stereo, not {} channels",
            channels.len()
        ));
    }
    let quality = if options.ogg_quality.is_finite() {
        options.ogg_quality.clamp(-1.0, 10.0)
    } else {
        3.0
    };
    let mut encoder = rusty_vorbis::VorbisEncoder::new(rusty_vorbis::VorbisEncoderConfig {
        bitrate_bps: None,
        quality: rusty_vorbis::quality01_from_vorbis_q(f64::from(quality)),
    });
    let mut interleaved = Vec::with_capacity(frames * channels.len());
    for i in 0..frames {
        for ch in 0..channels.len() {
            interleaved.push(sample_at(channels, ch, i));
        }
    }
    encoder
        .push_pcm_f32(&interleaved, channels.len() as u16, sample_rate)
        .map_err(|e| format!("Ogg Vorbis encoding failed: {e}"))?;
    encoder.finish();
    let mut packets = Vec::new();
    loop {
        match encoder.next_packet() {
            Ok(packet) => packets.push(packet),
            Err(rusty_vorbis::Error::Eof) => break,
            Err(e) => return Err(format!("Ogg Vorbis encoding failed: {e}")),
        }
    }
    if packets.len() < 3 {
        return Err("Ogg Vorbis encoder produced no header packets".to_string());
    }
    // rusty_vorbis writes an empty comment header; substitute ours.
    let pairs = metadata.vorbis_pairs();
    let pair_refs: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    packets[1].data = rusty_vorbis::write_comment_header(VORBIS_VENDOR, &pair_refs);

    let mut muxer = OggMuxer::new();
    let last = packets.len() - 1;
    for (i, packet) in packets.iter().enumerate() {
        let flags = if i == 0 {
            0x02 // BOS
        } else if i == last {
            0x04 // EOS
        } else {
            0
        };
        // Header packets (first three) sit at granule 0; audio packets
        // carry their end granule position in `pts`.
        let granule = if i < 3 { 0 } else { packet.pts };
        muxer.write_packet(&packet.data, granule, flags);
    }
    Ok(muxer.out)
}

/// Export an Ogg Vorbis file. See [`encode_ogg_vorbis_bytes`].
pub fn export_ogg_vorbis(
    path: &Path,
    channels: &[Vec<f32>],
    sample_rate: u32,
    metadata: &Metadata,
    options: &ExportOptions,
) -> Result<(), String> {
    write_file(
        path,
        &encode_ogg_vorbis_bytes(channels, sample_rate, metadata, options)?,
    )
}

// ---------------------------------------------------------------- AIFF

/// Encode a sample rate as an 80-bit IEEE 754 extended float (the AIFF
/// COMM chunk format).
fn write_extended_rate(out: &mut Vec<u8>, rate: u32) {
    if rate == 0 {
        out.extend_from_slice(&[0; 10]);
        return;
    }
    let exponent = 63 - rate.leading_zeros(); // floor(log2(rate))
    let mantissa = u64::from(rate) << (63 - exponent);
    out.extend_from_slice(&((exponent + 16_383) as u16).to_be_bytes());
    out.extend_from_slice(&mantissa.to_be_bytes());
}

fn read_extended_rate(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 10 {
        return None;
    }
    let sign = bytes[0] & 0x80 != 0;
    let exponent = (u16::from_be_bytes([bytes[0] & 0x7f, bytes[1]]) as i32) - 16_383;
    let mantissa = u64::from_be_bytes(bytes[2..10].try_into().ok()?);
    if mantissa == 0 {
        return Some(0);
    }
    // value = mantissa / 2^63 * 2^exponent
    let value = (mantissa as f64 / 9_223_372_036_854_775_808.0) * 2f64.powi(exponent);
    if sign || !value.is_finite() || value < 0.0 {
        return None;
    }
    Some(value.round() as u32)
}

/// Encode AIFF bytes: 16-bit big-endian PCM in FORM/AIFF with COMM and
/// SSND chunks. Metadata is not embedded.
pub fn encode_aiff_bytes(
    channels: &[Vec<f32>],
    sample_rate: u32,
    _metadata: &Metadata,
    _options: &ExportOptions,
) -> Result<Vec<u8>, String> {
    let frames = check_input(channels, sample_rate)?;
    if channels.len() > i16::MAX as usize {
        return Err(format!(
            "AIFF export: too many channels ({})",
            channels.len()
        ));
    }
    let data_len = frames * channels.len() * 2;
    let ssnd_len = 8 + data_len;
    let form_len = 4 + (8 + 18) + (8 + ssnd_len) + (ssnd_len % 2);
    let mut out = Vec::with_capacity(8 + form_len);
    out.extend_from_slice(b"FORM");
    out.extend_from_slice(&(form_len as u32).to_be_bytes());
    out.extend_from_slice(b"AIFF");
    // COMM
    out.extend_from_slice(b"COMM");
    out.extend_from_slice(&18u32.to_be_bytes());
    out.extend_from_slice(&(channels.len() as i16).to_be_bytes());
    out.extend_from_slice(&(frames as u32).to_be_bytes());
    out.extend_from_slice(&16i16.to_be_bytes());
    write_extended_rate(&mut out, sample_rate);
    // SSND
    out.extend_from_slice(b"SSND");
    out.extend_from_slice(&(ssnd_len as u32).to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes()); // offset
    out.extend_from_slice(&0u32.to_be_bytes()); // block size
    for i in 0..frames {
        for ch in 0..channels.len() {
            out.extend_from_slice(&to_i16(sample_at(channels, ch, i)).to_be_bytes());
        }
    }
    if ssnd_len % 2 == 1 {
        out.push(0); // chunks are word-aligned
    }
    Ok(out)
}

/// Export an AIFF file. See [`encode_aiff_bytes`].
pub fn export_aiff(
    path: &Path,
    channels: &[Vec<f32>],
    sample_rate: u32,
    metadata: &Metadata,
    options: &ExportOptions,
) -> Result<(), String> {
    write_file(
        path,
        &encode_aiff_bytes(channels, sample_rate, metadata, options)?,
    )
}

/// Decode AIFF/AIFC bytes into deinterleaved channels and sample rate.
///
/// Supports uncompressed PCM at 8/16/24/32 bits (big-endian, plus the
/// little-endian `sowt` AIFC variant) and `fl32`/`fl64` float. Other AIFC
/// compression types (µ-law, ADPCM, …) return an error naming the type.
pub fn decode_aiff_bytes(bytes: &[u8]) -> Result<(Vec<Vec<f32>>, u32), String> {
    if bytes.len() < 12 || &bytes[0..4] != b"FORM" {
        return Err("Not an AIFF file (missing FORM chunk)".to_string());
    }
    let form_type = &bytes[8..12];
    if form_type != b"AIFF" && form_type != b"AIFC" {
        return Err(format!(
            "Not an AIFF file (FORM type {})",
            String::from_utf8_lossy(form_type)
        ));
    }
    let mut comm: Option<(usize, usize, i16, u32, [u8; 4])> = None;
    let mut ssnd: Option<&[u8]> = None;
    let mut at = 12usize;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_be_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let data_start = at + 8;
        let data_end = data_start.saturating_add(size).min(bytes.len());
        let data = &bytes[data_start..data_end];
        match id {
            b"COMM" => {
                if data.len() < 18 {
                    return Err("AIFF COMM chunk is truncated".to_string());
                }
                let channels = i16::from_be_bytes(data[0..2].try_into().unwrap());
                let frames = u32::from_be_bytes(data[2..6].try_into().unwrap()) as usize;
                let bits = i16::from_be_bytes(data[6..8].try_into().unwrap());
                let rate = read_extended_rate(&data[8..18])
                    .ok_or_else(|| "AIFF COMM chunk has an invalid sample rate".to_string())?;
                let compression = if data.len() >= 22 {
                    data[18..22].try_into().unwrap()
                } else {
                    *b"NONE"
                };
                if channels <= 0 {
                    return Err("AIFF file reports no channels".to_string());
                }
                comm = Some((channels as usize, frames, bits, rate, compression));
            }
            b"SSND" => {
                if data.len() < 8 {
                    return Err("AIFF SSND chunk is truncated".to_string());
                }
                let offset = u32::from_be_bytes(data[0..4].try_into().unwrap()) as usize;
                let start = 8usize.saturating_add(offset).min(data.len());
                ssnd = Some(&data[start..]);
            }
            _ => {}
        }
        // Chunks are padded to even sizes.
        at = data_start + size + (size % 2);
    }
    let (channels, declared_frames, bits, sample_rate, compression) =
        comm.ok_or_else(|| "AIFF file has no COMM chunk".to_string())?;
    let data = ssnd.ok_or_else(|| "AIFF file has no SSND chunk".to_string())?;
    if sample_rate == 0 {
        return Err("AIFF file reports a zero sample rate".to_string());
    }

    enum SampleKind {
        IntBe,
        IntLe16,
        Float32,
        Float64,
    }
    let (kind, bytes_per_sample) = match &compression {
        b"NONE" | b"twos" => (SampleKind::IntBe, (bits.max(0) as usize).div_ceil(8)),
        b"sowt" => (SampleKind::IntLe16, 2),
        b"fl32" | b"FL32" => (SampleKind::Float32, 4),
        b"fl64" | b"FL64" => (SampleKind::Float64, 8),
        other => {
            return Err(format!(
                "Unsupported AIFF compression type {}",
                String::from_utf8_lossy(other)
            ))
        }
    };
    if !matches!(bits, 8 | 16 | 24 | 32) && matches!(kind, SampleKind::IntBe) {
        return Err(format!("Unsupported AIFF sample size: {bits} bits"));
    }
    let frame_bytes = bytes_per_sample * channels;
    let available_frames = data.len() / frame_bytes.max(1);
    let frames = declared_frames.min(available_frames);
    if frames == 0 {
        return Err("AIFF file contained no audio samples".to_string());
    }

    let mut out = vec![Vec::with_capacity(frames); channels];
    for frame in 0..frames {
        for (ch, plane) in out.iter_mut().enumerate() {
            let at = (frame * channels + ch) * bytes_per_sample;
            let raw = &data[at..at + bytes_per_sample];
            let sample = match kind {
                SampleKind::IntLe16 => {
                    i16::from_le_bytes(raw.try_into().unwrap()) as f32 / 32_768.0
                }
                SampleKind::Float32 => f32::from_be_bytes(raw.try_into().unwrap()),
                SampleKind::Float64 => f64::from_be_bytes(raw.try_into().unwrap()) as f32,
                SampleKind::IntBe => match bits {
                    8 => raw[0] as i8 as f32 / 128.0,
                    16 => i16::from_be_bytes(raw.try_into().unwrap()) as f32 / 32_768.0,
                    24 => {
                        let v = i32::from_be_bytes([raw[0], raw[1], raw[2], 0]) >> 8;
                        v as f32 / 8_388_608.0
                    }
                    _ => i32::from_be_bytes(raw.try_into().unwrap()) as f32 / 2_147_483_648.0,
                },
            };
            plane.push(if sample.is_finite() { sample } else { 0.0 });
        }
    }
    Ok((out, sample_rate))
}

/// Import an AIFF/AIFC file. See [`decode_aiff_bytes`].
pub fn import_aiff(path: &Path) -> Result<(Vec<Vec<f32>>, u32), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
    decode_aiff_bytes(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

// ---------------------------------------------------------------- WAV + dispatch

/// Export a WAV file at `options.wav_bit_depth`. Metadata is not embedded.
pub fn export_wav(
    path: &Path,
    channels: &[Vec<f32>],
    sample_rate: u32,
    _metadata: &Metadata,
    options: &ExportOptions,
) -> Result<(), String> {
    check_input(channels, sample_rate)?;
    write_wav_channels(path, channels, sample_rate, options.wav_bit_depth)
}

/// Export audio, dispatching on the file extension: `wav`, `mp3`, `flac`,
/// `ogg`/`oga` (Vorbis), `aiff`/`aif`. Anything else (including `m4a`,
/// for which there is no encoder here) is an error.
pub fn export_audio(
    path: &Path,
    channels: &[Vec<f32>],
    sample_rate: u32,
    metadata: &Metadata,
    options: &ExportOptions,
) -> Result<(), String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "wav" => export_wav(path, channels, sample_rate, metadata, options),
        "mp3" => export_mp3(path, channels, sample_rate, metadata, options),
        "flac" => export_flac(path, channels, sample_rate, metadata, options),
        "ogg" | "oga" => export_ogg_vorbis(path, channels, sample_rate, metadata, options),
        "aiff" | "aif" => export_aiff(path, channels, sample_rate, metadata, options),
        "" => Err(format!(
            "Cannot tell the export format from {} (no extension); use .wav, .mp3, .flac, .ogg or .aiff",
            path.display()
        )),
        other => Err(format!(
            "Unsupported export format .{other}; use .wav, .mp3, .flac, .ogg or .aiff"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::load_audio_file;

    fn sine_stereo(frames: usize, sample_rate: u32) -> Vec<Vec<f32>> {
        let left: Vec<f32> = (0..frames)
            .map(|i| {
                0.5 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / sample_rate as f32).sin()
            })
            .collect();
        let right: Vec<f32> = left.iter().map(|s| s * 0.5).collect();
        vec![left, right]
    }

    fn sample_metadata() -> Metadata {
        Metadata {
            title: Some("Sine Test".to_string()),
            artist: Some("ruAudacity".to_string()),
            album: Some("Unit Tests".to_string()),
            track_number: Some(3),
            year: Some(2026),
            genre: Some("Electronic".to_string()),
            comments: Some("generated".to_string()),
        }
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("ruaudacity-encode-{}-{name}", std::process::id()))
    }

    fn peak(channels: &[Vec<f32>]) -> f32 {
        channels
            .iter()
            .flatten()
            .fold(0.0f32, |m, s| m.max(s.abs()))
    }

    #[test]
    fn encode_mp3_magic_id3_and_redecode() {
        let sr = 44_100;
        let channels = sine_stereo(sr as usize / 2, sr);
        let path = temp_path("sine.mp3");
        export_mp3(
            &path,
            &channels,
            sr,
            &sample_metadata(),
            &ExportOptions::default(),
        )
        .unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[0..3], b"ID3");
        assert!(String::from_utf8_lossy(&bytes).contains("Sine Test"));
        // First MP3 frame after the tag must start with a frame sync.
        let tag_size = ((bytes[6] as usize) << 21)
            | ((bytes[7] as usize) << 14)
            | ((bytes[8] as usize) << 7)
            | bytes[9] as usize;
        let frame = &bytes[10 + tag_size..];
        assert_eq!(frame[0], 0xff);
        assert_eq!(frame[1] & 0xe0, 0xe0);
        let track = load_audio_file(&path).unwrap();
        assert_eq!(track.sample_rate, sr);
        assert_eq!(track.channel_count(), 2);
        assert!(
            track.frames() > sr as usize / 4,
            "frames {}",
            track.frames()
        );
        assert!(peak(&track.channels) > 0.2);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn encode_flac_magic_metadata_and_redecode() {
        let sr = 44_100;
        let channels = sine_stereo(sr as usize / 4, sr);
        let path = temp_path("sine.flac");
        export_flac(
            &path,
            &channels,
            sr,
            &sample_metadata(),
            &ExportOptions::default(),
        )
        .unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[0..4], b"fLaC");
        // STREAMINFO is not last (a comment block follows), type 0.
        assert_eq!(bytes[4], 0x00);
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("TITLE=Sine Test"));
        assert!(text.contains("ARTIST=ruAudacity"));
        let track = load_audio_file(&path).unwrap();
        assert_eq!(track.sample_rate, sr);
        assert_eq!(track.frames(), channels[0].len());
        for (a, b) in channels[0].iter().zip(track.channels[0].iter()) {
            assert!((a - b).abs() < 0.001, "{a} vs {b}");
        }
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn encode_ogg_vorbis_magic_metadata_and_redecode() {
        let sr = 44_100;
        let channels = sine_stereo(sr as usize / 2, sr);
        let path = temp_path("sine.ogg");
        export_ogg_vorbis(
            &path,
            &channels,
            sr,
            &sample_metadata(),
            &ExportOptions::default(),
        )
        .unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[0..4], b"OggS");
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("vorbis"));
        assert!(text.contains("TITLE=Sine Test"));
        let track = load_audio_file(&path).unwrap();
        assert_eq!(track.sample_rate, sr);
        assert_eq!(track.channel_count(), 2);
        let frames = track.frames() as i64;
        let expected = channels[0].len() as i64;
        assert!(
            (frames - expected).abs() <= 4096,
            "frames {frames} vs {expected}"
        );
        assert!(peak(&track.channels) > 0.2);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn encode_aiff_round_trip() {
        let sr = 48_000;
        let channels = sine_stereo(4_800, sr);
        let path = temp_path("sine.aiff");
        export_aiff(
            &path,
            &channels,
            sr,
            &sample_metadata(),
            &ExportOptions::default(),
        )
        .unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[0..4], b"FORM");
        assert_eq!(&bytes[8..12], b"AIFF");
        let (decoded, rate) = import_aiff(&path).unwrap();
        assert_eq!(rate, sr);
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].len(), channels[0].len());
        for ch in 0..2 {
            for (a, b) in channels[ch].iter().zip(decoded[ch].iter()) {
                assert!((a - b).abs() <= 1.0 / 32_767.0, "{a} vs {b}");
            }
        }
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn encode_aiff_import_24bit_and_float() {
        // Hand-build AIFC files: 24-bit PCM and fl32 float, mono.
        fn build(compression: &[u8; 4], bits: i16, data: &[u8], frames: u32) -> Vec<u8> {
            let mut comm = Vec::new();
            comm.extend_from_slice(&1i16.to_be_bytes());
            comm.extend_from_slice(&frames.to_be_bytes());
            comm.extend_from_slice(&bits.to_be_bytes());
            write_extended_rate(&mut comm, 44_100);
            comm.extend_from_slice(compression);
            comm.extend_from_slice(&[0]); // empty Pascal-string name
            if comm.len() % 2 == 1 {
                comm.push(0);
            }
            let mut ssnd = Vec::new();
            ssnd.extend_from_slice(&0u32.to_be_bytes());
            ssnd.extend_from_slice(&0u32.to_be_bytes());
            ssnd.extend_from_slice(data);
            let form_len = 4 + 8 + comm.len() + 8 + ssnd.len() + (ssnd.len() % 2);
            let mut out = Vec::new();
            out.extend_from_slice(b"FORM");
            out.extend_from_slice(&(form_len as u32).to_be_bytes());
            out.extend_from_slice(b"AIFC");
            out.extend_from_slice(b"COMM");
            out.extend_from_slice(&(comm.len() as u32).to_be_bytes());
            out.extend_from_slice(&comm);
            out.extend_from_slice(b"SSND");
            out.extend_from_slice(&(ssnd.len() as u32).to_be_bytes());
            out.extend_from_slice(&ssnd);
            if ssnd.len() % 2 == 1 {
                out.push(0);
            }
            out
        }

        let mut pcm24 = Vec::new();
        for v in [0i32, 4_194_304, -4_194_304, 8_388_607] {
            pcm24.extend_from_slice(&v.to_be_bytes()[1..4]);
        }
        let (channels, rate) = decode_aiff_bytes(&build(b"NONE", 24, &pcm24, 4)).unwrap();
        assert_eq!(rate, 44_100);
        assert!((channels[0][1] - 0.5).abs() < 1e-6);
        assert!((channels[0][2] + 0.5).abs() < 1e-6);
        assert!(channels[0][3] > 0.999);

        let mut float_data = Vec::new();
        for v in [0.0f32, 0.25, -0.75] {
            float_data.extend_from_slice(&v.to_be_bytes());
        }
        let (channels, _) = decode_aiff_bytes(&build(b"fl32", 32, &float_data, 3)).unwrap();
        assert_eq!(channels[0], vec![0.0, 0.25, -0.75]);

        // Garbage and unsupported compression are honest errors.
        assert!(decode_aiff_bytes(b"not aiff at all").is_err());
        assert!(decode_aiff_bytes(&build(b"ulaw", 8, &[0xff; 4], 4)).is_err());
    }

    #[test]
    fn encode_export_audio_dispatch_and_errors() {
        let sr = 44_100;
        let channels = sine_stereo(4_410, sr);
        let meta = sample_metadata();
        let options = ExportOptions::default();
        for name in [
            "dispatch.wav",
            "dispatch.flac",
            "dispatch.aif",
            "dispatch.oga",
        ] {
            let path = temp_path(name);
            export_audio(&path, &channels, sr, &meta, &options).unwrap();
            assert!(std::fs::metadata(&path).unwrap().len() > 0);
            std::fs::remove_file(&path).ok();
        }
        let bad = temp_path("dispatch.m4a");
        let err = export_audio(&bad, &channels, sr, &meta, &options).unwrap_err();
        assert!(err.contains("Unsupported export format"), "{err}");
        // Empty input is rejected by every exporter.
        assert!(encode_mp3_bytes(&[vec![]], sr, &meta, &options).is_err());
        assert!(encode_flac_bytes(&[], sr, &meta, &options).is_err());
        assert!(
            encode_ogg_vorbis_bytes(&[vec![0.0], vec![0.0], vec![0.0]], sr, &meta, &options)
                .is_err()
        );
    }
}
