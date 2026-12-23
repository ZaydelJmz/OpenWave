//! Second wave of effects and generators: graphic / filter-curve EQ,
//! repair, studio & adjustable fades, crossfades, delay, legacy and
//! multiband compression, lookahead limiting, Karplus-Strong pluck,
//! and a beat finder.
//!
//! Independent implementation, standard library only (plus this crate's
//! own [`crate::dsp`] helpers). Multi-channel audio is consistently
//! `Vec<Vec<f32>>` (one inner vector per channel, nominally
//! `-1.0..=1.0`); effects either modify it in place or return new
//! channels. Sample ranges are `[start, end)` frame indices and are
//! always clamped to the available length.

use crate::dsp::{compressor, db_to_gain, gain_to_db, Biquad, CompressorParams};
use std::collections::VecDeque;
use std::f32::consts::PI;

// ---------------------------------------------------------------------
// Graphic EQ
// ---------------------------------------------------------------------

/// Centre frequencies of the 10 graphic-EQ bands (octave spacing).
pub const GRAPHIC_EQ_FREQS: [f32; 10] = [
    31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];

/// 10-band graphic EQ (Audacity's Graphic EQ): a cascade of peaking
/// biquads at [`GRAPHIC_EQ_FREQS`] with Q ~ 1.41 (one-octave
/// bandwidth). `gains_db[i]` is the gain of band `i`; bands at or
/// above Nyquist and near-zero gains are skipped.
pub fn graphic_eq(channels: &mut Vec<Vec<f32>>, sample_rate: u32, gains_db: &[f32; 10]) {
    let nyquist = sample_rate as f32 / 2.0;
    for ch in channels.iter_mut() {
        for (i, &freq) in GRAPHIC_EQ_FREQS.iter().enumerate() {
            let gain = gains_db[i];
            if gain.abs() < 0.01 || freq >= nyquist * 0.95 {
                continue;
            }
            let mut filter = Biquad::peaking(sample_rate, freq, gain, 1.41);
            filter.process_block(ch);
        }
    }
}

// ---------------------------------------------------------------------
// Filter-curve EQ
// ---------------------------------------------------------------------

/// Gain in dB of a filter curve at `freq`, interpolating linearly in
/// log-frequency between control `points` (`(freq_hz, gain_db)`, any
/// order). Outside the point range the nearest point's gain is held.
/// An empty curve is flat (0 dB).
pub fn filter_curve_gain_db(points: &[(f32, f32)], freq: f32) -> f32 {
    if points.is_empty() || freq <= 0.0 {
        return 0.0;
    }
    let mut pts: Vec<(f32, f32)> = points.iter().copied().filter(|(f, _)| *f > 0.0).collect();
    if pts.is_empty() {
        return 0.0;
    }
    pts.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    if freq <= pts[0].0 {
        return pts[0].1;
    }
    if freq >= pts[pts.len() - 1].0 {
        return pts[pts.len() - 1].1;
    }
    for w in pts.windows(2) {
        let (f1, g1) = w[0];
        let (f2, g2) = w[1];
        if freq >= f1 && freq <= f2 {
            if (f2 - f1).abs() < f32::EPSILON {
                return g2;
            }
            let t = (freq.ln() - f1.ln()) / (f2.ln() - f1.ln());
            return g1 + t * (g2 - g1);
        }
    }
    0.0
}

/// Filter-curve EQ (Audacity's Filter Curve EQ): the arbitrary
/// `(freq, gain_db)` curve is sampled at 20 log-spaced anchor
/// frequencies from 25 Hz to 16 kHz (clamped below Nyquist) and
/// realized as a cascade of peaking biquads (Q = 1.8) whose gains are
/// the log-frequency-interpolated curve values. This is an
/// approximation of Audacity's FFT-based curve: broad shapes are
/// reproduced well, very narrow notches/peaks are smoothed.
pub fn filter_curve_eq(channels: &mut Vec<Vec<f32>>, sample_rate: u32, points: &[(f32, f32)]) {
    if points.is_empty() {
        return;
    }
    let nyquist = sample_rate as f32 / 2.0;
    let lo = 25.0f32;
    let hi = 16000.0f32.min(nyquist * 0.9);
    if hi <= lo {
        return;
    }
    let anchors = 20usize;
    let mut bands: Vec<(f32, f32)> = Vec::new();
    for i in 0..anchors {
        let t = i as f32 / (anchors - 1) as f32;
        let freq = lo * (hi / lo).powf(t);
        let gain = filter_curve_gain_db(points, freq);
        if gain.abs() >= 0.05 {
            bands.push((freq, gain));
        }
    }
    for ch in channels.iter_mut() {
        for &(freq, gain) in &bands {
            let mut filter = Biquad::peaking(sample_rate, freq, gain, 1.8);
            filter.process_block(ch);
        }
    }
}

// ---------------------------------------------------------------------
// Repair
// ---------------------------------------------------------------------

/// Repair (Audacity's Repair): replace the selection `[start, end)`
/// in every channel by a cubic Hermite interpolation between the
/// samples just outside the selection, using edge slopes estimated
/// from neighbouring samples. Best for very short damaged regions
/// (clicks, dropouts); long selections become a smooth swell between
/// the edge values. Selections touching a file edge fall back to
/// holding/interpolating from the one available edge.
pub fn repair(channels: &mut Vec<Vec<f32>>, start: usize, end: usize) {
    for ch in channels.iter_mut() {
        let s = start.min(ch.len());
        let e = end.min(ch.len()).max(s);
        if e <= s || ch.is_empty() {
            continue;
        }
        let n = (e - s) as f32;
        // Edge values and per-sample slopes just outside the selection.
        let (y0, m0) = if s > 0 {
            let y = ch[s - 1];
            let prev = if s > 1 { ch[s - 2] } else { y };
            (y, y - prev)
        } else if e < ch.len() {
            (ch[e], 0.0)
        } else {
            (0.0, 0.0)
        };
        let (y1, m1) = if e < ch.len() {
            let y = ch[e];
            let next = if e + 1 < ch.len() { ch[e + 1] } else { y };
            (y, next - y)
        } else if s > 0 {
            (ch[s - 1], 0.0)
        } else {
            (0.0, 0.0)
        };
        // Hermite basis over t in (0,1); slopes scaled by length but
        // damped so long selections do not overshoot wildly.
        let damp = 1.0 / (1.0 + n / 128.0);
        let (m0, m1) = (m0 * n * damp, m1 * n * damp);
        for i in s..e {
            let t = (i - s + 1) as f32 / (n + 1.0);
            let t2 = t * t;
            let t3 = t2 * t;
            let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
            let h10 = t3 - 2.0 * t2 + t;
            let h01 = -2.0 * t3 + 3.0 * t2;
            let h11 = t3 - t2;
            ch[i] = h00 * y0 + h10 * m0 + h01 * y1 + h11 * m1;
        }
    }
}

// ---------------------------------------------------------------------
// Fades
// ---------------------------------------------------------------------

/// Clamp a `[start, end)` range to `len`, returning `(s, e)` with
/// `s <= e <= len`.
fn clamp_range(start: usize, end: usize, len: usize) -> (usize, usize) {
    let s = start.min(len);
    let e = end.min(len).max(s);
    (s, e)
}

/// Studio Fade Out (Audacity): an exponential fade to silence over
/// `[start, end)`, modelled on a mixing-console fader pulled down at
/// constant speed. Gain follows a normalized exponential decay
/// reaching exactly 0 at the end, so the tail disappears faster than
/// a linear fade while the start stays comparatively loud.
pub fn studio_fade_out(channels: &mut Vec<Vec<f32>>, start: usize, end: usize) {
    // exp(-k t) renormalized to hit 0 at t=1.
    let k = 4.0f32;
    let tail = (-k).exp();
    for ch in channels.iter_mut() {
        let (s, e) = clamp_range(start, end, ch.len());
        if e <= s {
            continue;
        }
        let n = (e - s) as f32;
        for i in s..e {
            let t = (i - s) as f32 / n;
            let gain = ((-k * t).exp() - tail) / (1.0 - tail);
            ch[i] *= gain;
        }
    }
}

/// Direction for [`adjustable_fade`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FadeDirection {
    In,
    Out,
}

/// Adjustable Fade (Audacity): fade in or out over `[start, end)`
/// with a power curve. `curve_exponent` 1.0 is linear, > 1 keeps the
/// signal quieter longer on a fade-in (concave), < 1 rises quickly
/// then eases in. Clamped to `0.1..=10`.
pub fn adjustable_fade(
    channels: &mut Vec<Vec<f32>>,
    start: usize,
    end: usize,
    direction: FadeDirection,
    curve_exponent: f32,
) {
    adjustable_fade_gains(
        channels,
        start,
        end,
        direction,
        curve_exponent,
        // Fade from/to silence, to/from unity.
        f32::NEG_INFINITY,
        0.0,
    );
}

/// [`adjustable_fade`] with explicit start/end gains in dB (use
/// `f32::NEG_INFINITY` for silence). For [`FadeDirection::Out`] the
/// gains are swapped, i.e. the fade runs `end_gain_db ->
/// start_gain_db`. The curve shapes the interpolation between the
/// two gains in the linear domain.
pub fn adjustable_fade_gains(
    channels: &mut Vec<Vec<f32>>,
    start: usize,
    end: usize,
    direction: FadeDirection,
    curve_exponent: f32,
    start_gain_db: f32,
    end_gain_db: f32,
) {
    let p = curve_exponent.clamp(0.1, 10.0);
    let g_start = if start_gain_db.is_finite() {
        db_to_gain(start_gain_db)
    } else {
        0.0
    };
    let g_end = if end_gain_db.is_finite() {
        db_to_gain(end_gain_db)
    } else {
        0.0
    };
    let (from, to) = match direction {
        FadeDirection::In => (g_start, g_end),
        FadeDirection::Out => (g_end, g_start),
    };
    for ch in channels.iter_mut() {
        let (s, e) = clamp_range(start, end, ch.len());
        if e <= s {
            continue;
        }
        let n = (e - s) as f32;
        for i in s..e {
            let t = (i - s) as f32 / n;
            let shaped = t.powf(p);
            ch[i] *= from + (to - from) * shaped;
        }
    }
}

// ---------------------------------------------------------------------
// Crossfades
// ---------------------------------------------------------------------

/// Crossfade Clips (Audacity): join clip `a` and clip `b` with an
/// equal-power crossfade of `fade_len` frames — the tail of `a` fades
/// out with a cosine curve while the head of `b` fades in with a sine
/// curve, so total power stays constant through the overlap. Returns
/// new channels of length `a_len + b_len - fade_len` (`fade_len` is
/// clamped to the shorter clip; channel count is the larger of the
/// two, missing channels are silence).
pub fn crossfade_clips(a: &[Vec<f32>], b: &[Vec<f32>], fade_len: usize) -> Vec<Vec<f32>> {
    let a_len = a.first().map_or(0, |c| c.len());
    let b_len = b.first().map_or(0, |c| c.len());
    let fade = fade_len.min(a_len).min(b_len);
    let out_len = a_len + b_len - fade;
    let n_ch = a.len().max(b.len());
    let get = |clip: &[Vec<f32>], ch: usize, i: usize| -> f32 {
        clip.get(ch).and_then(|c| c.get(i)).copied().unwrap_or(0.0)
    };
    (0..n_ch)
        .map(|ch| {
            (0..out_len)
                .map(|i| {
                    if i < a_len - fade {
                        get(a, ch, i)
                    } else if i < a_len {
                        let t = (i - (a_len - fade)) as f32 / fade.max(1) as f32;
                        let g_out = (t * PI / 2.0).cos();
                        let g_in = (t * PI / 2.0).sin();
                        get(a, ch, i) * g_out + get(b, ch, i - (a_len - fade)) * g_in
                    } else {
                        get(b, ch, i - (a_len - fade))
                    }
                })
                .collect()
        })
        .collect()
}

/// Crossfade Tracks (Audacity): over the shared selection
/// `[start, end)`, fade track `a` out and track `b` in with
/// equal-power (cosine/sine) curves, in place. Mixing the two tracks
/// down afterwards yields a constant-power transition. The range is
/// clamped to both tracks' lengths.
pub fn crossfade_tracks(a: &mut Vec<Vec<f32>>, b: &mut Vec<Vec<f32>>, start: usize, end: usize) {
    let a_len = a.first().map_or(0, |c| c.len());
    let b_len = b.first().map_or(0, |c| c.len());
    let (s, e) = clamp_range(start, end, a_len.min(b_len));
    if e <= s {
        return;
    }
    let n = (e - s) as f32;
    for i in s..e {
        let t = (i - s) as f32 / n;
        let g_out = (t * PI / 2.0).cos();
        let g_in = (t * PI / 2.0).sin();
        for ch in a.iter_mut() {
            if i < ch.len() {
                ch[i] *= g_out;
            }
        }
        for ch in b.iter_mut() {
            if i < ch.len() {
                ch[i] *= g_in;
            }
        }
    }
}

// ---------------------------------------------------------------------
// Delay
// ---------------------------------------------------------------------

/// Parameters for [`delay_effect`], mirroring Audacity's Delay.
#[derive(Clone, Copy, Debug)]
pub struct DelayParams {
    /// Time between repeats, in seconds.
    pub delay_time_sec: f32,
    /// Feedback factor 0..1: each repeat is this fraction of the
    /// previous repeat's level (Audacity's "delay factor").
    pub feedback: f32,
    /// Level of the first repeat relative to the dry signal.
    pub mix: f32,
    /// Pitch change applied cumulatively per repeat, in semitones
    /// (Audacity's "pitch change effect"). 0 = plain repeats.
    pub pitch_change_semitones: f32,
    /// Hard cap on the number of repeats generated.
    pub max_repeats: usize,
}

impl Default for DelayParams {
    fn default() -> Self {
        Self {
            delay_time_sec: 0.5,
            feedback: 0.5,
            mix: 1.0,
            pitch_change_semitones: 0.0,
            max_repeats: 64,
        }
    }
}

/// Delay (Audacity): repeats of the signal every `delay_time_sec`,
/// each `feedback` times quieter than the previous, optionally pitch
/// shifted by a further `pitch_change_semitones` on every repeat.
/// Channels are extended in place to hold the tail (repeats stop once
/// their level falls below -60 dB or `max_repeats` is reached).
///
/// Pitch shifting is the simple resampling kind (a repeat played
/// faster/slower, truncated or zero-padded to the original length),
/// so large cumulative shifts sound crude — as in the original
/// effect's spirit, it is a creative tool, not a transparent one.
pub fn delay_effect(channels: &mut Vec<Vec<f32>>, sample_rate: u32, params: DelayParams) {
    let delay = ((params.delay_time_sec.max(0.001) * sample_rate as f32) as usize).max(1);
    let feedback = params.feedback.clamp(0.0, 0.98);
    // Number of repeats until level < -60 dB.
    let mut repeats = 0usize;
    let mut level = params.mix.abs();
    while repeats < params.max_repeats && level > 0.001 {
        repeats += 1;
        level *= feedback;
        if feedback <= 0.0 {
            break;
        }
    }
    if repeats == 0 {
        return;
    }
    for ch in channels.iter_mut() {
        let dry = ch.clone();
        let out_len = dry.len() + repeats * delay;
        ch.resize(out_len, 0.0);
        let mut gain = params.mix;
        for r in 1..=repeats {
            let shift = params.pitch_change_semitones * r as f32;
            let rate = 2f32.powf(shift / 12.0);
            let offset = r * delay;
            for i in 0..dry.len() {
                // Resample the dry signal at `rate` (linear interp).
                let pos = i as f32 * rate;
                let idx = pos.floor() as usize;
                if idx >= dry.len() {
                    break;
                }
                let frac = pos - idx as f32;
                let a = dry[idx];
                let b = dry.get(idx + 1).copied().unwrap_or(0.0);
                ch[offset + i] += gain * (a + (b - a) * frac);
            }
            gain *= feedback;
        }
    }
}

// ---------------------------------------------------------------------
// Legacy compressor
// ---------------------------------------------------------------------

/// Parameters for [`legacy_compressor`], mirroring Audacity's legacy
/// Compressor (pre-3.x dynamics effect).
#[derive(Clone, Copy, Debug)]
pub struct LegacyCompressorParams {
    /// Level above which compression applies, in dBFS.
    pub threshold_db: f32,
    /// Level below which the signal is treated as noise and left
    /// alone (no gain pumping on the noise floor), in dBFS.
    pub noise_floor_db: f32,
    /// Compression ratio (e.g. 4.0 = 4:1).
    pub ratio: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    /// Make-up gain applied after compression, in dB.
    pub makeup_db: f32,
}

impl Default for LegacyCompressorParams {
    fn default() -> Self {
        Self {
            threshold_db: -12.0,
            noise_floor_db: -40.0,
            ratio: 2.0,
            attack_ms: 0.2,
            release_ms: 1000.0,
            makeup_db: 0.0,
        }
    }
}

/// Legacy Compressor: peak-envelope compression where gain reduction
/// only engages while the envelope is above both the threshold and
/// the noise floor; below the noise floor the current gain is held
/// (then released toward unity), so quiet passages are not pumped.
/// Channels are processed independently.
pub fn legacy_compressor(
    channels: &mut Vec<Vec<f32>>,
    sample_rate: u32,
    params: LegacyCompressorParams,
) {
    let sr = sample_rate.max(1) as f32;
    let attack = (-1.0 / (params.attack_ms.max(0.01) * 0.001 * sr)).exp();
    let release = (-1.0 / (params.release_ms.max(1.0) * 0.001 * sr)).exp();
    let makeup = db_to_gain(params.makeup_db);
    let ratio = params.ratio.max(1.0);
    for ch in channels.iter_mut() {
        let mut env = 0.0f32;
        let mut gain = 1.0f32;
        for s in ch.iter_mut() {
            let level = s.abs();
            let coeff = if level > env { attack } else { release };
            env = coeff * env + (1.0 - coeff) * level;
            let env_db = gain_to_db(env.max(1e-9));
            let target_gain = if env_db > params.threshold_db && env_db > params.noise_floor_db {
                let over = env_db - params.threshold_db;
                db_to_gain(-over * (1.0 - 1.0 / ratio))
            } else {
                1.0
            };
            // Smooth gain changes: fast attack, slow release.
            let g_coeff = if target_gain < gain { attack } else { release };
            gain = g_coeff * gain + (1.0 - g_coeff) * target_gain;
            *s *= gain * makeup;
        }
    }
}

// ---------------------------------------------------------------------
// Pluck generator (Karplus-Strong)
// ---------------------------------------------------------------------

/// Pluck generator (Audacity's Pluck): a Karplus-Strong plucked
/// string at `freq_hz` lasting `duration_sec`, peak-normalized to
/// `amplitude`. Returns a single (mono) channel. Excitation noise is
/// generated from a fixed seed, so output is deterministic.
pub fn pluck(sample_rate: u32, freq_hz: f32, duration_sec: f32, amplitude: f32) -> Vec<f32> {
    let sr = sample_rate.max(1);
    let n = (duration_sec.max(0.0) * sr as f32) as usize;
    let period = ((sr as f32 / freq_hz.max(1.0)).round() as usize).max(2);
    let mut out = vec![0.0f32; n];
    if n == 0 {
        return out;
    }
    // Deterministic noise burst excitation.
    let mut state = 0x1234_5678u32;
    let mut next_noise = move || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
    };
    let mut ring: VecDeque<f32> = (0..period).map(|_| next_noise()).collect();
    // Slight loss per period so the note decays like a real string.
    let decay = 0.996f32;
    for slot in out.iter_mut() {
        let cur = ring.pop_front().unwrap_or(0.0);
        let next = ring.front().copied().unwrap_or(0.0);
        *slot = cur;
        ring.push_back(decay * 0.5 * (cur + next));
    }
    let peak = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    if peak > 0.0 {
        let scale = amplitude.abs() / peak;
        for s in out.iter_mut() {
            *s *= scale;
        }
    }
    out
}

// ---------------------------------------------------------------------
// Beat finder
// ---------------------------------------------------------------------

/// Parameters for [`beat_finder`], mirroring Audacity's Beat Finder.
#[derive(Clone, Copy, Debug)]
pub struct BeatFinderParams {
    /// Onset strength needed to register a beat, as a multiple of the
    /// mean onset strength (Audacity's threshold percentage maps
    /// roughly to this). Lower = more beats. Default 3.0.
    pub threshold_factor: f32,
    /// Minimum spacing between beats, in seconds.
    pub min_interval_sec: f32,
}

impl Default for BeatFinderParams {
    fn default() -> Self {
        Self {
            threshold_factor: 3.0,
            min_interval_sec: 0.15,
        }
    }
}

/// Beat Finder (Audacity): detect beats/onsets and return label times
/// in seconds. Channels are mixed to mono; an energy envelope is
/// computed in 512-sample windows hopping 256 samples, and onsets are
/// positive energy jumps (spectral-flux-style, energy domain) that
/// exceed `threshold_factor` times the mean jump and are local maxima
/// at least `min_interval_sec` apart. Works well on percussive
/// material; sustained pads will (correctly) yield few labels.
pub fn beat_finder(channels: &[Vec<f32>], sample_rate: u32, params: BeatFinderParams) -> Vec<f64> {
    let sr = sample_rate.max(1);
    let len = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    if len == 0 || channels.is_empty() {
        return Vec::new();
    }
    let mono: Vec<f32> = (0..len)
        .map(|i| {
            channels
                .iter()
                .map(|c| c.get(i).copied().unwrap_or(0.0))
                .sum::<f32>()
                / channels.len() as f32
        })
        .collect();
    let window = 512usize;
    let hop = 256usize;
    let frames = if len <= window {
        1
    } else {
        1 + (len - window) / hop
    };
    let energy: Vec<f32> = (0..frames)
        .map(|f| {
            let start = f * hop;
            let end = (start + window).min(len);
            mono[start..end].iter().map(|s| s * s).sum::<f32>() / (end - start) as f32
        })
        .collect();
    // Onset strength: positive energy increase.
    let flux: Vec<f32> = (0..frames)
        .map(|f| {
            if f == 0 {
                energy[0]
            } else {
                (energy[f] - energy[f - 1]).max(0.0)
            }
        })
        .collect();
    let mean_flux = flux.iter().sum::<f32>() / flux.len().max(1) as f32;
    let threshold = mean_flux * params.threshold_factor.max(0.1);
    let min_gap_frames = ((params.min_interval_sec * sr as f32) / hop as f32).ceil() as usize;

    let mut beats = Vec::new();
    let mut last_frame: Option<usize> = None;
    for f in 0..frames {
        if flux[f] <= threshold || flux[f] <= 0.0 {
            continue;
        }
        // Local maximum within +/-2 frames.
        let lo = f.saturating_sub(2);
        let hi = (f + 3).min(frames);
        if flux[lo..hi].iter().any(|&v| v > flux[f]) {
            continue;
        }
        if let Some(last) = last_frame {
            if f - last < min_gap_frames.max(1) {
                continue;
            }
        }
        last_frame = Some(f);
        beats.push((f * hop) as f64 / sr as f64);
    }
    beats
}

// ---------------------------------------------------------------------
// Multiband compressor
// ---------------------------------------------------------------------

/// Minimal RBJ biquad with low/high-pass constructors (the crate's
/// [`Biquad`] only exposes shelves/peaking). Used for crossovers.
#[derive(Clone, Copy)]
struct CrossoverBiquad {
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

impl CrossoverBiquad {
    fn new(sample_rate: u32, freq: f32, q: f32, high_pass: bool) -> Self {
        let freq = freq.clamp(10.0, sample_rate as f32 * 0.45);
        let w = 2.0 * PI * freq / sample_rate as f32;
        let (sin_w, cos_w) = w.sin_cos();
        let alpha = sin_w / (2.0 * q);
        let (b0, b1, b2) = if high_pass {
            ((1.0 + cos_w) / 2.0, -(1.0 + cos_w), (1.0 + cos_w) / 2.0)
        } else {
            ((1.0 - cos_w) / 2.0, 1.0 - cos_w, (1.0 - cos_w) / 2.0)
        };
        let a0 = 1.0 + alpha;
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: -2.0 * cos_w / a0,
            a2: (1.0 - alpha) / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }
    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

/// 4th-order Linkwitz-Riley style split: two cascaded Butterworth
/// sections (Q = 1/sqrt(2)). Returns the filtered signal.
fn lr4(samples: &[f32], sample_rate: u32, freq: f32, high_pass: bool) -> Vec<f32> {
    let q = std::f32::consts::FRAC_1_SQRT_2;
    let mut s1 = CrossoverBiquad::new(sample_rate, freq, q, high_pass);
    let mut s2 = CrossoverBiquad::new(sample_rate, freq, q, high_pass);
    samples.iter().map(|&x| s2.process(s1.process(x))).collect()
}

/// Multiband compressor: split each channel into low / mid / high
/// bands at `crossover_low_hz` and `crossover_high_hz` with
/// Linkwitz-Riley 4th-order crossovers, compress each band with its
/// own [`CompressorParams`] (`bands[0]` = low, `[1]` = mid, `[2]` =
/// high), and sum the bands back together.
pub fn multiband_compressor(
    channels: &mut Vec<Vec<f32>>,
    sample_rate: u32,
    crossover_low_hz: f32,
    crossover_high_hz: f32,
    bands: [CompressorParams; 3],
) {
    for ch in channels.iter_mut() {
        if ch.is_empty() {
            continue;
        }
        let mut low = lr4(ch, sample_rate, crossover_low_hz, false);
        let rest = lr4(ch, sample_rate, crossover_low_hz, true);
        let mut mid = lr4(&rest, sample_rate, crossover_high_hz, false);
        let mut high = lr4(&rest, sample_rate, crossover_high_hz, true);
        compressor(&mut low, sample_rate, bands[0]);
        compressor(&mut mid, sample_rate, bands[1]);
        compressor(&mut high, sample_rate, bands[2]);
        for i in 0..ch.len() {
            ch[i] = low[i] + mid[i] + high[i];
        }
    }
}

// ---------------------------------------------------------------------
// Lookahead limiter
// ---------------------------------------------------------------------

/// Lookahead limiter: like the crate's plain limiter, but gain
/// reduction is anticipated `lookahead_ms` ahead of each peak, so the
/// gain ramps down smoothly before the transient instead of clamping
/// it. The output stays time-aligned with the input (the "delay line"
/// is absorbed into the gain computation; no latency is introduced).
/// Gain is linked across channels so the stereo image does not shift.
/// `ceiling_db` is a hard ceiling: no output sample exceeds it.
pub fn lookahead_limiter(
    channels: &mut Vec<Vec<f32>>,
    sample_rate: u32,
    ceiling_db: f32,
    lookahead_ms: f32,
    release_ms: f32,
) {
    let ceiling = db_to_gain(ceiling_db);
    let len = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    if len == 0 || ceiling <= 0.0 {
        return;
    }
    let lookahead = ((lookahead_ms.max(0.0) * 0.001 * sample_rate as f32) as usize).max(1);

    // Required gain per frame (linked across channels).
    let required: Vec<f32> = (0..len)
        .map(|i| {
            let peak = channels
                .iter()
                .map(|c| c.get(i).copied().unwrap_or(0.0).abs())
                .fold(0.0f32, f32::max);
            if peak > ceiling {
                ceiling / peak
            } else {
                1.0
            }
        })
        .collect();

    // Sliding minimum of `required` over the next `lookahead` frames:
    // gain[i] must already accommodate the worst peak ahead.
    let mut gain = vec![1.0f32; len];
    let mut deque: VecDeque<usize> = VecDeque::new();
    for i in (0..len).rev() {
        while let Some(&j) = deque.front() {
            if j >= i + lookahead {
                deque.pop_front();
            } else {
                break;
            }
        }
        while let Some(&j) = deque.back() {
            if required[j] >= required[i] {
                deque.pop_back();
            } else {
                break;
            }
        }
        deque.push_back(i);
        gain[i] = deque.front().map_or(1.0, |&j| required[j]);
    }

    // Smooth the attack: walking backwards, gain may rise (toward the
    // past) by at most a fixed slope per sample, turning the step at
    // the lookahead boundary into a ramp that finishes at the peak.
    let slope = 1.0 / lookahead as f32;
    for i in (0..len.saturating_sub(1)).rev() {
        gain[i] = gain[i].min(gain[i + 1] + slope);
    }
    // Release smoothing forwards (never above the required gain).
    let release = (-1.0 / (release_ms.max(1.0) * 0.001 * sample_rate as f32)).exp();
    let mut g = gain[0];
    for i in 0..len {
        if gain[i] < g {
            g = gain[i];
        } else {
            g = (release * g + (1.0 - release) * gain[i]).min(gain[i]);
        }
        gain[i] = g;
    }

    for ch in channels.iter_mut() {
        for (i, s) in ch.iter_mut().enumerate() {
            *s = (*s * gain[i]).clamp(-ceiling, ceiling);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, amp: f32, sr: u32, secs: f32) -> Vec<f32> {
        let n = (sr as f32 * secs) as usize;
        (0..n)
            .map(|i| amp * (2.0 * PI * freq * i as f32 / sr as f32).sin())
            .collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }

    #[test]
    fn graphic_eq_boosts_band_energy() {
        let sr = 44100;
        // 1 kHz tone, boost only the 1 kHz band by +12 dB.
        let mut channels = vec![sine(1000.0, 0.2, sr, 0.5)];
        let before = rms(&channels[0][8000..16000]);
        let mut gains = [0.0f32; 10];
        gains[5] = 12.0; // 1000 Hz
        graphic_eq(&mut channels, sr, &gains);
        let after = rms(&channels[0][8000..16000]);
        assert!(
            after > before * 3.0,
            "1 kHz RMS {before} -> {after} (expect ~x4)"
        );
        // A far-away band boost barely affects a 1 kHz tone.
        let mut ch2 = vec![sine(1000.0, 0.2, sr, 0.5)];
        let mut gains2 = [0.0f32; 10];
        gains2[0] = 12.0; // 31 Hz
        graphic_eq(&mut ch2, sr, &gains2);
        let after2 = rms(&ch2[0][8000..16000]);
        assert!(after2 < before * 1.3, "31 Hz boost leaked: {after2}");
    }

    #[test]
    fn filter_curve_interpolation_and_eq() {
        let points = [(100.0, 0.0), (1000.0, 12.0), (10000.0, 0.0)];
        assert!((filter_curve_gain_db(&points, 1000.0) - 12.0).abs() < 0.01);
        // Log midpoint of 100..1000 is ~316 Hz, gain ~6 dB.
        assert!((filter_curve_gain_db(&points, 316.2) - 6.0).abs() < 0.2);
        assert_eq!(filter_curve_gain_db(&points, 10.0), 0.0);
        assert_eq!(filter_curve_gain_db(&[], 1000.0), 0.0);

        let sr = 44100;
        let mut channels = vec![sine(1000.0, 0.2, sr, 0.5)];
        let before = rms(&channels[0][8000..16000]);
        filter_curve_eq(&mut channels, sr, &points);
        let after = rms(&channels[0][8000..16000]);
        assert!(after > before * 1.8, "curve EQ RMS {before} -> {after}");
    }

    #[test]
    fn repair_interpolates_over_damage() {
        let sr = 44100;
        let mut channels = vec![sine(440.0, 0.5, sr, 0.1)];
        let original = channels[0].clone();
        // Punch a hole of garbage.
        for s in &mut channels[0][1000..1010] {
            *s = 1.0;
        }
        repair(&mut channels, 1000, 1010);
        for i in 1000..1010 {
            assert!(
                (channels[0][i] - original[i]).abs() < 0.05,
                "sample {i}: {} vs {}",
                channels[0][i],
                original[i]
            );
        }
    }

    #[test]
    fn studio_and_adjustable_fades() {
        let mut ch = vec![vec![1.0f32; 1000]];
        studio_fade_out(&mut ch, 0, 1000);
        assert!((ch[0][0] - 1.0).abs() < 0.01);
        assert!(ch[0][999].abs() < 0.01);
        // Exponential: midpoint is well below the linear 0.5.
        assert!(ch[0][500] < 0.2, "midpoint {}", ch[0][500]);

        let mut ch = vec![vec![1.0f32; 1000]];
        adjustable_fade(&mut ch, 0, 1000, FadeDirection::In, 2.0);
        assert!(ch[0][0].abs() < 0.01);
        assert!((ch[0][500] - 0.25).abs() < 0.01); // (0.5)^2
        assert!(ch[0][999] > 0.99);

        let mut ch = vec![vec![1.0f32; 1000]];
        adjustable_fade(&mut ch, 0, 1000, FadeDirection::Out, 1.0);
        assert!((ch[0][500] - 0.5).abs() < 0.01);
    }

    #[test]
    fn crossfade_clips_midpoint_equal_power() {
        let a = vec![vec![1.0f32; 1000]];
        let b = vec![vec![1.0f32; 1000]];
        let out = crossfade_clips(&a, &b, 200);
        assert_eq!(out[0].len(), 1800);
        // Midpoint of overlap: cos(pi/4) + sin(pi/4) = sqrt(2).
        let mid = out[0][800 + 100];
        assert!((mid - std::f32::consts::SQRT_2).abs() < 0.02, "mid {mid}");
        // Outside the overlap the clips pass through unchanged.
        assert_eq!(out[0][0], 1.0);
        assert_eq!(out[0][1799], 1.0);

        // Crossfade tracks: a fades out, b fades in.
        let mut ta = vec![vec![1.0f32; 1000]];
        let mut tb = vec![vec![1.0f32; 1000]];
        crossfade_tracks(&mut ta, &mut tb, 0, 1000);
        assert!((ta[0][500] - std::f32::consts::FRAC_1_SQRT_2).abs() < 0.01);
        assert!((tb[0][500] - std::f32::consts::FRAC_1_SQRT_2).abs() < 0.01);
        assert!(ta[0][999].abs() < 0.01 && tb[0][0].abs() < 0.01);
    }

    #[test]
    fn delay_repeats_decay_and_extend() {
        let sr = 44100;
        let mut ch = vec![vec![0.0f32; sr as usize]];
        ch[0][0] = 1.0; // impulse
        delay_effect(
            &mut ch,
            sr,
            DelayParams {
                delay_time_sec: 0.1,
                feedback: 0.5,
                mix: 1.0,
                pitch_change_semitones: 0.0,
                max_repeats: 64,
            },
        );
        assert!(ch[0].len() > sr as usize, "tail extended");
        let d = (0.1 * sr as f32) as usize;
        assert!((ch[0][d] - 1.0).abs() < 0.01, "repeat1 {}", ch[0][d]);
        assert!(
            (ch[0][2 * d] - 0.5).abs() < 0.01,
            "repeat2 {}",
            ch[0][2 * d]
        );
        assert!((ch[0][3 * d] - 0.25).abs() < 0.01);
    }

    #[test]
    fn legacy_compressor_reduces_loud_passes_quiet() {
        let sr = 44100;
        // Loud 0.9-amp tone then quiet 0.01-amp tone.
        let mut x = sine(1000.0, 0.9, sr, 0.5);
        x.extend(sine(1000.0, 0.01, sr, 0.5));
        let mut ch = vec![x];
        legacy_compressor(
            &mut ch,
            sr,
            LegacyCompressorParams {
                threshold_db: -12.0,
                noise_floor_db: -40.0,
                ratio: 4.0,
                attack_ms: 1.0,
                release_ms: 100.0,
                makeup_db: 0.0,
            },
        );
        let loud_peak = ch[0][8000..20000]
            .iter()
            .fold(0.0f32, |m, s| m.max(s.abs()));
        // -0.9 dB in, threshold -12, 4:1 -> -12 + 11.1/4 = -9.2 dB
        // out (~0.35 peak).
        assert!(
            loud_peak < 0.45 && loud_peak > 0.25,
            "loud peak {loud_peak}"
        );
        let quiet_rms = rms(&ch[0][30000..43000]);
        assert!(
            (quiet_rms - 0.01 / std::f32::consts::SQRT_2).abs() < 0.003,
            "quiet RMS {quiet_rms}"
        );
    }

    #[test]
    fn pluck_decays_and_is_pitched() {
        let sr = 44100;
        let x = pluck(sr, 220.0, 1.0, 0.8);
        assert_eq!(x.len(), sr as usize);
        let early = rms(&x[0..4410]);
        let late = rms(&x[39690..44100]);
        assert!(early > 0.1, "early RMS {early}");
        assert!(late < early * 0.5, "late RMS {late} vs early {early}");
        let peak = x.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!((peak - 0.8).abs() < 0.01);
        // Autocorrelation period near 220 Hz in the sustained part
        // (zero crossings are dominated by bright harmonics early on).
        let seg = &x[22050..39690];
        let mut best_lag = 0usize;
        let mut best_corr = f32::MIN;
        for lag in 100..400usize {
            let corr: f32 = seg[..seg.len() - lag]
                .iter()
                .zip(seg[lag..].iter())
                .map(|(a, b)| a * b)
                .sum();
            if corr > best_corr {
                best_corr = corr;
                best_lag = lag;
            }
        }
        let est_freq = sr as f32 / best_lag as f32;
        assert!(
            (est_freq - 220.0).abs() < 40.0,
            "estimated freq {est_freq} Hz"
        );
    }

    #[test]
    fn beat_finder_finds_clicks() {
        let sr = 44100;
        let mut x = vec![0.0f32; sr as usize * 2];
        // Clicks (short decaying bursts) every 0.5 s starting at 0.25 s.
        for k in 0..4 {
            let start = (0.25 + 0.5 * k as f32) as f64;
            let idx = (start * sr as f64) as usize;
            for i in 0..200 {
                x[idx + i] = (1.0 - i as f32 / 200.0) * if i % 2 == 0 { 0.9 } else { -0.9 };
            }
        }
        let beats = beat_finder(&[x], sr, BeatFinderParams::default());
        assert_eq!(beats.len(), 4, "beats {beats:?}");
        for (k, &t) in beats.iter().enumerate() {
            let expected = 0.25 + 0.5 * k as f64;
            assert!(
                (t - expected).abs() < 0.03,
                "beat {k} at {t}, want {expected}"
            );
        }
    }

    #[test]
    fn multiband_compressor_tames_loud_band() {
        let sr = 44100;
        // Loud low tone + quiet high tone; compress only the low band.
        let x: Vec<f32> = sine(100.0, 0.9, sr, 0.5)
            .iter()
            .zip(sine(8000.0, 0.1, sr, 0.5).iter())
            .map(|(a, b)| a + b)
            .collect();
        let mut ch = vec![x];
        let idle = CompressorParams {
            threshold_db: 0.0,
            ratio: 1.0,
            ..Default::default()
        };
        multiband_compressor(
            &mut ch,
            sr,
            250.0,
            4000.0,
            [
                CompressorParams {
                    threshold_db: -20.0,
                    ratio: 8.0,
                    attack_ms: 5.0,
                    release_ms: 100.0,
                    makeup_db: 0.0,
                },
                idle,
                idle,
            ],
        );
        let peak = ch[0][10000..20000]
            .iter()
            .fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak < 0.65, "peak after multiband {peak} (was ~1.0)");
        assert!(peak > 0.15, "signal not crushed to nothing: {peak}");
    }

    #[test]
    fn lookahead_limiter_respects_ceiling() {
        let sr = 44100;
        // Quiet signal with a sudden full-scale burst.
        let mut x = sine(1000.0, 0.1, sr, 0.5);
        for s in &mut x[10000..11000] {
            *s = 1.0;
        }
        let mut ch = vec![x.clone(), x];
        lookahead_limiter(&mut ch, sr, -6.0, 5.0, 50.0);
        let ceiling = db_to_gain(-6.0);
        for c in &ch {
            let peak = c.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!(peak <= ceiling + 1e-6, "peak {peak} > ceiling {ceiling}");
        }
        // Gain anticipates: just before the burst the quiet tone is
        // already being pulled down (lookahead ramp), not clamped.
        let pre = rms(&ch[0][9800..10000]);
        let far = rms(&ch[0][2000..4000]);
        assert!(pre < far, "pre-burst RMS {pre} vs far {far}");
    }
}
