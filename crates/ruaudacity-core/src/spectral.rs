//! Spectral analysis and processing: FFT/STFT, spectrogram, noise
//! reduction, spectral editing, spectrum plotting data, and K-weighted
//! loudness (LUFS) measurement / normalization.
//!
//! Independent implementation using only the standard library. Channel
//! data is consistently represented as `Vec<Vec<f32>>` (one inner vector
//! per channel, samples nominally in `-1.0..=1.0`), matching the rest of
//! the crate's multi-channel convention.

use crate::dsp::{db_to_gain, gain_to_db};
use std::f32::consts::PI;

// ---------------------------------------------------------------------
// Complex numbers and FFT
// ---------------------------------------------------------------------

/// Minimal `f32` complex number for FFT work.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Complex {
    pub re: f32,
    pub im: f32,
}

impl Complex {
    pub fn new(re: f32, im: f32) -> Self {
        Self { re, im }
    }
    /// Magnitude `|z|`.
    pub fn mag(self) -> f32 {
        (self.re * self.re + self.im * self.im).sqrt()
    }
    /// Squared magnitude `|z|^2` (power).
    pub fn mag_sq(self) -> f32 {
        self.re * self.re + self.im * self.im
    }
    pub fn scale(self, s: f32) -> Self {
        Self::new(self.re * s, self.im * s)
    }
}

impl std::ops::Add for Complex {
    type Output = Self;
    fn add(self, o: Self) -> Self {
        Self::new(self.re + o.re, self.im + o.im)
    }
}
impl std::ops::Sub for Complex {
    type Output = Self;
    fn sub(self, o: Self) -> Self {
        Self::new(self.re - o.re, self.im - o.im)
    }
}
impl std::ops::Mul for Complex {
    type Output = Self;
    fn mul(self, o: Self) -> Self {
        Self::new(
            self.re * o.re - self.im * o.im,
            self.re * o.im + self.im * o.re,
        )
    }
}

/// In-place iterative radix-2 FFT (forward, negative exponent).
///
/// `data.len()` must be a power of two; otherwise this is a no-op in
/// release builds and panics in debug builds. Use [`next_pow2`] to size
/// buffers.
pub fn fft(data: &mut [Complex]) {
    fft_inner(data, false);
}

/// In-place inverse FFT, scaled by `1/N` so `ifft(fft(x)) == x`.
/// Same power-of-two requirement as [`fft`].
pub fn ifft(data: &mut [Complex]) {
    fft_inner(data, true);
}

fn fft_inner(data: &mut [Complex], inverse: bool) {
    let n = data.len();
    debug_assert!(n.is_power_of_two(), "FFT length must be a power of two");
    if n <= 1 || !n.is_power_of_two() {
        return;
    }
    // Bit-reversal permutation.
    let bits = n.trailing_zeros();
    for i in 0..n {
        let j = (i as u32).reverse_bits() >> (32 - bits);
        let j = j as usize;
        if j > i {
            data.swap(i, j);
        }
    }
    let sign = if inverse { 1.0f32 } else { -1.0f32 };
    let mut len = 2;
    while len <= n {
        let ang = sign * 2.0 * PI / len as f32;
        let w_len = Complex::new(ang.cos(), ang.sin());
        for chunk in data.chunks_exact_mut(len) {
            let mut w = Complex::new(1.0, 0.0);
            for k in 0..len / 2 {
                let u = chunk[k];
                let v = chunk[k + len / 2] * w;
                chunk[k] = u + v;
                chunk[k + len / 2] = u - v;
                w = w * w_len;
            }
        }
        len *= 2;
    }
    if inverse {
        let s = 1.0 / n as f32;
        for c in data.iter_mut() {
            *c = c.scale(s);
        }
    }
}

/// Smallest power of two `>= n` (at least 2).
pub fn next_pow2(n: usize) -> usize {
    n.max(2).next_power_of_two()
}

/// Periodic Hann window of length `n` (the form suited to STFT
/// overlap-add: `w[i] = 0.5 - 0.5*cos(2*pi*i/n)`).
pub fn hann_window(n: usize) -> Vec<f32> {
    if n == 0 {
        return Vec::new();
    }
    (0..n)
        .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / n as f32).cos())
        .collect()
}

// ---------------------------------------------------------------------
// STFT / ISTFT
// ---------------------------------------------------------------------

/// Short-time Fourier transform of a mono signal.
///
/// The signal is padded by `fft_size / 2` zeros on both sides so edge
/// samples are covered by full windows; [`istft`] removes that padding.
/// `fft_size` is rounded up to a power of two and `hop` is clamped to
/// `1..=fft_size` (a hop of `fft_size / 4` is a good default).
/// Returns one spectrum of length `fft_size` per frame.
pub fn stft(samples: &[f32], fft_size: usize, hop: usize) -> Vec<Vec<Complex>> {
    let fft_size = next_pow2(fft_size);
    let hop = hop.clamp(1, fft_size);
    let window = hann_window(fft_size);
    let pad = fft_size / 2;
    let padded_len = samples.len() + 2 * pad;
    let frames = if padded_len <= fft_size {
        1
    } else {
        1 + (padded_len - fft_size).div_ceil(hop)
    };
    let mut out = Vec::with_capacity(frames);
    for f in 0..frames {
        let start = f * hop;
        let mut frame = vec![Complex::default(); fft_size];
        for (i, slot) in frame.iter_mut().enumerate() {
            let pos = start + i;
            let x = if pos >= pad && pos < pad + samples.len() {
                samples[pos - pad]
            } else {
                0.0
            };
            *slot = Complex::new(x * window[i], 0.0);
        }
        fft(&mut frame);
        out.push(frame);
    }
    out
}

/// Inverse STFT with Hann-window overlap-add, normalized by the summed
/// squared window envelope. Returns exactly `out_len` samples (the
/// padding added by [`stft`] is trimmed). Frames whose length differs
/// from `fft_size` are skipped.
pub fn istft(frames: &[Vec<Complex>], fft_size: usize, hop: usize, out_len: usize) -> Vec<f32> {
    let fft_size = next_pow2(fft_size);
    let hop = hop.clamp(1, fft_size);
    if frames.is_empty() || out_len == 0 {
        return vec![0.0; out_len];
    }
    let window = hann_window(fft_size);
    let pad = fft_size / 2;
    let total = (frames.len() - 1) * hop + fft_size;
    let mut buf = vec![0.0f32; total];
    let mut envelope = vec![0.0f32; total];
    for (f, frame) in frames.iter().enumerate() {
        if frame.len() != fft_size {
            continue;
        }
        let mut spec = frame.clone();
        ifft(&mut spec);
        let start = f * hop;
        for i in 0..fft_size {
            buf[start + i] += spec[i].re * window[i];
            envelope[start + i] += window[i] * window[i];
        }
    }
    (0..out_len)
        .map(|i| {
            let pos = i + pad;
            if pos < total && envelope[pos] > 1e-8 {
                buf[pos] / envelope[pos]
            } else {
                0.0
            }
        })
        .collect()
}

// ---------------------------------------------------------------------
// Spectrogram
// ---------------------------------------------------------------------

/// Magnitude spectrogram: `magnitudes_db[frame][bin]`, bins covering
/// `0..=sample_rate/2`. Values are dBFS-like: a full-scale sine centred
/// on a bin reads approximately 0 dB. Floored at -120 dB.
#[derive(Clone, Debug)]
pub struct Spectrogram {
    pub fft_size: usize,
    pub hop: usize,
    pub sample_rate: u32,
    pub magnitudes_db: Vec<Vec<f32>>,
}

impl Spectrogram {
    pub fn frames(&self) -> usize {
        self.magnitudes_db.len()
    }
    pub fn bins(&self) -> usize {
        self.fft_size / 2 + 1
    }
    /// Centre frequency of bin `bin` in Hz.
    pub fn bin_freq(&self, bin: usize) -> f32 {
        bin as f32 * self.sample_rate as f32 / self.fft_size as f32
    }
    /// Start time of frame `frame` in seconds.
    pub fn frame_time(&self, frame: usize) -> f64 {
        frame as f64 * self.hop as f64 / self.sample_rate.max(1) as f64
    }
}

/// Compute the magnitude spectrogram of a mono signal.
pub fn spectrogram(samples: &[f32], sample_rate: u32, fft_size: usize, hop: usize) -> Spectrogram {
    let fft_size = next_pow2(fft_size);
    let hop = hop.clamp(1, fft_size);
    let frames = stft(samples, fft_size, hop);
    // Hann coherent gain is 0.5, so a sine of amplitude A peaks at
    // A * fft_size / 4 in raw FFT magnitude.
    let norm = 4.0 / fft_size as f32;
    let magnitudes_db = frames
        .iter()
        .map(|frame| {
            frame[..fft_size / 2 + 1]
                .iter()
                .map(|c| gain_to_db((c.mag() * norm).max(1e-6)).max(-120.0))
                .collect()
        })
        .collect();
    Spectrogram {
        fft_size,
        hop,
        sample_rate,
        magnitudes_db,
    }
}

// ---------------------------------------------------------------------
// Noise reduction (spectral gating / subtraction)
// ---------------------------------------------------------------------

/// Average noise magnitude spectrum estimated from a noise-only
/// selection (Audacity's "Get Noise Profile" step). `mean_mag` holds
/// raw FFT magnitudes for bins `0..=fft_size/2`.
#[derive(Clone, Debug)]
pub struct NoiseProfile {
    pub fft_size: usize,
    pub sample_rate: u32,
    pub mean_mag: Vec<f32>,
}

/// Estimate a [`NoiseProfile`] from `channels[..][start..end]` (sample
/// indices, clamped). All channels are averaged together. A selection
/// shorter than one FFT frame is zero-padded into a single frame.
pub fn estimate_noise_profile(
    channels: &[Vec<f32>],
    sample_rate: u32,
    start: usize,
    end: usize,
    fft_size: usize,
) -> NoiseProfile {
    let fft_size = next_pow2(fft_size);
    let bins = fft_size / 2 + 1;
    let mut sum = vec![0.0f64; bins];
    let mut count = 0usize;
    for ch in channels {
        let s = start.min(ch.len());
        let e = end.min(ch.len()).max(s);
        let sel = &ch[s..e];
        let hop = (fft_size / 2).max(1);
        for frame in stft(sel, fft_size, hop) {
            // Skip frames that are mostly the zero padding stft() adds:
            // keep all frames anyway for short selections so we always
            // have at least one measurement.
            for (b, c) in frame[..bins].iter().enumerate() {
                sum[b] += c.mag() as f64;
            }
            count += 1;
        }
    }
    let mean_mag = if count == 0 {
        vec![0.0; bins]
    } else {
        sum.iter().map(|v| (v / count as f64) as f32).collect()
    };
    NoiseProfile {
        fft_size,
        sample_rate,
        mean_mag,
    }
}

/// Parameters for [`noise_reduction`], mirroring Audacity's effect.
#[derive(Clone, Copy, Debug)]
pub struct NoiseReductionParams {
    /// Maximum attenuation of noise-only bins, in dB (e.g. 12.0).
    pub reduction_db: f32,
    /// How far above the estimated noise a bin must sit to pass
    /// untouched, in dB. Higher = more aggressive (Audacity default
    /// is around 6 dB). 0 dB subtracts exactly the mean noise power.
    pub sensitivity_db: f32,
    /// Radius, in FFT bins, of the moving-average smoothing applied to
    /// the per-bin gain curve (Audacity's "frequency smoothing bands"
    /// idea). 0 disables smoothing; 2-4 reduces musical noise.
    pub freq_smoothing_bands: usize,
    /// FFT size; should match the profile's. The profile's size wins
    /// if they differ.
    pub fft_size: usize,
}

impl Default for NoiseReductionParams {
    fn default() -> Self {
        Self {
            reduction_db: 12.0,
            sensitivity_db: 6.0,
            freq_smoothing_bands: 3,
            fft_size: 2048,
        }
    }
}

/// Spectral-gating noise reduction in place, using a previously
/// estimated [`NoiseProfile`].
///
/// Per frame and bin, estimated signal power is
/// `max(|X|^2 - (k * N)^2, floor * |X|^2)` where `N` is the profile
/// magnitude, `k = 10^(sensitivity_db/20)` and `floor` limits
/// attenuation to `reduction_db`. The resulting gain curve is smoothed
/// across frequency (peak-preserved, so narrowband signal is not
/// pulled down by neighbouring noise-only bins) before being applied.
/// Bins well above the noise (e.g. a tone) pass essentially unchanged.
pub fn noise_reduction(
    channels: &mut Vec<Vec<f32>>,
    sample_rate: u32,
    profile: &NoiseProfile,
    params: NoiseReductionParams,
) {
    let _ = sample_rate;
    let fft_size = profile.fft_size;
    let bins = fft_size / 2 + 1;
    if profile.mean_mag.len() != bins {
        return;
    }
    let hop = (fft_size / 4).max(1);
    let k = db_to_gain(params.sensitivity_db);
    let floor_gain = db_to_gain(-params.reduction_db.abs());
    let floor_power = floor_gain * floor_gain;
    let radius = params.freq_smoothing_bands;

    for ch in channels.iter_mut() {
        let len = ch.len();
        if len == 0 {
            continue;
        }
        let mut frames = stft(ch, fft_size, hop);
        for frame in frames.iter_mut() {
            let mut gains = vec![1.0f32; bins];
            for b in 0..bins {
                let mag = frame[b].mag();
                if mag <= 1e-12 {
                    gains[b] = floor_gain;
                    continue;
                }
                let noise = k * profile.mean_mag[b];
                let signal_power = (mag * mag - noise * noise).max(floor_power * mag * mag);
                gains[b] = (signal_power.sqrt() / mag).clamp(floor_gain, 1.0);
            }
            if radius > 0 {
                // Smooth the gain curve to suppress musical noise, but
                // never pull a bin below its own unsmoothed gain:
                // plain averaging would attenuate a narrowband tone
                // whose neighbouring bins are noise-only (gain ~floor).
                let smoothed = smooth(&gains, radius);
                for (g, s) in gains.iter_mut().zip(smoothed.iter()) {
                    *g = g.max(*s);
                }
            }
            for b in 0..fft_size {
                let bin = if b < bins { b } else { fft_size - b };
                frame[b] = frame[b].scale(gains[bin]);
            }
        }
        *ch = istft(&frames, fft_size, hop, len);
    }
}

/// Moving average with radius `radius`, edges clamped.
fn smooth(values: &[f32], radius: usize) -> Vec<f32> {
    let n = values.len();
    if n == 0 || radius == 0 {
        return values.to_vec();
    }
    // Prefix sums for O(n) smoothing.
    let mut prefix = vec![0.0f64; n + 1];
    for (i, v) in values.iter().enumerate() {
        prefix[i + 1] = prefix[i] + *v as f64;
    }
    (0..n)
        .map(|i| {
            let lo = i.saturating_sub(radius);
            let hi = (i + radius + 1).min(n);
            ((prefix[hi] - prefix[lo]) / (hi - lo) as f64) as f32
        })
        .collect()
}

// ---------------------------------------------------------------------
// Spectral delete / filter
// ---------------------------------------------------------------------

/// Shared core: multiply bins in `[low_hz, high_hz]` by `gain` over the
/// sample range `[start, end)` of every channel. Only the selection is
/// transformed (with STFT padding at its edges), so content outside the
/// selection is untouched; expect frame-scale smearing at the edges.
fn spectral_gain_range(
    channels: &mut Vec<Vec<f32>>,
    sample_rate: u32,
    start: usize,
    end: usize,
    low_hz: f32,
    high_hz: f32,
    gain: f32,
    fft_size: usize,
) {
    let fft_size = next_pow2(fft_size);
    let hop = (fft_size / 4).max(1);
    let (lo, hi) = if low_hz <= high_hz {
        (low_hz, high_hz)
    } else {
        (high_hz, low_hz)
    };
    for ch in channels.iter_mut() {
        let s = start.min(ch.len());
        let e = end.min(ch.len()).max(s);
        if e <= s {
            continue;
        }
        let segment: Vec<f32> = ch[s..e].to_vec();
        let mut frames = stft(&segment, fft_size, hop);
        for frame in frames.iter_mut() {
            for (b, slot) in frame.iter_mut().enumerate() {
                let bin = if b <= fft_size / 2 { b } else { fft_size - b };
                let freq = bin as f32 * sample_rate as f32 / fft_size as f32;
                if freq >= lo && freq <= hi {
                    *slot = slot.scale(gain);
                }
            }
        }
        let processed = istft(&frames, fft_size, hop, segment.len());
        ch[s..e].copy_from_slice(&processed);
    }
}

/// Spectral delete: zero all frequency content in `[low_hz, high_hz]`
/// over the sample range `[start, end)` (Audacity's Spectral Delete).
pub fn spectral_delete(
    channels: &mut Vec<Vec<f32>>,
    sample_rate: u32,
    start: usize,
    end: usize,
    low_hz: f32,
    high_hz: f32,
    fft_size: usize,
) {
    spectral_gain_range(
        channels,
        sample_rate,
        start,
        end,
        low_hz,
        high_hz,
        0.0,
        fft_size,
    );
}

/// Spectral filter: apply `gain_db` (positive boosts, negative cuts)
/// to `[low_hz, high_hz]` over the sample range `[start, end)`.
pub fn spectral_filter(
    channels: &mut Vec<Vec<f32>>,
    sample_rate: u32,
    start: usize,
    end: usize,
    low_hz: f32,
    high_hz: f32,
    gain_db: f32,
    fft_size: usize,
) {
    spectral_gain_range(
        channels,
        sample_rate,
        start,
        end,
        low_hz,
        high_hz,
        db_to_gain(gain_db),
        fft_size,
    );
}

// ---------------------------------------------------------------------
// Plot spectrum
// ---------------------------------------------------------------------

/// Spectrum plot data (Audacity's "Plot Spectrum"): Welch-averaged
/// magnitude spectrum of a mono signal, resampled onto `points`
/// log-spaced frequencies from 20 Hz to Nyquist. Returns
/// `(freq_hz, magnitude_db)` pairs; a full-scale sine reads ~0 dB at
/// its peak. Floored at -120 dB.
pub fn plot_spectrum(
    samples: &[f32],
    sample_rate: u32,
    fft_size: usize,
    points: usize,
) -> Vec<(f32, f32)> {
    let fft_size = next_pow2(fft_size);
    let bins = fft_size / 2 + 1;
    let hop = (fft_size / 2).max(1);
    let frames = stft(samples, fft_size, hop);
    let mut power = vec![0.0f64; bins];
    for frame in &frames {
        for (b, c) in frame[..bins].iter().enumerate() {
            power[b] += c.mag_sq() as f64;
        }
    }
    let norm = 4.0 / fft_size as f32;
    let bin_db: Vec<f32> = power
        .iter()
        .map(|p| {
            let mag = (*p / frames.len().max(1) as f64).sqrt() as f32 * norm;
            gain_to_db(mag.max(1e-6)).max(-120.0)
        })
        .collect();

    let nyquist = sample_rate as f32 / 2.0;
    let min_freq = 20.0f32.min(nyquist);
    let points = points.max(2);
    // Each log-spaced point reports the peak bin in its frequency
    // interval (half a step either side in log domain). Plain
    // interpolation would miss narrow peaks that fall between points,
    // under-reading a tone by tens of dB at high frequencies where
    // the log step spans many FFT bins.
    let step_ratio = (nyquist / min_freq).powf(1.0 / (points - 1) as f32);
    let half_step = step_ratio.sqrt();
    let bin_hz = sample_rate.max(1) as f32 / fft_size as f32;
    (0..points)
        .map(|i| {
            let t = i as f32 / (points - 1) as f32;
            let freq = min_freq * (nyquist / min_freq).powf(t);
            let lo = ((freq / half_step) / bin_hz).floor() as usize;
            let hi = (((freq * half_step) / bin_hz).ceil() as usize).min(bins - 1);
            let lo = lo.min(hi);
            let peak = bin_db[lo..=hi].iter().fold(f32::MIN, |m, &v| m.max(v));
            (freq, peak)
        })
        .collect()
}

// ---------------------------------------------------------------------
// LUFS (ITU-R BS.1770 K-weighting, simplified gating)
// ---------------------------------------------------------------------

/// One biquad section with `f64` coefficients for the K-weighting
/// filters (coefficients are small differences of large terms, so f32
/// would lose precision at low frequencies).
#[derive(Clone, Copy)]
struct Biquad64 {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl Biquad64 {
    fn process(&mut self, x: f64) -> f64 {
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

/// BS.1770 K-weighting pre-filter (high shelf) for any sample rate,
/// using the generalized coefficients from the standard's derivation.
fn k_weighting_shelf(sample_rate: u32) -> Biquad64 {
    let f0 = 1681.974_450_955_533f64;
    let g = 3.999_843_853_973_347f64;
    let q = 0.707_175_236_955_419_6f64;
    let k = (std::f64::consts::PI * f0 / sample_rate as f64).tan();
    let vh = 10f64.powf(g / 20.0);
    let vb = vh.powf(0.499_666_774_154_541_6);
    let a0 = 1.0 + k / q + k * k;
    Biquad64 {
        b0: (vh + vb * k / q + k * k) / a0,
        b1: 2.0 * (k * k - vh) / a0,
        b2: (vh - vb * k / q + k * k) / a0,
        a1: 2.0 * (k * k - 1.0) / a0,
        a2: (1.0 - k / q + k * k) / a0,
        x1: 0.0,
        x2: 0.0,
        y1: 0.0,
        y2: 0.0,
    }
}

/// BS.1770 RLB high-pass filter for any sample rate.
fn k_weighting_rlb(sample_rate: u32) -> Biquad64 {
    let f0 = 38.135_470_876_024_44f64;
    let q = 0.500_327_037_323_877_3f64;
    let k = (std::f64::consts::PI * f0 / sample_rate as f64).tan();
    let a0 = 1.0 + k / q + k * k;
    Biquad64 {
        b0: 1.0,
        b1: -2.0,
        b2: 1.0,
        a1: 2.0 * (k * k - 1.0) / a0,
        a2: (1.0 - k / q + k * k) / a0,
        x1: 0.0,
        x2: 0.0,
        y1: 0.0,
        y2: 0.0,
    }
}

/// Integrated loudness in LUFS per ITU-R BS.1770: K-weighting
/// (pre-filter shelf + RLB high-pass) per channel, 400 ms blocks with
/// 75% overlap, absolute gate at -70 LUFS and relative gate 10 LU
/// below the absolute-gated result.
///
/// Simplifications versus a certified meter, documented for honesty:
/// channel weights are 1.0 for the first three channels and 1.41 for
/// channels 4-5 (surround positions assumed; extra channels weight
/// 1.0), there is no true-peak oversampling, and material shorter
/// than one 400 ms block is measured as a single block. Silence (or
/// empty input) returns `f32::NEG_INFINITY`.
pub fn measure_lufs_integrated(channels: &[Vec<f32>], sample_rate: u32) -> f32 {
    if channels.is_empty() || sample_rate == 0 {
        return f32::NEG_INFINITY;
    }
    let len = channels.iter().map(|c| c.len()).min().unwrap_or(0);
    if len == 0 {
        return f32::NEG_INFINITY;
    }
    let weights: Vec<f64> = (0..channels.len())
        .map(|i| if i == 3 || i == 4 { 1.41 } else { 1.0 })
        .collect();

    // K-weight every channel once, keeping squared samples.
    let mut weighted_sq: Vec<Vec<f64>> = Vec::with_capacity(channels.len());
    for ch in channels {
        let mut shelf = k_weighting_shelf(sample_rate);
        let mut rlb = k_weighting_rlb(sample_rate);
        weighted_sq.push(
            ch[..len]
                .iter()
                .map(|&x| {
                    let y = rlb.process(shelf.process(x as f64));
                    y * y
                })
                .collect(),
        );
    }

    // Block mean-square sums (summed over weighted channels).
    let block = ((0.4 * sample_rate as f64) as usize).clamp(1, len);
    let hop = ((0.1 * sample_rate as f64) as usize).max(1);
    let mut block_energy: Vec<f64> = Vec::new();
    let mut start = 0usize;
    loop {
        let end = (start + block).min(len);
        let n = (end - start).max(1) as f64;
        let mut sum = 0.0f64;
        for (ci, sq) in weighted_sq.iter().enumerate() {
            sum += weights[ci] * sq[start..end].iter().sum::<f64>() / n;
        }
        block_energy.push(sum);
        if end >= len {
            break;
        }
        start += hop;
    }

    let loudness = |energy: f64| -0.691 + 10.0 * energy.max(1e-12).log10();
    // Absolute gate.
    let abs_gated: Vec<f64> = block_energy
        .iter()
        .copied()
        .filter(|&e| loudness(e) > -70.0)
        .collect();
    if abs_gated.is_empty() {
        return f32::NEG_INFINITY;
    }
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
    // Relative gate: 10 LU below the absolute-gated integrated value.
    let relative_threshold = loudness(mean(&abs_gated)) - 10.0;
    let rel_gated: Vec<f64> = abs_gated
        .iter()
        .copied()
        .filter(|&e| loudness(e) > relative_threshold)
        .collect();
    let final_energy = if rel_gated.is_empty() {
        mean(&abs_gated)
    } else {
        mean(&rel_gated)
    };
    loudness(final_energy) as f32
}

/// Loudness-normalize to `target_lufs` (Audacity's Loudness
/// Normalization in LUFS mode), measuring with
/// [`measure_lufs_integrated`]. Gain is reduced if needed so the
/// sample peak does not exceed `ceiling_dbfs` (sample peak, not
/// oversampled true peak). Returns the gain actually applied, in dB;
/// silent input is left unchanged and returns 0.
pub fn loudness_normalize_lufs(
    channels: &mut Vec<Vec<f32>>,
    sample_rate: u32,
    target_lufs: f32,
    ceiling_dbfs: f32,
) -> f32 {
    let measured = measure_lufs_integrated(channels, sample_rate);
    if !measured.is_finite() {
        return 0.0;
    }
    let peak = channels
        .iter()
        .flat_map(|c| c.iter())
        .fold(0.0f32, |m, s| m.max(s.abs()));
    let mut gain_db = target_lufs - measured;
    if peak > 0.0 {
        let max_gain_db = ceiling_dbfs - gain_to_db(peak);
        gain_db = gain_db.min(max_gain_db);
    }
    let gain = db_to_gain(gain_db);
    for ch in channels.iter_mut() {
        for s in ch.iter_mut() {
            *s *= gain;
        }
    }
    gain_db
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

    /// Deterministic pseudo-noise in -1..1 (LCG), so tests are stable.
    fn noise(n: usize, seed: u32) -> Vec<f32> {
        let mut state = seed.max(1);
        (0..n)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
            })
            .collect()
    }

    #[test]
    fn fft_round_trip() {
        let mut data: Vec<Complex> = (0..256)
            .map(|i| Complex::new((i as f32 * 0.37).sin(), (i as f32 * 0.11).cos() * 0.5))
            .collect();
        let original = data.clone();
        fft(&mut data);
        ifft(&mut data);
        for (a, b) in data.iter().zip(original.iter()) {
            assert!((a.re - b.re).abs() < 1e-4, "{} vs {}", a.re, b.re);
            assert!((a.im - b.im).abs() < 1e-4);
        }
    }

    #[test]
    fn stft_istft_round_trip() {
        let sr = 44100;
        let x: Vec<f32> = sine(440.0, 0.5, sr, 0.5)
            .iter()
            .zip(noise(22050, 7).iter())
            .map(|(a, b)| a + 0.1 * b)
            .collect();
        let frames = stft(&x, 2048, 512);
        let y = istft(&frames, 2048, 512, x.len());
        assert_eq!(y.len(), x.len());
        let err = rms(&x
            .iter()
            .zip(y.iter())
            .map(|(a, b)| a - b)
            .collect::<Vec<_>>());
        assert!(err < 1e-4, "round-trip RMS error {err}");
    }

    #[test]
    fn spectrogram_peak_at_tone() {
        let sr = 44100;
        let x = sine(1000.0, 1.0, sr, 0.25);
        let spec = spectrogram(&x, sr, 2048, 512);
        assert_eq!(spec.bins(), 1025);
        let frame = &spec.magnitudes_db[spec.frames() / 2];
        let (peak_bin, peak_db) = frame.iter().enumerate().fold(
            (0, f32::MIN),
            |(bi, bv), (i, &v)| {
                if v > bv {
                    (i, v)
                } else {
                    (bi, bv)
                }
            },
        );
        assert!((spec.bin_freq(peak_bin) - 1000.0).abs() < 30.0);
        assert!(peak_db > -3.0 && peak_db < 1.0, "peak {peak_db} dB");
    }

    #[test]
    fn noise_reduction_reduces_noise_keeps_tone() {
        let sr = 44100;
        // 0.5 s noise-only (profile), then 1 s tone + same-level noise.
        let mut x = noise(22050, 42);
        for s in x.iter_mut() {
            *s *= 0.2;
        }
        let tone = sine(1000.0, 0.5, sr, 1.0);
        let nz = noise(44100, 99);
        x.extend(tone.iter().zip(nz.iter()).map(|(t, n)| t + 0.2 * n));
        let mut channels = vec![x.clone()];
        let profile = estimate_noise_profile(&channels, sr, 0, 22050, 2048);
        noise_reduction(
            &mut channels,
            sr,
            &profile,
            NoiseReductionParams {
                reduction_db: 18.0,
                sensitivity_db: 6.0,
                freq_smoothing_bands: 3,
                fft_size: 2048,
            },
        );
        let out = &channels[0];
        // Noise-only head must drop substantially.
        let head_before = rms(&x[4000..20000]);
        let head_after = rms(&out[4000..20000]);
        assert!(
            head_after < head_before * 0.45,
            "noise RMS {head_before} -> {head_after}"
        );
        // Tone section keeps most of its energy (tone RMS ~0.354).
        let tail_after = rms(&out[30000..60000]);
        assert!(tail_after > 0.28, "tone RMS after {tail_after}");
        assert!(tail_after < 0.45, "tone RMS after {tail_after}");
    }

    #[test]
    fn spectral_delete_kills_tone_in_band() {
        let sr = 44100;
        let x: Vec<f32> = sine(1000.0, 0.5, sr, 0.5)
            .iter()
            .zip(sine(4000.0, 0.5, sr, 0.5).iter())
            .map(|(a, b)| a + b)
            .collect();
        let mut channels = vec![x];
        spectral_delete(&mut channels, sr, 0, 22050, 800.0, 1200.0, 2048);
        let out = &channels[0][4000..18000];
        // Remaining signal should be ~the 4 kHz tone alone (RMS 0.354).
        let r = rms(out);
        assert!(r > 0.30 && r < 0.40, "RMS after delete {r}");
        // And a spectrum check: 1 kHz bin far below 4 kHz bin.
        let pts = plot_spectrum(&channels[0], sr, 4096, 512);
        let near = |f: f32| {
            pts.iter()
                .min_by_key(|(pf, _)| ((pf - f).abs() * 100.0) as i64)
                .unwrap()
                .1
        };
        assert!(near(1000.0) < near(4000.0) - 25.0);
    }

    #[test]
    fn spectral_filter_boosts_band() {
        let sr = 44100;
        let mut channels = vec![sine(1000.0, 0.25, sr, 0.5)];
        spectral_filter(&mut channels, sr, 0, 22050, 800.0, 1200.0, 6.0, 2048);
        let r = rms(&channels[0][4000..18000]);
        // 0.25 amplitude -> RMS 0.177, +6 dB -> ~0.354.
        assert!(r > 0.30 && r < 0.41, "RMS after +6 dB filter {r}");
    }

    #[test]
    fn plot_spectrum_log_points_peak() {
        let sr = 44100;
        let x = sine(2000.0, 0.5, sr, 0.5);
        let pts = plot_spectrum(&x, sr, 4096, 256);
        assert_eq!(pts.len(), 256);
        assert!(pts[0].0 >= 19.0 && pts[0].0 < 21.0);
        assert!((pts[255].0 - 22050.0).abs() < 1.0);
        let (pf, pdb) = pts.iter().fold(
            (0.0, f32::MIN),
            |acc, &(f, db)| if db > acc.1 { (f, db) } else { acc },
        );
        assert!((pf - 2000.0).abs() < 150.0, "peak at {pf} Hz");
        assert!(pdb > -9.0 && pdb < -3.0, "peak {pdb} dB"); // amp 0.5 = -6 dB
    }

    #[test]
    fn lufs_known_sine() {
        let sr = 48000;
        // Stereo 1 kHz sine, amplitude 0.5: K-weighting gain at 1 kHz
        // is +0.70 dB, so LUFS = -0.691 + 10*log10(2 * 0.5^2/2)
        // + 0.70 ~= -6.0 LUFS.
        let ch = sine(1000.0, 0.5, sr, 2.0);
        let lufs = measure_lufs_integrated(&[ch.clone(), ch], sr);
        assert!((lufs - (-6.0)).abs() < 0.4, "stereo LUFS {lufs}");
        // Mono is 3.01 LU lower.
        let mono = sine(1000.0, 0.5, sr, 2.0);
        let lufs_mono = measure_lufs_integrated(&[mono], sr);
        assert!((lufs_mono - (-9.0)).abs() < 0.4, "mono LUFS {lufs_mono}");
        // Silence.
        assert_eq!(
            measure_lufs_integrated(&[vec![0.0; 48000]], sr),
            f32::NEG_INFINITY
        );
    }

    #[test]
    fn loudness_normalize_hits_target() {
        let sr = 48000;
        let ch = sine(1000.0, 0.1, sr, 2.0);
        let mut channels = vec![ch.clone(), ch];
        let applied = loudness_normalize_lufs(&mut channels, sr, -14.0, -1.0);
        assert!(applied > 0.0);
        let after = measure_lufs_integrated(&channels, sr);
        assert!((after - (-14.0)).abs() < 0.2, "after {after} LUFS");
    }
}
