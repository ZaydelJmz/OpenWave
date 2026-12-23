//! Waveform peak computation for display.
//!
//! The editor draws one vertical line per pixel column, spanning the
//! minimum to maximum sample in that column, with a darker inner line
//! spanning the RMS level. Peaks are precomputed in fixed-size buckets
//! and merged per column, so rendering stays fast on long tracks.

/// Min, max, and RMS of one bucket of samples.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PeakBucket {
    pub min: f32,
    pub max: f32,
    pub rms: f32,
}

/// Number of samples per precomputed bucket.
pub const PEAK_BUCKET: usize = 256;

/// Compute min/max/RMS buckets over `samples`.
pub fn compute_peaks(samples: &[f32], bucket: usize) -> Vec<PeakBucket> {
    let bucket = bucket.max(1);
    let mut out = Vec::with_capacity(samples.len().div_ceil(bucket));
    let mut start = 0;
    while start < samples.len() {
        let end = (start + bucket).min(samples.len());
        let slice = &samples[start..end];
        let mut min = f32::MAX;
        let mut max = f32::MIN;
        let mut sum_sq = 0.0f64;
        for &s in slice {
            min = min.min(s);
            max = max.max(s);
            sum_sq += (s as f64) * (s as f64);
        }
        out.push(PeakBucket {
            min,
            max,
            rms: (sum_sq / slice.len() as f64).sqrt() as f32,
        });
        start = end;
    }
    out
}

/// Merge the buckets covering frame range `[frame_start, frame_end)` into
/// one column peak. Returns `None` when the range is outside the audio.
pub fn column_peak(
    peaks: &[PeakBucket],
    bucket: usize,
    frame_start: f64,
    frame_end: f64,
    total_frames: usize,
) -> Option<PeakBucket> {
    if peaks.is_empty() || frame_end <= 0.0 || frame_start >= total_frames as f64 {
        return None;
    }
    let bucket = bucket.max(1) as f64;
    let first = (frame_start.max(0.0) / bucket).floor() as usize;
    let last = ((frame_end.max(0.0) / bucket).ceil() as usize).min(peaks.len());
    if first >= peaks.len() {
        return None;
    }
    let last = last.max(first + 1).min(peaks.len());
    let mut merged = PeakBucket {
        min: 0.0,
        max: 0.0,
        rms: 0.0,
    };
    let mut sum_sq = 0.0f64;
    let mut count = 0usize;
    for b in &peaks[first..last] {
        merged.min = merged.min.min(b.min);
        merged.max = merged.max.max(b.max);
        sum_sq += (b.rms as f64) * (b.rms as f64);
        count += 1;
    }
    if count > 0 {
        merged.rms = (sum_sq / count as f64).sqrt() as f32;
    }
    Some(merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peaks_min_max_rms() {
        let samples = vec![0.5, -0.25, 0.0, 1.0, -1.0, 0.25];
        let peaks = compute_peaks(&samples, 3);
        assert_eq!(peaks.len(), 2);
        assert_eq!(peaks[0].min, -0.25);
        assert_eq!(peaks[0].max, 0.5);
        let expected_rms = ((0.25f64 + 0.0625) / 3.0).sqrt() as f32;
        assert!((peaks[0].rms - expected_rms).abs() < 1e-6);
        assert_eq!(peaks[1].min, -1.0);
        assert_eq!(peaks[1].max, 1.0);
    }

    #[test]
    fn column_peak_merges_buckets() {
        let samples: Vec<f32> = (0..1000)
            .map(|i| ((i as f32) / 1000.0) * 2.0 - 1.0)
            .collect();
        let peaks = compute_peaks(&samples, PEAK_BUCKET);
        let col = column_peak(&peaks, PEAK_BUCKET, 0.0, 1000.0, 1000).unwrap();
        assert!(col.min <= -0.99);
        assert!(col.max >= 0.99);
        assert!(col.rms > 0.4 && col.rms < 0.7);
        // A narrow column inside one bucket still returns that bucket.
        let narrow = column_peak(&peaks, PEAK_BUCKET, 10.0, 11.0, 1000).unwrap();
        assert_eq!(narrow.min, peaks[0].min);
        // Outside the audio there is no column.
        assert!(column_peak(&peaks, PEAK_BUCKET, 2000.0, 2100.0, 1000).is_none());
        assert!(column_peak(&peaks, PEAK_BUCKET, -500.0, -100.0, 1000).is_none());
        assert!(column_peak(&[], PEAK_BUCKET, 0.0, 10.0, 0).is_none());
    }

    #[test]
    fn silence_peaks_are_zero() {
        let peaks = compute_peaks(&vec![0.0; 512], PEAK_BUCKET);
        assert!(peaks
            .iter()
            .all(|p| p.min == 0.0 && p.max == 0.0 && p.rms == 0.0));
    }
}
