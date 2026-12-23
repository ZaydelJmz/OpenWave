use crate::dsp;
use crate::dsp_extra;
use crate::model::{FrameRange, Track};

#[derive(Clone, Copy, Debug)]
pub enum Effect {
    Amplify {
        db: f32,
    },
    Normalize {
        target_db: f32,
    },
    FadeIn,
    FadeOut,
    Reverse,
    Invert,
    ChangeSpeed {
        factor: f64,
    },
    PitchShift {
        semitones: f64,
    },
    Eq3Band {
        low_db: f32,
        mid_db: f32,
        high_db: f32,
    },
    Compressor(dsp::CompressorParams),
    Limiter {
        ceiling_db: f32,
    },
    NoiseGate {
        threshold_db: f32,
    },
    Echo {
        delay_ms: f32,
        feedback: f32,
        mix: f32,
    },
    Reverb {
        room_size: f32,
        mix: f32,
    },
    RemoveDcOffset,
    StereoToMono,
    MonoToStereo,
    BassAndTreble {
        bass_db: f32,
        treble_db: f32,
    },
    LoudnessNormalize {
        target_db: f32,
    },
    TruncateSilence {
        threshold_db: f32,
        max_silence_sec: f64,
    },
    Repeat {
        count: usize,
    },
    ClickRemoval {
        threshold: f32,
    },
    ClipFix {
        threshold: f32,
    },
    Distortion {
        drive_db: f32,
        mix: f32,
    },
    Phaser {
        rate_hz: f32,
        depth: f32,
        feedback: f32,
    },
    Wahwah {
        rate_hz: f32,
        depth: f32,
    },
    Vocoder {
        carrier_hz: f32,
    },
    Paulstretch {
        factor: f64,
    },
    ChangeTempo {
        percent: f64,
    },
    SlidingStretch {
        tempo_percent: f64,
        semitones: f64,
    },
    Tremolo {
        rate_hz: f32,
        depth: f32,
    },
    HighPass {
        freq: f32,
    },
    LowPass {
        freq: f32,
    },
    Notch {
        freq: f32,
    },
}

impl Effect {
    pub fn name(&self) -> &'static str {
        match self {
            Effect::Amplify { .. } => "Amplify",
            Effect::Normalize { .. } => "Normalize",
            Effect::FadeIn => "Fade In",
            Effect::FadeOut => "Fade Out",
            Effect::Reverse => "Reverse",
            Effect::Invert => "Invert",
            Effect::ChangeSpeed { .. } => "Change Speed",
            Effect::PitchShift { .. } => "Change Pitch",
            Effect::Eq3Band { .. } => "Filter Curve EQ",
            Effect::Compressor(_) => "Compressor",
            Effect::Limiter { .. } => "Limiter",
            Effect::NoiseGate { .. } => "Noise Gate",
            Effect::Echo { .. } => "Echo",
            Effect::Reverb { .. } => "Reverb",
            Effect::RemoveDcOffset => "Remove DC Offset",
            Effect::StereoToMono => "Stereo to Mono",
            Effect::MonoToStereo => "Mono to Stereo",
            Effect::BassAndTreble { .. } => "Bass and Treble",
            Effect::LoudnessNormalize { .. } => "Loudness Normalization",
            Effect::TruncateSilence { .. } => "Truncate Silence",
            Effect::Repeat { .. } => "Repeat",
            Effect::ClickRemoval { .. } => "Click Removal",
            Effect::ClipFix { .. } => "Clip Fix",
            Effect::Distortion { .. } => "Distortion",
            Effect::Phaser { .. } => "Phaser",
            Effect::Wahwah { .. } => "Wahwah",
            Effect::Vocoder { .. } => "Vocoder",
            Effect::Paulstretch { .. } => "Paulstretch",
            Effect::ChangeTempo { .. } => "Change Tempo",
            Effect::SlidingStretch { .. } => "Sliding Stretch",
            Effect::Tremolo { .. } => "Tremolo",
            Effect::HighPass { .. } => "High-Pass Filter",
            Effect::LowPass { .. } => "Low-Pass Filter",
            Effect::Notch { .. } => "Notch Filter",
        }
    }

    /// True when the effect can change the length of the processed range.
    pub fn changes_length(&self) -> bool {
        matches!(
            self,
            Effect::ChangeSpeed { .. }
                | Effect::TruncateSilence { .. }
                | Effect::Repeat { .. }
                | Effect::Paulstretch { .. }
                | Effect::ChangeTempo { .. }
                | Effect::SlidingStretch { .. }
        )
    }
}

fn replace_range(ch: &mut Vec<f32>, start: usize, end: usize, processed: &[f32]) {
    let tail: Vec<f32> = ch.split_off(end);
    ch.truncate(start);
    ch.extend_from_slice(processed);
    ch.extend_from_slice(&tail);
}

fn clamp(track: &Track, range: FrameRange) -> FrameRange {
    let frames = track.frames();
    let start = range.0.min(frames);
    let end = range.1.min(frames).max(start);
    (start, end)
}

/// Apply an effect to a frame range of a track. An empty range means the
/// whole track.
pub fn apply_effect(track: &mut Track, range: FrameRange, effect: Effect) {
    let range = if range.0 == range.1 {
        (0, track.frames())
    } else {
        clamp(track, range)
    };
    let sr = track.sample_rate;
    match effect {
        Effect::StereoToMono => {
            if track.channels.len() > 1 {
                let frames = track.frames();
                let mut mono = vec![0.0f32; frames];
                for ch in &track.channels {
                    for (i, s) in ch.iter().enumerate() {
                        mono[i] += s / track.channels.len() as f32;
                    }
                }
                track.channels = vec![mono];
            }
            return;
        }
        Effect::MonoToStereo => {
            if track.channels.len() == 1 {
                let copy = track.channels[0].clone();
                track.channels.push(copy);
            }
            return;
        }
        _ => {}
    }
    for ch in &mut track.channels {
        let (start, end) = range;
        match effect {
            Effect::Amplify { db } => dsp::amplify(&mut ch[start..end], db),
            Effect::Normalize { target_db } => {
                dsp::normalize(&mut ch[start..end], target_db);
            }
            Effect::FadeIn => dsp::fade_in(&mut ch[start..end]),
            Effect::FadeOut => dsp::fade_out(&mut ch[start..end]),
            Effect::Reverse => dsp::reverse(&mut ch[start..end]),
            Effect::Invert => dsp::invert(&mut ch[start..end]),
            Effect::Eq3Band {
                low_db,
                mid_db,
                high_db,
            } => dsp::eq_3band(&mut ch[start..end], sr, low_db, mid_db, high_db),
            Effect::Compressor(p) => dsp::compressor(&mut ch[start..end], sr, p),
            Effect::Limiter { ceiling_db } => dsp::limiter(&mut ch[start..end], sr, ceiling_db),
            Effect::NoiseGate { threshold_db } => {
                dsp::noise_gate(&mut ch[start..end], sr, threshold_db)
            }
            Effect::Echo {
                delay_ms,
                feedback,
                mix,
            } => dsp::echo(&mut ch[start..end], sr, delay_ms, feedback, mix),
            Effect::Reverb { room_size, mix } => {
                dsp::reverb(&mut ch[start..end], sr, room_size, mix)
            }
            Effect::RemoveDcOffset => {
                dsp::remove_dc_offset(&mut ch[start..end]);
            }
            Effect::PitchShift { semitones } => {
                let processed = dsp::pitch_shift(&ch[start..end], semitones);
                ch[start..end].copy_from_slice(&processed[..end - start]);
            }
            Effect::ChangeSpeed { factor } => {
                let processed = dsp::change_speed(&ch[start..end], factor);
                let tail: Vec<f32> = ch.split_off(end);
                ch.truncate(start);
                ch.extend_from_slice(&processed);
                ch.extend_from_slice(&tail);
            }
            Effect::BassAndTreble { bass_db, treble_db } => {
                dsp_extra::bass_and_treble(&mut ch[start..end], sr, bass_db, treble_db)
            }
            Effect::LoudnessNormalize { target_db } => {
                dsp_extra::loudness_normalize(&mut ch[start..end], target_db)
            }
            Effect::ClickRemoval { threshold } => {
                dsp_extra::click_removal(&mut ch[start..end], threshold)
            }
            Effect::ClipFix { threshold } => dsp_extra::clip_fix(&mut ch[start..end], threshold),
            Effect::Distortion { drive_db, mix } => {
                dsp_extra::distortion(&mut ch[start..end], drive_db, mix)
            }
            Effect::Phaser {
                rate_hz,
                depth,
                feedback,
            } => dsp_extra::phaser(&mut ch[start..end], sr, rate_hz, depth, feedback),
            Effect::Wahwah { rate_hz, depth } => {
                dsp_extra::wahwah(&mut ch[start..end], sr, rate_hz, depth)
            }
            Effect::Vocoder { carrier_hz } => {
                dsp_extra::vocoder(&mut ch[start..end], sr, carrier_hz)
            }
            Effect::Tremolo { rate_hz, depth } => {
                dsp_extra::tremolo(&mut ch[start..end], sr, rate_hz, depth)
            }
            Effect::HighPass { freq } => dsp_extra::high_pass(&mut ch[start..end], sr, freq),
            Effect::LowPass { freq } => dsp_extra::low_pass(&mut ch[start..end], sr, freq),
            Effect::Notch { freq } => dsp_extra::notch(&mut ch[start..end], sr, freq),
            Effect::TruncateSilence {
                threshold_db,
                max_silence_sec,
            } => {
                let processed =
                    dsp_extra::truncate_silence(&ch[start..end], sr, threshold_db, max_silence_sec);
                replace_range(ch, start, end, &processed);
            }
            Effect::Repeat { count } => {
                let segment: Vec<f32> = ch[start..end].to_vec();
                let mut processed = Vec::with_capacity(segment.len() * (count + 1));
                for _ in 0..=count {
                    processed.extend_from_slice(&segment);
                }
                replace_range(ch, start, end, &processed);
            }
            Effect::Paulstretch { factor } => {
                let processed = dsp_extra::paulstretch(&ch[start..end], factor);
                replace_range(ch, start, end, &processed);
            }
            Effect::ChangeTempo { percent } => {
                let ratio = 100.0 / (100.0 + percent).max(1.0);
                let processed = dsp::time_stretch_wsola(&ch[start..end], ratio);
                replace_range(ch, start, end, &processed);
            }
            Effect::SlidingStretch {
                tempo_percent,
                semitones,
            } => {
                let ratio = 100.0 / (100.0 + tempo_percent).max(1.0);
                let stretched = dsp::time_stretch_wsola(&ch[start..end], ratio);
                let processed = dsp::pitch_shift(&stretched, semitones);
                replace_range(ch, start, end, &processed);
            }
            Effect::StereoToMono | Effect::MonoToStereo => unreachable!(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_amplify_to_selection_only() {
        let mut t = Track::new(1, "t", vec![vec![0.5; 10]], 44_100);
        apply_effect(&mut t, (2, 4), Effect::Amplify { db: -6.0206 });
        assert!((t.channels[0][0] - 0.5).abs() < 1e-6);
        assert!((t.channels[0][2] - 0.25).abs() < 0.01);
    }

    #[test]
    fn change_speed_changes_length() {
        let mut t = Track::new(1, "t", vec![vec![0.5; 1000]], 44_100);
        apply_effect(&mut t, (0, 0), Effect::ChangeSpeed { factor: 2.0 });
        assert_eq!(t.frames(), 500);
    }

    #[test]
    fn stereo_mono_conversions() {
        let mut t = Track::new(1, "t", vec![vec![1.0, 0.0], vec![0.0, 1.0]], 44_100);
        apply_effect(&mut t, (0, 0), Effect::StereoToMono);
        assert_eq!(t.channel_count(), 1);
        assert_eq!(t.channels[0], vec![0.5, 0.5]);
        apply_effect(&mut t, (0, 0), Effect::MonoToStereo);
        assert_eq!(t.channel_count(), 2);
    }
}
