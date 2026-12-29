//! One-click audio cleanup presets (`Quick Fix`) and offline neural voice
//! denoising powered by `nnnoiseless` (pure-Rust RNNoise).

use nnnoiseless::DenoiseState;

use crate::dsp::{self, CompressorParams};
use crate::effects::{apply_effect, Effect};
use crate::model::{FrameRange, Track};
use crate::spectral::{self, NoiseProfile, NoiseReductionParams};

const RNNOISE_SR: u32 = 48_000;
const SCALE: f32 = 32_768.0;

/// Run offline RNNoise neural denoising on one mono channel.
///
/// - `strength`: `0.0` (dry / untouched) to `1.0` (100% denoised).
/// - Automatically resamples to/from 48 kHz when needed.
/// - Drops RNNoise's initial fade-in frame and pads the tail so output
///   length and timing match `samples` for clean dry/wet mixing.
pub fn ai_denoise_channel(samples: &[f32], sample_rate: u32, strength: f32) -> Vec<f32> {
    let wet = strength.clamp(0.0, 1.0);
    if samples.is_empty() || wet <= 0.0 {
        return samples.to_vec();
    }
    let orig_len = samples.len();
    let needs_resample = sample_rate > 0 && sample_rate != RNNOISE_SR;
    let work: Vec<f32> = if needs_resample {
        dsp::resample(samples, RNNOISE_SR as f64 / sample_rate as f64)
    } else {
        samples.to_vec()
    };

    let frame_size = DenoiseState::FRAME_SIZE;
    let mut state = DenoiseState::new();
    let mut in_buf = vec![0.0f32; frame_size];
    let mut out_buf = vec![0.0f32; frame_size];

    let total_frames = work.len().div_ceil(frame_size);
    // Warm up RNNoise on the first frames (without emitting them) so the
    // very beginning of a recording does not leak an un-suppressed hiss burst.
    let warmup_frames = total_frames.min(4);
    for frame_idx in 0..warmup_frames {
        let start = frame_idx * frame_size;
        for i in 0..frame_size {
            let s = work.get(start + i).copied().unwrap_or(0.0);
            in_buf[i] = (s * SCALE).clamp(-32_768.0, 32_767.0);
        }
        state.process_frame(&mut out_buf, &in_buf);
    }
    // Feed one extra trailing frame so we can discard RNNoise's first
    // fade-in frame while keeping exact alignment with the dry signal.
    let mut denoised = Vec::with_capacity((total_frames + 1) * frame_size);
    for frame_idx in 0..=total_frames {
        let start = frame_idx * frame_size;
        for i in 0..frame_size {
            let s = work.get(start + i).copied().unwrap_or(0.0);
            in_buf[i] = (s * SCALE).clamp(-32_768.0, 32_767.0);
        }
        state.process_frame(&mut out_buf, &in_buf);
        if frame_idx > 0 {
            for &y in &out_buf {
                denoised.push((y / SCALE).clamp(-1.0, 1.0));
            }
        }
    }
    denoised.truncate(work.len());

    let mut aligned = if needs_resample {
        let mut back = dsp::resample(&denoised, sample_rate as f64 / RNNOISE_SR as f64);
        back.resize(orig_len, 0.0);
        back
    } else {
        denoised
    };
    aligned.resize(orig_len, 0.0);

    if (wet - 1.0).abs() < 1e-4 {
        return aligned;
    }
    let dry = 1.0 - wet;
    samples
        .iter()
        .zip(aligned.iter())
        .map(|(&x, &y)| x * dry + y * wet)
        .collect()
}

/// Apply offline RNNoise neural denoising to every channel of `channels`.
pub fn ai_denoise_channels(channels: &mut [Vec<f32>], sample_rate: u32, strength: f32) {
    for ch in channels.iter_mut() {
        *ch = ai_denoise_channel(ch, sample_rate, strength);
    }
}

/// Automatically find the quietest non-silent segment (0.25 s window) of
/// a track to build a [`NoiseProfile`] without requiring manual selection.
pub fn auto_noise_profile(channels: &[Vec<f32>], sample_rate: u32) -> Option<NoiseProfile> {
    let total = channels.first().map(|c| c.len()).unwrap_or(0);
    if total < 256 || channels.is_empty() {
        return None;
    }
    let win = ((sample_rate as usize) / 4).clamp(256, total);
    let step = (win / 2).max(128);
    let mut best_range: Option<(usize, usize, f32)> = None;
    let mut fallback_range: Option<(usize, usize, f32)> = None;

    let mut pos = 0usize;
    while pos < total {
        let end = (pos + win).min(total);
        if end - pos < 128 {
            break;
        }
        let mut sum_sq = 0.0f64;
        let mut count = 0usize;
        for ch in channels {
            for &s in &ch[pos..end] {
                sum_sq += (s as f64) * (s as f64);
                count += 1;
            }
        }
        let rms = (sum_sq / count.max(1) as f64).sqrt() as f32;
        if fallback_range.is_none_or(|(_, _, b)| rms < b) {
            fallback_range = Some((pos, end, rms));
        }
        // Ignore pure digital silence (e.g. padded regions).
        if rms > 1e-5 && best_range.is_none_or(|(_, _, b)| rms < b) {
            best_range = Some((pos, end, rms));
        }
        if end == total {
            break;
        }
        pos += step;
    }

    let (s, e, _) = best_range.or(fallback_range)?;
    Some(spectral::estimate_noise_profile(
        channels,
        sample_rate,
        s,
        e,
        2048,
    ))
}

/// Curated one-click audio cleanup / mastering chains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickFixPreset {
    CleanVoiceAI,
    CleanVoiceDsp,
    LevelAndCompensate,
    AutoDenoise,
    RemoveHum60Hz,
    RemoveHum50Hz,
}

impl QuickFixPreset {
    pub const ALL: [QuickFixPreset; 6] = [
        QuickFixPreset::CleanVoiceAI,
        QuickFixPreset::CleanVoiceDsp,
        QuickFixPreset::LevelAndCompensate,
        QuickFixPreset::AutoDenoise,
        QuickFixPreset::RemoveHum60Hz,
        QuickFixPreset::RemoveHum50Hz,
    ];

    pub fn label(self) -> &'static str {
        match self {
            QuickFixPreset::CleanVoiceAI => "Clean Voice (AI - RNNoise)",
            QuickFixPreset::CleanVoiceDsp => "Clean Voice (Classic DSP)",
            QuickFixPreset::LevelAndCompensate => "Level & Compensate Volume",
            QuickFixPreset::AutoDenoise => "Auto Noise Reduction",
            QuickFixPreset::RemoveHum60Hz => "Remove Hum (60 Hz / Americas)",
            QuickFixPreset::RemoveHum50Hz => "Remove Hum (50 Hz / Europe)",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            QuickFixPreset::CleanVoiceAI => {
                "DC offset + 80 Hz HPF + RNNoise AI denoise + gentle compressor + -16 LUFS + -1 dB limiter"
            }
            QuickFixPreset::CleanVoiceDsp => {
                "DC offset + 80 Hz HPF + auto noise reduction + gentle compressor + -16 LUFS + -1 dB limiter"
            }
            QuickFixPreset::LevelAndCompensate => {
                "DC offset + normalize (-3 dB) + compressor + lookahead limiter (-1 dB)"
            }
            QuickFixPreset::AutoDenoise => {
                "Automatically finds the quietest noise floor segment and applies spectral noise reduction"
            }
            QuickFixPreset::RemoveHum60Hz => {
                "Notch filters at 60, 120, 180, and 240 Hz to remove AC ground hum"
            }
            QuickFixPreset::RemoveHum50Hz => {
                "Notch filters at 50, 100, 150, and 200 Hz to remove AC ground hum"
            }
        }
    }
}

/// Apply a [`QuickFixPreset`] to `range` (or whole track when `range` is empty)
/// on `track`. Returns a concise human-readable summary of what ran.
pub fn apply_quick_fix(
    track: &mut Track,
    range: FrameRange,
    preset: QuickFixPreset,
) -> Result<&'static str, String> {
    let total = track.frames();
    if total == 0 || track.channels.is_empty() {
        return Err("Track is empty".to_string());
    }
    let (start, end) = if range.0 >= range.1 {
        (0, total)
    } else {
        (range.0.min(total), range.1.min(total))
    };
    let eff_range = (start, end);
    let sr = track.sample_rate;

    let run_spectral_auto = |track: &mut Track, r: FrameRange| {
        let seg: Vec<Vec<f32>> = track
            .channels
            .iter()
            .map(|c| c[r.0..r.1].to_vec())
            .collect();
        if let Some(profile) = auto_noise_profile(&seg, sr) {
            let mut processed = seg;
            spectral::noise_reduction(
                &mut processed,
                sr,
                &profile,
                NoiseReductionParams {
                    reduction_db: 14.0,
                    sensitivity_db: 6.0,
                    freq_smoothing_bands: 3,
                    fft_size: 2048,
                },
            );
            for (ch, p) in track.channels.iter_mut().zip(processed.iter()) {
                let n = p.len().min(r.1 - r.0);
                ch[r.0..r.0 + n].copy_from_slice(&p[..n]);
            }
        }
    };

    let run_ai_denoise = |track: &mut Track, r: FrameRange, strength: f32| {
        let mut seg: Vec<Vec<f32>> = track
            .channels
            .iter()
            .map(|c| c[r.0..r.1].to_vec())
            .collect();
        ai_denoise_channels(&mut seg, sr, strength);
        for (ch, p) in track.channels.iter_mut().zip(seg.iter()) {
            let n = p.len().min(r.1 - r.0);
            ch[r.0..r.0 + n].copy_from_slice(&p[..n]);
        }
    };

    // Safe loudness normalize using gated K-weighted LUFS so pauses and
    // room noise do not trigger huge gain boosts. Never boosts pure noise
    // (below -50 LUFS) and caps positive gain to `max_boost_db`.
    let safe_lufs_normalize =
        |track: &mut Track, r: FrameRange, target_lufs: f32, max_boost_db: f32| {
            let mut seg: Vec<Vec<f32>> = track
                .channels
                .iter()
                .map(|c| c[r.0..r.1].to_vec())
                .collect();
            let measured = spectral::measure_lufs_integrated(&seg, sr);
            if !measured.is_finite() || measured < -50.0 {
                return;
            }
            let ceiling_db = -1.0f32;
            let peak = seg
                .iter()
                .flat_map(|c| c.iter())
                .fold(0.0f32, |m, s| m.max(s.abs()));
            let mut gain_db = (target_lufs - measured).min(max_boost_db);
            if peak > 0.0 {
                let max_gain_db = ceiling_db - dsp::gain_to_db(peak);
                gain_db = gain_db.min(max_gain_db);
            }
            let gain = dsp::db_to_gain(gain_db);
            for ch in &mut seg {
                for s in ch.iter_mut() {
                    *s *= gain;
                }
            }
            for (ch, p) in track.channels.iter_mut().zip(seg.iter()) {
                let n = p.len().min(r.1 - r.0);
                ch[r.0..r.0 + n].copy_from_slice(&p[..n]);
            }
        };

    let safe_peak_normalize =
        |track: &mut Track, r: FrameRange, target_db: f32, max_boost_db: f32| {
            let peak = track
                .channels
                .iter()
                .flat_map(|c| c[r.0..r.1].iter())
                .fold(0.0f32, |m, s| m.max(s.abs()));
            let peak_db = dsp::gain_to_db(peak.max(1e-9));
            if peak_db < -48.0 {
                return;
            }
            let gain_db = (target_db - peak_db).min(max_boost_db);
            apply_effect(track, r, Effect::Amplify { db: gain_db });
        };

    let voice_comp = CompressorParams {
        threshold_db: -18.0,
        ratio: 2.5,
        attack_ms: 10.0,
        release_ms: 140.0,
        makeup_db: 0.0,
    };

    match preset {
        QuickFixPreset::CleanVoiceAI => {
            apply_effect(track, eff_range, Effect::RemoveDcOffset);
            apply_effect(track, eff_range, Effect::HighPass { freq: 80.0 });
            run_ai_denoise(track, eff_range, 1.0);
            apply_effect(track, eff_range, Effect::Compressor(voice_comp));
            safe_lufs_normalize(track, eff_range, -16.0, 10.0);
            apply_effect(track, eff_range, Effect::Limiter { ceiling_db: -1.0 });
        }
        QuickFixPreset::CleanVoiceDsp => {
            apply_effect(track, eff_range, Effect::RemoveDcOffset);
            apply_effect(track, eff_range, Effect::HighPass { freq: 80.0 });
            run_spectral_auto(track, eff_range);
            apply_effect(track, eff_range, Effect::Compressor(voice_comp));
            safe_lufs_normalize(track, eff_range, -16.0, 10.0);
            apply_effect(track, eff_range, Effect::Limiter { ceiling_db: -1.0 });
        }
        QuickFixPreset::LevelAndCompensate => {
            apply_effect(track, eff_range, Effect::RemoveDcOffset);
            safe_peak_normalize(track, eff_range, -2.0, 10.0);
            apply_effect(track, eff_range, Effect::Compressor(voice_comp));
            apply_effect(track, eff_range, Effect::Limiter { ceiling_db: -1.0 });
        }
        QuickFixPreset::AutoDenoise => {
            run_spectral_auto(track, eff_range);
        }
        QuickFixPreset::RemoveHum60Hz => {
            for f in [60.0f32, 120.0, 180.0, 240.0] {
                if f < sr as f32 * 0.45 {
                    apply_effect(track, eff_range, Effect::Notch { freq: f });
                }
            }
        }
        QuickFixPreset::RemoveHum50Hz => {
            for f in [50.0f32, 100.0, 150.0, 200.0] {
                if f < sr as f32 * 0.45 {
                    apply_effect(track, eff_range, Effect::Notch { freq: f });
                }
            }
        }
    }

    Ok(preset.label())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generate::{tone, white_noise, Waveform};

    #[test]
    fn ai_denoise_preserves_length_and_reduces_noise() {
        let sr = 48_000;
        let noise = white_noise(sr, 1.5, 0.02, 42);
        let out = ai_denoise_channel(&noise, sr, 1.0);
        assert_eq!(out.len(), noise.len());
        // Measure steady-state noise reduction after RNNoise warms up.
        let tail = sr as usize / 2;
        let in_rms = dsp::rms(&noise[tail..]);
        let out_rms = dsp::rms(&out[tail..]);
        assert!(
            out_rms < in_rms * 0.5,
            "expected RNNoise to reduce white noise RMS ({out_rms} vs {in_rms})"
        );
        // Zero strength leaves signal untouched.
        let dry = ai_denoise_channel(&noise, sr, 0.0);
        assert_eq!(dry, noise);
    }

    #[test]
    fn ai_denoise_resamples_44100_cleanly() {
        let sr = 44_100;
        let noise = white_noise(sr, 0.5, 0.05, 7);
        let out = ai_denoise_channel(&noise, sr, 0.85);
        assert_eq!(out.len(), noise.len());
        assert!(out.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn auto_noise_profile_finds_quiet_floor() {
        let sr = 48_000;
        let mut sig = white_noise(sr, 0.5, 0.01, 1);
        sig.extend(tone(Waveform::Sine, 440.0, sr, 0.6, 0.5));
        let profile = auto_noise_profile(&[sig], sr).expect("should find profile");
        assert!(profile.mean_mag.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn all_quick_fix_presets_run_cleanly() {
        let sr = 48_000;
        let mut sig = white_noise(sr, 0.3, 0.01, 9);
        sig.extend(tone(Waveform::Sine, 220.0, sr, 0.3, 0.7));
        for preset in QuickFixPreset::ALL {
            let mut track = Track::new(1, "Voice", vec![sig.clone()], sr);
            apply_quick_fix(&mut track, (0, 0), preset).unwrap();
            assert_eq!(track.frames(), sig.len(), "length changed for {preset:?}");
            assert!(
                track.channels[0].iter().all(|s| s.is_finite()),
                "non-finite sample for {preset:?}"
            );
        }
    }

    #[test]
    fn quick_fix_never_blows_up_quiet_noise_floor() {
        let sr = 44_100;
        let quiet = white_noise(sr, 2.0, 0.003, 11);
        let in_rms = dsp::rms(&quiet);
        for preset in QuickFixPreset::ALL {
            let mut track = Track::new(1, "Quiet", vec![quiet.clone()], sr);
            apply_quick_fix(&mut track, (0, 0), preset).unwrap();
            let out_rms = dsp::rms(&track.channels[0]);
            assert!(
                out_rms <= in_rms * 1.1,
                "{preset:?} boosted pure noise floor ({out_rms} vs {in_rms})"
            );
        }
    }
}
