use crate::dsp::db_to_gain;
use crate::model::{FrameRange, Project};

/// Render the project to interleaved stereo f32. Mute and solo are honored.
/// An empty range renders the whole project.
pub fn mixdown(project: &Project, range: FrameRange) -> Vec<f32> {
    let total = project.total_frames();
    let (start, end) = if range.0 == range.1 {
        (0, total)
    } else {
        (
            range.0.min(total),
            range.1.min(total).max(range.0.min(total)),
        )
    };
    let frames = end.saturating_sub(start);
    let mut out = vec![0.0f32; frames * 2];
    let any_solo = project.any_solo();
    for track in &project.tracks {
        if track.mute || (any_solo && !track.solo) {
            continue;
        }
        let gain = db_to_gain(track.gain_db);
        let track_start = track.offset_frames;
        let track_end = track.end_frame();
        let overlap_start = start.max(track_start);
        let overlap_end = end.min(track_end);
        if overlap_start >= overlap_end {
            continue;
        }
        for frame in overlap_start..overlap_end {
            let src = frame - track_start;
            let dst = (frame - start) * 2;
            // Automation envelopes: gain points are linear multipliers,
            // pan points override track pan, both interpolated.
            let env_gain = envelope_value(&track.gain_envelope, src).unwrap_or(1.0);
            let pan = envelope_value(&track.pan_envelope, src)
                .unwrap_or(track.pan)
                .clamp(-1.0, 1.0);
            let pan_angle = (pan + 1.0) * std::f32::consts::FRAC_PI_4;
            let (pan_r, pan_l) = pan_angle.sin_cos();
            let gain = gain * env_gain;
            if track.channels.len() == 1 {
                let s = track.channels[0][src] * gain;
                out[dst] += s * pan_l * std::f32::consts::SQRT_2;
                out[dst + 1] += s * pan_r * std::f32::consts::SQRT_2;
            } else {
                out[dst] += track.channels[0][src] * gain * pan_l * std::f32::consts::SQRT_2;
                out[dst + 1] += track.channels[1][src] * gain * pan_r * std::f32::consts::SQRT_2;
            }
        }
    }
    out
}

/// Peak and RMS statistics for Analyze style reporting.
#[derive(Clone, Copy, Debug)]
pub struct AudioStats {
    pub peak: f32,
    pub peak_db: f32,
    pub rms: f32,
    pub rms_db: f32,
    pub dc_offset: f32,
    pub clipping_samples: usize,
}

pub fn stats(samples: &[f32]) -> AudioStats {
    use crate::dsp::{gain_to_db, peak, rms};
    let p = peak(samples);
    let r = rms(samples);
    let dc = if samples.is_empty() {
        0.0
    } else {
        samples.iter().sum::<f32>() / samples.len() as f32
    };
    AudioStats {
        peak: p,
        peak_db: gain_to_db(p),
        rms: r,
        rms_db: gain_to_db(r),
        dc_offset: dc,
        clipping_samples: samples.iter().filter(|s| s.abs() >= 0.999).count(),
    }
}

/// Linear interpolation over sorted (frame, value) envelope points.
pub fn envelope_value(points: &[(usize, f32)], frame: usize) -> Option<f32> {
    if points.is_empty() {
        return None;
    }
    if frame <= points[0].0 {
        return Some(points[0].1);
    }
    for pair in points.windows(2) {
        let (f0, v0) = pair[0];
        let (f1, v1) = pair[1];
        if frame <= f1 {
            if f1 == f0 {
                return Some(v1);
            }
            let t = (frame - f0) as f32 / (f1 - f0) as f32;
            return Some(v0 + (v1 - v0) * t);
        }
    }
    points.last().map(|p| p.1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Track;

    #[test]
    fn mixdown_honors_mute_solo_pan() {
        let mut p = Project::new(44_100);
        p.add_track(Track::new(0, "a", vec![vec![0.5; 100]], 44_100));
        let mut b = Track::new(0, "b", vec![vec![0.5; 100]], 44_100);
        b.mute = true;
        p.add_track(b);
        let mix = mixdown(&p, (0, 0));
        assert_eq!(mix.len(), 200);
        assert!((mix[0] - 0.5).abs() < 0.01);
        assert!((mix[1] - 0.5).abs() < 0.01);

        p.tracks[0].pan = -1.0;
        let mix = mixdown(&p, (0, 0));
        assert!(mix[0] > 0.6);
        assert!(mix[1].abs() < 0.01);
    }

    #[test]
    fn stats_reports_clipping() {
        let s = stats(&[1.0, -1.0, 0.5, 0.0]);
        assert_eq!(s.clipping_samples, 2);
        assert!((s.peak - 1.0).abs() < 1e-6);
    }
}
