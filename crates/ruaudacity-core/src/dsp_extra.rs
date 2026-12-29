//! Additional effects matching the Audacity built-in effect inventory.
//! Independent implementations, basic quality where noted.

use crate::dsp::{db_to_gain, gain_to_db, peak, rms, Biquad};

pub fn bass_and_treble(samples: &mut [f32], sample_rate: u32, bass_db: f32, treble_db: f32) {
    let mut bass = Biquad::low_shelf(sample_rate, 250.0, bass_db);
    let mut treble = Biquad::high_shelf(sample_rate, 4_000.0, treble_db);
    for s in samples.iter_mut() {
        *s = treble.process(bass.process(*s));
    }
}

/// Loudness normalization approximated with RMS level in dBFS. This is not
/// a certified EBU R128 LUFS measurement, it targets a consistent RMS level
/// and then applies a peak ceiling.
pub fn loudness_normalize(samples: &mut [f32], target_db: f32) {
    let level = rms(samples);
    if level <= 0.0 {
        return;
    }
    let gain = db_to_gain(target_db - gain_to_db(level));
    for s in samples.iter_mut() {
        *s *= gain;
    }
    let p = peak(samples);
    if p > 0.99 {
        let ceiling = 0.99 / p;
        for s in samples.iter_mut() {
            *s *= ceiling;
        }
    }
}

/// Shorten silent regions longer than `max_silence_sec` down to that length.
/// Silence is anything below `threshold_db`. Returns new samples.
pub fn truncate_silence(
    samples: &[f32],
    sample_rate: u32,
    threshold_db: f32,
    max_silence_sec: f64,
) -> Vec<f32> {
    let threshold = db_to_gain(threshold_db);
    let max_silence = (max_silence_sec * sample_rate as f64) as usize;
    let mut out = Vec::with_capacity(samples.len());
    let mut silent_run = 0usize;
    for &s in samples {
        if s.abs() < threshold {
            silent_run += 1;
            if silent_run <= max_silence {
                out.push(s);
            }
        } else {
            silent_run = 0;
            out.push(s);
        }
    }
    out
}

/// Simple click removal: median-style repair of isolated spikes that jump
/// far from both neighbors.
pub fn click_removal(samples: &mut [f32], threshold: f32) {
    if samples.len() < 3 {
        return;
    }
    let original = samples.to_vec();
    for i in 1..samples.len() - 1 {
        let expected = (original[i - 1] + original[i + 1]) * 0.5;
        if (original[i] - expected).abs() > threshold {
            samples[i] = expected;
        }
    }
}

/// Simple clip fix: pull clipped plateaus down and round them with a
/// parabolic interpolation between the unclipped edges.
pub fn clip_fix(samples: &mut [f32], threshold: f32) {
    let n = samples.len();
    let mut i = 0;
    while i < n {
        if samples[i].abs() >= threshold {
            let start = i;
            while i < n && samples[i].abs() >= threshold {
                i += 1;
            }
            let end = i;
            let left = if start > 0 { samples[start - 1] } else { 0.0 };
            let right = if end < n { samples[end] } else { 0.0 };
            let sign = if samples[start] >= 0.0 { 1.0 } else { -1.0 };
            let peak_target = sign * (threshold * 1.05).min(0.99);
            let len = (end - start).max(1) as f32;
            for (j, s) in samples[start..end].iter_mut().enumerate() {
                let t = (j as f32 + 1.0) / (len + 1.0);
                let parabola = 1.0 - (2.0 * t - 1.0).powi(2);
                let base = left + (right - left) * t;
                *s = base + (peak_target - base) * parabola;
            }
        } else {
            i += 1;
        }
    }
}

pub fn distortion(samples: &mut [f32], drive_db: f32, mix: f32) {
    let drive = db_to_gain(drive_db).max(1.0);
    for s in samples.iter_mut() {
        let wet = (*s * drive).tanh() / drive.tanh().max(0.001);
        *s = *s * (1.0 - mix) + wet.clamp(-1.0, 1.0) * mix;
    }
}

pub fn phaser(samples: &mut [f32], sample_rate: u32, rate_hz: f32, depth: f32, feedback: f32) {
    // Four first-order allpass stages with an LFO swept coefficient.
    let mut stages = [(0.0f32, 0.0f32); 4];
    let mut feedback_sample = 0.0f32;
    for (i, s) in samples.iter_mut().enumerate() {
        let lfo = (2.0 * std::f32::consts::PI * rate_hz * i as f32 / sample_rate as f32).sin();
        let freq = 800.0 + 600.0 * depth.clamp(0.0, 1.0) * lfo;
        let tan = (std::f32::consts::PI * freq / sample_rate as f32).tan();
        let coeff = (tan - 1.0) / (tan + 1.0);
        let mut x = *s + feedback_sample * feedback.clamp(0.0, 0.9);
        for (x_prev, y_prev) in stages.iter_mut() {
            let y = coeff * x + *x_prev - coeff * *y_prev;
            *x_prev = x;
            *y_prev = y;
            x = y;
        }
        feedback_sample = x;
        *s = (*s + x) * 0.5;
    }
}

pub fn wahwah(samples: &mut [f32], sample_rate: u32, rate_hz: f32, depth: f32) {
    // Swept peaking filter.
    let mut filter;
    let block = 128usize;
    for (block_idx, chunk) in samples.chunks_mut(block).enumerate() {
        let t = block_idx * block;
        let lfo = (2.0 * std::f32::consts::PI * rate_hz * t as f32 / sample_rate as f32).sin();
        let freq = 800.0 + 600.0 * depth.clamp(0.0, 1.0) * lfo;
        filter = Biquad::peaking(sample_rate, freq.max(100.0), 12.0, 2.0);
        for s in chunk.iter_mut() {
            *s = filter.process(*s) * 0.7;
        }
    }
}

/// Simple vocoder: the input envelope in four bands modulates a sawtooth
/// carrier at `carrier_hz`. Robotic and basic, like the classic effect.
pub fn vocoder(samples: &mut [f32], sample_rate: u32, carrier_hz: f32) {
    let bands = [300.0f32, 800.0, 2_000.0, 4_500.0];
    let mut envelopes = vec![0.0f32; bands.len()];
    let mut filters: Vec<Biquad> = bands
        .iter()
        .map(|f| Biquad::peaking(sample_rate, *f, 18.0, 1.5))
        .collect();
    let mut carrier_filters: Vec<Biquad> = bands
        .iter()
        .map(|f| Biquad::peaking(sample_rate, *f, 18.0, 1.5))
        .collect();
    let attack = 0.01f32;
    let release = 0.001f32;
    for (i, s) in samples.iter_mut().enumerate() {
        let phase = (i as f32 * carrier_hz / sample_rate as f32).fract();
        let carrier = 2.0 * phase - 1.0;
        let mut out = 0.0f32;
        for band in 0..bands.len() {
            let analyzed = filters[band].process(*s).abs();
            let coeff = if analyzed > envelopes[band] {
                attack
            } else {
                release
            };
            envelopes[band] += coeff * (analyzed - envelopes[band]);
            out += carrier_filters[band].process(carrier) * envelopes[band] * 2.0;
        }
        *s = out.clamp(-1.0, 1.0);
    }
}

/// Paulstretch style extreme time stretch with randomized granular overlap.
/// Very smeared by design, best at large factors.
pub fn paulstretch(samples: &[f32], factor: f64) -> Vec<f32> {
    if samples.is_empty() || factor <= 1.0 {
        return samples.to_vec();
    }
    let window = 4096usize.min(samples.len().max(1));
    let hop_out = window / 4;
    let out_len = (samples.len() as f64 * factor) as usize;
    let mut out = vec![0.0f32; out_len + window];
    let mut norm = vec![0.0f32; out_len + window];
    let hann: Vec<f32> = (0..window)
        .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / window as f32).cos())
        .collect();
    let mut state = 0x1234_5678_9ABC_DEF0u64;
    let mut next_rand = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 40) as f64 / (1u64 << 24) as f64
    };
    let mut out_pos = 0usize;
    while out_pos < out_len {
        let progress = out_pos as f64 / out_len.max(1) as f64;
        let center = progress * samples.len() as f64;
        let jitter = (next_rand() - 0.5) * window as f64;
        let src =
            (center + jitter).clamp(0.0, samples.len().saturating_sub(window) as f64) as usize;
        for i in 0..window {
            if src + i < samples.len() && out_pos + i < out.len() {
                out[out_pos + i] += samples[src + i] * hann[i];
                norm[out_pos + i] += hann[i];
            }
        }
        out_pos += hop_out;
    }
    for i in 0..out.len() {
        if norm[i] > 1e-6 {
            out[i] /= norm[i];
        }
    }
    out.truncate(out_len);
    out
}

/// Duck `samples` whenever the control signal is loud.
pub fn auto_duck(
    samples: &mut [f32],
    control: &[f32],
    sample_rate: u32,
    threshold_db: f32,
    duck_db: f32,
) {
    let threshold = db_to_gain(threshold_db);
    let duck_gain = db_to_gain(-duck_db.abs());
    let attack = (-1.0 / (0.01 * sample_rate as f32)).exp();
    let release = (-1.0 / (0.3 * sample_rate as f32)).exp();
    let mut env = 0.0f32;
    let mut gain = 1.0f32;
    for (i, s) in samples.iter_mut().enumerate() {
        let level = control.get(i).copied().unwrap_or(0.0).abs();
        let coeff = if level > env { attack } else { release };
        env = coeff * env + (1.0 - coeff) * level;
        let target = if env >= threshold { duck_gain } else { 1.0 };
        let g_coeff = if target < gain { attack } else { release };
        gain = g_coeff * gain + (1.0 - g_coeff) * target;
        *s *= gain;
    }
}

pub fn tremolo(samples: &mut [f32], sample_rate: u32, rate_hz: f32, depth: f32) {
    for (i, s) in samples.iter_mut().enumerate() {
        let lfo = 0.5
            + 0.5 * (2.0 * std::f32::consts::PI * rate_hz * i as f32 / sample_rate as f32).sin();
        *s *= 1.0 - depth.clamp(0.0, 1.0) * lfo;
    }
}

pub fn high_pass(samples: &mut [f32], sample_rate: u32, freq: f32) {
    let mut filter = Biquad::low_shelf(sample_rate, freq, -24.0);
    filter.process_block(samples);
}

pub fn low_pass(samples: &mut [f32], sample_rate: u32, freq: f32) {
    let mut filter = Biquad::high_shelf(sample_rate, freq, -24.0);
    filter.process_block(samples);
}

pub fn notch(samples: &mut [f32], sample_rate: u32, freq: f32) {
    let mut filter = Biquad::peaking(sample_rate, freq, -24.0, 30.0);
    filter.process_block(samples);
}

/// DTMF tone sequence. Digits 0-9, *, #, A-D.
pub fn dtmf(
    sequence: &str,
    sample_rate: u32,
    tone_sec: f64,
    pause_sec: f64,
    amplitude: f32,
) -> Vec<f32> {
    let rows = [697.0f32, 770.0, 852.0, 941.0];
    let cols = [1209.0f32, 1336.0, 1477.0, 1633.0];
    let key = |c: char| -> Option<(usize, usize)> {
        match c {
            '1' => Some((0, 0)),
            '2' => Some((0, 1)),
            '3' => Some((0, 2)),
            'A' | 'a' => Some((0, 3)),
            '4' => Some((1, 0)),
            '5' => Some((1, 1)),
            '6' => Some((1, 2)),
            'B' | 'b' => Some((1, 3)),
            '7' => Some((2, 0)),
            '8' => Some((2, 1)),
            '9' => Some((2, 2)),
            'C' | 'c' => Some((2, 3)),
            '*' => Some((3, 0)),
            '0' => Some((3, 1)),
            '#' => Some((3, 2)),
            'D' | 'd' => Some((3, 3)),
            _ => None,
        }
    };
    let mut out = Vec::new();
    for c in sequence.chars() {
        let Some((row, col)) = key(c) else { continue };
        let frames = (tone_sec * sample_rate as f64) as usize;
        for i in 0..frames {
            let t = i as f32 / sample_rate as f32;
            let v = (2.0 * std::f32::consts::PI * rows[row] * t).sin()
                + (2.0 * std::f32::consts::PI * cols[col] * t).sin();
            out.push(v * 0.5 * amplitude);
        }
        out.extend(std::iter::repeat_n(
            0.0,
            (pause_sec * sample_rate as f64) as usize,
        ));
    }
    out
}

/// Rhythm track: metronome clicks, accent on the first beat of each bar.
pub fn rhythm_track(
    sample_rate: u32,
    bpm: f64,
    beats_per_bar: usize,
    bars: usize,
    amplitude: f32,
) -> Vec<f32> {
    let beat_sec = 60.0 / bpm.max(1.0);
    let total = (beat_sec * beats_per_bar as f64 * bars as f64 * sample_rate as f64) as usize;
    let mut out = vec![0.0f32; total];
    let click_frames = (0.03 * sample_rate as f64) as usize;
    for beat in 0..beats_per_bar * bars {
        let start = (beat as f64 * beat_sec * sample_rate as f64) as usize;
        let freq = if beat % beats_per_bar == 0 {
            1500.0
        } else {
            1000.0
        };
        for i in 0..click_frames {
            if start + i < total {
                let t = i as f32 / sample_rate as f32;
                let env = 1.0 - i as f32 / click_frames as f32;
                out[start + i] += (2.0 * std::f32::consts::PI * freq * t).sin() * amplitude * env;
            }
        }
    }
    out
}

/// Find silent regions at least `min_silence_sec` long. Returns
/// (start_sec, end_sec) pairs.
pub fn find_silences(
    samples: &[f32],
    sample_rate: u32,
    threshold_db: f32,
    min_silence_sec: f64,
) -> Vec<(f64, f64)> {
    let threshold = db_to_gain(threshold_db);
    let min_frames = (min_silence_sec * sample_rate as f64) as usize;
    let mut regions = Vec::new();
    let mut start: Option<usize> = None;
    for (i, s) in samples.iter().enumerate() {
        if s.abs() < threshold {
            if start.is_none() {
                start = Some(i);
            }
        } else if let Some(s0) = start.take() {
            if i - s0 >= min_frames {
                regions.push((
                    s0 as f64 / sample_rate as f64,
                    i as f64 / sample_rate as f64,
                ));
            }
        }
    }
    if let Some(s0) = start {
        if samples.len() - s0 >= min_frames {
            regions.push((
                s0 as f64 / sample_rate as f64,
                samples.len() as f64 / sample_rate as f64,
            ));
        }
    }
    regions
}

/// Find sound regions separated by silence. Returns (start_sec, end_sec).
pub fn find_sounds(
    samples: &[f32],
    sample_rate: u32,
    threshold_db: f32,
    min_silence_sec: f64,
) -> Vec<(f64, f64)> {
    let silences = find_silences(samples, sample_rate, threshold_db, min_silence_sec);
    let duration = samples.len() as f64 / sample_rate as f64;
    let mut sounds = Vec::new();
    let mut cursor = 0.0;
    for (start, end) in silences {
        if start > cursor + 0.01 {
            sounds.push((cursor, start));
        }
        cursor = end;
    }
    if duration > cursor + 0.01 {
        sounds.push((cursor, duration));
    }
    sounds
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generate::{silence, tone, Waveform};

    #[test]
    fn bass_treble_and_loudness() {
        let sr = 44_100;
        let mut s = tone(Waveform::Sine, 60.0, sr, 0.5, 0.4);
        let before = rms(&s[10_000..]);
        bass_and_treble(&mut s, sr, 12.0, 0.0);
        assert!(rms(&s[10_000..]) > before * 1.4);
        let mut quiet = tone(Waveform::Sine, 440.0, sr, 0.5, 0.05);
        loudness_normalize(&mut quiet, -16.0);
        assert!((gain_to_db(rms(&quiet)) + 16.0).abs() < 1.5);
        assert!(peak(&quiet) <= 0.99);
    }

    #[test]
    fn truncate_silence_shortens() {
        let sr = 44_100;
        let mut s = tone(Waveform::Sine, 440.0, sr, 0.2, 0.5);
        s.extend(silence(sr, 2.0));
        s.extend(tone(Waveform::Sine, 440.0, sr, 0.2, 0.5));
        let out = truncate_silence(&s, sr, -40.0, 0.5);
        assert!(out.len() < s.len());
        assert!(out.len() > sr as usize / 2);
    }

    #[test]
    fn click_removal_and_clip_fix() {
        let mut s = vec![0.1f32; 100];
        s[50] = 1.0;
        click_removal(&mut s, 0.3);
        assert!(s[50] < 0.2);
        let mut clipped = tone(Waveform::Sine, 440.0, 44_100, 0.2, 1.5)
            .iter()
            .map(|x| x.clamp(-1.0, 1.0))
            .collect::<Vec<_>>();
        clip_fix(&mut clipped, 0.99);
        assert!(peak(&clipped) <= 0.99);
    }

    #[test]
    fn distortion_phaser_wah_vocoder_tremolo() {
        let sr = 44_100;
        let base = tone(Waveform::Sine, 440.0, sr, 0.5, 0.8);
        let mut s = base.clone();
        distortion(&mut s, 20.0, 1.0);
        assert!(peak(&s) <= 1.0);
        assert!(rms(&s) > rms(&base) * 0.8);
        let mut s = base.clone();
        phaser(&mut s, sr, 0.5, 0.8, 0.5);
        assert!(rms(&s) > 0.05);
        let mut s = base.clone();
        wahwah(&mut s, sr, 1.0, 0.8);
        assert!(rms(&s) > 0.01);
        let mut s = base.clone();
        vocoder(&mut s, sr, 110.0);
        assert!(peak(&s) <= 1.0);
        let mut s = base.clone();
        tremolo(&mut s, sr, 5.0, 1.0);
        assert!(rms(&s) < rms(&base));
    }

    #[test]
    fn paulstretch_and_auto_duck() {
        let sr = 44_100;
        let s = tone(Waveform::Sine, 440.0, sr, 0.5, 0.5);
        let stretched = paulstretch(&s, 4.0);
        assert_eq!(stretched.len(), s.len() * 4);
        assert!(rms(&stretched) > 0.01);
        let mut music = vec![0.8f32; sr as usize];
        let control = vec![0.9f32; sr as usize];
        auto_duck(&mut music, &control, sr, -20.0, 12.0);
        assert!(music[sr as usize - 1] < 0.4);
    }

    #[test]
    fn dtmf_rhythm_and_finders() {
        let sr = 44_100;
        let tones = dtmf("123", sr, 0.1, 0.05, 0.8);
        assert_eq!(tones.len(), (0.45 * sr as f64) as usize);
        assert!(peak(&tones) > 0.3);
        let rhythm = rhythm_track(sr, 120.0, 4, 2, 0.8);
        assert_eq!(rhythm.len(), 4 * sr as usize);
        assert!(peak(&rhythm) > 0.3);
        let mut s = tone(Waveform::Sine, 440.0, sr, 0.5, 0.5);
        s.extend(silence(sr, 1.0));
        s.extend(tone(Waveform::Sine, 440.0, sr, 0.5, 0.5));
        let silences = find_silences(&s, sr, -40.0, 0.5);
        assert_eq!(silences.len(), 1);
        let sounds = find_sounds(&s, sr, -40.0, 0.5);
        assert_eq!(sounds.len(), 2);
    }
}
