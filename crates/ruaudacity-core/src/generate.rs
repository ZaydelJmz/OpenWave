#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waveform {
    Sine,
    Square,
    Sawtooth,
    Triangle,
}

pub fn tone(
    waveform: Waveform,
    freq_hz: f32,
    sample_rate: u32,
    duration_sec: f64,
    amplitude: f32,
) -> Vec<f32> {
    let frames = (duration_sec.max(0.0) * sample_rate as f64).round() as usize;
    (0..frames)
        .map(|i| {
            let phase = (i as f64 * freq_hz as f64 / sample_rate as f64).fract() as f32;
            let v = match waveform {
                Waveform::Sine => (2.0 * std::f32::consts::PI * phase).sin(),
                Waveform::Square => {
                    if phase < 0.5 {
                        1.0
                    } else {
                        -1.0
                    }
                }
                Waveform::Sawtooth => 2.0 * phase - 1.0,
                Waveform::Triangle => {
                    if phase < 0.5 {
                        4.0 * phase - 1.0
                    } else {
                        3.0 - 4.0 * phase
                    }
                }
            };
            v * amplitude
        })
        .collect()
}

/// Deterministic white noise from a small xorshift generator, so tests and
/// demo renders are reproducible.
pub fn white_noise(sample_rate: u32, duration_sec: f64, amplitude: f32, seed: u64) -> Vec<f32> {
    let frames = (duration_sec.max(0.0) * sample_rate as f64).round() as usize;
    let mut state = if seed == 0 {
        0x9E37_79B9_7F4A_7C15
    } else {
        seed
    };
    (0..frames)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let v = (state >> 40) as f32 / (1u64 << 24) as f32;
            (v * 2.0 - 1.0) * amplitude
        })
        .collect()
}

pub fn silence(sample_rate: u32, duration_sec: f64) -> Vec<f32> {
    vec![0.0; (duration_sec.max(0.0) * sample_rate as f64).round() as usize]
}

/// Linear frequency sweep from `start_hz` to `end_hz`.
pub fn chirp(
    start_hz: f32,
    end_hz: f32,
    sample_rate: u32,
    duration_sec: f64,
    amplitude: f32,
) -> Vec<f32> {
    let frames = (duration_sec.max(0.0) * sample_rate as f64).round() as usize;
    let mut phase = 0.0f64;
    (0..frames)
        .map(|i| {
            let t = if frames > 1 {
                i as f64 / (frames - 1) as f64
            } else {
                0.0
            };
            let freq = start_hz as f64 + (end_hz as f64 - start_hz as f64) * t;
            phase += freq / sample_rate as f64;
            (2.0 * std::f64::consts::PI * phase).sin() as f32 * amplitude
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::{peak, rms};

    #[test]
    fn tone_length_and_peak() {
        let s = tone(Waveform::Sine, 440.0, 44_100, 1.0, 0.8);
        assert_eq!(s.len(), 44_100);
        assert!((peak(&s) - 0.8).abs() < 0.01);
        let sq = tone(Waveform::Square, 100.0, 44_100, 0.1, 0.5);
        assert!((rms(&sq) - 0.5).abs() < 0.01);
    }

    #[test]
    fn noise_is_deterministic() {
        let a = white_noise(44_100, 0.1, 0.5, 42);
        let b = white_noise(44_100, 0.1, 0.5, 42);
        assert_eq!(a, b);
        assert!(peak(&a) <= 0.5);
        assert!(rms(&a) > 0.1);
    }

    #[test]
    fn chirp_and_silence() {
        assert_eq!(silence(48_000, 0.5).len(), 24_000);
        let c = chirp(100.0, 1_000.0, 44_100, 1.0, 0.7);
        assert_eq!(c.len(), 44_100);
        assert!((peak(&c) - 0.7).abs() < 0.01);
    }
}
