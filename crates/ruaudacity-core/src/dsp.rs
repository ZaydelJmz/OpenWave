//! Pure Rust DSP primitives and effects. All functions work on one channel
//! of f32 samples in the range -1.0..=1.0 unless noted.

pub fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

pub fn gain_to_db(gain: f32) -> f32 {
    if gain <= 0.0 {
        -120.0
    } else {
        20.0 * gain.log10()
    }
}

pub fn amplify(samples: &mut [f32], db: f32) {
    let g = db_to_gain(db);
    for s in samples.iter_mut() {
        *s *= g;
    }
}

pub fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0f32, |m, s| m.max(s.abs()))
}

pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|s| (*s as f64) * (*s as f64)).sum();
    (sum / samples.len() as f64).sqrt() as f32
}

/// Scale so the peak reaches `target_db`. Returns the gain applied in dB.
pub fn normalize(samples: &mut [f32], target_db: f32) -> f32 {
    let p = peak(samples);
    if p <= 0.0 {
        return 0.0;
    }
    let target = db_to_gain(target_db);
    let g = target / p;
    for s in samples.iter_mut() {
        *s *= g;
    }
    gain_to_db(g)
}

pub fn fade_in(samples: &mut [f32]) {
    let n = samples.len();
    if n == 0 {
        return;
    }
    let denom = (n - 1).max(1) as f32;
    for (i, s) in samples.iter_mut().enumerate() {
        *s *= i as f32 / denom;
    }
}

pub fn fade_out(samples: &mut [f32]) {
    let n = samples.len();
    if n == 0 {
        return;
    }
    let denom = (n - 1).max(1) as f32;
    for (i, s) in samples.iter_mut().enumerate() {
        *s *= 1.0 - i as f32 / denom;
    }
}

pub fn reverse(samples: &mut [f32]) {
    samples.reverse();
}

pub fn invert(samples: &mut [f32]) {
    for s in samples.iter_mut() {
        *s = -*s;
    }
}

pub fn silence(samples: &mut [f32]) {
    for s in samples.iter_mut() {
        *s = 0.0;
    }
}

pub fn remove_dc_offset(samples: &mut [f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mean = samples.iter().sum::<f32>() / samples.len() as f32;
    for s in samples.iter_mut() {
        *s -= mean;
    }
    mean
}

/// Resample by linear interpolation. `ratio` > 1 means longer (slower).
pub fn resample(samples: &[f32], ratio: f64) -> Vec<f32> {
    if samples.is_empty() || ratio <= 0.0 {
        return Vec::new();
    }
    let out_len = ((samples.len() as f64) * ratio).round().max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 / ratio;
        let idx = pos.floor() as usize;
        let frac = (pos - idx as f64) as f32;
        let a = samples[idx.min(samples.len() - 1)];
        let b = samples[(idx + 1).min(samples.len() - 1)];
        out.push(a + (b - a) * frac);
    }
    out
}

/// Change speed by `factor` (2.0 = twice as fast, half the length, pitch up).
pub fn change_speed(samples: &[f32], factor: f64) -> Vec<f32> {
    if factor <= 0.0 {
        return samples.to_vec();
    }
    resample(samples, 1.0 / factor)
}

/// Simple WSOLA time stretch. `ratio` > 1 makes the audio longer without
/// changing pitch. Quality is basic: fine for voice and simple material,
/// expect artifacts on dense mixes.
pub fn time_stretch_wsola(samples: &[f32], ratio: f64) -> Vec<f32> {
    if samples.len() < 2048 || ratio <= 0.0 {
        return resample(samples, ratio);
    }
    let window = 1024usize;
    let synth_hop = 256usize;
    let analysis_hop = (synth_hop as f64 / ratio).max(1.0);
    let out_len = ((samples.len() as f64) * ratio).round() as usize;
    let mut out = vec![0.0f32; out_len + window];
    let mut norm = vec![0.0f32; out_len + window];
    let hann: Vec<f32> = (0..window)
        .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / window as f32).cos())
        .collect();
    let tolerance = 256isize;
    let mut out_pos = 0usize;
    let mut in_pos = 0.0f64;
    while out_pos + window < out.len() && (in_pos as usize) + window < samples.len() {
        // Search near in_pos for the segment that best continues the output.
        let center = in_pos as isize;
        let mut best = center;
        if out_pos > 0 {
            let overlap = window - synth_hop;
            let mut best_err = f32::MAX;
            let mut cand = (center - tolerance).max(0);
            while cand <= center + tolerance {
                let c = cand as usize;
                if c + overlap >= samples.len() {
                    break;
                }
                let mut err = 0.0f32;
                let step = 8;
                let mut i = 0;
                while i < overlap {
                    let expected = out[out_pos + i];
                    let got = samples[c + i] * hann[synth_hop + i];
                    let d = expected - got;
                    err += d * d;
                    i += step;
                }
                if err < best_err {
                    best_err = err;
                    best = cand;
                }
                cand += 4;
            }
        }
        let src = best.max(0) as usize;
        for i in 0..window {
            if src + i < samples.len() {
                out[out_pos + i] += samples[src + i] * hann[i];
                norm[out_pos + i] += hann[i];
            }
        }
        out_pos += synth_hop;
        in_pos += analysis_hop;
    }
    for i in 0..out.len() {
        if norm[i] > 1e-6 {
            out[i] /= norm[i];
        }
    }
    out.truncate(out_len);
    out
}

/// Pitch shift by `semitones`, keeping duration. Implemented as resample
/// plus WSOLA time stretch back to the original length. Basic quality.
pub fn pitch_shift(samples: &[f32], semitones: f64) -> Vec<f32> {
    if samples.is_empty() || semitones == 0.0 {
        return samples.to_vec();
    }
    let factor = 2f64.powf(semitones / 12.0);
    let shifted = resample(samples, 1.0 / factor);
    let mut out = time_stretch_wsola(&shifted, factor);
    out.resize(samples.len(), 0.0);
    out
}

#[derive(Clone, Copy, Debug)]
pub struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl Biquad {
    pub fn low_shelf(sample_rate: u32, freq: f32, gain_db: f32) -> Self {
        Self::shelf(sample_rate, freq, gain_db, true)
    }
    pub fn high_shelf(sample_rate: u32, freq: f32, gain_db: f32) -> Self {
        Self::shelf(sample_rate, freq, gain_db, false)
    }
    fn shelf(sample_rate: u32, freq: f32, gain_db: f32, low: bool) -> Self {
        let a = 10f32.powf(gain_db / 40.0);
        let w = 2.0 * std::f32::consts::PI * freq / sample_rate as f32;
        let (sin_w, cos_w) = w.sin_cos();
        let alpha = sin_w / 2.0 * ((a + 1.0 / a) * (1.0 / 0.9 - 1.0) + 2.0).sqrt();
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
        let (b0, b1, b2, a0, a1, a2) = if low {
            (
                a * ((a + 1.0) - (a - 1.0) * cos_w + two_sqrt_a_alpha),
                2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w),
                a * ((a + 1.0) - (a - 1.0) * cos_w - two_sqrt_a_alpha),
                (a + 1.0) + (a - 1.0) * cos_w + two_sqrt_a_alpha,
                -2.0 * ((a - 1.0) + (a + 1.0) * cos_w),
                (a + 1.0) + (a - 1.0) * cos_w - two_sqrt_a_alpha,
            )
        } else {
            (
                a * ((a + 1.0) + (a - 1.0) * cos_w + two_sqrt_a_alpha),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w),
                a * ((a + 1.0) + (a - 1.0) * cos_w - two_sqrt_a_alpha),
                (a + 1.0) - (a - 1.0) * cos_w + two_sqrt_a_alpha,
                2.0 * ((a - 1.0) - (a + 1.0) * cos_w),
                (a + 1.0) - (a - 1.0) * cos_w - two_sqrt_a_alpha,
            )
        };
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    pub fn peaking(sample_rate: u32, freq: f32, gain_db: f32, q: f32) -> Self {
        let a = 10f32.powf(gain_db / 40.0);
        let w = 2.0 * std::f32::consts::PI * freq / sample_rate as f32;
        let (sin_w, cos_w) = w.sin_cos();
        let alpha = sin_w / (2.0 * q);
        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cos_w;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cos_w;
        let a2 = 1.0 - alpha / a;
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    pub fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }

    pub fn process_block(&mut self, samples: &mut [f32]) {
        for s in samples.iter_mut() {
            *s = self.process(*s);
        }
    }
}

/// 3-band EQ: low shelf 200 Hz, peaking 1 kHz, high shelf 4 kHz.
pub fn eq_3band(samples: &mut [f32], sample_rate: u32, low_db: f32, mid_db: f32, high_db: f32) {
    let mut low = Biquad::low_shelf(sample_rate, 200.0, low_db);
    let mut mid = Biquad::peaking(sample_rate, 1_000.0, mid_db, 0.9);
    let mut high = Biquad::high_shelf(sample_rate, 4_000.0, high_db);
    for s in samples.iter_mut() {
        *s = high.process(mid.process(low.process(*s)));
    }
}

#[derive(Clone, Copy, Debug)]
pub struct CompressorParams {
    pub threshold_db: f32,
    pub ratio: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub makeup_db: f32,
}

impl Default for CompressorParams {
    fn default() -> Self {
        Self {
            threshold_db: -18.0,
            ratio: 4.0,
            attack_ms: 10.0,
            release_ms: 100.0,
            makeup_db: 0.0,
        }
    }
}

pub fn compressor(samples: &mut [f32], sample_rate: u32, p: CompressorParams) {
    let attack = (-1.0 / (p.attack_ms.max(0.1) * 0.001 * sample_rate as f32)).exp();
    let release = (-1.0 / (p.release_ms.max(1.0) * 0.001 * sample_rate as f32)).exp();
    let makeup = db_to_gain(p.makeup_db);
    let mut env = 0.0f32;
    for s in samples.iter_mut() {
        let level = s.abs();
        let coeff = if level > env { attack } else { release };
        env = coeff * env + (1.0 - coeff) * level;
        let env_db = gain_to_db(env.max(1e-9));
        let over = env_db - p.threshold_db;
        let gain_db = if over > 0.0 {
            -over * (1.0 - 1.0 / p.ratio.max(1.0))
        } else {
            0.0
        };
        *s *= db_to_gain(gain_db) * makeup;
    }
}

/// Lookahead-free peak limiter with soft ceiling at `ceiling_db`.
pub fn limiter(samples: &mut [f32], sample_rate: u32, ceiling_db: f32) {
    let ceiling = db_to_gain(ceiling_db);
    let release = (-1.0 / (0.05 * sample_rate as f32)).exp();
    let mut gain = 1.0f32;
    for s in samples.iter_mut() {
        let needed = if s.abs() > ceiling {
            ceiling / s.abs()
        } else {
            1.0
        };
        if needed < gain {
            gain = needed;
        } else {
            gain = release * gain + (1.0 - release) * 1.0;
            gain = gain.min(1.0);
        }
        *s *= gain;
        *s = s.clamp(-ceiling, ceiling);
    }
}

pub fn noise_gate(samples: &mut [f32], sample_rate: u32, threshold_db: f32) {
    let threshold = db_to_gain(threshold_db);
    let attack = (-1.0 / (0.002 * sample_rate as f32)).exp();
    let release = (-1.0 / (0.1 * sample_rate as f32)).exp();
    let mut env = 0.0f32;
    let mut gain = 0.0f32;
    for s in samples.iter_mut() {
        let level = s.abs();
        let coeff = if level > env { attack } else { release };
        env = coeff * env + (1.0 - coeff) * level;
        let target = if env >= threshold { 1.0 } else { 0.0 };
        let g_coeff = if target > gain { attack } else { release };
        gain = g_coeff * gain + (1.0 - g_coeff) * target;
        *s *= gain;
    }
}

pub fn echo(samples: &mut [f32], sample_rate: u32, delay_ms: f32, feedback: f32, mix: f32) {
    let delay = ((delay_ms.max(1.0) * 0.001) * sample_rate as f32) as usize;
    if delay == 0 || samples.is_empty() {
        return;
    }
    let mut buffer = vec![0.0f32; delay];
    let mut idx = 0usize;
    for s in samples.iter_mut() {
        let delayed = buffer[idx];
        let input = *s;
        buffer[idx] = input + delayed * feedback.clamp(0.0, 0.95);
        *s = input * (1.0 - mix) + delayed * mix;
        idx = (idx + 1) % delay;
    }
}

/// Simple Schroeder reverb: 4 parallel comb filters into 2 series allpass.
pub fn reverb(samples: &mut [f32], sample_rate: u32, room_size: f32, mix: f32) {
    if samples.is_empty() {
        return;
    }
    let scale = sample_rate as f32 / 44_100.0;
    let comb_delays = [1557usize, 1617, 1491, 1422];
    let feedback = 0.7 + 0.28 * room_size.clamp(0.0, 1.0);
    let mut combs: Vec<(Vec<f32>, usize, f32)> = comb_delays
        .iter()
        .map(|d| (vec![0.0f32; ((*d as f32 * scale) as usize).max(1)], 0, 0.0))
        .collect();
    let allpass_delays = [225usize, 556];
    let mut allpasses: Vec<(Vec<f32>, usize)> = allpass_delays
        .iter()
        .map(|d| (vec![0.0f32; ((*d as f32 * scale) as usize).max(1)], 0))
        .collect();
    for s in samples.iter_mut() {
        let input = *s;
        let mut wet = 0.0f32;
        for (buf, idx, store) in combs.iter_mut() {
            let out = buf[*idx];
            *store = out * 0.2 + *store * 0.8;
            buf[*idx] = input + *store * feedback;
            *idx = (*idx + 1) % buf.len();
            wet += out;
        }
        wet *= 0.25;
        for (buf, idx) in allpasses.iter_mut() {
            let buffered = buf[*idx];
            let out = -wet + buffered;
            buf[*idx] = wet + buffered * 0.5;
            *idx = (*idx + 1) % buf.len();
            wet = out;
        }
        *s = input * (1.0 - mix) + wet * mix;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, sr: u32, secs: f32, amp: f32) -> Vec<f32> {
        (0..(sr as f32 * secs) as usize)
            .map(|i| amp * (2.0 * std::f32::consts::PI * freq * i as f32 / sr as f32).sin())
            .collect()
    }

    #[test]
    fn amplify_and_normalize() {
        let mut s = vec![0.25, -0.5, 0.1];
        amplify(&mut s, 6.0206);
        assert!((peak(&s) - 1.0).abs() < 0.01);
        let mut s2 = vec![0.1, -0.2];
        normalize(&mut s2, -1.0);
        assert!((peak(&s2) - db_to_gain(-1.0)).abs() < 1e-6);
    }

    #[test]
    fn fade_reverse_invert() {
        let mut s = vec![1.0; 100];
        fade_in(&mut s);
        assert!(s[0].abs() < 1e-6);
        assert!(s[99] > 0.98);
        let mut s = vec![1.0; 100];
        fade_out(&mut s);
        assert!(s[0] > 0.98);
        assert!(s[99] < 0.02);
        let mut s = vec![1.0, 2.0, 3.0];
        reverse(&mut s);
        assert_eq!(s, vec![3.0, 2.0, 1.0]);
        invert(&mut s);
        assert_eq!(s, vec![-3.0, -2.0, -1.0]);
    }

    #[test]
    fn dc_offset_removed() {
        let mut s: Vec<f32> = sine(440.0, 44_100, 0.1, 0.5)
            .iter()
            .map(|x| x + 0.3)
            .collect();
        let dc = remove_dc_offset(&mut s);
        assert!((dc - 0.3).abs() < 0.01);
        assert!(s.iter().sum::<f32>().abs() / s.len() as f32 <= 0.01);
    }

    #[test]
    fn eq_boosts_low_band() {
        let sr = 44_100;
        let mut low = sine(60.0, sr, 0.5, 0.5);
        let before = rms(&low[10_000..]);
        eq_3band(&mut low, sr, 12.0, 0.0, 0.0);
        let after = rms(&low[10_000..]);
        assert!(after > before * 1.5, "before {before} after {after}");
    }

    #[test]
    fn compressor_reduces_peaks() {
        let sr = 44_100;
        let mut s = sine(440.0, sr, 0.5, 0.95);
        compressor(
            &mut s,
            sr,
            CompressorParams {
                threshold_db: -20.0,
                ratio: 10.0,
                ..Default::default()
            },
        );
        assert!(peak(&s[10_000..]) < 0.5);
    }

    #[test]
    fn limiter_holds_ceiling() {
        let mut s = sine(440.0, 44_100, 0.2, 1.5);
        limiter(&mut s, 44_100, -1.0);
        assert!(peak(&s) <= db_to_gain(-1.0) + 1e-6);
    }

    #[test]
    fn noise_gate_silences_quiet() {
        let sr = 44_100;
        let mut s = sine(440.0, sr, 0.5, 0.001);
        noise_gate(&mut s, sr, -40.0);
        assert!(peak(&s[10_000..]) < 0.0005);
    }

    #[test]
    fn echo_and_reverb_produce_tail() {
        let sr = 44_100;
        let mut s = vec![0.0f32; sr as usize];
        s[0] = 1.0;
        echo(&mut s, sr, 100.0, 0.5, 0.5);
        assert!(peak(&s[4_000..5_000]) > 0.1);
        let mut s = vec![0.0f32; sr as usize];
        s[0] = 1.0;
        reverb(&mut s, sr, 0.7, 0.5);
        assert!(rms(&s[10_000..20_000]) > 0.0001);
    }

    #[test]
    fn speed_and_pitch_lengths() {
        let s = sine(440.0, 44_100, 1.0, 0.5);
        assert_eq!(change_speed(&s, 2.0).len(), 22_050);
        let shifted = pitch_shift(&s, 12.0);
        assert_eq!(shifted.len(), s.len());
        assert!(peak(&shifted) > 0.1);
    }
}
