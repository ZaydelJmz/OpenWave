//! Core support for user-facing features that Audacity added across its
//! 3.4–4.0 releases and that ruAudacity previously lacked in the core
//! library. Everything here is an independent implementation written for
//! ruAudacity; no Audacity code or text is reproduced.
//!
//! Covered here, in core (UI wiring is the GUI crate's job):
//!
//! - Non-destructive clip pitch / speed / time-stretch metadata and its
//!   rendering ([`ClipTransform`]).
//! - Automatic tempo detection from a file name or from audio analysis,
//!   plus aligning a clip to a project tempo.
//! - A master effect stack applied to the whole mix.
//! - Label export/import as WebVTT and SubRip subtitles.
//! - Simple centre/side separation (the classic stereo trick; this is
//!   *not* machine-learning stem separation and is labelled as such).
//! - Custom channel mapping (for example stereo placed into a 5.1 or
//!   7.1 layout), export-multiple segment planning, and slicing a
//!   selection for export.
//! - Raw PCM import with a byte offset (offsets above 2 GB are accepted
//!   as `u64` and checked, not truncated).
//! - Play-at-speed rendering, with or without pitch preservation.
//! - Compressor/limiter gain-reduction history and factory-style presets.
//! - Multi-clip move/trim, clip groups, overlap-replacing moves, and
//!   mono/stereo channel adaptation for clips.
//! - Split-at-silences regions.
//! - Workspace presets, accent/clip colours, per-project snap settings
//!   (including frame-rate snapping), and waveform thumbnails for a
//!   home/recent-projects screen.

use serde::{Deserialize, Serialize};

use crate::advanced::{Clip, ClipTrack, EffectStack};
use crate::dsp::{change_speed, db_to_gain, gain_to_db, pitch_shift, time_stretch_wsola};
use crate::dsp_extra::find_sounds;
use crate::effects::Effect;
use crate::mix::mixdown;
use crate::model::{FrameRange, Marker, Project};

// ---------------------------------------------------------------------------
// Non-destructive clip pitch / speed / stretch
// ---------------------------------------------------------------------------

/// Non-destructive clip transform metadata.
///
/// The three controls are independent, matching the mental model of a
/// clip "pitch and speed" dialog plus edge time-stretching:
///
/// - `pitch_semitones`: pitch shift that keeps duration.
/// - `stretch_ratio`: output duration divided by input duration, pitch
///   preserved (`2.0` = twice as long).
/// - `speed_factor`: varispeed (`2.0` = twice as fast, half as long,
///   pitch up one octave as a side effect).
///
/// Rendering never mutates the source clip; [`ClipTransform::render_clip`]
/// returns a new clip.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipTransform {
    pub pitch_semitones: f64,
    pub stretch_ratio: f64,
    pub speed_factor: f64,
}

impl Default for ClipTransform {
    fn default() -> Self {
        Self::identity()
    }
}

impl ClipTransform {
    pub fn identity() -> Self {
        Self {
            pitch_semitones: 0.0,
            stretch_ratio: 1.0,
            speed_factor: 1.0,
        }
    }

    pub fn pitch(semitones: f64) -> Self {
        Self {
            pitch_semitones: semitones,
            ..Self::identity()
        }
    }

    pub fn stretch(ratio: f64) -> Self {
        Self {
            stretch_ratio: ratio,
            ..Self::identity()
        }
    }

    pub fn speed(factor: f64) -> Self {
        Self {
            speed_factor: factor,
            ..Self::identity()
        }
    }

    /// Transform that makes a loop recorded at `source_bpm` play in time
    /// with a project at `project_bpm`, pitch preserved. A 120 BPM loop
    /// in a 60 BPM project must last twice as long, so the stretch ratio
    /// is `source / project`.
    pub fn for_tempo(source_bpm: f64, project_bpm: f64) -> Self {
        if source_bpm <= 0.0 || project_bpm <= 0.0 {
            return Self::identity();
        }
        Self::stretch(source_bpm / project_bpm)
    }

    /// Clamp to ranges the renderers can honour: pitch ±24 semitones,
    /// stretch and speed within 0.1×–10×. Non-finite values fall back
    /// to the identity for that control.
    pub fn sanitized(self) -> Self {
        fn clamp_or(value: f64, lo: f64, hi: f64, fallback: f64) -> f64 {
            if value.is_finite() {
                value.clamp(lo, hi)
            } else {
                fallback
            }
        }
        Self {
            pitch_semitones: clamp_or(self.pitch_semitones, -24.0, 24.0, 0.0),
            stretch_ratio: clamp_or(self.stretch_ratio, 0.1, 10.0, 1.0),
            speed_factor: clamp_or(self.speed_factor, 0.1, 10.0, 1.0),
        }
    }

    pub fn is_identity(&self) -> bool {
        let t = self.sanitized();
        t.pitch_semitones == 0.0 && t.stretch_ratio == 1.0 && t.speed_factor == 1.0
    }

    /// Output frame count for an input of `input_frames` frames.
    pub fn effective_frames(&self, input_frames: usize) -> usize {
        let t = self.sanitized();
        ((input_frames as f64) * t.stretch_ratio / t.speed_factor)
            .round()
            .max(0.0) as usize
    }

    /// Net pitch change in semitones, including the varispeed side
    /// effect of `speed_factor`.
    pub fn effective_pitch_semitones(&self) -> f64 {
        let t = self.sanitized();
        t.pitch_semitones + 12.0 * t.speed_factor.log2()
    }

    /// Short indicator text for a clip header, e.g. `+2 st · 1.25×`.
    /// Empty for the identity transform.
    pub fn indicator_label(&self) -> String {
        let t = self.sanitized();
        let mut parts = Vec::new();
        if t.pitch_semitones != 0.0 {
            parts.push(format!("{:+.0} st", t.pitch_semitones));
        }
        if t.stretch_ratio != 1.0 {
            parts.push(format!("{:.2}× stretch", t.stretch_ratio));
        }
        if t.speed_factor != 1.0 {
            parts.push(format!("{:.2}× speed", t.speed_factor));
        }
        parts.join(" · ")
    }

    /// Render deinterleaved channels through the transform. The input
    /// is not modified.
    pub fn render_channels(&self, channels: &[Vec<f32>]) -> Vec<Vec<f32>> {
        let t = self.sanitized();
        if t.is_identity() {
            return channels.to_vec();
        }
        channels
            .iter()
            .map(|ch| {
                let mut out = ch.clone();
                if t.pitch_semitones != 0.0 {
                    out = pitch_shift(&out, t.pitch_semitones);
                }
                if t.stretch_ratio != 1.0 {
                    out = time_stretch_wsola(&out, t.stretch_ratio);
                }
                if t.speed_factor != 1.0 {
                    out = change_speed(&out, t.speed_factor);
                }
                out
            })
            .collect()
    }

    /// Render a clip through the transform, returning a new clip with
    /// the same id, name, start position, and sample rate. The source
    /// clip is left untouched (non-destructive).
    pub fn render_clip(&self, clip: &Clip) -> Clip {
        Clip::new(
            clip.id,
            clip.name.clone(),
            clip.start_frames,
            self.render_channels(&clip.channels),
            clip.sample_rate,
        )
    }
}

// ---------------------------------------------------------------------------
// Automatic tempo detection
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TempoEstimate {
    pub bpm: f64,
    /// 0.0–1.0; how strongly the onset pattern repeats at this tempo.
    pub confidence: f64,
}

/// Parse a tempo written in text, as in a file name such as
/// `drum loop 123 bpm.wav` or a tag value `BPM: 98.5`. Returns `None`
/// when no plausible tempo (20–300 BPM) is present.
pub fn parse_bpm_from_text(text: &str) -> Option<f64> {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut search_from = 0;
    while let Some(rel) = lower[search_from..].find("bpm") {
        let at = search_from + rel;
        // Number before "bpm" (allowing spaces, '-', '_', '=').
        let mut end = at;
        while end > 0 && matches!(bytes[end - 1], b' ' | b'-' | b'_' | b'=' | b':') {
            end -= 1;
        }
        let mut start = end;
        while start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.') {
            start -= 1;
        }
        if start < end {
            if let Ok(bpm) = lower[start..end].parse::<f64>() {
                if (20.0..=300.0).contains(&bpm) {
                    return Some(bpm);
                }
            }
        }
        // Number after "bpm" (allowing spaces, '-', '_', '=', ':').
        let mut start = at + 3;
        while start < bytes.len() && matches!(bytes[start], b' ' | b'-' | b'_' | b'=' | b':') {
            start += 1;
        }
        let mut end = start;
        while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'.') {
            end += 1;
        }
        if start < end {
            if let Ok(bpm) = lower[start..end].parse::<f64>() {
                if (20.0..=300.0).contains(&bpm) {
                    return Some(bpm);
                }
            }
        }
        search_from = at + 3;
    }
    None
}

/// Estimate tempo from audio by autocorrelating an onset-strength
/// envelope (positive energy changes in 10 ms hops) over the lag range
/// for 40–240 BPM. This is a basic estimator: it works well on loops
/// and click-like material and can pick a double/half tempo on dense
/// mixes, which is why the confidence is reported alongside.
pub fn detect_tempo_bpm(channels: &[Vec<f32>], sample_rate: u32) -> Option<TempoEstimate> {
    if channels.is_empty() || sample_rate == 0 {
        return None;
    }
    let frames = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let hop = (sample_rate as usize / 100).max(1);
    let hops = frames / hop;
    if hops < 200 {
        return None; // under ~2 s: not enough beats to judge
    }
    // Onset envelope: positive change in per-hop RMS energy.
    let mut onset = Vec::with_capacity(hops);
    let mut prev_energy = 0.0f64;
    for h in 0..hops {
        let start = h * hop;
        let mut sum_sq = 0.0f64;
        let mut count = 0usize;
        for ch in channels {
            for i in start..(start + hop).min(ch.len()) {
                sum_sq += (ch[i] as f64) * (ch[i] as f64);
                count += 1;
            }
        }
        let energy = if count > 0 {
            (sum_sq / count as f64).sqrt()
        } else {
            0.0
        };
        onset.push((energy - prev_energy).max(0.0));
        prev_energy = energy;
    }
    let mean = onset.iter().sum::<f64>() / onset.len() as f64;
    if mean <= 1e-9 {
        return None;
    }
    for v in &mut onset {
        *v -= mean;
    }
    let variance = onset.iter().map(|v| v * v).sum::<f64>() / onset.len() as f64;
    if variance <= 1e-12 {
        return None;
    }
    // Lag in hops: 10 ms per hop, so BPM = 6000 / lag.
    let min_lag = 25usize; // 240 BPM
    let max_lag = 150usize.min(hops / 2); // 40 BPM
    if max_lag <= min_lag {
        return None;
    }
    let mut scores = Vec::with_capacity(max_lag - min_lag + 1);
    for lag in min_lag..=max_lag {
        let mut sum = 0.0f64;
        for i in 0..(hops - lag) {
            sum += onset[i] * onset[i + lag];
        }
        scores.push(sum / (hops - lag) as f64 / variance);
    }
    let best = scores.iter().copied().fold(f64::MIN, f64::max);
    if best <= 0.05 {
        return None;
    }
    // Prefer the shortest period that explains almost as much as the
    // best one, so exact click trains report their true tempo instead
    // of a multiple of the beat.
    let chosen = scores
        .iter()
        .position(|&s| s >= best * 0.9)
        .map(|i| min_lag + i)
        .unwrap_or(min_lag);
    Some(TempoEstimate {
        bpm: 6000.0 / chosen as f64,
        confidence: best.clamp(0.0, 1.0),
    })
}

/// Tempo for an imported loop: a tempo written in the file name wins,
/// otherwise audio analysis is used. `None` means "leave it alone".
pub fn loop_tempo_bpm(
    file_name: &str,
    channels: &[Vec<f32>],
    sample_rate: u32,
) -> Option<TempoEstimate> {
    if let Some(bpm) = parse_bpm_from_text(file_name) {
        return Some(TempoEstimate {
            bpm,
            confidence: 1.0,
        });
    }
    detect_tempo_bpm(channels, sample_rate)
}

// ---------------------------------------------------------------------------
// Master effects
// ---------------------------------------------------------------------------

/// Effect stack applied to the whole project mix, after every track's
/// own realtime stack. Bypass and an output gain are included.
#[derive(Clone, Debug, Default)]
pub struct MasterEffects {
    pub stack: EffectStack,
    pub bypass: bool,
    pub gain_db: f32,
}

impl MasterEffects {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, effect: Effect) -> usize {
        self.stack.add(effect)
    }

    /// Apply to deinterleaved channels in place.
    pub fn apply_channels(&self, channels: &mut Vec<Vec<f32>>, sample_rate: u32) {
        if self.bypass {
            return;
        }
        self.stack.apply_stack(channels, sample_rate);
        if self.gain_db != 0.0 {
            let gain = db_to_gain(self.gain_db);
            for ch in channels.iter_mut() {
                for s in ch.iter_mut() {
                    *s *= gain;
                }
            }
        }
    }

    /// Apply to an interleaved stereo buffer, returning a new buffer.
    pub fn apply_interleaved_stereo(&self, interleaved: &[f32], sample_rate: u32) -> Vec<f32> {
        if self.bypass {
            return interleaved.to_vec();
        }
        let mut channels = deinterleave_stereo(interleaved);
        self.apply_channels(&mut channels, sample_rate);
        interleave_stereo(&channels)
    }

    /// Mix the project down and run the result through the master stack.
    pub fn mixdown_with_master(&self, project: &Project, range: FrameRange) -> Vec<f32> {
        let mix = mixdown(project, range);
        self.apply_interleaved_stereo(&mix, project.sample_rate)
    }
}

pub fn deinterleave_stereo(interleaved: &[f32]) -> Vec<Vec<f32>> {
    let frames = interleaved.len() / 2;
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);
    for i in 0..frames {
        left.push(interleaved[i * 2]);
        right.push(interleaved[i * 2 + 1]);
    }
    vec![left, right]
}

pub fn interleave_stereo(channels: &[Vec<f32>]) -> Vec<f32> {
    let frames = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let mut out = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        for ch in 0..2 {
            out.push(
                channels
                    .get(ch)
                    .and_then(|c| c.get(i))
                    .copied()
                    .unwrap_or(0.0),
            );
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Labels as subtitles (WebVTT / SubRip)
// ---------------------------------------------------------------------------

/// A labelled region with an explicit end time, as subtitles need.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LabelRegion {
    pub start_sec: f64,
    pub end_sec: f64,
    pub text: String,
}

/// Convert point markers to regions: each region runs until the next
/// marker, and the last one until `total_duration_sec`. Markers at or
/// after the end are dropped; regions are sorted by start.
pub fn markers_to_regions(markers: &[Marker], total_duration_sec: f64) -> Vec<LabelRegion> {
    let mut sorted: Vec<&Marker> = markers.iter().collect();
    sorted.sort_by(|a, b| {
        a.time_sec
            .partial_cmp(&b.time_sec)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut regions = Vec::new();
    for (i, marker) in sorted.iter().enumerate() {
        let start = marker.time_sec.max(0.0);
        let end = sorted
            .get(i + 1)
            .map(|m| m.time_sec)
            .unwrap_or(total_duration_sec);
        if end > start {
            regions.push(LabelRegion {
                start_sec: start,
                end_sec: end,
                text: marker.label.clone(),
            });
        }
    }
    regions
}

pub fn regions_to_markers(regions: &[LabelRegion]) -> Vec<Marker> {
    regions
        .iter()
        .map(|r| Marker {
            time_sec: r.start_sec,
            label: r.text.clone(),
        })
        .collect()
}

fn format_timestamp(sec: f64, millis_separator: char) -> String {
    let total_ms = (sec.max(0.0) * 1000.0).round() as u64;
    let ms = total_ms % 1000;
    let total_s = total_ms / 1000;
    format!(
        "{:02}:{:02}:{:02}{}{:03}",
        total_s / 3600,
        (total_s / 60) % 60,
        total_s % 60,
        millis_separator,
        ms
    )
}

fn parse_timestamp(text: &str) -> Option<f64> {
    let text = text.trim().replace(',', ".");
    let mut parts = text.rsplitn(2, ':');
    let sec: f64 = parts.next()?.parse().ok()?;
    let rest = parts.next().unwrap_or("0");
    let mut rest_parts = rest.rsplitn(2, ':');
    let min: f64 = rest_parts.next()?.parse().ok()?;
    let hour: f64 = match rest_parts.next() {
        Some(h) => h.parse().ok()?,
        None => 0.0,
    };
    Some(hour * 3600.0 + min * 60.0 + sec)
}

fn sorted_regions(regions: &[LabelRegion]) -> Vec<LabelRegion> {
    let mut out: Vec<LabelRegion> = regions
        .iter()
        .filter(|r| r.end_sec > r.start_sec)
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        a.start_sec
            .partial_cmp(&b.start_sec)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// Serialise label regions as a WebVTT subtitle file.
pub fn export_labels_webvtt(regions: &[LabelRegion]) -> String {
    let mut out = String::from("WEBVTT\n\n");
    for region in sorted_regions(regions) {
        out += &format!(
            "{} --> {}\n{}\n\n",
            format_timestamp(region.start_sec, '.'),
            format_timestamp(region.end_sec, '.'),
            region.text.replace("-->", "->")
        );
    }
    out
}

/// Serialise label regions as a SubRip (.srt) subtitle file.
pub fn export_labels_subrip(regions: &[LabelRegion]) -> String {
    let mut out = String::new();
    for (i, region) in sorted_regions(regions).iter().enumerate() {
        out += &format!(
            "{}\n{} --> {}\n{}\n\n",
            i + 1,
            format_timestamp(region.start_sec, ','),
            format_timestamp(region.end_sec, ','),
            region.text
        );
    }
    out
}

/// Parse a SubRip subtitle file into label regions. Malformed blocks
/// are skipped rather than failing the whole import.
pub fn import_labels_subrip(text: &str) -> Vec<LabelRegion> {
    parse_subtitle_blocks(text)
}

/// Parse a WebVTT subtitle file into label regions.
pub fn import_labels_webvtt(text: &str) -> Vec<LabelRegion> {
    let body = text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .lines()
        .skip_while(|line| !line.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    parse_subtitle_blocks(&body)
}

fn parse_subtitle_blocks(text: &str) -> Vec<LabelRegion> {
    let mut regions = Vec::new();
    for block in text.replace("\r\n", "\n").split("\n\n") {
        let lines: Vec<&str> = block.lines().filter(|l| !l.trim().is_empty()).collect();
        let Some(timing_at) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let timing = lines[timing_at];
        let Some((start_text, end_text)) = timing.split_once("-->") else {
            continue;
        };
        // WebVTT cue settings may follow the end time; keep the first token.
        let end_token = end_text.split_whitespace().next().unwrap_or("");
        let (Some(start_sec), Some(end_sec)) =
            (parse_timestamp(start_text), parse_timestamp(end_token))
        else {
            continue;
        };
        if end_sec <= start_sec {
            continue;
        }
        regions.push(LabelRegion {
            start_sec,
            end_sec,
            text: lines[timing_at + 1..].join("\n"),
        });
    }
    sorted_regions(&regions)
}

// ---------------------------------------------------------------------------
// Centre / side separation (simple stereo trick, not ML stems)
// ---------------------------------------------------------------------------

/// Mid/side encode: mid is what both channels share, side is how they
/// differ. Returns `(mid, side)`, each one channel.
pub fn mid_side_encode(left: &[f32], right: &[f32]) -> (Vec<f32>, Vec<f32>) {
    let frames = left.len().max(right.len());
    let mut mid = Vec::with_capacity(frames);
    let mut side = Vec::with_capacity(frames);
    for i in 0..frames {
        let l = left.get(i).copied().unwrap_or(0.0);
        let r = right.get(i).copied().unwrap_or(0.0);
        mid.push((l + r) * 0.5);
        side.push((l - r) * 0.5);
    }
    (mid, side)
}

pub fn mid_side_decode(mid: &[f32], side: &[f32]) -> (Vec<f32>, Vec<f32>) {
    let frames = mid.len().max(side.len());
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);
    for i in 0..frames {
        let m = mid.get(i).copied().unwrap_or(0.0);
        let s = side.get(i).copied().unwrap_or(0.0);
        left.push(m + s);
        right.push(m - s);
    }
    (left, right)
}

/// Split a stereo mix into a centre part (material common to both
/// channels, typically a lead vocal) and a side part (everything
/// else). This is the classic centre-extraction trick: it only works
/// when the centre material really is identical in both channels, and
/// it is *not* a substitute for ML stem separation. Mono input yields
/// the signal as centre and silence as side.
pub fn separate_center_side(channels: &[Vec<f32>]) -> (Vec<Vec<f32>>, Vec<Vec<f32>>) {
    if channels.len() < 2 {
        let mono = channels.first().cloned().unwrap_or_default();
        let silence = vec![0.0; mono.len()];
        return (vec![mono.clone(), mono], vec![silence.clone(), silence]);
    }
    let (mid, side) = mid_side_encode(&channels[0], &channels[1]);
    let center = vec![mid.clone(), mid];
    let side_stereo = vec![side.clone(), side.iter().map(|s| -s).collect()];
    (center, side_stereo)
}

/// Keep only the centre material (see [`separate_center_side`]).
pub fn center_isolate(channels: &[Vec<f32>]) -> Vec<Vec<f32>> {
    separate_center_side(channels).0
}

/// Remove the centre material, keeping the sides (the old "vocal
/// reduction" idea; see [`separate_center_side`] for its limits).
pub fn side_isolate(channels: &[Vec<f32>]) -> Vec<Vec<f32>> {
    separate_center_side(channels).1
}

// ---------------------------------------------------------------------------
// Channel mapping, export-multiple planning, selection slicing
// ---------------------------------------------------------------------------

/// Build output channels from a mapping: entry `i` is the source
/// channel index for output channel `i`, or `None` for silence. This
/// is the core of custom export mapping (for example placing stereo
/// into the front pair of a 5.1 layout).
pub fn map_channels(channels: &[Vec<f32>], mapping: &[Option<usize>]) -> Vec<Vec<f32>> {
    let frames = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    mapping
        .iter()
        .map(|source| match source {
            Some(index) if *index < channels.len() => {
                let mut ch = channels[*index].clone();
                ch.resize(frames, 0.0);
                ch
            }
            _ => vec![0.0; frames],
        })
        .collect()
}

/// Mapping that places a stereo source in the front-left/front-right
/// of a 5.1 layout (L, R, C, LFE, Ls, Rs), other channels silent.
pub fn stereo_to_5_1_mapping() -> Vec<Option<usize>> {
    vec![Some(0), Some(1), None, None, None, None]
}

/// Mapping that places a stereo source in the front pair of a 7.1
/// layout (L, R, C, LFE, Ls, Rs, Lb, Rb), other channels silent.
pub fn stereo_to_7_1_mapping() -> Vec<Option<usize>> {
    vec![Some(0), Some(1), None, None, None, None, None, None]
}

/// Downmix any channel count to stereo. For 5.1-style layouts the
/// centre and surround channels are folded in at -3 dB; mono is
/// duplicated; stereo passes through.
pub fn downmix_to_stereo(channels: &[Vec<f32>]) -> Vec<Vec<f32>> {
    let frames = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let at = |ch: usize, i: usize| {
        channels
            .get(ch)
            .and_then(|c| c.get(i))
            .copied()
            .unwrap_or(0.0)
    };
    let mut left = vec![0.0f32; frames];
    let mut right = vec![0.0f32; frames];
    match channels.len() {
        0 => {}
        1 => {
            left.copy_from_slice(&channels[0][..frames.min(channels[0].len())]);
            right.clone_from(&left);
        }
        2 => {
            for i in 0..frames {
                left[i] = at(0, i);
                right[i] = at(1, i);
            }
        }
        n => {
            let fold = std::f32::consts::FRAC_1_SQRT_2;
            for i in 0..frames {
                left[i] = at(0, i);
                right[i] = at(1, i);
                if n >= 3 {
                    left[i] += at(2, i) * fold;
                    right[i] += at(2, i) * fold;
                }
                // LFE (index 3) is dropped, surrounds fold to their side.
                if n >= 5 {
                    left[i] += at(4, i) * fold;
                }
                if n >= 6 {
                    right[i] += at(5, i) * fold;
                }
                if n >= 7 {
                    left[i] += at(6, i) * fold;
                }
                if n >= 8 {
                    right[i] += at(7, i) * fold;
                }
            }
        }
    }
    vec![left, right]
}

/// One file of an export-multiple run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportSegment {
    pub name: String,
    pub start_frame: usize,
    pub end_frame: usize,
}

/// File-system-safe version of a track/label name for export.
pub fn sanitize_export_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "untitled".to_string()
    } else {
        trimmed.to_string()
    }
}

fn dedupe_names(segments: &mut [ExportSegment]) {
    let mut seen: Vec<String> = Vec::new();
    for segment in segments.iter_mut() {
        let base = segment.name.clone();
        let mut candidate = base.clone();
        let mut suffix = 2;
        while seen.contains(&candidate) {
            candidate = format!("{base}-{suffix}");
            suffix += 1;
        }
        seen.push(candidate.clone());
        segment.name = candidate;
    }
}

/// Export-multiple by label: one segment per marker, running to the
/// next marker (the last runs to `total_frames`).
pub fn export_segments_by_label(
    markers: &[Marker],
    sample_rate: u32,
    total_frames: usize,
) -> Vec<ExportSegment> {
    let regions = markers_to_regions(markers, total_frames as f64 / sample_rate.max(1) as f64);
    let mut segments: Vec<ExportSegment> = regions
        .iter()
        .map(|r| ExportSegment {
            name: sanitize_export_name(&r.text),
            start_frame: (r.start_sec * sample_rate as f64).round() as usize,
            end_frame: ((r.end_sec * sample_rate as f64).round() as usize).min(total_frames),
        })
        .filter(|s| s.end_frame > s.start_frame)
        .collect();
    dedupe_names(&mut segments);
    segments
}

/// Export-multiple by track: one segment per track, spanning the
/// track's place on the timeline.
pub fn export_segments_by_track(project: &Project) -> Vec<ExportSegment> {
    let mut segments: Vec<ExportSegment> = project
        .tracks
        .iter()
        .map(|t| ExportSegment {
            name: sanitize_export_name(&t.name),
            start_frame: t.offset_frames,
            end_frame: t.end_frame(),
        })
        .collect();
    dedupe_names(&mut segments);
    segments
}

/// Slice deinterleaved channels to a frame range (export-selected).
/// Out-of-range ends are clamped; an empty range yields empty channels.
pub fn slice_channels(channels: &[Vec<f32>], range: FrameRange) -> Vec<Vec<f32>> {
    channels
        .iter()
        .map(|ch| {
            let start = range.0.min(ch.len());
            let end = range.1.min(ch.len()).max(start);
            ch[start..end].to_vec()
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Raw PCM import
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawSampleFormat {
    U8,
    I16,
    I24,
    I32,
    F32,
    F64,
}

impl RawSampleFormat {
    pub fn bytes_per_sample(&self) -> usize {
        match self {
            RawSampleFormat::U8 => 1,
            RawSampleFormat::I16 => 2,
            RawSampleFormat::I24 => 3,
            RawSampleFormat::I32 | RawSampleFormat::F32 => 4,
            RawSampleFormat::F64 => 8,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RawImportOptions {
    pub sample_rate: u32,
    pub channels: usize,
    pub format: RawSampleFormat,
    pub big_endian: bool,
    /// Byte offset into the data where audio starts. `u64` so offsets
    /// above 2 GB are representable and checked, never truncated.
    pub offset_bytes: u64,
}

impl Default for RawImportOptions {
    fn default() -> Self {
        Self {
            sample_rate: 44_100,
            channels: 2,
            format: RawSampleFormat::I16,
            big_endian: false,
            offset_bytes: 0,
        }
    }
}

/// Decode headerless PCM from `bytes` into deinterleaved channels.
/// A trailing partial frame is ignored.
pub fn import_raw_bytes(bytes: &[u8], options: &RawImportOptions) -> Result<Vec<Vec<f32>>, String> {
    if options.channels == 0 {
        return Err("Raw import: channel count must not be zero".to_string());
    }
    if options.sample_rate == 0 {
        return Err("Raw import: sample rate must not be zero".to_string());
    }
    let offset = usize::try_from(options.offset_bytes)
        .map_err(|_| "Raw import: offset is too large for this platform".to_string())?;
    if offset > bytes.len() {
        return Err(format!(
            "Raw import: offset {} is beyond the {} available bytes",
            options.offset_bytes,
            bytes.len()
        ));
    }
    let data = &bytes[offset..];
    let sample_bytes = options.format.bytes_per_sample();
    let frame_bytes = sample_bytes * options.channels;
    let frames = data.len() / frame_bytes;
    let mut channels = vec![Vec::with_capacity(frames); options.channels];
    for frame in 0..frames {
        for (ch, channel) in channels.iter_mut().enumerate() {
            let at = frame * frame_bytes + ch * sample_bytes;
            channel.push(decode_raw_sample(
                &data[at..at + sample_bytes],
                options.format,
                options.big_endian,
            ));
        }
    }
    Ok(channels)
}

fn decode_raw_sample(bytes: &[u8], format: RawSampleFormat, big_endian: bool) -> f32 {
    fn ordered<const N: usize>(bytes: &[u8], big_endian: bool) -> [u8; N] {
        let mut out = [0u8; N];
        out.copy_from_slice(&bytes[..N]);
        if big_endian {
            out.reverse();
        }
        out
    }
    match format {
        RawSampleFormat::U8 => (bytes[0] as f32 - 128.0) / 128.0,
        RawSampleFormat::I16 => i16::from_le_bytes(ordered(bytes, big_endian)) as f32 / 32_768.0,
        RawSampleFormat::I24 => {
            let b = ordered::<3>(bytes, big_endian);
            let value = (b[0] as i32) | ((b[1] as i32) << 8) | ((b[2] as i32) << 16);
            let signed = if value & 0x80_0000 != 0 {
                value - 0x100_0000
            } else {
                value
            };
            signed as f32 / 8_388_608.0
        }
        RawSampleFormat::I32 => {
            i32::from_le_bytes(ordered(bytes, big_endian)) as f32 / 2_147_483_648.0
        }
        RawSampleFormat::F32 => f32::from_le_bytes(ordered(bytes, big_endian)),
        RawSampleFormat::F64 => f64::from_le_bytes(ordered(bytes, big_endian)) as f32,
    }
}

// ---------------------------------------------------------------------------
// Play at speed
// ---------------------------------------------------------------------------

/// Render channels for play-at-speed audition. With
/// `preserve_pitch` the duration changes but pitch stays (time
/// stretch); without it this is varispeed. Factor 1.0 is a copy.
pub fn render_play_at_speed(
    channels: &[Vec<f32>],
    factor: f64,
    preserve_pitch: bool,
) -> Vec<Vec<f32>> {
    if !factor.is_finite() || factor <= 0.0 || factor == 1.0 {
        return channels.to_vec();
    }
    let factor = factor.clamp(0.1, 10.0);
    channels
        .iter()
        .map(|ch| {
            if preserve_pitch {
                time_stretch_wsola(ch, 1.0 / factor)
            } else {
                change_speed(ch, factor)
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Compressor / limiter gain-reduction history and presets
// ---------------------------------------------------------------------------

/// Per-hop gain reduction (dB, zero or negative) a compressor with the
/// given settings would apply, for a gain-reduction history display
/// when the effect runs in realtime. `hop_frames` sets the resolution.
pub fn compressor_gain_reduction_db(
    channels: &[Vec<f32>],
    sample_rate: u32,
    threshold_db: f32,
    ratio: f32,
    hop_frames: usize,
) -> Vec<f32> {
    let frames = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let hop = hop_frames.max(1);
    if frames == 0 || sample_rate == 0 {
        return Vec::new();
    }
    let hop_sec = hop as f32 / sample_rate as f32;
    // 10 ms attack, 100 ms release envelope follower, per hop.
    let attack = (-hop_sec / 0.010).exp();
    let release = (-hop_sec / 0.100).exp();
    let ratio = ratio.max(1.0);
    let mut env = 0.0f32;
    let mut out = Vec::with_capacity(frames.div_ceil(hop));
    let mut start = 0;
    while start < frames {
        let end = (start + hop).min(frames);
        let mut peak = 0.0f32;
        for ch in channels {
            for i in start..end.min(ch.len()) {
                peak = peak.max(ch[i].abs());
            }
        }
        let coeff = if peak > env { attack } else { release };
        env = coeff * env + (1.0 - coeff) * peak;
        let over = gain_to_db(env.max(1e-9)) - threshold_db;
        out.push(if over > 0.0 {
            -over * (1.0 - 1.0 / ratio)
        } else {
            0.0
        });
        start = end;
    }
    out
}

/// Gain-reduction history for a limiter ceiling (infinite ratio).
pub fn limiter_gain_reduction_db(
    channels: &[Vec<f32>],
    sample_rate: u32,
    ceiling_db: f32,
    hop_frames: usize,
) -> Vec<f32> {
    compressor_gain_reduction_db(channels, sample_rate, ceiling_db, f32::INFINITY, hop_frames)
        .into_iter()
        .map(|gr| if gr.is_finite() { gr } else { 0.0 })
        .collect()
}

/// Named starting points for the compressor, in the spirit of factory
/// presets. Values are ruAudacity's own.
pub fn compressor_presets() -> Vec<(&'static str, crate::dsp::CompressorParams)> {
    use crate::dsp::CompressorParams;
    vec![
        (
            "Gentle levelling",
            CompressorParams {
                threshold_db: -24.0,
                ratio: 2.0,
                attack_ms: 20.0,
                release_ms: 200.0,
                makeup_db: 2.0,
            },
        ),
        (
            "Voice",
            CompressorParams {
                threshold_db: -18.0,
                ratio: 4.0,
                attack_ms: 10.0,
                release_ms: 100.0,
                makeup_db: 3.0,
            },
        ),
        (
            "Podcast",
            CompressorParams {
                threshold_db: -16.0,
                ratio: 3.0,
                attack_ms: 5.0,
                release_ms: 150.0,
                makeup_db: 4.0,
            },
        ),
        (
            "Drums",
            CompressorParams {
                threshold_db: -12.0,
                ratio: 6.0,
                attack_ms: 2.0,
                release_ms: 80.0,
                makeup_db: 2.0,
            },
        ),
        (
            "Brick wall",
            CompressorParams {
                threshold_db: -6.0,
                ratio: 20.0,
                attack_ms: 1.0,
                release_ms: 50.0,
                makeup_db: 0.0,
            },
        ),
    ]
}

// ---------------------------------------------------------------------------
// Multi-clip editing, clip groups, overlap replace, channel adaptation
// ---------------------------------------------------------------------------

/// A named set of clips that move together.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipGroup {
    pub id: u64,
    pub name: String,
    pub clip_ids: Vec<u64>,
}

/// Move every listed clip by `delta_frames` (negative moves earlier,
/// clamped at frame 0). Returns how many clips moved.
pub fn move_clips(track: &mut ClipTrack, clip_ids: &[u64], delta_frames: i64) -> usize {
    let mut moved = 0;
    for clip in &mut track.clips {
        if clip_ids.contains(&clip.id) {
            clip.start_frames = (clip.start_frames as i64 + delta_frames).max(0) as usize;
            moved += 1;
        }
    }
    track.sort_clips();
    moved
}

/// Trim the same amounts from every listed clip. Returns how many
/// clips were trimmed.
pub fn trim_clips(
    track: &mut ClipTrack,
    clip_ids: &[u64],
    trim_start: usize,
    trim_end: usize,
) -> usize {
    let mut trimmed = 0;
    for &id in clip_ids {
        if track.trim_clip(id, trim_start, trim_end) {
            trimmed += 1;
        }
    }
    trimmed
}

/// Move a whole group by `delta_frames`. Returns how many clips moved.
pub fn move_clip_group(track: &mut ClipTrack, group: &ClipGroup, delta_frames: i64) -> usize {
    move_clips(track, &group.clip_ids, delta_frames)
}

/// Adapt a clip's channel count: mono duplicates to stereo, stereo
/// folds to mono by averaging, extra channels are dropped and missing
/// ones are silence. Returns a new clip; the source is untouched.
pub fn adapt_clip_channels(clip: &Clip, target_channels: usize) -> Clip {
    let target = target_channels.max(1);
    let channels = if clip.channels.len() == 1 && target > 1 {
        vec![clip.channels[0].clone(); target]
    } else if target == 1 && clip.channels.len() > 1 {
        let frames = clip.frames();
        let mono: Vec<f32> = (0..frames)
            .map(|i| {
                clip.channels
                    .iter()
                    .map(|c| c.get(i).copied().unwrap_or(0.0))
                    .sum::<f32>()
                    / clip.channels.len() as f32
            })
            .collect();
        vec![mono]
    } else {
        map_channels(&clip.channels, &(0..target).map(Some).collect::<Vec<_>>())
    };
    Clip::new(
        clip.id,
        clip.name.clone(),
        clip.start_frames,
        channels,
        clip.sample_rate,
    )
}

/// Move a clip to `new_start_frames`; where it lands on top of other
/// clips, the overlapped parts of those clips are removed (split or
/// trimmed) instead of blocking the move. Returns false for an
/// unknown clip id.
pub fn move_clip_replacing_overlap(
    track: &mut ClipTrack,
    clip_id: u64,
    new_start_frames: usize,
) -> bool {
    let Some(moving) = track.clip(clip_id).cloned() else {
        return false;
    };
    let new_end = new_start_frames + moving.frames();
    let mut kept: Vec<Clip> = Vec::new();
    for clip in track.clips.drain(..) {
        if clip.id == clip_id {
            continue;
        }
        let start = clip.start_frames;
        let end = clip.end_frame();
        if end <= new_start_frames || start >= new_end {
            kept.push(clip);
            continue;
        }
        // Left remainder before the moved clip.
        if start < new_start_frames {
            let keep = new_start_frames - start;
            kept.push(Clip::new(
                clip.id,
                clip.name.clone(),
                start,
                clip.channels
                    .iter()
                    .map(|ch| ch[..keep.min(ch.len())].to_vec())
                    .collect(),
                clip.sample_rate,
            ));
        }
        // Right remainder after the moved clip. When both remainders
        // exist the right one needs a fresh id.
        if end > new_end {
            let skip = new_end - start;
            let id = if start < new_start_frames {
                let id = track.next_clip_id;
                track.next_clip_id += 1;
                id
            } else {
                clip.id
            };
            kept.push(Clip::new(
                id,
                clip.name.clone(),
                new_end,
                clip.channels
                    .iter()
                    .map(|ch| ch[skip.min(ch.len())..].to_vec())
                    .collect(),
                clip.sample_rate,
            ));
        }
    }
    let mut moved = moving;
    moved.start_frames = new_start_frames;
    kept.push(moved);
    track.clips = kept;
    track.sort_clips();
    true
}

/// Sound regions separated by silence, as frame ranges, for
/// split-at-silences. Channels are mixed to mono for detection.
pub fn split_at_silences_regions(
    channels: &[Vec<f32>],
    sample_rate: u32,
    threshold_db: f32,
    min_silence_sec: f64,
) -> Vec<FrameRange> {
    if channels.is_empty() || sample_rate == 0 {
        return Vec::new();
    }
    let frames = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let mono: Vec<f32> = (0..frames)
        .map(|i| {
            channels
                .iter()
                .map(|c| c.get(i).copied().unwrap_or(0.0))
                .sum::<f32>()
                / channels.len() as f32
        })
        .collect();
    find_sounds(&mono, sample_rate, threshold_db, min_silence_sec)
        .into_iter()
        .map(|(start, end)| {
            (
                (start * sample_rate as f64).round() as usize,
                ((end * sample_rate as f64).round() as usize).min(frames),
            )
        })
        .filter(|(start, end)| end > start)
        .collect()
}

// ---------------------------------------------------------------------------
// Workspaces, colours, snap settings, thumbnails (core models for the GUI)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RulerMode {
    Seconds,
    BeatsAndMeasures,
}

/// A saved UI layout preset. The GUI decides how to render these
/// flags; the core owns the model so layouts can be persisted with a
/// project or in preferences.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub name: String,
    pub ruler: RulerMode,
    pub show_transport: bool,
    pub show_meters: bool,
    pub show_effects_panel: bool,
    pub show_labels: bool,
}

impl Workspace {
    pub fn modern() -> Self {
        Self {
            name: "Modern".to_string(),
            ruler: RulerMode::Seconds,
            show_transport: true,
            show_meters: true,
            show_effects_panel: true,
            show_labels: true,
        }
    }

    pub fn classic() -> Self {
        Self {
            name: "Classic".to_string(),
            ruler: RulerMode::Seconds,
            show_transport: true,
            show_meters: true,
            show_effects_panel: false,
            show_labels: true,
        }
    }

    pub fn music() -> Self {
        Self {
            name: "Music".to_string(),
            ruler: RulerMode::BeatsAndMeasures,
            show_transport: true,
            show_meters: true,
            show_effects_panel: true,
            show_labels: false,
        }
    }

    pub fn presets() -> Vec<Workspace> {
        vec![Self::modern(), Self::classic(), Self::music()]
    }
}

/// An RGB colour used for the UI accent and for clip/track colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RgbColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl RgbColor {
    pub fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Parse `#rrggbb` or `rrggbb`.
    pub fn parse_hex(text: &str) -> Option<Self> {
        let hex = text.trim().strip_prefix('#').unwrap_or(text.trim());
        if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        Some(Self {
            r: u8::from_str_radix(&hex[0..2], 16).ok()?,
            g: u8::from_str_radix(&hex[2..4], 16).ok()?,
            b: u8::from_str_radix(&hex[4..6], 16).ok()?,
        })
    }

    pub fn to_hex(&self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    /// A small palette offered for clip colours.
    pub fn clip_palette() -> Vec<RgbColor> {
        [
            (0x4a, 0x90, 0xd9),
            (0xe0, 0x6c, 0x5a),
            (0x5a, 0xb8, 0x6e),
            (0xe0, 0xb3, 0x4a),
            (0x9a, 0x6e, 0xc8),
            (0x4a, 0xb8, 0xb0),
            (0xc8, 0x5a, 0x8a),
            (0x8a, 0x8a, 0x8a),
        ]
        .iter()
        .map(|&(r, g, b)| RgbColor::new(r, g, b))
        .collect()
    }
}

/// Per-project snapping behaviour.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SnapSettings {
    pub enabled: bool,
    /// Snap to individual sample boundaries.
    pub to_samples: bool,
    /// Snap to beats of the project tempo (when a tempo is given).
    pub to_beats: bool,
    /// Frame rate for timecode snapping, e.g. 29.97 for NTSC.
    /// `None` disables frame snapping.
    pub frame_rate: Option<f64>,
}

impl Default for SnapSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            to_samples: true,
            to_beats: false,
            frame_rate: None,
        }
    }
}

impl SnapSettings {
    /// Snap a time in seconds according to the settings. Beat snapping
    /// (when enabled and `bpm` is given) wins over frame snapping,
    /// which wins over sample snapping.
    pub fn snap_time_sec(&self, time_sec: f64, sample_rate: u32, bpm: Option<f64>) -> f64 {
        if !self.enabled || time_sec < 0.0 {
            return time_sec.max(0.0);
        }
        if self.to_beats {
            if let Some(bpm) = bpm.filter(|b| *b > 0.0) {
                let beat_sec = 60.0 / bpm;
                return (time_sec / beat_sec).round() * beat_sec;
            }
        }
        if let Some(fps) = self.frame_rate.filter(|f| *f > 0.0) {
            return (time_sec * fps).round() / fps;
        }
        if self.to_samples && sample_rate > 0 {
            return (time_sec * sample_rate as f64).round() / sample_rate as f64;
        }
        time_sec
    }
}

/// Min/max peak pairs for a waveform thumbnail of `width` columns,
/// as shown for recent projects on a home screen.
pub fn waveform_thumbnail(channels: &[Vec<f32>], width: usize) -> Vec<(f32, f32)> {
    let frames = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    if width == 0 {
        return Vec::new();
    }
    if frames == 0 {
        return vec![(0.0, 0.0); width];
    }
    (0..width)
        .map(|col| {
            let start = col * frames / width;
            let end = ((col + 1) * frames / width).max(start + 1).min(frames);
            let mut lo = f32::MAX;
            let mut hi = f32::MIN;
            for ch in channels {
                for i in start..end.min(ch.len()) {
                    lo = lo.min(ch[i]);
                    hi = hi.max(ch[i]);
                }
            }
            if lo == f32::MAX {
                (0.0, 0.0)
            } else {
                (lo, hi)
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Scripting: selection info
// ---------------------------------------------------------------------------

/// Snapshot of the current selection for scripting/macro queries
/// (the equivalent of a "get info: selection" command).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SelectionInfo {
    pub start_frame: usize,
    pub end_frame: usize,
    pub start_sec: f64,
    pub end_sec: f64,
    pub duration_sec: f64,
    pub sample_rate: u32,
    pub track_count: usize,
}

pub fn selection_info(project: &Project, range: FrameRange) -> SelectionInfo {
    let total = project.total_frames();
    let start = range.0.min(total);
    let end = range.1.min(total).max(start);
    let sr = project.sample_rate.max(1) as f64;
    SelectionInfo {
        start_frame: start,
        end_frame: end,
        start_sec: start as f64 / sr,
        end_sec: end as f64 / sr,
        duration_sec: (end - start) as f64 / sr,
        sample_rate: project.sample_rate,
        track_count: project.tracks.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Track;

    fn sine(frames: usize, freq: f32, sample_rate: u32) -> Vec<f32> {
        (0..frames)
            .map(|i| {
                0.5 * (2.0 * std::f32::consts::PI * freq * i as f32 / sample_rate as f32).sin()
            })
            .collect()
    }

    #[test]
    fn clip_transform_identity_and_indicators() {
        let t = ClipTransform::identity();
        assert!(t.is_identity());
        assert_eq!(t.indicator_label(), "");
        let t = ClipTransform {
            pitch_semitones: 2.0,
            stretch_ratio: 1.25,
            speed_factor: 1.0,
        };
        assert_eq!(t.indicator_label(), "+2 st · 1.25× stretch");
        assert_eq!(t.effective_frames(8000), 10_000);
        assert!((ClipTransform::speed(2.0).effective_pitch_semitones() - 12.0).abs() < 1e-9);
        // Sanitising keeps renderers away from nonsense values.
        let wild = ClipTransform {
            pitch_semitones: f64::NAN,
            stretch_ratio: -3.0,
            speed_factor: 100.0,
        }
        .sanitized();
        assert_eq!(wild.pitch_semitones, 0.0);
        assert_eq!(wild.stretch_ratio, 0.1);
        assert_eq!(wild.speed_factor, 10.0);
    }

    #[test]
    fn clip_transform_renders_non_destructively() {
        let sr = 44_100;
        let clip = Clip::new(7, "loop", 100, vec![sine(8192, 440.0, sr)], sr);
        let stretched = ClipTransform::stretch(2.0).render_clip(&clip);
        assert_eq!(clip.frames(), 8192, "source clip must be untouched");
        assert_eq!(stretched.id, 7);
        assert_eq!(stretched.start_frames, 100);
        assert!(
            (stretched.frames() as i64 - 16_384).abs() < 512,
            "stretched frames {}",
            stretched.frames()
        );
        let pitched = ClipTransform::pitch(12.0).render_clip(&clip);
        assert_eq!(pitched.frames(), 8192, "pitch shift keeps duration");
        let faster = ClipTransform::speed(2.0).render_clip(&clip);
        assert!((faster.frames() as i64 - 4096).abs() < 8);
        // Tempo alignment: 120 BPM loop into a 60 BPM project doubles.
        assert_eq!(ClipTransform::for_tempo(120.0, 60.0).stretch_ratio, 2.0);
        assert_eq!(
            ClipTransform::for_tempo(0.0, 60.0),
            ClipTransform::identity()
        );
    }

    #[test]
    fn bpm_parsed_from_names_and_tags() {
        assert_eq!(parse_bpm_from_text("drum loop 123 bpm.wav"), Some(123.0));
        assert_eq!(parse_bpm_from_text("loop_98.5bpm"), Some(98.5));
        assert_eq!(parse_bpm_from_text("BPM: 140"), Some(140.0));
        assert_eq!(parse_bpm_from_text("no tempo here.wav"), None);
        assert_eq!(parse_bpm_from_text("999 bpm is not plausible"), None);
    }

    #[test]
    fn tempo_detected_from_click_track() {
        let sr = 44_100u32;
        // Clicks every 0.5 s = 120 BPM, for 6 seconds.
        let mut samples = vec![0.0f32; sr as usize * 6];
        for beat in 0..12 {
            let at = beat * (sr as usize / 2);
            for i in 0..512 {
                samples[at + i] = 0.9 * (1.0 - i as f32 / 512.0);
            }
        }
        let estimate = detect_tempo_bpm(&[samples], sr).expect("tempo should be detected");
        assert!(
            (estimate.bpm - 120.0).abs() < 3.0,
            "expected ~120 BPM, got {}",
            estimate.bpm
        );
        assert!(estimate.confidence > 0.1);
        // Silence and very short audio report nothing instead of guessing.
        assert!(detect_tempo_bpm(&[vec![0.0; sr as usize * 4]], sr).is_none());
        assert!(detect_tempo_bpm(&[vec![0.5; 1000]], sr).is_none());
        // A tempo in the file name wins over analysis.
        let named = loop_tempo_bpm("loop 90 bpm.wav", &[vec![0.0; 100]], sr).unwrap();
        assert_eq!(named.bpm, 90.0);
    }

    #[test]
    fn master_stack_applies_to_whole_mix() {
        let mut project = Project::new(44_100);
        project.add_track(Track::new(0, "a", vec![vec![0.25; 1000]], 44_100));
        project.add_track(Track::new(0, "b", vec![vec![0.25; 1000]], 44_100));
        let plain = mixdown(&project, (0, 0));
        let mut master = MasterEffects::new();
        master.add(Effect::Amplify { db: 6.0 });
        let mastered = master.mixdown_with_master(&project, (0, 0));
        assert_eq!(mastered.len(), plain.len());
        assert!(
            mastered[0] > plain[0] * 1.9,
            "master +6 dB should roughly double: {} vs {}",
            mastered[0],
            plain[0]
        );
        master.bypass = true;
        assert_eq!(master.mixdown_with_master(&project, (0, 0)), plain);
    }

    #[test]
    fn label_subtitles_round_trip() {
        let markers = vec![
            Marker {
                time_sec: 0.0,
                label: "Intro".to_string(),
            },
            Marker {
                time_sec: 1.5,
                label: "Verse".to_string(),
            },
        ];
        let regions = markers_to_regions(&markers, 4.0);
        assert_eq!(regions.len(), 2);
        assert_eq!(regions[0].end_sec, 1.5);
        assert_eq!(regions[1].end_sec, 4.0);

        let vtt = export_labels_webvtt(&regions);
        assert!(vtt.starts_with("WEBVTT"));
        assert!(vtt.contains("00:00:01.500 --> 00:00:04.000"));
        assert_eq!(import_labels_webvtt(&vtt), regions);

        let srt = export_labels_subrip(&regions);
        assert!(srt.contains("00:00:01,500 --> 00:00:04,000"));
        assert_eq!(import_labels_subrip(&srt), regions);
        assert_eq!(regions_to_markers(&regions)[1].label, "Verse");
    }

    #[test]
    fn center_side_separation() {
        // Centre vocal identical in both channels, side instrument opposite.
        let vocal = sine(1000, 440.0, 44_100);
        let side: Vec<f32> = sine(1000, 220.0, 44_100).iter().map(|s| s * 0.5).collect();
        let left: Vec<f32> = vocal.iter().zip(&side).map(|(v, s)| v + s).collect();
        let right: Vec<f32> = vocal.iter().zip(&side).map(|(v, s)| v - s).collect();
        let (center, sides) = separate_center_side(&[left, right]);
        for i in 0..1000 {
            assert!((center[0][i] - vocal[i]).abs() < 1e-6);
            assert!((sides[0][i] - side[i]).abs() < 1e-6);
            assert!((sides[1][i] + side[i]).abs() < 1e-6);
        }
        // Mid/side encode/decode is lossless.
        let (mid, sd) = mid_side_encode(&center[0], &sides[0]);
        let (l, r) = mid_side_decode(&mid, &sd);
        assert!((l[10] - center[0][10]).abs() < 1e-6);
        assert!((r[10] - sides[0][10]).abs() < 1e-6);
    }

    #[test]
    fn channel_mapping_and_downmix() {
        let stereo = vec![vec![0.5; 10], vec![-0.5; 10]];
        let surround = map_channels(&stereo, &stereo_to_5_1_mapping());
        assert_eq!(surround.len(), 6);
        assert_eq!(surround[0][0], 0.5);
        assert_eq!(surround[1][0], -0.5);
        assert!(surround[2].iter().all(|s| *s == 0.0));
        assert_eq!(map_channels(&stereo, &stereo_to_7_1_mapping()).len(), 8);
        // 5.1 downmix folds the centre into both sides.
        let mut five_one = vec![vec![0.0; 4]; 6];
        five_one[2] = vec![1.0; 4];
        let down = downmix_to_stereo(&five_one);
        assert!((down[0][0] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        assert_eq!(down[0], down[1]);
        assert_eq!(downmix_to_stereo(&[vec![0.3; 3]])[1], vec![0.3; 3]);
    }

    #[test]
    fn export_multiple_planning_and_slicing() {
        let markers = vec![
            Marker {
                time_sec: 0.0,
                label: "Intro!".to_string(),
            },
            Marker {
                time_sec: 1.0,
                label: "Intro!".to_string(),
            },
        ];
        let segments = export_segments_by_label(&markers, 1000, 3000);
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].name, "Intro");
        assert_eq!(segments[1].name, "Intro-2", "duplicate names are deduped");
        assert_eq!(
            (segments[1].start_frame, segments[1].end_frame),
            (1000, 3000)
        );

        let mut project = Project::new(44_100);
        let mut track = Track::new(0, "My Track", vec![vec![0.0; 100]], 44_100);
        track.offset_frames = 50;
        project.add_track(track);
        let by_track = export_segments_by_track(&project);
        assert_eq!(by_track[0].name, "My_Track");
        assert_eq!((by_track[0].start_frame, by_track[0].end_frame), (50, 150));

        let sliced = slice_channels(&[vec![1.0, 2.0, 3.0, 4.0]], (1, 99));
        assert_eq!(sliced[0], vec![2.0, 3.0, 4.0]);
    }

    #[test]
    fn raw_import_formats_and_offset() {
        // Stereo i16 little-endian with a 4-byte header skipped by offset.
        let mut bytes = vec![0xAA; 4];
        for value in [16_384i16, -16_384, 8192, -8192] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        let options = RawImportOptions {
            offset_bytes: 4,
            ..RawImportOptions::default()
        };
        let channels = import_raw_bytes(&bytes, &options).unwrap();
        assert_eq!(channels.len(), 2);
        assert!((channels[0][0] - 0.5).abs() < 1e-4);
        assert!((channels[1][0] + 0.5).abs() < 1e-4);
        assert!((channels[0][1] - 0.25).abs() < 1e-4);

        // Big-endian i24 and float32.
        let be24 = RawImportOptions {
            channels: 1,
            format: RawSampleFormat::I24,
            big_endian: true,
            ..RawImportOptions::default()
        };
        let decoded = import_raw_bytes(&[0x40, 0x00, 0x00], &be24).unwrap();
        assert!((decoded[0][0] - 0.5).abs() < 1e-6);
        let f32_opts = RawImportOptions {
            channels: 1,
            format: RawSampleFormat::F32,
            ..RawImportOptions::default()
        };
        let decoded = import_raw_bytes(&0.25f32.to_le_bytes(), &f32_opts).unwrap();
        assert_eq!(decoded[0][0], 0.25);

        // Offsets above 2 GB are accepted as u64 and reported honestly
        // when the data is not actually that large.
        let huge = RawImportOptions {
            offset_bytes: 3_000_000_000,
            ..RawImportOptions::default()
        };
        let err = import_raw_bytes(&bytes, &huge).unwrap_err();
        assert!(err.contains("3000000000"), "error was: {err}");
    }

    #[test]
    fn play_at_speed_renders() {
        let sr = 44_100;
        let channels = vec![sine(16_384, 440.0, sr)];
        let varispeed = render_play_at_speed(&channels, 2.0, false);
        assert!((varispeed[0].len() as i64 - 8192).abs() < 8);
        let preserved = render_play_at_speed(&channels, 2.0, true);
        assert!(
            (preserved[0].len() as i64 - 8192).abs() < 512,
            "pitch-preserved length {}",
            preserved[0].len()
        );
        assert_eq!(render_play_at_speed(&channels, 1.0, true), channels);
    }

    #[test]
    fn gain_reduction_history_and_presets() {
        let sr = 44_100;
        let loud = vec![vec![0.9; sr as usize]];
        let history = compressor_gain_reduction_db(&loud, sr, -18.0, 4.0, 1024);
        assert!(!history.is_empty());
        assert!(history.iter().all(|gr| *gr <= 0.0));
        assert!(
            *history.last().unwrap() < -5.0,
            "loud signal should show clear reduction, got {:?}",
            history.last()
        );
        let quiet = vec![vec![0.01; sr as usize]];
        let history = compressor_gain_reduction_db(&quiet, sr, -18.0, 4.0, 1024);
        assert!(history.iter().all(|gr| *gr == 0.0));
        let limiter = limiter_gain_reduction_db(&loud, sr, -1.0, 1024);
        assert!(*limiter.last().unwrap() < 0.0);
        assert!(compressor_presets().len() >= 4);
    }

    #[test]
    fn multi_clip_group_overlap_and_adapt() {
        let sr = 44_100;
        let mut track = ClipTrack::new(1, "t", sr);
        let a = track.add_clip(Clip::new(0, "a", 0, vec![vec![1.0; 100]], sr));
        let b = track.add_clip(Clip::new(0, "b", 200, vec![vec![2.0; 100]], sr));
        let group = ClipGroup {
            id: 1,
            name: "g".to_string(),
            clip_ids: vec![a, b],
        };
        assert_eq!(move_clip_group(&mut track, &group, 50), 2);
        assert_eq!(track.clip(a).unwrap().start_frames, 50);
        assert_eq!(track.clip(b).unwrap().start_frames, 250);
        assert_eq!(trim_clips(&mut track, &[a, b], 10, 10), 2);
        assert_eq!(track.clip(a).unwrap().frames(), 80);

        // Moving b over a replaces the overlapped part of a.
        let a_start = track.clip(a).unwrap().start_frames;
        assert!(move_clip_replacing_overlap(&mut track, b, a_start + 40));
        let a_clip = track.clip(a).unwrap();
        assert_eq!(
            a_clip.frames(),
            40,
            "overlap should trim the clip underneath"
        );
        assert_eq!(track.clip(b).unwrap().start_frames, a_start + 40);

        // Mono <-> stereo adaptation.
        let mono = Clip::new(9, "m", 0, vec![vec![0.5; 10]], sr);
        let stereo = adapt_clip_channels(&mono, 2);
        assert_eq!(stereo.channels.len(), 2);
        assert_eq!(stereo.channels[0], stereo.channels[1]);
        let back = adapt_clip_channels(&stereo, 1);
        assert_eq!(back.channels.len(), 1);
        assert_eq!(back.channels[0][0], 0.5);
    }

    #[test]
    fn split_at_silences_finds_sound_regions() {
        let sr = 1000;
        let mut samples = vec![0.0f32; 3000];
        samples[100..600].fill(0.5);
        samples[1500..2200].fill(0.5);
        let regions = split_at_silences_regions(&[samples], sr, -40.0, 0.2);
        assert_eq!(regions.len(), 2);
        assert!(regions[0].0 <= 100 && regions[0].1 >= 600);
        assert!(regions[1].0 <= 1500 && regions[1].1 >= 2200);
    }

    #[test]
    fn workspace_colour_snap_thumbnail_models() {
        let presets = Workspace::presets();
        assert_eq!(presets.len(), 3);
        assert_eq!(Workspace::music().ruler, RulerMode::BeatsAndMeasures);

        let color = RgbColor::parse_hex("#4a90d9").unwrap();
        assert_eq!(color.to_hex(), "#4a90d9");
        assert!(RgbColor::parse_hex("not-a-colour").is_none());
        assert_eq!(RgbColor::clip_palette().len(), 8);

        // NTSC frame snapping: 29.97 fps grid.
        let snap = SnapSettings {
            frame_rate: Some(29.97),
            ..SnapSettings::default()
        };
        let snapped = snap.snap_time_sec(1.0, 44_100, None);
        assert!((snapped * 29.97 - (snapped * 29.97).round()).abs() < 1e-9);
        // Beat snapping at 120 BPM lands on half-second boundaries.
        let snap = SnapSettings {
            to_beats: true,
            ..SnapSettings::default()
        };
        assert_eq!(snap.snap_time_sec(0.62, 44_100, Some(120.0)), 0.5);

        let thumb = waveform_thumbnail(&[vec![-1.0, 0.5, 0.25, -0.25]], 2);
        assert_eq!(thumb, vec![(-1.0, 0.5), (-0.25, 0.25)]);
        assert_eq!(waveform_thumbnail(&[], 3), vec![(0.0, 0.0); 3]);

        // Selection info for scripting queries.
        let mut project = Project::new(1000);
        project.add_track(Track::new(0, "a", vec![vec![0.0; 2000]], 1000));
        let info = selection_info(&project, (500, 1500));
        assert_eq!(info.start_sec, 0.5);
        assert_eq!(info.duration_sec, 1.0);
        assert_eq!(info.track_count, 1);
        // Out-of-range selections clamp to the project.
        assert_eq!(selection_info(&project, (0, 999_999)).end_frame, 2000);
    }
}
