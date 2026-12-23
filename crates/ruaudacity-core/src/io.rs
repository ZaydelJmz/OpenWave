use std::fs::File;
use std::path::Path;

use symphonia::core::audio::{AudioBufferRef, Signal};
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use crate::model::Track;

#[derive(Clone, Debug)]
pub struct AudioFileInfo {
    pub path: String,
    pub sample_rate: u32,
    pub channels: usize,
    pub frames: usize,
    pub duration_sec: f64,
    pub peak: f32,
    pub rms: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavBitDepth {
    Int16,
    Int24,
    Float32,
}

impl WavBitDepth {
    pub fn label(&self) -> &'static str {
        match self {
            WavBitDepth::Int16 => "16-bit PCM",
            WavBitDepth::Int24 => "24-bit PCM",
            WavBitDepth::Float32 => "32-bit float",
        }
    }
}

fn append_buffer(channels: &mut Vec<Vec<f32>>, buffer: &AudioBufferRef<'_>) {
    let spec = buffer.spec();
    let n_channels = spec.channels.count();
    if channels.is_empty() {
        *channels = vec![Vec::new(); n_channels];
    }
    macro_rules! push_typed {
        ($buf:expr, $conv:expr) => {{
            let buf = $buf;
            for ch in 0..n_channels.min(channels.len()) {
                let plane = buf.chan(ch);
                channels[ch].extend(plane.iter().map($conv));
            }
        }};
    }
    match buffer {
        AudioBufferRef::U8(buf) => push_typed!(buf, |s: &u8| (*s as f32 - 128.0) / 128.0),
        AudioBufferRef::U16(buf) => push_typed!(buf, |s: &u16| (*s as f32 - 32768.0) / 32768.0),
        AudioBufferRef::U24(buf) => {
            push_typed!(buf, |s: &symphonia::core::sample::u24| {
                (s.inner() as f32 - 8_388_608.0) / 8_388_608.0
            })
        }
        AudioBufferRef::U32(buf) => {
            push_typed!(buf, |s: &u32| (*s as f64 - 2_147_483_648.0) as f32
                / 2_147_483_648.0)
        }
        AudioBufferRef::S8(buf) => push_typed!(buf, |s: &i8| *s as f32 / 128.0),
        AudioBufferRef::S16(buf) => push_typed!(buf, |s: &i16| *s as f32 / 32768.0),
        AudioBufferRef::S24(buf) => {
            push_typed!(buf, |s: &symphonia::core::sample::i24| {
                s.inner() as f32 / 8_388_608.0
            })
        }
        AudioBufferRef::S32(buf) => push_typed!(buf, |s: &i32| *s as f32 / 2_147_483_648.0),
        AudioBufferRef::F32(buf) => push_typed!(buf, |s: &f32| *s),
        AudioBufferRef::F64(buf) => push_typed!(buf, |s: &f64| *s as f32),
    }
}

/// Decode WAV, MP3, FLAC, or OGG Vorbis into a track.
pub fn load_audio_file(path: &Path) -> Result<Track, String> {
    let file = File::open(path).map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    let mut format = probed.format;
    let track = format
        .default_track()
        .ok_or_else(|| "No audio track found in file".to_string())?
        .clone();
    let sample_rate = track
        .codec_params
        .sample_rate
        .ok_or_else(|| "File does not report a sample rate".to_string())?;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| format!("Unsupported codec: {e}"))?;
    let mut channels: Vec<Vec<f32>> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(symphonia::core::errors::Error::IoError(_)) => break,
            Err(symphonia::core::errors::Error::ResetRequired) => continue,
            Err(e) => return Err(format!("Decode error: {e}")),
        };
        if packet.track_id() != track.id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(buffer) => append_buffer(&mut channels, &buffer),
            Err(symphonia::core::errors::Error::DecodeError(_)) => continue,
            Err(e) => return Err(format!("Decode error: {e}")),
        }
    }
    if channels.is_empty() || channels.iter().all(|c| c.is_empty()) {
        return Err("File contained no audio samples".to_string());
    }
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Imported audio")
        .to_string();
    Ok(Track::new(0, name, channels, sample_rate))
}

pub fn audio_file_info(path: &Path) -> Result<AudioFileInfo, String> {
    let track = load_audio_file(path)?;
    let flat: Vec<f32> = track.channels.iter().flatten().copied().collect();
    Ok(AudioFileInfo {
        path: path.display().to_string(),
        sample_rate: track.sample_rate,
        channels: track.channel_count(),
        frames: track.frames(),
        duration_sec: track.duration_sec(),
        peak: crate::dsp::peak(&flat),
        rms: crate::dsp::rms(&flat),
    })
}

/// Write interleaved samples to a WAV file.
pub fn write_wav(
    path: &Path,
    interleaved: &[f32],
    channels: u16,
    sample_rate: u32,
    depth: WavBitDepth,
) -> Result<(), String> {
    let spec = hound::WavSpec {
        channels,
        sample_rate,
        bits_per_sample: match depth {
            WavBitDepth::Int16 => 16,
            WavBitDepth::Int24 => 24,
            WavBitDepth::Float32 => 32,
        },
        sample_format: match depth {
            WavBitDepth::Float32 => hound::SampleFormat::Float,
            _ => hound::SampleFormat::Int,
        },
    };
    let mut writer = hound::WavWriter::create(path, spec)
        .map_err(|e| format!("Cannot create {}: {e}", path.display()))?;
    for &s in interleaved {
        let clamped = s.clamp(-1.0, 1.0);
        let result = match depth {
            WavBitDepth::Int16 => writer.write_sample((clamped * 32_767.0) as i16),
            WavBitDepth::Int24 => writer.write_sample((clamped * 8_388_607.0) as i32),
            WavBitDepth::Float32 => writer.write_sample(s),
        };
        result.map_err(|e| format!("Write failed: {e}"))?;
    }
    writer
        .finalize()
        .map_err(|e| format!("Cannot finish {}: {e}", path.display()))
}

/// Write deinterleaved channels to a WAV file.
pub fn write_wav_channels(
    path: &Path,
    channels_data: &[Vec<f32>],
    sample_rate: u32,
    depth: WavBitDepth,
) -> Result<(), String> {
    let frames = channels_data.iter().map(|c| c.len()).max().unwrap_or(0);
    let mut interleaved = Vec::with_capacity(frames * channels_data.len().max(1));
    for i in 0..frames {
        for ch in channels_data {
            interleaved.push(ch.get(i).copied().unwrap_or(0.0));
        }
    }
    write_wav(
        path,
        &interleaved,
        channels_data.len().max(1) as u16,
        sample_rate,
        depth,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("ruaudacity-test-{}-{name}", std::process::id()))
    }

    #[test]
    fn wav_write_read_round_trip_all_depths() {
        let sr = 44_100;
        let left: Vec<f32> = (0..sr / 10)
            .map(|i| 0.5 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / sr as f32).sin())
            .collect();
        let right: Vec<f32> = left.iter().map(|s| s * 0.5).collect();
        for depth in [WavBitDepth::Int16, WavBitDepth::Int24, WavBitDepth::Float32] {
            let path = temp_path(&format!("roundtrip-{depth:?}.wav"));
            write_wav_channels(&path, &[left.clone(), right.clone()], sr, depth).unwrap();
            let track = load_audio_file(&path).unwrap();
            assert_eq!(track.sample_rate, sr);
            assert_eq!(track.channel_count(), 2);
            assert_eq!(track.frames(), left.len());
            let tolerance = match depth {
                WavBitDepth::Int16 => 0.001,
                WavBitDepth::Int24 => 0.0001,
                WavBitDepth::Float32 => 1e-6,
            };
            for (a, b) in left.iter().zip(track.channels[0].iter()) {
                assert!((a - b).abs() <= tolerance, "{depth:?}: {a} vs {b}");
            }
            let info = audio_file_info(&path).unwrap();
            assert!((info.duration_sec - 0.1).abs() < 0.01);
            std::fs::remove_file(&path).ok();
        }
    }
}
