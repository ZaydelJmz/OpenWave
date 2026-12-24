use serde::{Deserialize, Serialize};

pub type FrameRange = (usize, usize);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Marker {
    pub time_sec: f64,
    pub label: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MetadataData {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub track_number: String,
    pub year: String,
    pub genre: String,
    pub comments: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClipData {
    pub id: u64,
    pub name: String,
    pub start_frames: usize,
    pub length_frames: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RealtimeSlot {
    pub name: String,
    pub params: Vec<f32>,
    pub bypass: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NoteData {
    pub start_sec: f64,
    pub dur_sec: f64,
    pub pitch: u8,
    pub velocity: u8,
    pub channel: u8,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct TempoPoint {
    pub time_sec: f64,
    pub bpm: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackKind {
    #[default]
    Wave,
    Note,
    Time,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Track {
    pub id: u64,
    pub name: String,
    /// Deinterleaved channels, each the same length in frames.
    pub channels: Vec<Vec<f32>>,
    pub sample_rate: u32,
    pub gain_db: f32,
    /// -1.0 left, 0.0 center, 1.0 right.
    pub pan: f32,
    pub mute: bool,
    pub solo: bool,
    /// Start position of the track content on the project timeline, in frames.
    pub offset_frames: usize,
    #[serde(default)]
    pub clips: Vec<ClipData>,
    #[serde(default)]
    pub gain_envelope: Vec<(usize, f32)>,
    #[serde(default)]
    pub pan_envelope: Vec<(usize, f32)>,
    #[serde(default)]
    pub realtime: Vec<RealtimeSlot>,
    /// Power toggle for this track's realtime stack (sidebar header).
    #[serde(default = "default_true")]
    pub realtime_enabled: bool,
    #[serde(default)]
    pub spectrogram: bool,
    /// Waveform and spectrogram stacked in one track row.
    #[serde(default)]
    pub multi_view: bool,
    #[serde(default)]
    pub notes: Vec<NoteData>,
    #[serde(default)]
    pub kind: TrackKind,
}

impl Track {
    pub fn new(
        id: u64,
        name: impl Into<String>,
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
            channels,
            sample_rate,
            gain_db: 0.0,
            pan: 0.0,
            mute: false,
            solo: false,
            offset_frames: 0,
            clips: Vec::new(),
            gain_envelope: Vec::new(),
            pan_envelope: Vec::new(),
            realtime: Vec::new(),
            realtime_enabled: true,
            spectrogram: false,
            multi_view: false,
            notes: Vec::new(),
            kind: TrackKind::Wave,
        }
    }

    pub fn frames(&self) -> usize {
        self.channels.first().map(|c| c.len()).unwrap_or(0)
    }

    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    pub fn duration_sec(&self) -> f64 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.frames() as f64 / self.sample_rate as f64
        }
    }

    pub fn end_frame(&self) -> usize {
        self.offset_frames + self.frames()
    }

    pub fn peak(&self) -> f32 {
        self.channels
            .iter()
            .flat_map(|c| c.iter())
            .fold(0.0f32, |m, s| m.max(s.abs()))
    }

    /// Min/max peak pairs, one per `bucket` frames, merged across channels.
    pub fn peaks(&self, bucket: usize) -> Vec<(f32, f32)> {
        let bucket = bucket.max(1);
        let frames = self.frames();
        let mut out = Vec::with_capacity(frames.div_ceil(bucket));
        let mut start = 0;
        while start < frames {
            let end = (start + bucket).min(frames);
            let mut lo = f32::MAX;
            let mut hi = f32::MIN;
            for ch in &self.channels {
                for &s in &ch[start..end] {
                    lo = lo.min(s);
                    hi = hi.max(s);
                }
            }
            if lo == f32::MAX {
                lo = 0.0;
                hi = 0.0;
            }
            out.push((lo, hi));
            start = end;
        }
        out
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    pub sample_rate: u32,
    pub tracks: Vec<Track>,
    pub markers: Vec<Marker>,
    pub next_track_id: u64,
    #[serde(default)]
    pub metadata: MetadataData,
    #[serde(default)]
    pub tempo_points: Vec<TempoPoint>,
    /// Master realtime effect stack, applied to the mixdown.
    #[serde(default)]
    pub master_realtime: Vec<RealtimeSlot>,
    /// Power toggle for the master stack.
    #[serde(default = "default_true")]
    pub master_enabled: bool,
}

fn default_true() -> bool {
    true
}

impl Default for Project {
    fn default() -> Self {
        Self::new(44_100)
    }
}

impl Project {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            name: "Untitled".to_string(),
            sample_rate,
            tracks: Vec::new(),
            markers: Vec::new(),
            next_track_id: 1,
            metadata: MetadataData::default(),
            tempo_points: vec![TempoPoint {
                time_sec: 0.0,
                bpm: 120.0,
            }],
            master_realtime: Vec::new(),
            master_enabled: true,
        }
    }

    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_track_id;
        self.next_track_id += 1;
        id
    }

    pub fn add_track(&mut self, mut track: Track) -> u64 {
        if track.id == 0 {
            track.id = self.alloc_id();
        } else {
            self.next_track_id = self.next_track_id.max(track.id + 1);
        }
        let id = track.id;
        self.tracks.push(track);
        id
    }

    pub fn track_mut(&mut self, id: u64) -> Option<&mut Track> {
        self.tracks.iter_mut().find(|t| t.id == id)
    }

    pub fn track(&self, id: u64) -> Option<&Track> {
        self.tracks.iter().find(|t| t.id == id)
    }

    pub fn remove_track(&mut self, id: u64) -> Option<Track> {
        let pos = self.tracks.iter().position(|t| t.id == id)?;
        Some(self.tracks.remove(pos))
    }

    pub fn total_frames(&self) -> usize {
        self.tracks.iter().map(|t| t.end_frame()).max().unwrap_or(0)
    }

    pub fn duration_sec(&self) -> f64 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.total_frames() as f64 / self.sample_rate as f64
        }
    }

    pub fn any_solo(&self) -> bool {
        self.tracks.iter().any(|t| t.solo)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_normalizes_channel_lengths() {
        let t = Track::new(1, "x", vec![vec![0.1, 0.2, 0.3], vec![0.4]], 44_100);
        assert_eq!(t.frames(), 3);
        assert_eq!(t.channels[1].len(), 3);
        assert!((t.peak() - 0.4).abs() < 1e-6);
    }

    #[test]
    fn peaks_bucket() {
        let t = Track::new(1, "x", vec![vec![-0.5, 0.25, 0.75, -0.1]], 44_100);
        let p = t.peaks(2);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0], (-0.5, 0.25));
        assert_eq!(p[1], (-0.1, 0.75));
    }

    #[test]
    fn master_stack_defaults() {
        let p = Project::new(44_100);
        assert!(p.master_realtime.is_empty());
        assert!(p.master_enabled);
    }

    #[test]
    fn project_ids_and_duration() {
        let mut p = Project::new(48_000);
        let id = p.add_track(Track::new(0, "a", vec![vec![0.0; 48_000]], 48_000));
        assert_eq!(id, 1);
        assert!((p.duration_sec() - 1.0).abs() < 1e-9);
    }
}
