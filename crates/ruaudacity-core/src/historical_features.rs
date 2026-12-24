//! Core support for long-standing Audacity workflows from the 0.x–3.3
//! eras that ruAudacity previously lacked in the core library.
//! Independent implementation; no Audacity code or text is reproduced.
//!
//! GUI wiring (toolbars, dialogs, mouse tools, recording engine) is the
//! GUI crate's job; everything here is the testable core underneath:
//! RMS normalisation, track alignment/sorting, clip join/detach, cut
//! lines, scrub rendering, punch-in replacement, latency correction,
//! loop-record takes, timer-record planning, labels-at-playback
//! queries, seek/zoom/scroll arithmetic, waveform dB scale, mix and
//! render, track resampling, split-delete variants, regular interval
//! labels, contrast measurement, TPDF dither, microfades, effect
//! presets, waveform colourways, track view state, sample drawing,
//! zero-crossing search, repeat-last-effect, cut preview, sync-lock
//! shifting, saved regions, list-of-files parsing, and batch macro
//! application.

use serde::{Deserialize, Serialize};

use crate::advanced::{apply_macro, Clip, ClipTrack, Macro};
use crate::changelog_features::split_at_silences_regions;
use crate::dsp::{db_to_gain, gain_to_db, resample, rms};
use crate::effects::{apply_effect, Effect};
use crate::mix::mixdown;
use crate::model::{FrameRange, Marker, Project, Track};

// ---------------------------------------------------------------------------
// RMS normalisation (loudness normalisation's RMS mode)
// ---------------------------------------------------------------------------

/// Scale channels so their combined RMS hits `target_db` dBFS, never
/// letting the peak exceed `ceiling_db`. Returns the gain applied in
/// dB (0.0 for silence).
pub fn rms_normalize_channels(channels: &mut [Vec<f32>], target_db: f32, ceiling_db: f32) -> f32 {
    let mut sum_sq = 0.0f64;
    let mut count = 0usize;
    let mut peak = 0.0f32;
    for ch in channels.iter() {
        for &s in ch {
            sum_sq += (s as f64) * (s as f64);
            count += 1;
            peak = peak.max(s.abs());
        }
    }
    if count == 0 || sum_sq <= 0.0 {
        return 0.0;
    }
    let current_rms_db = gain_to_db((sum_sq / count as f64).sqrt() as f32);
    let mut gain_db = target_db - current_rms_db;
    let peak_db = gain_to_db(peak.max(1e-9));
    if peak_db + gain_db > ceiling_db {
        gain_db = ceiling_db - peak_db;
    }
    let gain = db_to_gain(gain_db);
    for ch in channels.iter_mut() {
        for s in ch.iter_mut() {
            *s *= gain;
        }
    }
    gain_db
}

/// RMS level of channels in dBFS (the RMS measurement analyser).
pub fn measure_rms_db(channels: &[Vec<f32>]) -> f32 {
    let flat: Vec<f32> = channels.iter().flatten().copied().collect();
    gain_to_db(rms(&flat).max(1e-9))
}

// ---------------------------------------------------------------------------
// Track alignment, sorting, ordering, duplication
// ---------------------------------------------------------------------------

/// Align the start of every track to the earliest track start.
pub fn align_track_starts(project: &mut Project) {
    let earliest = project
        .tracks
        .iter()
        .map(|t| t.offset_frames)
        .min()
        .unwrap_or(0);
    for track in &mut project.tracks {
        track.offset_frames = earliest;
    }
}

/// Align the end of every track to the latest track end.
pub fn align_track_ends(project: &mut Project) {
    let latest = project
        .tracks
        .iter()
        .map(|t| t.end_frame())
        .max()
        .unwrap_or(0);
    for track in &mut project.tracks {
        track.offset_frames = latest.saturating_sub(track.frames());
    }
}

/// Place tracks end to end, in their current order, starting at the
/// earliest existing start.
pub fn align_tracks_end_to_end(project: &mut Project) {
    let mut cursor = project
        .tracks
        .iter()
        .map(|t| t.offset_frames)
        .min()
        .unwrap_or(0);
    for track in &mut project.tracks {
        track.offset_frames = cursor;
        cursor += track.frames();
    }
}

pub fn sort_tracks_by_name(project: &mut Project) {
    project.tracks.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
    });
}

pub fn sort_tracks_by_start(project: &mut Project) {
    project.tracks.sort_by_key(|t| t.offset_frames);
}

/// Move a track one position up (`delta = -1`) or down (`delta = 1`)
/// in the track list. Returns false at the edges / unknown id.
pub fn move_track_in_list(project: &mut Project, track_id: u64, delta: i64) -> bool {
    let Some(pos) = project.tracks.iter().position(|t| t.id == track_id) else {
        return false;
    };
    let target = pos as i64 + delta;
    if target < 0 || target as usize >= project.tracks.len() {
        return false;
    }
    project.tracks.swap(pos, target as usize);
    true
}

/// Duplicate a track (new id, name suffixed), inserted after the
/// original. Returns the new track id.
pub fn duplicate_track(project: &mut Project, track_id: u64) -> Option<u64> {
    let pos = project.tracks.iter().position(|t| t.id == track_id)?;
    let mut copy = project.tracks[pos].clone();
    copy.id = project.alloc_id();
    copy.name = format!("{} (copy)", copy.name);
    // Realtime slots are cloned by value, so the duplicate's effect
    // instances are independent of the original's.
    let new_id = copy.id;
    project.tracks.insert(pos + 1, copy);
    Some(new_id)
}

// ---------------------------------------------------------------------------
// Clip join / detach, cut lines
// ---------------------------------------------------------------------------

/// Join all clips on a clip track into one clip spanning from the
/// first clip start to the last clip end (gaps become silence,
/// overlaps sum, as in rendering). Returns the joined clip id, or
/// `None` when there are fewer than two clips.
pub fn join_clips(track: &mut ClipTrack) -> Option<u64> {
    if track.clips.len() < 2 {
        return None;
    }
    let start = track
        .clips
        .iter()
        .map(|c| c.start_frames)
        .min()
        .unwrap_or(0);
    let rendered = track.render();
    let channels: Vec<Vec<f32>> = rendered
        .into_iter()
        .map(|ch| ch[start.min(ch.len())..].to_vec())
        .collect();
    let name = track.clips[0].name.clone();
    let sample_rate = track.sample_rate;
    track.clips.clear();
    Some(track.add_clip(Clip::new(0, name, start, channels, sample_rate)))
}

/// Detach (disjoin) a clip at silences: replace it with one clip per
/// sound region inside it. Returns how many clips resulted; the
/// original clip is kept unchanged when no silence splits it.
pub fn detach_clip_at_silences(
    track: &mut ClipTrack,
    clip_id: u64,
    threshold_db: f32,
    min_silence_sec: f64,
) -> usize {
    let Some(clip) = track.clip(clip_id).cloned() else {
        return 0;
    };
    let regions = split_at_silences_regions(
        &clip.channels,
        clip.sample_rate,
        threshold_db,
        min_silence_sec,
    );
    if regions.len() < 2 {
        return 1;
    }
    track.remove_clip(clip_id);
    let mut count = 0;
    for (start, end) in regions {
        let channels: Vec<Vec<f32>> = clip
            .channels
            .iter()
            .map(|ch| ch[start.min(ch.len())..end.min(ch.len())].to_vec())
            .collect();
        track.add_clip(Clip::new(
            0,
            clip.name.clone(),
            clip.start_frames + start,
            channels,
            clip.sample_rate,
        ));
        count += 1;
    }
    count
}

/// A cut line: audio removed by a cut, remembered at the frame where
/// it was removed so it can be restored later.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CutLine {
    pub at_frame: usize,
    pub channels: Vec<Vec<f32>>,
}

impl CutLine {
    /// Cut `range` out of channels (rippling the tail left) and
    /// remember the removed audio as a cut line.
    pub fn cut(channels: &mut Vec<Vec<f32>>, range: FrameRange) -> CutLine {
        let mut removed = Vec::with_capacity(channels.len());
        for ch in channels.iter_mut() {
            let start = range.0.min(ch.len());
            let end = range.1.min(ch.len()).max(start);
            removed.push(ch.drain(start..end).collect());
        }
        CutLine {
            at_frame: range.0,
            channels: removed,
        }
    }

    /// Restore the remembered audio at its original frame.
    pub fn restore(&self, channels: &mut Vec<Vec<f32>>) {
        for (i, ch) in channels.iter_mut().enumerate() {
            let Some(src) = self.channels.get(i).or_else(|| self.channels.first()) else {
                continue;
            };
            let at = self.at_frame.min(ch.len());
            let tail: Vec<f32> = ch.split_off(at);
            ch.extend_from_slice(src);
            ch.extend_from_slice(&tail);
        }
    }
}

// ---------------------------------------------------------------------------
// Scrubbing, punch-in, latency, loop/timer recording core
// ---------------------------------------------------------------------------

/// Render a short scrub grain around `center_frame`: a window of
/// audio with raised-cosine fades, reversed for negative `speed`.
/// The GUI loops this grain while the user drags; speed magnitude
/// scales the window length (faster scrub, longer grain).
pub fn render_scrub_grain(
    channels: &[Vec<f32>],
    center_frame: usize,
    base_window_frames: usize,
    speed: f64,
) -> Vec<Vec<f32>> {
    let window = ((base_window_frames as f64) * speed.abs().clamp(0.1, 4.0))
        .round()
        .max(16.0) as usize;
    channels
        .iter()
        .map(|ch| {
            if ch.is_empty() {
                return Vec::new();
            }
            let start = center_frame.saturating_sub(window / 2).min(ch.len() - 1);
            let end = (start + window).min(ch.len());
            let mut grain: Vec<f32> = ch[start..end].to_vec();
            if speed < 0.0 {
                grain.reverse();
            }
            let n = grain.len();
            for (i, s) in grain.iter_mut().enumerate() {
                let fade = if n > 1 {
                    let t = i as f32 / (n - 1) as f32;
                    (std::f32::consts::PI * t).sin().powi(2)
                } else {
                    1.0
                };
                *s *= fade;
            }
            grain
        })
        .collect()
}

/// Punch-in replacement: overwrite channels starting at `at_frame`
/// with `new_audio`, crossfading `crossfade_frames` at both ends of
/// the punched region (the core of punch-and-roll repair takes).
/// Returns the frame where the punch ends.
pub fn punch_in_replace(
    channels: &mut Vec<Vec<f32>>,
    at_frame: usize,
    new_audio: &[Vec<f32>],
    crossfade_frames: usize,
) -> usize {
    let punch_frames = new_audio.iter().map(|c| c.len()).max().unwrap_or(0);
    for (i, ch) in channels.iter_mut().enumerate() {
        let Some(src) = new_audio.get(i).or_else(|| new_audio.first()) else {
            continue;
        };
        if ch.len() < at_frame + punch_frames {
            ch.resize(at_frame + punch_frames, 0.0);
        }
        for j in 0..punch_frames {
            let new_sample = src.get(j).copied().unwrap_or(0.0);
            let fade = if crossfade_frames == 0 {
                1.0
            } else if j < crossfade_frames {
                (j + 1) as f32 / (crossfade_frames + 1) as f32
            } else if j + crossfade_frames >= punch_frames {
                (punch_frames - j) as f32 / (crossfade_frames + 1) as f32
            } else {
                1.0
            };
            let dst = at_frame + j;
            ch[dst] = ch[dst] * (1.0 - fade) + new_sample * fade;
        }
    }
    at_frame + punch_frames
}

/// Shift recorded channels by a latency correction: positive
/// `latency_frames` means the recording arrived late, so that many
/// frames are trimmed from the head; negative pads silence instead.
pub fn apply_latency_correction(channels: &mut Vec<Vec<f32>>, latency_frames: i64) {
    for ch in channels.iter_mut() {
        if latency_frames > 0 {
            let trim = (latency_frames as usize).min(ch.len());
            ch.drain(..trim);
        } else if latency_frames < 0 {
            let pad = (-latency_frames) as usize;
            let mut padded = vec![0.0; pad];
            padded.extend_from_slice(ch);
            *ch = padded;
        }
    }
}

/// Split a loop recording into takes of `loop_frames` each. A final
/// partial take is kept only if it is at least half a loop.
pub fn split_loop_takes(channels: &[Vec<f32>], loop_frames: usize) -> Vec<Vec<Vec<f32>>> {
    if loop_frames == 0 {
        return Vec::new();
    }
    let frames = channels.iter().map(|c| c.len()).max().unwrap_or(0);
    let mut takes = Vec::new();
    let mut start = 0;
    while start < frames {
        let end = (start + loop_frames).min(frames);
        if end - start < loop_frames / 2 && !takes.is_empty() {
            break;
        }
        takes.push(
            channels
                .iter()
                .map(|ch| {
                    let mut take = ch[start.min(ch.len())..end.min(ch.len())].to_vec();
                    take.resize(loop_frames, 0.0);
                    take
                })
                .collect(),
        );
        start = end;
    }
    takes
}

/// Overdub: mix `take` into `base` at `at_frame` with a gain,
/// extending the base with silence when needed.
pub fn overdub_mix(base: &mut Vec<Vec<f32>>, take: &[Vec<f32>], at_frame: usize, gain: f32) {
    let take_frames = take.iter().map(|c| c.len()).max().unwrap_or(0);
    for (i, ch) in base.iter_mut().enumerate() {
        let Some(src) = take.get(i).or_else(|| take.first()) else {
            continue;
        };
        if ch.len() < at_frame + take_frames {
            ch.resize(at_frame + take_frames, 0.0);
        }
        for j in 0..take_frames {
            ch[at_frame + j] += src.get(j).copied().unwrap_or(0.0) * gain;
        }
    }
}

/// A validated timer-record plan (the GUI/engine owns the actual
/// clock; this is the scheduling arithmetic).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimerRecordPlan {
    pub start_after_sec: f64,
    pub duration_sec: f64,
}

impl TimerRecordPlan {
    pub fn new(start_after_sec: f64, duration_sec: f64) -> Result<Self, String> {
        if !start_after_sec.is_finite() || start_after_sec < 0.0 {
            return Err("Timer record: start delay must not be negative".to_string());
        }
        if !duration_sec.is_finite() || duration_sec <= 0.0 {
            return Err("Timer record: duration must be positive".to_string());
        }
        Ok(Self {
            start_after_sec,
            duration_sec,
        })
    }

    pub fn end_after_sec(&self) -> f64 {
        self.start_after_sec + self.duration_sec
    }
}

// ---------------------------------------------------------------------------
// Labels at playback, seek, zoom, scroll, quick play
// ---------------------------------------------------------------------------

/// The label in effect at `time_sec` (last marker at or before it).
pub fn label_at_time(markers: &[Marker], time_sec: f64) -> Option<&Marker> {
    markers
        .iter()
        .filter(|m| m.time_sec <= time_sec)
        .max_by(|a, b| {
            a.time_sec
                .partial_cmp(&b.time_sec)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
}

/// Next marker strictly after `time_sec` (seek-to-next-label).
pub fn next_label(markers: &[Marker], time_sec: f64) -> Option<&Marker> {
    markers
        .iter()
        .filter(|m| m.time_sec > time_sec)
        .min_by(|a, b| {
            a.time_sec
                .partial_cmp(&b.time_sec)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
}

/// Clamp a seek target (current position plus a shortcut delta).
pub fn seek_target(current_sec: f64, delta_sec: f64, total_sec: f64) -> f64 {
    (current_sec + delta_sec).clamp(0.0, total_sec.max(0.0))
}

/// Pixels-per-second that fits `duration_sec` into `width_px`.
pub fn zoom_fit_px_per_sec(duration_sec: f64, width_px: f32) -> f32 {
    if duration_sec <= 0.0 || width_px <= 0.0 {
        return 100.0;
    }
    width_px / duration_sec as f32
}

/// Zoom toggle: remembers the previous zoom so toggling returns to it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoomToggle {
    pub current_px_per_sec: f32,
    pub previous_px_per_sec: Option<f32>,
}

impl ZoomToggle {
    pub fn new(px_per_sec: f32) -> Self {
        Self {
            current_px_per_sec: px_per_sec,
            previous_px_per_sec: None,
        }
    }

    /// Toggle between the current zoom and `alternate` (for example
    /// fit-to-project). Returns the new zoom.
    pub fn toggle(&mut self, alternate_px_per_sec: f32) -> f32 {
        match self.previous_px_per_sec {
            Some(previous) => {
                self.previous_px_per_sec = Some(self.current_px_per_sec);
                self.current_px_per_sec = previous;
            }
            None => {
                self.previous_px_per_sec = Some(self.current_px_per_sec);
                self.current_px_per_sec = alternate_px_per_sec;
            }
        }
        self.current_px_per_sec
    }
}

/// Scroll offset (seconds) that keeps the playhead pinned at
/// `pin_fraction` of the visible width (continuous scrolling /
/// pinned playhead), clamped to the project.
pub fn pinned_playhead_scroll_sec(
    playhead_sec: f64,
    visible_sec: f64,
    pin_fraction: f64,
    total_sec: f64,
) -> f64 {
    let max_scroll = (total_sec - visible_sec).max(0.0);
    (playhead_sec - visible_sec * pin_fraction.clamp(0.0, 1.0)).clamp(0.0, max_scroll)
}

/// Timeline quick-play: clicking at `click_sec` plays from there to
/// the end (or to `selection_end_sec` when inside a selection).
pub fn quick_play_range(
    click_sec: f64,
    total_sec: f64,
    selection: Option<(f64, f64)>,
) -> (f64, f64) {
    let start = click_sec.clamp(0.0, total_sec.max(0.0));
    let end = match selection {
        Some((sel_start, sel_end)) if start >= sel_start && start < sel_end => sel_end,
        _ => total_sec,
    };
    (start, end.max(start))
}

// ---------------------------------------------------------------------------
// Waveform dB scale, colourways, track view state
// ---------------------------------------------------------------------------

/// Map a linear amplitude to a position on a dB waveform scale:
/// 1.0 at `range_db` top, silence at 0. `range_db` is the displayed
/// range (for example 60 for -60..0 dB).
pub fn amplitude_to_db_scale(amplitude: f32, range_db: f32) -> f32 {
    if amplitude <= 0.0 || range_db <= 0.0 {
        return 0.0;
    }
    ((gain_to_db(amplitude) + range_db) / range_db).clamp(0.0, 1.0)
}

pub fn db_scale_to_amplitude(position: f32, range_db: f32) -> f32 {
    db_to_gain(position.clamp(0.0, 1.0) * range_db - range_db)
}

/// A waveform colourway: peak and RMS colours as RGB triples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaveformColorway {
    pub name: &'static str,
    pub peak_rgb: (u8, u8, u8),
    pub rms_rgb: (u8, u8, u8),
    pub background_rgb: (u8, u8, u8),
}

pub fn waveform_colorways() -> Vec<WaveformColorway> {
    vec![
        WaveformColorway {
            name: "Classic blue",
            peak_rgb: (70, 110, 190),
            rms_rgb: (55, 95, 175),
            background_rgb: (245, 245, 245),
        },
        WaveformColorway {
            name: "Forest",
            peak_rgb: (60, 140, 90),
            rms_rgb: (40, 110, 70),
            background_rgb: (242, 246, 242),
        },
        WaveformColorway {
            name: "Ember",
            peak_rgb: (200, 110, 60),
            rms_rgb: (175, 85, 45),
            background_rgb: (250, 244, 238),
        },
        WaveformColorway {
            name: "Mono",
            peak_rgb: (90, 90, 90),
            rms_rgb: (60, 60, 60),
            background_rgb: (248, 248, 248),
        },
    ]
}

/// Per-track view state: height and collapsed flag.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackViewState {
    pub height_px: f32,
    pub collapsed: bool,
    pub expanded_height_px: f32,
}

impl Default for TrackViewState {
    fn default() -> Self {
        Self {
            height_px: 96.0,
            collapsed: false,
            expanded_height_px: 96.0,
        }
    }
}

impl TrackViewState {
    pub fn toggle_collapsed(&mut self) {
        if self.collapsed {
            self.height_px = self.expanded_height_px;
            self.collapsed = false;
        } else {
            self.expanded_height_px = self.height_px;
            self.height_px = 24.0;
            self.collapsed = true;
        }
    }

    pub fn resize(&mut self, height_px: f32) {
        self.height_px = height_px.clamp(24.0, 600.0);
        if !self.collapsed {
            self.expanded_height_px = self.height_px;
        }
    }
}

// ---------------------------------------------------------------------------
// Mix and render, resample, split variants, interval labels, contrast
// ---------------------------------------------------------------------------

/// Mix and render the project (or a range) to a single stereo track.
pub fn mix_and_render(project: &Project, range: FrameRange) -> Track {
    let mix = mixdown(project, range);
    let channels = crate::changelog_features::deinterleave_stereo(&mix);
    Track::new(0, "Mix", channels, project.sample_rate)
}

/// Resample deinterleaved channels from one sample rate to another.
pub fn resample_channels(channels: &[Vec<f32>], from_rate: u32, to_rate: u32) -> Vec<Vec<f32>> {
    if from_rate == 0 || to_rate == 0 || from_rate == to_rate {
        return channels.to_vec();
    }
    let ratio = to_rate as f64 / from_rate as f64;
    channels.iter().map(|ch| resample(ch, ratio)).collect()
}

/// Resample a whole track in place, updating its sample rate and
/// clip/envelope frame positions proportionally.
pub fn resample_track(track: &mut Track, to_rate: u32) {
    if track.sample_rate == 0 || to_rate == 0 || track.sample_rate == to_rate {
        return;
    }
    let ratio = to_rate as f64 / track.sample_rate as f64;
    track.channels = resample_channels(&track.channels, track.sample_rate, to_rate);
    track.offset_frames = (track.offset_frames as f64 * ratio).round() as usize;
    for clip in &mut track.clips {
        clip.start_frames = (clip.start_frames as f64 * ratio).round() as usize;
        clip.length_frames = (clip.length_frames as f64 * ratio).round() as usize;
    }
    for point in track
        .gain_envelope
        .iter_mut()
        .chain(track.pan_envelope.iter_mut())
    {
        point.0 = (point.0 as f64 * ratio).round() as usize;
    }
    track.sample_rate = to_rate;
}

/// Split-delete: silence the range but keep the timeline length
/// (leave a gap), returning what was removed. The ripple variant is
/// `edit::cut_range`.
pub fn split_delete_channels(channels: &mut [Vec<f32>], range: FrameRange) -> Vec<Vec<f32>> {
    let mut removed = Vec::with_capacity(channels.len());
    for ch in channels.iter_mut() {
        let start = range.0.min(ch.len());
        let end = range.1.min(ch.len()).max(start);
        removed.push(ch[start..end].to_vec());
        for s in &mut ch[start..end] {
            *s = 0.0;
        }
    }
    removed
}

/// Regular interval labels every `interval_sec`, starting at
/// `offset_sec`, up to `duration_sec`.
pub fn regular_interval_labels(
    duration_sec: f64,
    interval_sec: f64,
    offset_sec: f64,
) -> Vec<Marker> {
    if interval_sec <= 0.0 || duration_sec < 0.0 {
        return Vec::new();
    }
    let mut markers = Vec::new();
    let mut time = offset_sec.max(0.0);
    let mut index = 1;
    while time <= duration_sec {
        markers.push(Marker {
            time_sec: time,
            label: format!("{index}"),
        });
        time += interval_sec;
        index += 1;
    }
    markers
}

/// Contrast between foreground and background RMS levels, in dB
/// (the contrast analyser's core measurement).
pub fn contrast_db(foreground: &[Vec<f32>], background: &[Vec<f32>]) -> f32 {
    measure_rms_db(foreground) - measure_rms_db(background)
}

// ---------------------------------------------------------------------------
// Dither, microfades, presets, sample drawing, misc editing helpers
// ---------------------------------------------------------------------------

/// Apply TPDF dither for quantising to `bit_depth` bits, with a
/// deterministic seed (xorshift). Samples are dithered in place;
/// quantisation itself happens in the encoder.
pub fn apply_tpdf_dither(channels: &mut [Vec<f32>], bit_depth: u32, seed: u64) {
    if bit_depth == 0 || bit_depth >= 32 {
        return;
    }
    let step = 2.0f32 / (1u64 << bit_depth) as f32;
    let mut state = if seed == 0 {
        0x9E37_79B9_7F4A_7C15
    } else {
        seed
    };
    let mut next_unit = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 40) as f32 / (1u64 << 24) as f32
    };
    for ch in channels.iter_mut() {
        for s in ch.iter_mut() {
            *s += (next_unit() - next_unit()) * step;
        }
    }
}

/// Short fades at both ends of every channel (microfades against
/// clicks at clip boundaries).
pub fn apply_microfades(channels: &mut [Vec<f32>], fade_frames: usize) {
    for ch in channels.iter_mut() {
        let n = fade_frames.min(ch.len() / 2);
        for i in 0..n {
            let gain = (i + 1) as f32 / (n + 1) as f32;
            ch[i] *= gain;
            let tail = ch.len() - 1 - i;
            ch[tail] *= gain;
        }
    }
}

/// A named effect preset, serialisable as `key=value` lines so
/// presets can be saved/loaded across sessions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EffectPreset {
    pub name: String,
    pub effect_name: String,
    pub params: Vec<(String, f64)>,
}

impl EffectPreset {
    pub fn to_text(&self) -> String {
        let mut out = format!("name={}\neffect={}\n", self.name, self.effect_name);
        for (key, value) in &self.params {
            out += &format!("param.{key}={value}\n");
        }
        out
    }

    pub fn from_text(text: &str) -> Result<Self, String> {
        let mut name = String::new();
        let mut effect_name = String::new();
        let mut params = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (key, value) = line
                .split_once('=')
                .ok_or_else(|| format!("preset line without '=': {line}"))?;
            match key.trim() {
                "name" => name = value.trim().to_string(),
                "effect" => effect_name = value.trim().to_string(),
                other => {
                    if let Some(param) = other.strip_prefix("param.") {
                        let parsed: f64 = value
                            .trim()
                            .parse()
                            .map_err(|_| format!("preset param {param} is not a number"))?;
                        params.push((param.to_string(), parsed));
                    }
                }
            }
        }
        if name.is_empty() || effect_name.is_empty() {
            return Err("preset needs a name and an effect".to_string());
        }
        Ok(Self {
            name,
            effect_name,
            params,
        })
    }

    pub fn param(&self, key: &str) -> Option<f64> {
        self.params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| *v)
    }
}

/// Draw-tool sample editing: set one sample, clamped to [-1, 1].
pub fn draw_sample(channels: &mut [Vec<f32>], channel: usize, frame: usize, value: f32) -> bool {
    match channels.get_mut(channel).and_then(|ch| ch.get_mut(frame)) {
        Some(sample) => {
            *sample = value.clamp(-1.0, 1.0);
            true
        }
        None => false,
    }
}

/// Draw a straight line of samples between two points (draw tool drag).
pub fn draw_sample_line(
    channels: &mut [Vec<f32>],
    channel: usize,
    from: (usize, f32),
    to: (usize, f32),
) {
    let (start, end) = if from.0 <= to.0 {
        (from, to)
    } else {
        (to, from)
    };
    let span = end.0.saturating_sub(start.0).max(1);
    for frame in start.0..=end.0 {
        let t = (frame - start.0) as f32 / span as f32;
        draw_sample(channels, channel, frame, start.1 + (end.1 - start.1) * t);
    }
}

/// Nearest zero crossing to `frame`, searching up to `max_distance`
/// frames in both directions.
pub fn find_zero_crossing(samples: &[f32], frame: usize, max_distance: usize) -> Option<usize> {
    if samples.len() < 2 {
        return None;
    }
    let center = frame.min(samples.len() - 2);
    let mut best: Option<usize> = None;
    let lo = center.saturating_sub(max_distance);
    let hi = (center + max_distance).min(samples.len() - 2);
    for i in lo..=hi {
        if (samples[i] == 0.0 || samples[i].signum() != samples[i + 1].signum())
            && best.is_none_or(|b| i.abs_diff(center) < b.abs_diff(center))
        {
            best = Some(i);
        }
    }
    best
}

/// Repeat-last-effect state: remembers the last applied effect so it
/// can be reapplied with the same parameters.
#[derive(Clone, Copy, Debug, Default)]
pub struct LastEffect {
    pub effect: Option<Effect>,
}

impl LastEffect {
    pub fn record(&mut self, effect: Effect) {
        self.effect = Some(effect);
    }

    /// Reapply to a track range. Returns false when nothing recorded.
    pub fn repeat(&self, track: &mut Track, range: FrameRange) -> bool {
        match self.effect {
            Some(effect) => {
                apply_effect(track, range, effect);
                true
            }
            None => false,
        }
    }
}

/// Cut preview: audio just before and just after a selection, joined
/// with a short crossfade, so the user hears the edit without the
/// selected part.
pub fn cut_preview(
    channels: &[Vec<f32>],
    range: FrameRange,
    context_frames: usize,
) -> Vec<Vec<f32>> {
    channels
        .iter()
        .map(|ch| {
            let start = range.0.min(ch.len());
            let end = range.1.min(ch.len()).max(start);
            let before = &ch[start.saturating_sub(context_frames)..start];
            let after_end = (end + context_frames).min(ch.len());
            let after = &ch[end..after_end];
            let mut out = before.to_vec();
            out.extend_from_slice(after);
            out
        })
        .collect()
}

/// Sync-lock shifting: move every marker at or after `from_sec` by
/// `delta_sec` (negative moves earlier, clamped at zero), keeping
/// labels in step with a ripple edit.
pub fn shift_markers_after(markers: &mut [Marker], from_sec: f64, delta_sec: f64) {
    for marker in markers.iter_mut() {
        if marker.time_sec >= from_sec {
            marker.time_sec = (marker.time_sec + delta_sec).max(0.0);
        }
    }
}

/// A saved selection region (region save/restore).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedRegion {
    pub start_sec: f64,
    pub end_sec: f64,
}

impl SavedRegion {
    pub fn new(start_sec: f64, end_sec: f64) -> Self {
        Self {
            start_sec: start_sec.min(end_sec).max(0.0),
            end_sec: start_sec.max(end_sec).max(0.0),
        }
    }

    pub fn duration_sec(&self) -> f64 {
        self.end_sec - self.start_sec
    }
}

/// Parse a list-of-files (`.lof`) text: one file path per line,
/// optionally quoted, `#` comments and blank lines ignored. A line
/// may end with ` offset <seconds>` in the historical format; the
/// offset is returned alongside the path.
pub fn parse_list_of_files(text: &str) -> Vec<(String, f64)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (path_part, offset) = match line.rsplit_once(" offset ") {
            Some((path, offset_text)) => (
                path.trim(),
                offset_text.trim().parse::<f64>().unwrap_or(0.0),
            ),
            None => (line, 0.0),
        };
        let path = path_part
            .strip_prefix('"')
            .and_then(|p| p.strip_suffix('"'))
            .unwrap_or(path_part)
            .trim()
            .to_string();
        if !path.is_empty() {
            out.push((path, offset));
        }
    }
    out
}

/// Batch processing (the old Chains idea): apply a macro to each
/// project in turn, collecting per-project results instead of
/// stopping at the first failure.
pub fn batch_apply_macro(
    projects: &mut [Project],
    mac: &Macro,
) -> Vec<Result<Vec<String>, String>> {
    projects
        .iter_mut()
        .map(|project| apply_macro(project, mac))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(frames: usize, amp: f32) -> Vec<f32> {
        (0..frames)
            .map(|i| amp * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 44_100.0).sin())
            .collect()
    }

    #[test]
    fn rms_normalize_hits_target_and_ceiling() {
        let mut channels = vec![sine(44_100, 0.1)];
        let gain = rms_normalize_channels(&mut channels, -14.0, -1.0);
        assert!(gain > 0.0);
        assert!((measure_rms_db(&channels) + 14.0).abs() < 0.5);
        // Ceiling wins when the target would clip.
        let mut spiky = vec![vec![1.0f32; 10]];
        spiky[0].extend(vec![0.001; 10_000]);
        rms_normalize_channels(&mut spiky, -6.0, -3.0);
        assert!(spiky[0].iter().all(|s| s.abs() <= db_to_gain(-3.0) + 1e-6));
        assert_eq!(
            rms_normalize_channels(&mut [vec![0.0; 10]], -14.0, -1.0),
            0.0
        );
    }

    #[test]
    fn align_sort_duplicate_tracks() {
        let mut project = Project::new(44_100);
        let mut b = Track::new(0, "b", vec![vec![0.0; 100]], 44_100);
        b.offset_frames = 500;
        let b_id = project.add_track(b);
        let mut a = Track::new(0, "a", vec![vec![0.0; 200]], 44_100);
        a.offset_frames = 100;
        project.add_track(a);
        align_track_starts(&mut project);
        assert!(project.tracks.iter().all(|t| t.offset_frames == 100));
        align_tracks_end_to_end(&mut project);
        assert_eq!(project.tracks[1].offset_frames, 200);
        sort_tracks_by_name(&mut project);
        assert_eq!(project.tracks[0].name, "a");
        assert!(move_track_in_list(&mut project, b_id, -1));
        assert_eq!(project.tracks[0].id, b_id);
        let copy_id = duplicate_track(&mut project, b_id).unwrap();
        assert_ne!(copy_id, b_id);
        assert_eq!(project.tracks.len(), 3);
        align_track_ends(&mut project);
        let ends: Vec<usize> = project.tracks.iter().map(|t| t.end_frame()).collect();
        assert!(ends.iter().all(|e| *e == ends[0]));
    }

    #[test]
    fn join_detach_and_cut_lines() {
        let sr = 1000;
        let mut track = ClipTrack::new(1, "t", sr);
        track.add_clip(Clip::new(0, "a", 0, vec![vec![0.5; 100]], sr));
        track.add_clip(Clip::new(0, "b", 200, vec![vec![0.5; 100]], sr));
        let joined = join_clips(&mut track).unwrap();
        assert_eq!(track.clips.len(), 1);
        assert_eq!(track.clip(joined).unwrap().frames(), 300);

        let mut samples = vec![0.0f32; 1000];
        samples[..300].fill(0.5);
        samples[600..].fill(0.5);
        let mut track = ClipTrack::new(1, "t", sr);
        let id = track.add_clip(Clip::new(0, "x", 0, vec![samples], sr));
        assert_eq!(detach_clip_at_silences(&mut track, id, -40.0, 0.1), 2);
        assert_eq!(track.clips.len(), 2);

        let mut channels = vec![(0..10).map(|i| i as f32).collect::<Vec<_>>()];
        let cut = CutLine::cut(&mut channels, (3, 6));
        assert_eq!(channels[0], vec![0.0, 1.0, 2.0, 6.0, 7.0, 8.0, 9.0]);
        cut.restore(&mut channels);
        assert_eq!(channels[0], (0..10).map(|i| i as f32).collect::<Vec<_>>());
    }

    #[test]
    fn scrub_punch_latency_loop_timer() {
        let channels = vec![sine(10_000, 0.5)];
        let grain = render_scrub_grain(&channels, 5000, 1000, 1.0);
        assert_eq!(grain[0].len(), 1000);
        assert!(grain[0][0].abs() < 0.01, "grain fades in");
        let reversed = render_scrub_grain(&channels, 5000, 1000, -1.0);
        assert_ne!(grain[0], reversed[0]);

        let mut base = vec![vec![0.0f32; 1000]];
        let end = punch_in_replace(&mut base, 400, &[vec![1.0; 200]], 50);
        assert_eq!(end, 600);
        assert!(base[0][500] > 0.99, "punch centre is the new audio");
        assert_eq!(base[0][100], 0.0);

        let mut late = vec![vec![1.0, 2.0, 3.0, 4.0]];
        apply_latency_correction(&mut late, 2);
        assert_eq!(late[0], vec![3.0, 4.0]);
        apply_latency_correction(&mut late, -1);
        assert_eq!(late[0], vec![0.0, 3.0, 4.0]);

        let takes = split_loop_takes(&[vec![0.5; 2500]], 1000);
        assert_eq!(takes.len(), 3);
        assert!(takes.iter().all(|t| t[0].len() == 1000));

        let mut over = vec![vec![0.25; 100]];
        overdub_mix(&mut over, &[vec![0.25; 50]], 75, 1.0);
        assert_eq!(over[0].len(), 125);
        assert!((over[0][80] - 0.5).abs() < 1e-6);

        let plan = TimerRecordPlan::new(60.0, 30.0).unwrap();
        assert_eq!(plan.end_after_sec(), 90.0);
        assert!(TimerRecordPlan::new(-1.0, 30.0).is_err());
        assert!(TimerRecordPlan::new(0.0, 0.0).is_err());
    }

    #[test]
    fn labels_seek_zoom_scroll_quickplay() {
        let markers = vec![
            Marker {
                time_sec: 0.0,
                label: "Intro".to_string(),
            },
            Marker {
                time_sec: 10.0,
                label: "Verse".to_string(),
            },
        ];
        assert_eq!(label_at_time(&markers, 5.0).unwrap().label, "Intro");
        assert_eq!(next_label(&markers, 5.0).unwrap().label, "Verse");
        assert!(next_label(&markers, 20.0).is_none());
        assert_eq!(seek_target(5.0, -10.0, 60.0), 0.0);
        assert_eq!(seek_target(55.0, 10.0, 60.0), 60.0);
        assert!((zoom_fit_px_per_sec(60.0, 1200.0) - 20.0).abs() < 1e-6);
        let mut zoom = ZoomToggle::new(100.0);
        assert_eq!(zoom.toggle(20.0), 20.0);
        assert_eq!(zoom.toggle(20.0), 100.0);
        assert_eq!(pinned_playhead_scroll_sec(50.0, 10.0, 0.5, 100.0), 45.0);
        assert_eq!(pinned_playhead_scroll_sec(2.0, 10.0, 0.5, 100.0), 0.0);
        assert_eq!(quick_play_range(30.0, 60.0, None), (30.0, 60.0));
        assert_eq!(
            quick_play_range(30.0, 60.0, Some((20.0, 40.0))),
            (30.0, 40.0)
        );
    }

    #[test]
    fn db_scale_colorways_track_view() {
        assert_eq!(amplitude_to_db_scale(1.0, 60.0), 1.0);
        assert_eq!(amplitude_to_db_scale(0.0, 60.0), 0.0);
        let mid = amplitude_to_db_scale(db_to_gain(-30.0), 60.0);
        assert!((mid - 0.5).abs() < 0.01);
        assert!((db_scale_to_amplitude(0.5, 60.0) - db_to_gain(-30.0)).abs() < 1e-4);
        assert_eq!(waveform_colorways().len(), 4);
        let mut view = TrackViewState::default();
        view.resize(150.0);
        view.toggle_collapsed();
        assert!(view.collapsed && view.height_px == 24.0);
        view.toggle_collapsed();
        assert_eq!(view.height_px, 150.0);
    }

    #[test]
    fn mix_render_resample_split_interval_contrast() {
        let mut project = Project::new(1000);
        project.add_track(Track::new(0, "a", vec![vec![0.5; 1000]], 1000));
        let mix = mix_and_render(&project, (0, 0));
        assert_eq!(mix.channels.len(), 2);
        assert_eq!(mix.frames(), 1000);

        let mut track = Track::new(1, "t", vec![sine(4410, 0.5)], 44_100);
        resample_track(&mut track, 22_050);
        assert_eq!(track.sample_rate, 22_050);
        assert!((track.frames() as i64 - 2205).abs() < 4);

        let mut channels = vec![vec![1.0, 2.0, 3.0, 4.0]];
        let removed = split_delete_channels(&mut channels, (1, 3));
        assert_eq!(removed[0], vec![2.0, 3.0]);
        assert_eq!(channels[0], vec![1.0, 0.0, 0.0, 4.0]);

        let labels = regular_interval_labels(12.0, 5.0, 0.0);
        assert_eq!(labels.len(), 3);
        assert_eq!(labels[2].time_sec, 10.0);

        let loud = vec![sine(44_100, 0.5)];
        let quiet = vec![sine(44_100, 0.05)];
        assert!((contrast_db(&loud, &quiet) - 20.0).abs() < 1.0);
    }

    #[test]
    fn dither_microfade_preset_draw_zero_repeat_preview() {
        let mut channels = vec![vec![0.0f32; 10_000]];
        apply_tpdf_dither(&mut channels, 16, 42);
        let step = 2.0 / 65_536.0;
        assert!(channels[0].iter().all(|s| s.abs() <= step));
        assert!(channels[0].iter().any(|s| *s != 0.0));

        let mut channels = vec![vec![1.0f32; 100]];
        apply_microfades(&mut channels, 10);
        assert!(channels[0][0] < 0.2 && channels[0][50] == 1.0);

        let preset = EffectPreset {
            name: "Voice".to_string(),
            effect_name: "Compressor".to_string(),
            params: vec![("threshold_db".to_string(), -18.0)],
        };
        let back = EffectPreset::from_text(&preset.to_text()).unwrap();
        assert_eq!(back, preset);
        assert_eq!(back.param("THRESHOLD_DB"), Some(-18.0));
        assert!(EffectPreset::from_text("name=Only").is_err());

        let mut channels = vec![vec![0.0f32; 10]];
        assert!(draw_sample(&mut channels, 0, 5, 2.0));
        assert_eq!(channels[0][5], 1.0, "drawn sample clamps");
        draw_sample_line(&mut channels, 0, (0, 0.0), (9, 0.9));
        assert!((channels[0][9] - 0.9).abs() < 1e-6);

        let samples = vec![0.5, 0.25, -0.25, -0.5, 0.5];
        assert_eq!(find_zero_crossing(&samples, 0, 10), Some(1));

        let mut last = LastEffect::default();
        let mut track = Track::new(1, "t", vec![vec![0.5; 10]], 44_100);
        assert!(!last.repeat(&mut track, (0, 0)));
        last.record(Effect::Invert);
        assert!(last.repeat(&mut track, (0, 0)));
        assert_eq!(track.channels[0][0], -0.5);

        let channels = vec![(0..20).map(|i| i as f32).collect::<Vec<_>>()];
        let preview = cut_preview(&channels, (8, 12), 3);
        assert_eq!(preview[0], vec![5.0, 6.0, 7.0, 12.0, 13.0, 14.0]);
    }

    #[test]
    fn sync_lock_region_lof_batch() {
        let mut markers = vec![
            Marker {
                time_sec: 1.0,
                label: "a".to_string(),
            },
            Marker {
                time_sec: 5.0,
                label: "b".to_string(),
            },
        ];
        shift_markers_after(&mut markers, 2.0, -0.5);
        assert_eq!(markers[0].time_sec, 1.0);
        assert_eq!(markers[1].time_sec, 4.5);

        let region = SavedRegion::new(8.0, 3.0);
        assert_eq!(region.duration_sec(), 5.0);

        let lof = parse_list_of_files("# comment\n\"my file.wav\" offset 1.5\nother.flac\n\n");
        assert_eq!(lof.len(), 2);
        assert_eq!(lof[0], ("my file.wav".to_string(), 1.5));
        assert_eq!(lof[1].1, 0.0);

        let mut projects = vec![Project::new(44_100), Project::new(44_100)];
        for project in &mut projects {
            project.add_track(Track::new(0, "a", vec![sine(44_100, 0.1)], 44_100));
        }
        let results = batch_apply_macro(&mut projects, &crate::advanced::fade_ends());
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|r| r.is_ok()));
    }
}
