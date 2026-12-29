//! Advanced model modules: clips, envelopes, realtime effect stacks,
//! history, preferences, macros + script runner, tempo map, recent files.
//!
//! # Script runner commands ([`run_script`])
//!
//! One command per line; `#` starts a comment, blank lines are ignored.
//! Parameters are `key=value` pairs (values with spaces may be `"quoted"`).
//! Effects apply to every track, restricted to the current selection
//! (whole track when no selection is set). Execution is *not*
//! transactional: lines before a failing line stay applied.
//!
//! ```text
//! select start=0.0 end=1.0        # selection in seconds (or: select all / select none)
//! effect Amplify db=3             # also: Normalize target_db=-1, FadeIn, FadeOut,
//!                                 # Reverse, Invert, RemoveDcOffset, StereoToMono,
//!                                 # MonoToStereo, Echo delay_ms=250 feedback=0.4 mix=0.3,
//!                                 # Reverb room_size=0.5 mix=0.3, Limiter ceiling_db=-1,
//!                                 # NoiseGate threshold_db=-40, HighPass freq=100,
//!                                 # LowPass freq=8000, Notch freq=60,
//!                                 # Tremolo rate_hz=5 depth=0.5, Distortion drive_db=12 mix=0.5,
//!                                 # BassAndTreble bass_db=3 treble_db=2,
//!                                 # ChangeSpeed factor=1.5, ChangePitch semitones=2,
//!                                 # Eq3Band low_db=2 mid_db=0 high_db=2,
//!                                 # Compressor threshold_db=-18 ratio=4
//! generate Tone freq=440 dur=1 amp=0.8 waveform=sine   # waveform: sine|square|sawtooth|triangle
//! generate Noise dur=1 amp=0.5 seed=42
//! generate Silence dur=0.5
//! generate Chirp start=100 end=1000 dur=2 amp=0.7
//! set gain_db=-3 pan=0.2 mute=false solo=false        # applies to all tracks
//! marker time=1.5 label=Chorus
//! macro fade_ends                 # bundled macros: fade_ends, mp3_conversion
//! export /path/to/file.wav        # WAV only; other extensions are an honest error
//! ```
//!
//! Macros ([`Macro`]) use the Audacity-like text form `Command:Param=Value`
//! and share the same command engine; see [`apply_macro`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::dsp::db_to_gain;
use crate::effects::{apply_effect, Effect};
use crate::generate::{self, Waveform};
use crate::mix::mixdown;
use crate::model::{Marker, Project, Track};

// ---------------------------------------------------------------------------
// Clips
// ---------------------------------------------------------------------------

/// One clip on a [`ClipTrack`]: deinterleaved audio placed at
/// `start_frames` on the timeline. Gaps between clips render as silence.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Clip {
    pub id: u64,
    pub name: String,
    pub start_frames: usize,
    pub channels: Vec<Vec<f32>>,
    pub sample_rate: u32,
}

impl Clip {
    pub fn new(
        id: u64,
        name: impl Into<String>,
        start_frames: usize,
        channels: Vec<Vec<f32>>,
        sample_rate: u32,
    ) -> Self {
        let frames = channels.iter().map(|c| c.len()).max().unwrap_or(0);
        let mut channels = if channels.is_empty() {
            vec![Vec::new()]
        } else {
            channels
        };
        for ch in &mut channels {
            ch.resize(frames, 0.0);
        }
        Self {
            id,
            name: name.into(),
            start_frames,
            channels,
            sample_rate,
        }
    }

    pub fn frames(&self) -> usize {
        self.channels.first().map(|c| c.len()).unwrap_or(0)
    }

    pub fn end_frame(&self) -> usize {
        self.start_frames + self.frames()
    }

    pub fn duration_sec(&self) -> f64 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.frames() as f64 / self.sample_rate as f64
        }
    }
}

/// A track made of clips (Audacity-style clip track). Clips may overlap;
/// rendering sums overlaps.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClipTrack {
    pub id: u64,
    pub name: String,
    pub sample_rate: u32,
    pub clips: Vec<Clip>,
    pub next_clip_id: u64,
}

impl ClipTrack {
    pub fn new(id: u64, name: impl Into<String>, sample_rate: u32) -> Self {
        Self {
            id,
            name: name.into(),
            sample_rate,
            clips: Vec::new(),
            next_clip_id: 1,
        }
    }

    /// Add a clip; `clip.id == 0` allocates a fresh id. Returns the id.
    pub fn add_clip(&mut self, mut clip: Clip) -> u64 {
        if clip.id == 0 {
            clip.id = self.next_clip_id;
            self.next_clip_id += 1;
        } else {
            self.next_clip_id = self.next_clip_id.max(clip.id + 1);
        }
        let id = clip.id;
        self.clips.push(clip);
        self.sort_clips();
        id
    }

    pub fn remove_clip(&mut self, clip_id: u64) -> Option<Clip> {
        let pos = self.clips.iter().position(|c| c.id == clip_id)?;
        Some(self.clips.remove(pos))
    }

    pub fn clip(&self, clip_id: u64) -> Option<&Clip> {
        self.clips.iter().find(|c| c.id == clip_id)
    }

    pub fn clip_mut(&mut self, clip_id: u64) -> Option<&mut Clip> {
        self.clips.iter_mut().find(|c| c.id == clip_id)
    }

    pub fn sort_clips(&mut self) {
        self.clips.sort_by_key(|c| (c.start_frames, c.id));
    }

    pub fn total_frames(&self) -> usize {
        self.clips.iter().map(|c| c.end_frame()).max().unwrap_or(0)
    }

    /// Split the clip at a timeline frame. The left part keeps the id and
    /// name; the right part is a new clip named `"<name> (split)"`.
    /// Returns the new clip's id, or `None` when the frame is not strictly
    /// inside the clip.
    pub fn split_clip(&mut self, clip_id: u64, at_frame: usize) -> Option<u64> {
        let pos = self.clips.iter().position(|c| c.id == clip_id)?;
        let clip = &self.clips[pos];
        if at_frame <= clip.start_frames || at_frame >= clip.end_frame() {
            return None;
        }
        let cut = at_frame - clip.start_frames;
        let mut right_channels = Vec::with_capacity(clip.channels.len());
        let clip = &mut self.clips[pos];
        for ch in &mut clip.channels {
            right_channels.push(ch.split_off(cut));
        }
        let right = Clip::new(
            0,
            format!("{} (split)", clip.name),
            at_frame,
            right_channels,
            clip.sample_rate,
        );
        Some(self.add_clip(right))
    }

    /// Trim `trim_start` frames off the head (advancing the start) and
    /// `trim_end` frames off the tail. Returns false for an unknown id.
    /// Trimming everything leaves a zero-frame clip.
    pub fn trim_clip(&mut self, clip_id: u64, trim_start: usize, trim_end: usize) -> bool {
        let Some(clip) = self.clip_mut(clip_id) else {
            return false;
        };
        let frames = clip.frames();
        let head = trim_start.min(frames);
        let tail = trim_end.min(frames - head);
        for ch in &mut clip.channels {
            ch.drain(..head);
            let keep = ch.len() - tail;
            ch.truncate(keep);
        }
        clip.start_frames += head;
        true
    }

    /// Move a clip so it starts at `new_start_frames`.
    pub fn move_clip(&mut self, clip_id: u64, new_start_frames: usize) -> bool {
        let Some(clip) = self.clip_mut(clip_id) else {
            return false;
        };
        clip.start_frames = new_start_frames;
        self.sort_clips();
        true
    }

    /// Sorted, de-duplicated clip start/end frames (for snap targets and
    /// boundary navigation).
    pub fn clip_boundaries(&self) -> Vec<usize> {
        let mut out: Vec<usize> = self
            .clips
            .iter()
            .flat_map(|c| [c.start_frames, c.end_frame()])
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Render to a timeline buffer: deinterleaved channels from frame 0 to
    /// the last clip end, silence in gaps, overlaps summed. Channel count
    /// is the maximum over clips (mono clips feed every channel). An empty
    /// clip track renders one empty channel.
    pub fn render(&self) -> Vec<Vec<f32>> {
        let channel_count = self
            .clips
            .iter()
            .map(|c| c.channels.len())
            .max()
            .unwrap_or(1)
            .max(1);
        let total = self.total_frames();
        let mut out = vec![vec![0.0f32; total]; channel_count];
        for clip in &self.clips {
            for (i, dst) in out.iter_mut().enumerate() {
                let src = if clip.channels.len() == 1 {
                    &clip.channels[0]
                } else {
                    &clip.channels[i.min(clip.channels.len() - 1)]
                };
                for (j, &s) in src.iter().enumerate() {
                    dst[clip.start_frames + j] += s;
                }
            }
        }
        out
    }

    /// Flatten to a plain [`Track`] via [`ClipTrack::render`].
    pub fn to_track(&self) -> Track {
        Track::new(self.id, self.name.clone(), self.render(), self.sample_rate)
    }
}

// ---------------------------------------------------------------------------
// Envelopes
// ---------------------------------------------------------------------------

/// Piecewise-linear automation envelope over frames. `value_at` clamps to
/// the first/last point outside the point range; with no points it returns
/// `default_value` (1.0 for gain, 0.0 for pan).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Envelope {
    pub points: Vec<(usize, f32)>,
    pub default_value: f32,
}

impl Default for Envelope {
    fn default() -> Self {
        Self::gain()
    }
}

impl Envelope {
    pub fn new(default_value: f32) -> Self {
        Self {
            points: Vec::new(),
            default_value,
        }
    }

    /// Gain envelope (unity when empty).
    pub fn gain() -> Self {
        Self::new(1.0)
    }

    /// Pan envelope (center when empty; values -1.0..=1.0).
    pub fn pan() -> Self {
        Self::new(0.0)
    }

    pub fn value_at(&self, frame: usize) -> f32 {
        match self.points.first() {
            None => self.default_value,
            Some(&(f0, v0)) if frame <= f0 => v0,
            Some(_) => {
                for w in self.points.windows(2) {
                    let (fa, va) = w[0];
                    let (fb, vb) = w[1];
                    if frame <= fb {
                        if fb == fa {
                            return vb;
                        }
                        let t = (frame - fa) as f32 / (fb - fa) as f32;
                        return va + (vb - va) * t;
                    }
                }
                self.points
                    .last()
                    .map(|p| p.1)
                    .unwrap_or(self.default_value)
            }
        }
    }

    /// Add a point, keeping points sorted. A point on an existing frame
    /// replaces it. Returns the point's index.
    pub fn add_point(&mut self, frame: usize, value: f32) -> usize {
        match self.points.binary_search_by_key(&frame, |p| p.0) {
            Ok(i) => {
                self.points[i].1 = value;
                i
            }
            Err(i) => {
                self.points.insert(i, (frame, value));
                i
            }
        }
    }

    /// Move point `index` to a new frame/value (re-sorting). Returns the
    /// point's new index, or `None` for an out-of-range index.
    pub fn move_point(&mut self, index: usize, frame: usize, value: f32) -> Option<usize> {
        if index >= self.points.len() {
            return None;
        }
        self.points.remove(index);
        Some(self.add_point(frame, value))
    }

    pub fn delete_point(&mut self, index: usize) -> Option<(usize, f32)> {
        if index < self.points.len() {
            Some(self.points.remove(index))
        } else {
            None
        }
    }

    pub fn clear(&mut self) {
        self.points.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }
}

/// Multiply deinterleaved channels in place by a gain envelope. Envelope
/// frames are relative to the channel start.
pub fn apply_gain_envelope(channels: &mut [Vec<f32>], envelope: &Envelope) {
    for ch in channels.iter_mut() {
        for (i, s) in ch.iter_mut().enumerate() {
            *s *= envelope.value_at(i);
        }
    }
}

/// Render a track to interleaved stereo honoring track gain/pan plus
/// optional gain and pan envelopes (envelope frames are relative to the
/// track content start; the pan envelope adds to the track pan, clamped
/// to -1.0..=1.0). Leading silence for `track.offset_frames` is included,
/// matching the project timeline. Constant-power pan law, as in mixdown.
/// Mute/solo are *not* applied here (that is the mixer's job).
pub fn render_track_with_envelopes(
    track: &Track,
    gain_envelope: Option<&Envelope>,
    pan_envelope: Option<&Envelope>,
) -> Vec<f32> {
    let frames = track.frames();
    let mut out = vec![0.0f32; (track.offset_frames + frames) * 2];
    let gain = db_to_gain(track.gain_db);
    for i in 0..frames {
        let env_gain = gain_envelope.map(|e| e.value_at(i)).unwrap_or(1.0);
        let pan = (track.pan + pan_envelope.map(|e| e.value_at(i)).unwrap_or(0.0)).clamp(-1.0, 1.0);
        let angle = (pan + 1.0) * std::f32::consts::FRAC_PI_4;
        let (pan_r, pan_l) = angle.sin_cos();
        let dst = (track.offset_frames + i) * 2;
        if track.channels.len() == 1 {
            let s = track.channels[0][i] * gain * env_gain;
            out[dst] += s * pan_l * std::f32::consts::SQRT_2;
            out[dst + 1] += s * pan_r * std::f32::consts::SQRT_2;
        } else if track.channels.len() >= 2 {
            out[dst] += track.channels[0][i] * gain * env_gain * pan_l * std::f32::consts::SQRT_2;
            out[dst + 1] +=
                track.channels[1][i] * gain * env_gain * pan_r * std::f32::consts::SQRT_2;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Realtime effect stack
// ---------------------------------------------------------------------------

/// One slot in an [`EffectStack`]. Reuses the destructive [`Effect`] enum
/// (it is `Copy`), applied non-destructively to a render buffer.
#[derive(Clone, Debug)]
pub struct RealtimeEffect {
    pub name: String,
    pub effect: Effect,
    pub bypass: bool,
}

impl RealtimeEffect {
    pub fn new(effect: Effect) -> Self {
        Self {
            name: effect.name().to_string(),
            effect,
            bypass: false,
        }
    }

    pub fn with_name(name: impl Into<String>, effect: Effect) -> Self {
        Self {
            name: name.into(),
            effect,
            bypass: false,
        }
    }
}

/// Ordered realtime (non-destructive) effect chain for a track.
#[derive(Clone, Debug, Default)]
pub struct EffectStack {
    pub effects: Vec<RealtimeEffect>,
}

impl EffectStack {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append an effect; returns its index.
    pub fn add(&mut self, effect: Effect) -> usize {
        self.effects.push(RealtimeEffect::new(effect));
        self.effects.len() - 1
    }

    pub fn remove(&mut self, index: usize) -> Option<RealtimeEffect> {
        if index < self.effects.len() {
            Some(self.effects.remove(index))
        } else {
            None
        }
    }

    /// Move the effect at `from` to position `to`. False if either index
    /// is out of range.
    pub fn move_effect(&mut self, from: usize, to: usize) -> bool {
        if from >= self.effects.len() || to >= self.effects.len() {
            return false;
        }
        let fx = self.effects.remove(from);
        self.effects.insert(to, fx);
        true
    }

    pub fn set_bypass(&mut self, index: usize, bypass: bool) -> bool {
        match self.effects.get_mut(index) {
            Some(fx) => {
                fx.bypass = bypass;
                true
            }
            None => false,
        }
    }

    pub fn toggle_bypass(&mut self, index: usize) -> Option<bool> {
        let fx = self.effects.get_mut(index)?;
        fx.bypass = !fx.bypass;
        Some(fx.bypass)
    }

    pub fn clear(&mut self) {
        self.effects.clear();
    }

    pub fn len(&self) -> usize {
        self.effects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.effects.is_empty()
    }

    /// Apply every non-bypassed effect, in order, to deinterleaved
    /// channels. Length/channel-changing effects reshape `channels`.
    pub fn apply_stack(&self, channels: &mut Vec<Vec<f32>>, sample_rate: u32) {
        if self.effects.iter().all(|fx| fx.bypass) {
            return;
        }
        let mut track = Track::new(0, "realtime", std::mem::take(channels), sample_rate);
        for fx in &self.effects {
            if !fx.bypass {
                apply_effect(&mut track, (0, 0), fx.effect);
            }
        }
        *channels = track.channels;
    }
}

// ---------------------------------------------------------------------------
// History
// ---------------------------------------------------------------------------

/// Generic labelled undo history. `push` records a new state (truncating
/// any redo tail); `undo`/`redo`/`jump_to` move the cursor and return the
/// state there.
#[derive(Clone, Debug)]
pub struct History<T> {
    entries: Vec<(String, T)>,
    cursor: Option<usize>,
}

impl<T> Default for History<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> History<T> {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            cursor: None,
        }
    }

    pub fn with_initial(label: impl Into<String>, state: T) -> Self {
        let mut h = Self::new();
        h.push(label, state);
        h
    }

    pub fn push(&mut self, label: impl Into<String>, state: T) {
        if let Some(c) = self.cursor {
            self.entries.truncate(c + 1);
        }
        self.entries.push((label.into(), state));
        self.cursor = Some(self.entries.len() - 1);
    }

    pub fn current(&self) -> Option<&T> {
        self.cursor.map(|c| &self.entries[c].1)
    }

    pub fn current_label(&self) -> Option<&str> {
        self.cursor.map(|c| self.entries[c].0.as_str())
    }

    /// Cursor index into [`History::labels`], if any state exists.
    pub fn position(&self) -> Option<usize> {
        self.cursor
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn can_undo(&self) -> bool {
        matches!(self.cursor, Some(c) if c > 0)
    }

    pub fn can_redo(&self) -> bool {
        matches!(self.cursor, Some(c) if c + 1 < self.entries.len())
    }

    pub fn undo(&mut self) -> Option<&T> {
        if self.can_undo() {
            self.cursor = self.cursor.map(|c| c - 1);
        }
        self.current()
    }

    pub fn redo(&mut self) -> Option<&T> {
        if self.can_redo() {
            self.cursor = self.cursor.map(|c| c + 1);
        }
        self.current()
    }

    pub fn jump_to(&mut self, index: usize) -> Option<&T> {
        if index < self.entries.len() {
            self.cursor = Some(index);
            self.current()
        } else {
            None
        }
    }

    pub fn labels(&self) -> Vec<&str> {
        self.entries.iter().map(|e| e.0.as_str()).collect()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.cursor = None;
    }
}

// ---------------------------------------------------------------------------
// Preferences
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    Light,
    Dark,
    HighContrast,
}

impl Theme {
    pub fn as_str(&self) -> &'static str {
        match self {
            Theme::Light => "light",
            Theme::Dark => "dark",
            Theme::HighContrast => "high-contrast",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "light" => Some(Theme::Light),
            "dark" => Some(Theme::Dark),
            "high-contrast" | "highcontrast" | "high_contrast" => Some(Theme::HighContrast),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SampleFormat {
    Float32,
    Int24,
    Int16,
}

impl SampleFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            SampleFormat::Float32 => "float32",
            SampleFormat::Int24 => "int24",
            SampleFormat::Int16 => "int16",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "float32" | "32-bit float" => Some(SampleFormat::Float32),
            "int24" | "24-bit" => Some(SampleFormat::Int24),
            "int16" | "16-bit" => Some(SampleFormat::Int16),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExportFormat {
    Wav,
    Mp3,
    Flac,
    Ogg,
}

impl ExportFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            ExportFormat::Wav => "wav",
            ExportFormat::Mp3 => "mp3",
            ExportFormat::Flac => "flac",
            ExportFormat::Ogg => "ogg",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "wav" => Some(ExportFormat::Wav),
            "mp3" => Some(ExportFormat::Mp3),
            "flac" => Some(ExportFormat::Flac),
            "ogg" => Some(ExportFormat::Ogg),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct DevicePrefs {
    pub input_device: String,
    pub output_device: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlaybackPrefs {
    pub buffer_ms: u32,
    pub software_playthrough: bool,
}

impl Default for PlaybackPrefs {
    fn default() -> Self {
        Self {
            buffer_ms: 100,
            software_playthrough: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecordingPrefs {
    pub sound_activated: bool,
    /// Sound-activation threshold in dBFS (negative).
    pub threshold_db: f32,
    /// Overdub latency compensation in milliseconds (negative shifts the
    /// recorded track earlier to align with playback).
    #[serde(default)]
    pub latency_compensation_ms: f32,
}

impl Default for RecordingPrefs {
    fn default() -> Self {
        Self {
            sound_activated: false,
            threshold_db: -50.0,
            latency_compensation_ms: 0.0,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QualityPrefs {
    pub default_sample_rate: u32,
    pub sample_format: SampleFormat,
}

impl Default for QualityPrefs {
    fn default() -> Self {
        Self {
            default_sample_rate: 44_100,
            sample_format: SampleFormat::Float32,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InterfacePrefs {
    pub theme: Theme,
    pub language: String,
}

impl Default for InterfacePrefs {
    fn default() -> Self {
        Self {
            theme: Theme::Dark,
            language: "en".to_string(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrackPrefs {
    pub show_spectrogram_default: bool,
    /// Waveform vertical dB range (e.g. 60.0 for -60..0 dB display).
    pub waveform_db_range: f32,
    /// Show the RMS band inside waveforms (View menu toggle).
    #[serde(default = "default_true")]
    pub show_rms_in_waveform: bool,
}

fn default_true() -> bool {
    true
}

impl Default for TrackPrefs {
    fn default() -> Self {
        Self {
            show_spectrogram_default: false,
            waveform_db_range: 60.0,
            show_rms_in_waveform: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImportExportPrefs {
    pub export_format: ExportFormat,
    pub export_bitrate_kbps: u32,
    /// Detect an imported loop's tempo and align it to the project.
    #[serde(default = "default_true")]
    pub auto_tempo_detection: bool,
}

impl Default for ImportExportPrefs {
    fn default() -> Self {
        Self {
            export_format: ExportFormat::Wav,
            export_bitrate_kbps: 192,
            auto_tempo_detection: true,
        }
    }
}

/// Application preferences, grouped by category like Audacity's dialog.
///
/// Persistence is a simple `key=value` text format (one per line, `#`
/// comments) because `serde_json` is not a core dependency; the struct
/// still derives serde for other encoders (e.g. bincode).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Preferences {
    pub devices: DevicePrefs,
    pub playback: PlaybackPrefs,
    pub recording: RecordingPrefs,
    pub quality: QualityPrefs,
    pub interface: InterfacePrefs,
    pub tracks: TrackPrefs,
    pub import_export: ImportExportPrefs,
    /// Custom keyboard bindings: action name -> shortcut (e.g. "Ctrl+Shift+E").
    pub shortcuts: HashMap<String, String>,
    pub snap_enabled: bool,
    /// Autosave interval in minutes; 0 disables autosave.
    pub autosave_minutes: u32,
    /// Skip scanning plug-in folders at startup (Effects preference).
    #[serde(default)]
    pub skip_plugin_scan: bool,
}

impl Preferences {
    pub fn new() -> Self {
        Self {
            snap_enabled: false,
            autosave_minutes: 5,
            ..Self::default()
        }
    }

    /// Preferences file location:
    /// - honors `$XDG_CONFIG_HOME` when set
    /// - macOS: `~/Library/Application Support/ruaudacity/preferences`
    /// - other Unix: `~/.config/ruaudacity/preferences`
    pub fn config_path() -> PathBuf {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.is_empty() {
                return PathBuf::from(xdg).join("ruaudacity").join("preferences");
            }
        }
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        #[cfg(target_os = "macos")]
        {
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("ruaudacity")
                .join("preferences")
        }
        #[cfg(not(target_os = "macos"))]
        {
            PathBuf::from(home)
                .join(".config")
                .join("ruaudacity")
                .join("preferences")
        }
    }

    pub fn to_key_value_string(&self) -> String {
        fn clean(s: &str) -> String {
            s.replace(['\n', '\r'], " ")
        }
        let mut out = String::from("# ruAudacity preferences\n");
        out += &format!("devices.input={}\n", clean(&self.devices.input_device));
        out += &format!("devices.output={}\n", clean(&self.devices.output_device));
        out += &format!("playback.buffer_ms={}\n", self.playback.buffer_ms);
        out += &format!(
            "playback.software_playthrough={}\n",
            self.playback.software_playthrough
        );
        out += &format!(
            "recording.sound_activated={}\n",
            self.recording.sound_activated
        );
        out += &format!("recording.threshold_db={}\n", self.recording.threshold_db);
        out += &format!(
            "recording.latency_compensation_ms={}\n",
            self.recording.latency_compensation_ms
        );
        out += &format!(
            "quality.default_sample_rate={}\n",
            self.quality.default_sample_rate
        );
        out += &format!(
            "quality.sample_format={}\n",
            self.quality.sample_format.as_str()
        );
        out += &format!("interface.theme={}\n", self.interface.theme.as_str());
        out += &format!("interface.language={}\n", clean(&self.interface.language));
        out += &format!(
            "tracks.show_spectrogram_default={}\n",
            self.tracks.show_spectrogram_default
        );
        out += &format!(
            "tracks.waveform_db_range={}\n",
            self.tracks.waveform_db_range
        );
        out += &format!(
            "import_export.export_format={}\n",
            self.import_export.export_format.as_str()
        );
        out += &format!(
            "import_export.export_bitrate_kbps={}\n",
            self.import_export.export_bitrate_kbps
        );
        out += &format!(
            "tracks.show_rms_in_waveform={}\n",
            self.tracks.show_rms_in_waveform
        );
        out += &format!(
            "import_export.auto_tempo_detection={}\n",
            self.import_export.auto_tempo_detection
        );
        out += &format!("snap_enabled={}\n", self.snap_enabled);
        out += &format!("autosave_minutes={}\n", self.autosave_minutes);
        out += &format!("skip_plugin_scan={}\n", self.skip_plugin_scan);
        let mut shortcuts: Vec<_> = self.shortcuts.iter().collect();
        shortcuts.sort();
        for (action, binding) in shortcuts {
            // Action names must not contain '=' or '.'-leading segments that
            // would break parsing; '=' is replaced, dots are kept (the
            // "shortcut." prefix is stripped once, the rest is the action).
            out += &format!(
                "shortcut.{}={}\n",
                clean(action).replace('=', "_"),
                clean(binding)
            );
        }
        out
    }

    /// Parse the `key=value` format. Unknown keys are ignored (forward
    /// compatibility); malformed known values are an error naming the line.
    pub fn from_key_value_str(text: &str) -> Result<Self, String> {
        let mut prefs = Preferences::new();
        for (lineno, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(format!(
                    "preferences line {}: expected key=value",
                    lineno + 1
                ));
            };
            let key = key.trim();
            let value = value.trim();
            let err = |what: &str| {
                format!(
                    "preferences line {}: invalid {what} value {value:?}",
                    lineno + 1
                )
            };
            let parse_bool = |v: &str| match v.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "on" => Some(true),
                "false" | "0" | "no" | "off" => Some(false),
                _ => None,
            };
            match key {
                "devices.input" => prefs.devices.input_device = value.to_string(),
                "devices.output" => prefs.devices.output_device = value.to_string(),
                "playback.buffer_ms" => {
                    prefs.playback.buffer_ms = value.parse().map_err(|_| err("buffer_ms"))?
                }
                "playback.software_playthrough" => {
                    prefs.playback.software_playthrough =
                        parse_bool(value).ok_or_else(|| err("software_playthrough"))?
                }
                "recording.sound_activated" => {
                    prefs.recording.sound_activated =
                        parse_bool(value).ok_or_else(|| err("sound_activated"))?
                }
                "recording.threshold_db" => {
                    prefs.recording.threshold_db = value.parse().map_err(|_| err("threshold_db"))?
                }
                "recording.latency_compensation_ms" => {
                    prefs.recording.latency_compensation_ms = value
                        .parse()
                        .map_err(|_| err("latency_compensation_ms"))?
                }
                "quality.default_sample_rate" => {
                    prefs.quality.default_sample_rate =
                        value.parse().map_err(|_| err("default_sample_rate"))?
                }
                "quality.sample_format" => {
                    prefs.quality.sample_format =
                        SampleFormat::parse(value).ok_or_else(|| err("sample_format"))?
                }
                "interface.theme" => {
                    prefs.interface.theme = Theme::parse(value).ok_or_else(|| err("theme"))?
                }
                "interface.language" => prefs.interface.language = value.to_string(),
                "tracks.show_spectrogram_default" => {
                    prefs.tracks.show_spectrogram_default =
                        parse_bool(value).ok_or_else(|| err("show_spectrogram_default"))?
                }
                "tracks.waveform_db_range" => {
                    prefs.tracks.waveform_db_range =
                        value.parse().map_err(|_| err("waveform_db_range"))?
                }
                "import_export.export_format" => {
                    prefs.import_export.export_format =
                        ExportFormat::parse(value).ok_or_else(|| err("export_format"))?
                }
                "import_export.export_bitrate_kbps" => {
                    prefs.import_export.export_bitrate_kbps =
                        value.parse().map_err(|_| err("export_bitrate_kbps"))?
                }
                "snap_enabled" => {
                    prefs.snap_enabled = parse_bool(value).ok_or_else(|| err("snap_enabled"))?
                }
                "autosave_minutes" => {
                    prefs.autosave_minutes = value.parse().map_err(|_| err("autosave_minutes"))?
                }
                "tracks.show_rms_in_waveform" => {
                    prefs.tracks.show_rms_in_waveform =
                        parse_bool(value).ok_or_else(|| err("show_rms_in_waveform"))?
                }
                "import_export.auto_tempo_detection" => {
                    prefs.import_export.auto_tempo_detection =
                        parse_bool(value).ok_or_else(|| err("auto_tempo_detection"))?
                }
                "skip_plugin_scan" => {
                    prefs.skip_plugin_scan =
                        parse_bool(value).ok_or_else(|| err("skip_plugin_scan"))?
                }
                _ => {
                    if let Some(action) = key.strip_prefix("shortcut.") {
                        if !action.is_empty() {
                            prefs
                                .shortcuts
                                .insert(action.to_string(), value.to_string());
                        }
                    }
                    // Unknown keys ignored.
                }
            }
        }
        Ok(prefs)
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
            }
        }
        std::fs::write(path, self.to_key_value_string())
            .map_err(|e| format!("Cannot write {}: {e}", path.display()))
    }

    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        Self::from_key_value_str(&text)
    }

    /// Load from [`Preferences::config_path`]; missing file yields defaults.
    pub fn load() -> Self {
        Self::load_from_path(&Self::config_path()).unwrap_or_else(|_| Self::new())
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to_path(&Self::config_path())
    }
}

// ---------------------------------------------------------------------------
// Macros and script runner
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MacroStep {
    pub command: String,
    pub params: Vec<(String, String)>,
}

impl MacroStep {
    pub fn new(command: impl Into<String>, params: Vec<(String, String)>) -> Self {
        Self {
            command: command.into(),
            params,
        }
    }

    /// Case-insensitive parameter lookup.
    pub fn param(&self, key: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }
}

/// An Audacity-style macro: an ordered list of commands with parameters.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Macro {
    pub name: String,
    pub steps: Vec<MacroStep>,
}

/// Split `key=value key2="quoted value"` respecting double quotes.
fn tokenize_params(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for c in s.chars() {
        match c {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn parse_params(s: &str) -> Vec<(String, String)> {
    tokenize_params(s)
        .into_iter()
        .map(|tok| match tok.split_once('=') {
            Some((k, v)) => (k.to_string(), v.to_string()),
            None => (tok, String::new()),
        })
        .collect()
}

impl Macro {
    pub fn new(name: impl Into<String>, steps: Vec<MacroStep>) -> Self {
        Self {
            name: name.into(),
            steps,
        }
    }

    /// Serialize as Audacity-like macro text: an optional `# Macro: name`
    /// header, then `Command:Param=Value Param2="quoted value"` lines.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        if !self.name.is_empty() {
            out += &format!("# Macro: {}\n", self.name.replace(['\n', '\r'], " "));
        }
        for step in &self.steps {
            out += &step.command;
            out.push(':');
            let params: Vec<String> = step
                .params
                .iter()
                .map(|(k, v)| {
                    if v.is_empty() {
                        k.clone()
                    } else if v.chars().any(|c| c.is_whitespace() || c == '"') {
                        format!("{k}=\"{}\"", v.replace('"', ""))
                    } else {
                        format!("{k}={v}")
                    }
                })
                .collect();
            if !params.is_empty() {
                out += &params.join(" ");
            }
            out.push('\n');
        }
        out
    }

    /// Parse macro text. Accepts `Command:Param=Value`, `Command:` and a
    /// bare `Command`; `#` lines are comments (the `# Macro:` header sets
    /// the name). Unknown commands parse fine and fail at apply time.
    pub fn from_text(text: &str) -> Result<Self, String> {
        let mut mac = Macro::default();
        for (lineno, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() {
                continue;
            }
            if let Some(comment) = line.strip_prefix('#') {
                if let Some(name) = comment.trim().strip_prefix("Macro:") {
                    mac.name = name.trim().to_string();
                }
                continue;
            }
            let (command, rest) = match line.split_once(':') {
                Some((c, r)) => (c.trim(), r.trim()),
                None => (line, ""),
            };
            if command.is_empty() {
                return Err(format!("macro line {}: empty command", lineno + 1));
            }
            mac.steps.push(MacroStep {
                command: command.to_string(),
                params: parse_params(rest),
            });
        }
        Ok(mac)
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        std::fs::write(path, self.to_text())
            .map_err(|e| format!("Cannot write {}: {e}", path.display()))
    }

    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        let mut mac = Self::from_text(&text)?;
        if mac.name.is_empty() {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                mac.name = stem.to_string();
            }
        }
        Ok(mac)
    }
}

fn step(command: &str, params: &[(&str, &str)]) -> MacroStep {
    MacroStep::new(
        command,
        params
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    )
}

/// Bundled macro: 1-second fade in and fade out on every track
/// (Audacity's "Fade Ends" style macro).
pub fn fade_ends() -> Macro {
    Macro::new(
        "Fade Ends",
        vec![
            step("FadeIn", &[("Duration", "1")]),
            step("FadeOut", &[("Duration", "1")]),
        ],
    )
}

/// Bundled macro: normalize, then export as MP3 (Audacity's "MP3
/// Conversion" style macro). Note: this build has no MP3 encoder, so
/// applying it normalizes and then fails honestly at the export step
/// unless a `Path` ending in `.wav` is substituted.
pub fn mp3_conversion() -> Macro {
    Macro::new(
        "MP3 Conversion",
        vec![
            step("Normalize", &[("TargetDb", "-1")]),
            step("Export", &[("Format", "MP3"), ("Bitrate", "192")]),
        ],
    )
}

/// Shared execution state for macros and scripts.
struct ExecState {
    /// Selection in seconds (track-content relative); None = whole track.
    selection: Option<(f64, f64)>,
}

impl ExecState {
    fn range_for(&self, track: &Track) -> (usize, usize) {
        match self.selection {
            None => (0, 0), // apply_effect convention: empty = whole track
            Some((start, end)) => {
                let sr = track.sample_rate as f64;
                (
                    (start.max(0.0) * sr).round() as usize,
                    (end.max(0.0) * sr).round() as usize,
                )
            }
        }
    }
}

fn param_f32(params: &[(String, String)], keys: &[&str], default: f32) -> f32 {
    for key in keys {
        if let Some(v) = params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .and_then(|(_, v)| v.parse::<f32>().ok())
        {
            return v;
        }
    }
    default
}

fn param_f64(params: &[(String, String)], keys: &[&str], default: f64) -> f64 {
    param_f32(params, keys, default as f32) as f64
}

fn param_str<'a>(params: &'a [(String, String)], keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| {
        params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    })
}

/// Map a command name + params to an [`Effect`], if it is an effect.
fn effect_for_command(command: &str, params: &[(String, String)]) -> Option<Effect> {
    let p = |keys: &[&str], default: f32| param_f32(params, keys, default);
    let norm = command.replace([' ', '-', '_'], "").to_ascii_lowercase();
    Some(match norm.as_str() {
        "amplify" => {
            // Audacity macros use Ratio; scripts use db.
            if let Some(ratio) = param_str(params, &["ratio"]).and_then(|v| v.parse::<f32>().ok()) {
                Effect::Amplify {
                    db: crate::dsp::gain_to_db(ratio.max(1e-6)),
                }
            } else {
                Effect::Amplify {
                    db: p(&["db", "gain_db", "gain"], 0.0),
                }
            }
        }
        "normalize" => Effect::Normalize {
            target_db: p(&["target_db", "targetdb", "db"], -1.0),
        },
        "fadein" => Effect::FadeIn,
        "fadeout" => Effect::FadeOut,
        "reverse" => Effect::Reverse,
        "invert" => Effect::Invert,
        "removedcoffset" => Effect::RemoveDcOffset,
        "stereotomono" => Effect::StereoToMono,
        "monotostereo" => Effect::MonoToStereo,
        "echo" => Effect::Echo {
            delay_ms: p(&["delay_ms", "delay"], 250.0),
            feedback: p(&["feedback"], 0.4),
            mix: p(&["mix"], 0.3),
        },
        "reverb" => Effect::Reverb {
            room_size: p(&["room_size", "roomsize"], 0.5),
            mix: p(&["mix"], 0.3),
        },
        "limiter" => Effect::Limiter {
            ceiling_db: p(&["ceiling_db", "ceilingdb", "db"], -1.0),
        },
        "noisegate" => Effect::NoiseGate {
            threshold_db: p(&["threshold_db", "thresholddb"], -40.0),
        },
        "highpass" | "highpassfilter" => Effect::HighPass {
            freq: p(&["freq", "frequency", "hz"], 100.0),
        },
        "lowpass" | "lowpassfilter" => Effect::LowPass {
            freq: p(&["freq", "frequency", "hz"], 8_000.0),
        },
        "notch" | "notchfilter" => Effect::Notch {
            freq: p(&["freq", "frequency", "hz"], 60.0),
        },
        "tremolo" => Effect::Tremolo {
            rate_hz: p(&["rate_hz", "rate"], 5.0),
            depth: p(&["depth"], 0.5),
        },
        "distortion" => Effect::Distortion {
            drive_db: p(&["drive_db", "drivedb", "drive"], 12.0),
            mix: p(&["mix"], 0.5),
        },
        "bassandtreble" => Effect::BassAndTreble {
            bass_db: p(&["bass_db", "bassdb", "bass"], 0.0),
            treble_db: p(&["treble_db", "trebledb", "treble"], 0.0),
        },
        "eq3band" | "filtercurveeq" => Effect::Eq3Band {
            low_db: p(&["low_db", "lowdb", "low"], 0.0),
            mid_db: p(&["mid_db", "middb", "mid"], 0.0),
            high_db: p(&["high_db", "highdb", "high"], 0.0),
        },
        "compressor" => Effect::Compressor(crate::dsp::CompressorParams {
            threshold_db: p(&["threshold_db", "thresholddb"], -18.0),
            ratio: p(&["ratio"], 4.0),
            attack_ms: p(&["attack_ms", "attack"], 10.0),
            release_ms: p(&["release_ms", "release"], 100.0),
            makeup_db: p(&["makeup_db", "makeupdb", "makeup"], 0.0),
        }),
        "changespeed" => Effect::ChangeSpeed {
            factor: param_f64(params, &["factor", "speed"], 1.0),
        },
        "changepitch" | "pitchshift" => Effect::PitchShift {
            semitones: param_f64(params, &["semitones", "semi"], 0.0),
        },
        "loudnessnormalization" | "loudnessnormalize" => Effect::LoudnessNormalize {
            target_db: p(&["target_db", "targetdb", "db"], -14.0),
        },
        "clickremoval" => Effect::ClickRemoval {
            threshold: p(&["threshold"], 0.5),
        },
        "clipfix" => Effect::ClipFix {
            threshold: p(&["threshold"], 0.95),
        },
        "phaser" => Effect::Phaser {
            rate_hz: p(&["rate_hz", "rate"], 0.5),
            depth: p(&["depth"], 0.5),
            feedback: p(&["feedback"], 0.3),
        },
        "wahwah" => Effect::Wahwah {
            rate_hz: p(&["rate_hz", "rate"], 1.0),
            depth: p(&["depth"], 0.5),
        },
        _ => return None,
    })
}

fn apply_effect_all_tracks(
    project: &mut Project,
    state: &ExecState,
    effect: Effect,
    params: &[(String, String)],
) {
    // FadeIn/FadeOut with Duration: fade only that many seconds at the
    // track head/tail (used by the fade_ends macro).
    let fade_duration = param_str(params, &["duration"])
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|d| *d > 0.0);
    for track in &mut project.tracks {
        let range = match (effect, fade_duration) {
            (Effect::FadeIn, Some(d)) => {
                let n = (d * track.sample_rate as f64).round() as usize;
                (0, n.min(track.frames()))
            }
            (Effect::FadeOut, Some(d)) => {
                let n = (d * track.sample_rate as f64).round() as usize;
                (track.frames().saturating_sub(n), track.frames())
            }
            _ => state.range_for(track),
        };
        apply_effect(track, range, effect);
    }
}

fn export_project(project: &Project, path: &Path) -> Result<String, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let _ = ext;
    let mix = mixdown(project, (0, 0));
    let mut left = Vec::with_capacity(mix.len() / 2);
    let mut right = Vec::with_capacity(mix.len() / 2);
    for pair in mix.as_chunks::<2>().0 {
        left.push(pair[0]);
        right.push(pair[1]);
    }
    crate::encode::export_audio(
        path,
        &[left, right],
        project.sample_rate,
        &crate::metadata::Metadata::default(),
        &crate::encode::ExportOptions::default(),
    )?;
    Ok(format!("exported {}", path.display()))
}

/// Execute one macro-style command. Returns a log line.
fn exec_command(
    project: &mut Project,
    state: &mut ExecState,
    command: &str,
    params: &[(String, String)],
) -> Result<String, String> {
    let norm = command.replace([' ', '-', '_'], "").to_ascii_lowercase();
    match norm.as_str() {
        "select" | "selectall" => {
            if norm == "selectall" || param_str(params, &["all"]).is_some() {
                state.selection = None;
                return Ok("select all".to_string());
            }
            if param_str(params, &["none"]).is_some() {
                state.selection = Some((0.0, 0.0));
                return Ok("select none".to_string());
            }
            let start = param_f64(params, &["start"], 0.0);
            let end = param_f64(params, &["end"], start);
            state.selection = Some((start.min(end), start.max(end)));
            Ok(format!("select {start}..{end} s"))
        }
        "export" | "exportmp3" | "exportwav" => {
            let format = param_str(params, &["format"]).unwrap_or("");
            if norm == "exportmp3" || format.eq_ignore_ascii_case("mp3") {
                let path = param_str(params, &["path", "file"]).unwrap_or("export.mp3");
                return export_project(project, Path::new(path));
            }
            let path = param_str(params, &["path", "file"])
                .ok_or_else(|| "export: missing Path parameter".to_string())?;
            export_project(project, Path::new(path))
        }
        "tone" | "noise" | "silence" | "chirp" => generate_into_project(project, &norm, params),
        "marker" | "addlabel" => {
            let time = param_f64(params, &["time", "at"], 0.0);
            let label = param_str(params, &["label", "text", "name"])
                .unwrap_or("Marker")
                .to_string();
            project.markers.push(Marker {
                time_sec: time,
                label: label.clone(),
            });
            Ok(format!("marker {label:?} at {time} s"))
        }
        _ => match effect_for_command(command, params) {
            Some(effect) => {
                if project.tracks.is_empty() {
                    return Err(format!("{command}: project has no tracks"));
                }
                apply_effect_all_tracks(project, state, effect, params);
                Ok(format!("applied {}", effect.name()))
            }
            None => Err(format!("unknown command: {command}")),
        },
    }
}

fn generate_into_project(
    project: &mut Project,
    kind: &str,
    params: &[(String, String)],
) -> Result<String, String> {
    let sr = project.sample_rate;
    let dur = param_f64(params, &["dur", "duration", "length"], 1.0);
    let amp = param_f32(params, &["amp", "amplitude"], 0.8);
    let (name, samples) = match kind {
        "tone" => {
            let freq = param_f32(params, &["freq", "frequency", "hz"], 440.0);
            let waveform = match param_str(params, &["waveform", "wave"])
                .unwrap_or("sine")
                .to_ascii_lowercase()
                .as_str()
            {
                "square" => Waveform::Square,
                "sawtooth" | "saw" => Waveform::Sawtooth,
                "triangle" => Waveform::Triangle,
                _ => Waveform::Sine,
            };
            (
                format!("Tone {freq} Hz"),
                generate::tone(waveform, freq, sr, dur, amp),
            )
        }
        "noise" => {
            let seed = param_str(params, &["seed"])
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(42);
            (
                "Noise".to_string(),
                generate::white_noise(sr, dur, amp, seed),
            )
        }
        "silence" => ("Silence".to_string(), generate::silence(sr, dur)),
        "chirp" => {
            let start = param_f32(params, &["start", "start_hz", "from"], 100.0);
            let end = param_f32(params, &["end", "end_hz", "to"], 1_000.0);
            (
                "Chirp".to_string(),
                generate::chirp(start, end, sr, dur, amp),
            )
        }
        _ => return Err(format!("unknown generate kind: {kind}")),
    };
    let frames = samples.len();
    project.add_track(Track::new(0, name.clone(), vec![samples], sr));
    Ok(format!("generated {name} ({frames} frames)"))
}

/// Apply a macro to a project. Returns log lines; an unknown or
/// unsupported command is an error (earlier steps stay applied).
pub fn apply_macro(project: &mut Project, mac: &Macro) -> Result<Vec<String>, String> {
    let mut state = ExecState { selection: None };
    let mut log = Vec::new();
    for (i, step) in mac.steps.iter().enumerate() {
        let line = exec_command(project, &mut state, &step.command, &step.params).map_err(|e| {
            format!(
                "macro {:?} step {} ({}): {e}",
                mac.name,
                i + 1,
                step.command
            )
        })?;
        log.push(line);
    }
    Ok(log)
}

/// Run a script (see module docs for the command list). Returns log
/// lines; the first failing line aborts with its line number.
pub fn run_script(project: &mut Project, text: &str) -> Result<Vec<String>, String> {
    let mut state = ExecState { selection: None };
    let mut log = Vec::new();
    for (lineno, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let verb = parts.next().unwrap_or("").to_ascii_lowercase();
        let rest = parts.next().unwrap_or("").trim();
        let result: Result<String, String> = match verb.as_str() {
            "select" => {
                if rest.eq_ignore_ascii_case("all") {
                    state.selection = None;
                    Ok("select all".to_string())
                } else if rest.eq_ignore_ascii_case("none") {
                    state.selection = Some((0.0, 0.0));
                    Ok("select none".to_string())
                } else {
                    exec_command(project, &mut state, "Select", &parse_params(rest))
                }
            }
            "effect" => {
                let mut p = rest.splitn(2, char::is_whitespace);
                let name = p.next().unwrap_or("");
                if name.is_empty() {
                    Err("effect: missing effect name".to_string())
                } else {
                    exec_command(
                        project,
                        &mut state,
                        name,
                        &parse_params(p.next().unwrap_or("")),
                    )
                }
            }
            "generate" => {
                let mut p = rest.splitn(2, char::is_whitespace);
                let kind = p.next().unwrap_or("").to_ascii_lowercase();
                if kind.is_empty() {
                    Err("generate: missing kind (Tone|Noise|Silence|Chirp)".to_string())
                } else {
                    generate_into_project(project, &kind, &parse_params(p.next().unwrap_or("")))
                }
            }
            "export" => {
                let path = rest.trim_matches('"');
                if path.is_empty() {
                    Err("export: missing path".to_string())
                } else {
                    export_project(project, Path::new(path))
                }
            }
            "set" => {
                let params = parse_params(rest);
                for track in &mut project.tracks {
                    if let Some(v) =
                        param_str(&params, &["gain_db", "gain"]).and_then(|v| v.parse().ok())
                    {
                        track.gain_db = v;
                    }
                    if let Some(v) = param_str(&params, &["pan"]).and_then(|v| v.parse().ok()) {
                        track.pan = v;
                    }
                    if let Some(v) = param_str(&params, &["mute"]) {
                        track.mute =
                            matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "yes");
                    }
                    if let Some(v) = param_str(&params, &["solo"]) {
                        track.solo =
                            matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "yes");
                    }
                }
                Ok(format!("set {} track(s)", project.tracks.len()))
            }
            "marker" => exec_command(project, &mut state, "Marker", &parse_params(rest)),
            "macro" => {
                let mac = match rest.to_ascii_lowercase().as_str() {
                    "fade_ends" | "fade ends" => fade_ends(),
                    "mp3_conversion" | "mp3 conversion" => mp3_conversion(),
                    other => {
                        return Err(format!(
                            "script line {}: unknown macro {other:?}",
                            lineno + 1
                        ))
                    }
                };
                match apply_macro(project, &mac) {
                    Ok(lines) => {
                        log.extend(lines);
                        Ok(format!("macro {} done", mac.name))
                    }
                    Err(e) => Err(e),
                }
            }
            other => Err(format!("unknown script command: {other}")),
        };
        match result {
            Ok(line) => log.push(line),
            Err(e) => return Err(format!("script line {}: {e}", lineno + 1)),
        }
    }
    Ok(log)
}

// ---------------------------------------------------------------------------
// Tempo map (time track)
// ---------------------------------------------------------------------------

/// One ruler beat position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RulerBeat {
    /// Beat index from 0.
    pub beat: usize,
    pub time_sec: f64,
    /// Bar index from 0.
    pub bar: usize,
    pub is_downbeat: bool,
}

/// Piecewise-constant tempo map: `(time_sec, bpm)` points, sorted by time.
/// Before the first point (and when empty) the first/default tempo holds.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TempoMap {
    pub points: Vec<(f64, f64)>,
}

impl Default for TempoMap {
    fn default() -> Self {
        Self::new(120.0)
    }
}

impl TempoMap {
    pub fn new(bpm: f64) -> Self {
        Self {
            points: vec![(0.0, bpm.max(1.0))],
        }
    }

    pub fn add_point(&mut self, time_sec: f64, bpm: f64) {
        let time_sec = time_sec.max(0.0);
        match self.points.binary_search_by(|p| {
            p.0.partial_cmp(&time_sec)
                .unwrap_or(std::cmp::Ordering::Equal)
        }) {
            Ok(i) => self.points[i].1 = bpm.max(1.0),
            Err(i) => self.points.insert(i, (time_sec, bpm.max(1.0))),
        }
    }

    pub fn remove_point(&mut self, index: usize) -> Option<(f64, f64)> {
        if index < self.points.len() {
            Some(self.points.remove(index))
        } else {
            None
        }
    }

    pub fn bpm_at(&self, time_sec: f64) -> f64 {
        let mut bpm = self.points.first().map(|p| p.1).unwrap_or(120.0);
        for &(t, b) in &self.points {
            if t <= time_sec {
                bpm = b;
            } else {
                break;
            }
        }
        bpm
    }

    /// Beat position (fractional, beat 0 at time 0) of a time.
    pub fn time_to_beat(&self, time_sec: f64) -> f64 {
        if time_sec <= 0.0 {
            return time_sec * self.bpm_at(0.0) / 60.0;
        }
        let mut beat = 0.0;
        let mut prev_t = 0.0;
        let mut prev_bpm = self.bpm_at(0.0);
        for &(t, bpm) in &self.points {
            if t <= 0.0 {
                prev_bpm = bpm;
                continue;
            }
            if t >= time_sec {
                break;
            }
            beat += (t - prev_t) * prev_bpm / 60.0;
            prev_t = t;
            prev_bpm = bpm;
        }
        beat + (time_sec - prev_t) * prev_bpm / 60.0
    }

    /// Time in seconds of a (fractional) beat position.
    pub fn beat_to_time(&self, beat: f64) -> f64 {
        if beat <= 0.0 {
            return beat * 60.0 / self.bpm_at(0.0);
        }
        let mut remaining = beat;
        let mut prev_t = 0.0;
        let mut prev_bpm = self.bpm_at(0.0);
        for &(t, bpm) in &self.points {
            if t <= 0.0 {
                prev_bpm = bpm;
                continue;
            }
            let segment_beats = (t - prev_t) * prev_bpm / 60.0;
            if remaining <= segment_beats {
                return prev_t + remaining * 60.0 / prev_bpm;
            }
            remaining -= segment_beats;
            prev_t = t;
            prev_bpm = bpm;
        }
        prev_t + remaining * 60.0 / prev_bpm
    }

    /// Ruler beat positions up to `end_sec` (inclusive of beat 0).
    pub fn ruler_beat_positions(&self, end_sec: f64, beats_per_bar: usize) -> Vec<RulerBeat> {
        let beats_per_bar = beats_per_bar.max(1);
        let total_beats = self.time_to_beat(end_sec.max(0.0)).floor() as usize;
        (0..=total_beats)
            .map(|beat| RulerBeat {
                beat,
                time_sec: self.beat_to_time(beat as f64),
                bar: beat / beats_per_bar,
                is_downbeat: beat % beats_per_bar == 0,
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Recent files
// ---------------------------------------------------------------------------

/// Most-recent-first file list, de-duplicated and capped (default 10).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecentFiles {
    pub paths: Vec<PathBuf>,
    pub cap: usize,
}

impl Default for RecentFiles {
    fn default() -> Self {
        Self::new(10)
    }
}

impl RecentFiles {
    pub fn new(cap: usize) -> Self {
        Self {
            paths: Vec::new(),
            cap: cap.max(1),
        }
    }

    /// Add (or move to front) a path; trims to the cap.
    pub fn add(&mut self, path: impl Into<PathBuf>) {
        let path = path.into();
        self.paths.retain(|p| p != &path);
        self.paths.insert(0, path);
        self.paths.truncate(self.cap);
    }

    pub fn remove(&mut self, path: &Path) -> bool {
        let before = self.paths.len();
        self.paths.retain(|p| p != path);
        self.paths.len() != before
    }

    pub fn clear(&mut self) {
        self.paths.clear();
    }

    pub fn list(&self) -> &[PathBuf] {
        &self.paths
    }

    /// Persist as one path per line.
    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
            }
        }
        let text: String = self
            .paths
            .iter()
            .map(|p| format!("{}\n", p.display()))
            .collect();
        std::fs::write(path, text).map_err(|e| format!("Cannot write {}: {e}", path.display()))
    }

    pub fn load_from_path(path: &Path, cap: usize) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
        let mut recent = Self::new(cap);
        // File is most-recent-first; add in reverse so order is preserved.
        for line in text.lines().rev() {
            let line = line.trim();
            if !line.is_empty() {
                recent.add(PathBuf::from(line));
            }
        }
        Ok(recent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("ruaudacity-adv-{}-{name}", std::process::id()))
    }

    #[test]
    fn clip_split_trim_move_render_boundaries() {
        let mut ct = ClipTrack::new(1, "clips", 44_100);
        let a = ct.add_clip(Clip::new(0, "a", 2, vec![vec![1.0, 1.0, 1.0, 1.0]], 44_100));
        let b = ct.add_clip(Clip::new(0, "b", 8, vec![vec![2.0, 2.0]], 44_100));
        assert_eq!(ct.total_frames(), 10);
        let rendered = ct.render();
        assert_eq!(rendered.len(), 1);
        assert_eq!(
            rendered[0],
            vec![0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 2.0, 2.0]
        );
        assert_eq!(ct.clip_boundaries(), vec![2, 6, 8, 10]);

        // Split inside, reject outside.
        assert!(ct.split_clip(a, 2).is_none());
        let right = ct.split_clip(a, 4).expect("split");
        assert_eq!(ct.clip(a).unwrap().frames(), 2);
        assert_eq!(ct.clip(right).unwrap().start_frames, 4);
        assert_eq!(ct.clip(right).unwrap().frames(), 2);

        // Trim head+tail, then move into the gap.
        assert!(ct.trim_clip(b, 1, 0));
        assert_eq!(ct.clip(b).unwrap().start_frames, 9);
        assert_eq!(ct.clip(b).unwrap().frames(), 1);
        assert!(ct.move_clip(b, 6));
        assert_eq!(ct.render()[0][6], 2.0);
        assert!(!ct.move_clip(999, 0));
    }

    #[test]
    fn clip_render_stereo_overlap_sums() {
        let mut ct = ClipTrack::new(1, "s", 48_000);
        ct.add_clip(Clip::new(0, "mono", 0, vec![vec![0.5, 0.5]], 48_000));
        ct.add_clip(Clip::new(0, "st", 1, vec![vec![0.25], vec![-0.25]], 48_000));
        let r = ct.render();
        assert_eq!(r.len(), 2);
        assert_eq!(r[0], vec![0.5, 0.75]);
        assert_eq!(r[1], vec![0.5, 0.25]);
        assert!(ClipTrack::new(2, "e", 44_100).render()[0].is_empty());
    }

    #[test]
    fn envelope_interp_and_editing() {
        let mut env = Envelope::gain();
        assert_eq!(env.value_at(100), 1.0);
        env.add_point(0, 0.0);
        env.add_point(100, 1.0);
        env.add_point(200, 0.0);
        assert!((env.value_at(50) - 0.5).abs() < 1e-6);
        assert_eq!(env.value_at(500), 0.0);
        // Replace on same frame, move re-sorts, delete.
        env.add_point(100, 0.5);
        assert_eq!(env.points.len(), 3);
        let idx = env.move_point(2, 300, 1.0).unwrap();
        assert_eq!(idx, 2);
        assert_eq!(env.value_at(300), 1.0);
        assert_eq!(env.delete_point(0), Some((0, 0.0)));
        assert!(env.delete_point(99).is_none());

        let mut channels = vec![vec![1.0; 101]];
        let mut ramp = Envelope::gain();
        ramp.add_point(0, 0.0);
        ramp.add_point(100, 1.0);
        apply_gain_envelope(&mut channels, &ramp);
        assert_eq!(channels[0][0], 0.0);
        assert!((channels[0][50] - 0.5).abs() < 1e-6);
        assert_eq!(channels[0][100], 1.0);
    }

    #[test]
    fn render_track_gain_and_pan_envelopes() {
        let mut track = Track::new(1, "t", vec![vec![1.0; 4]], 44_100);
        track.offset_frames = 2;
        let mut pan = Envelope::pan();
        pan.add_point(0, -1.0);
        pan.add_point(3, 1.0);
        let out = render_track_with_envelopes(&track, None, Some(&pan));
        assert_eq!(out.len(), 12);
        assert_eq!(&out[0..4], &[0.0, 0.0, 0.0, 0.0]); // offset silence
        assert!(out[4] > 1.0 && out[5].abs() < 0.01); // hard left
        assert!(out[10].abs() < 0.01 && out[11] > 1.0); // hard right

        let mut gain = Envelope::gain();
        gain.add_point(0, 0.0);
        let out = render_track_with_envelopes(&track, Some(&gain), None);
        assert!(out.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn effect_stack_order_bypass_move() {
        let mut stack = EffectStack::new();
        stack.add(Effect::Amplify { db: -6.0206 });
        stack.add(Effect::Invert);
        assert_eq!(stack.len(), 2);
        let mut channels = vec![vec![1.0, 1.0]];
        stack.apply_stack(&mut channels, 44_100);
        assert!((channels[0][0] + 0.5).abs() < 0.01);

        stack.set_bypass(1, true);
        let mut channels = vec![vec![1.0]];
        stack.apply_stack(&mut channels, 44_100);
        assert!((channels[0][0] - 0.5).abs() < 0.01);

        assert!(stack.move_effect(1, 0));
        assert_eq!(stack.effects[0].name, "Invert");
        assert!(!stack.move_effect(0, 9));
        assert_eq!(stack.toggle_bypass(0), Some(false));
        assert!(stack.remove(0).is_some());
        assert!(stack.remove(9).is_none());

        // Length-changing effect reshapes the buffer.
        let mut stack = EffectStack::new();
        stack.add(Effect::ChangeSpeed { factor: 2.0 });
        let mut channels = vec![vec![0.5; 100]];
        stack.apply_stack(&mut channels, 44_100);
        assert_eq!(channels[0].len(), 50);
    }

    #[test]
    fn history_undo_redo_jump() {
        let mut h: History<i32> = History::with_initial("open", 0);
        h.push("edit", 1);
        h.push("effect", 2);
        assert_eq!(h.labels(), vec!["open", "edit", "effect"]);
        assert_eq!(h.undo(), Some(&1));
        assert!(h.can_redo());
        assert_eq!(h.redo(), Some(&2));
        assert_eq!(h.jump_to(0), Some(&0));
        assert!(!h.can_undo());
        assert_eq!(h.undo(), Some(&0));
        // Push after jump truncates the redo tail.
        h.push("new branch", 9);
        assert_eq!(h.labels(), vec!["open", "new branch"]);
        assert!(!h.can_redo());
        assert!(h.jump_to(99).is_none());
    }

    #[test]
    fn preferences_round_trip() {
        let mut prefs = Preferences::new();
        prefs.devices.input_device = "USB Mic".to_string();
        prefs.interface.theme = Theme::HighContrast;
        prefs.quality.default_sample_rate = 48_000;
        prefs.quality.sample_format = SampleFormat::Int24;
        prefs.import_export.export_format = ExportFormat::Mp3;
        prefs.recording.sound_activated = true;
        prefs.recording.threshold_db = -42.5;
        prefs.tracks.show_rms_in_waveform = false;
        prefs.import_export.auto_tempo_detection = false;
        prefs.skip_plugin_scan = true;
        prefs.snap_enabled = true;
        prefs
            .shortcuts
            .insert("export".to_string(), "Ctrl+Shift+E".to_string());
        let text = prefs.to_key_value_string();
        let back = Preferences::from_key_value_str(&text).unwrap();
        assert_eq!(back.devices.input_device, "USB Mic");
        assert_eq!(back.interface.theme, Theme::HighContrast);
        assert_eq!(back.quality.default_sample_rate, 48_000);
        assert_eq!(back.quality.sample_format, SampleFormat::Int24);
        assert_eq!(back.import_export.export_format, ExportFormat::Mp3);
        assert!(back.recording.sound_activated);
        assert!((back.recording.threshold_db + 42.5).abs() < 1e-6);
        assert_eq!(back.shortcuts["export"], "Ctrl+Shift+E");
        assert!(back.snap_enabled);
        assert_eq!(back.autosave_minutes, 5);
        assert!(!back.tracks.show_rms_in_waveform);
        assert!(!back.import_export.auto_tempo_detection);
        assert!(back.skip_plugin_scan);
        // Defaults: RMS shown, tempo detection on, plug-ins scanned.
        let defaults = Preferences::new();
        assert!(defaults.tracks.show_rms_in_waveform);
        assert!(defaults.import_export.auto_tempo_detection);
        assert!(!defaults.skip_plugin_scan);
        assert!(!defaults.snap_enabled);
        // Unknown keys ignored, bad known values rejected.
        assert!(Preferences::from_key_value_str("future.key=1\n").is_ok());
        assert!(Preferences::from_key_value_str("playback.buffer_ms=abc\n").is_err());
        assert!(Preferences::config_path().ends_with("ruaudacity/preferences"));

        let path = temp_path("prefs");
        prefs.save_to_path(&path).unwrap();
        let loaded = Preferences::load_from_path(&path).unwrap();
        assert_eq!(loaded.devices.input_device, "USB Mic");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn macro_text_round_trip_and_apply() {
        let mac = fade_ends();
        let text = mac.to_text();
        assert!(text.contains("FadeIn:Duration=1"));
        let back = Macro::from_text(&text).unwrap();
        assert_eq!(back.name, "Fade Ends");
        assert_eq!(back.steps.len(), 2);
        assert_eq!(back.steps[0].param("duration"), Some("1"));

        // Audacity-style quoted params parse.
        let aud = Macro::from_text("Amplify:Ratio=\"0.5\"\nSelectAll:\n").unwrap();
        assert_eq!(aud.steps[0].param("Ratio"), Some("0.5"));

        let mut project = Project::new(44_100);
        project.add_track(Track::new(0, "t", vec![vec![1.0; 44_100 * 3]], 44_100));
        let log = apply_macro(&mut project, &mac).unwrap();
        assert_eq!(log.len(), 2);
        assert!(project.tracks[0].channels[0][0].abs() < 0.01);
        assert!(project.tracks[0].channels[0][44_100 * 3 - 1].abs() < 0.01);
        assert!(project.tracks[0].channels[0][44_100 + 22_050] > 0.9);

        // Unknown command is an honest error.
        let bad = Macro::new("bad", vec![step("NoSuchCommand", &[])]);
        assert!(apply_macro(&mut project, &bad)
            .unwrap_err()
            .contains("unknown command"));

        // MP3 conversion: normalizes and exports a real MP3.
        let mp3 = temp_path("macro-conversion.mp3");
        let mac = Macro::new(
            "MP3 Conversion",
            vec![
                step("Normalize", &[("TargetDb", "-1")]),
                step(
                    "Export",
                    &[("Format", "MP3"), ("Path", mp3.to_str().unwrap())],
                ),
            ],
        );
        let log = apply_macro(&mut project, &mac).unwrap();
        assert_eq!(log.len(), 2);
        let bytes = std::fs::read(&mp3).unwrap();
        assert!(bytes.len() > 1000);
        let _ = std::fs::remove_file(&mp3);
    }

    #[test]
    fn script_runner_end_to_end() {
        let mut project = Project::new(44_100);
        let wav = temp_path("script.wav");
        let script = format!(
            "# demo\ngenerate Tone freq=440 dur=0.1 amp=0.5\nselect start=0 end=0.05\neffect Amplify db=-6.0206\nselect all\nmarker time=0.05 label=Mid\nset gain_db=-3\nexport {}\n",
            wav.display()
        );
        let log = run_script(&mut project, &script).unwrap();
        assert_eq!(project.tracks.len(), 1);
        assert_eq!(project.markers.len(), 1);
        assert_eq!(project.tracks[0].gain_db, -3.0);
        assert!(log.iter().any(|l| l.contains("exported")));
        assert!(wav.exists());
        let _ = std::fs::remove_file(&wav);

        // Unknown command / bad export carry line numbers.
        let err = run_script(&mut project, "generate Silence dur=0.1\nbogus x\n").unwrap_err();
        assert!(err.contains("line 2"), "{err}");
        let mp3 = temp_path("script.mp3");
        let log = run_script(&mut project, &format!("export {}\n", mp3.display())).unwrap();
        assert!(log.iter().any(|l| l.contains("exported")));
        assert!(mp3.exists());
        let _ = std::fs::remove_file(&mp3);
        let err = run_script(&mut project, "export /tmp/x.xyz\n").unwrap_err();
        assert!(err.contains("Unsupported export format"), "{err}");
    }

    #[test]
    fn tempo_map_conversions_and_ruler() {
        let mut map = TempoMap::new(120.0);
        assert!((map.time_to_beat(2.0) - 4.0).abs() < 1e-9);
        assert!((map.beat_to_time(4.0) - 2.0).abs() < 1e-9);
        map.add_point(2.0, 60.0); // from 2 s on: 1 beat/sec
        assert_eq!(map.bpm_at(1.0), 120.0);
        assert_eq!(map.bpm_at(3.0), 60.0);
        assert!((map.time_to_beat(4.0) - 6.0).abs() < 1e-9);
        assert!((map.beat_to_time(6.0) - 4.0).abs() < 1e-9);
        assert!((map.beat_to_time(map.time_to_beat(3.3)) - 3.3).abs() < 1e-9);

        let ruler = map.ruler_beat_positions(4.0, 4);
        assert_eq!(ruler.len(), 7); // beats 0..=6
        assert!(ruler[0].is_downbeat && ruler[0].bar == 0);
        assert!(ruler[4].is_downbeat && ruler[4].bar == 1);
        assert!((ruler[4].time_sec - 2.0).abs() < 1e-9);
    }

    #[test]
    fn recent_files_dedupe_cap_persist() {
        let mut recent = RecentFiles::new(3);
        recent.add("/a.wav");
        recent.add("/b.wav");
        recent.add("/a.wav"); // moves to front, no duplicate
        assert_eq!(recent.list().len(), 2);
        assert_eq!(recent.list()[0], PathBuf::from("/a.wav"));
        recent.add("/c.wav");
        recent.add("/d.wav"); // cap 3 drops /b.wav
        assert_eq!(recent.list().len(), 3);
        assert!(!recent.list().contains(&PathBuf::from("/b.wav")));

        let path = temp_path("recent.txt");
        recent.save_to_path(&path).unwrap();
        let loaded = RecentFiles::load_from_path(&path, 10).unwrap();
        assert_eq!(loaded.list(), recent.list());
        let _ = std::fs::remove_file(&path);
        assert!(recent.remove(Path::new("/a.wav")));
        assert!(!recent.remove(Path::new("/a.wav")));
    }
}
