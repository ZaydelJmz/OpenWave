use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::generate::white_noise;
use crate::model::{
    ClipData, Marker, MetadataData, NoteData, Project, RealtimeSlot, TempoPoint, Track, TrackKind,
};

const MAGIC: &[u8; 8] = b"RUAUD001";

#[derive(Serialize, Deserialize)]
struct ProjectFile {
    format_version: u32,
    project: Project,
}

/// Format version 2 layout, before the master realtime stack and the
/// per-track realtime power / multi-view fields existed. bincode is
/// not self-describing, so old files need their exact old layout to
/// load; they are converted to the current model on open.
#[derive(Serialize, Deserialize)]
struct LegacyTrack {
    id: u64,
    name: String,
    channels: Vec<Vec<f32>>,
    sample_rate: u32,
    gain_db: f32,
    pan: f32,
    mute: bool,
    solo: bool,
    offset_frames: usize,
    clips: Vec<ClipData>,
    gain_envelope: Vec<(usize, f32)>,
    pan_envelope: Vec<(usize, f32)>,
    realtime: Vec<RealtimeSlot>,
    spectrogram: bool,
    notes: Vec<NoteData>,
    kind: TrackKind,
}

#[derive(Serialize, Deserialize)]
struct LegacyProject {
    name: String,
    sample_rate: u32,
    tracks: Vec<LegacyTrack>,
    markers: Vec<Marker>,
    next_track_id: u64,
    metadata: MetadataData,
    tempo_points: Vec<TempoPoint>,
}

#[derive(Serialize, Deserialize)]
struct LegacyProjectFile {
    format_version: u32,
    project: LegacyProject,
}

impl From<LegacyProject> for Project {
    fn from(old: LegacyProject) -> Self {
        Self {
            name: old.name,
            sample_rate: old.sample_rate,
            tracks: old
                .tracks
                .into_iter()
                .map(|t| Track {
                    id: t.id,
                    name: t.name,
                    channels: t.channels,
                    sample_rate: t.sample_rate,
                    gain_db: t.gain_db,
                    pan: t.pan,
                    mute: t.mute,
                    solo: t.solo,
                    offset_frames: t.offset_frames,
                    clips: t.clips,
                    gain_envelope: t.gain_envelope,
                    pan_envelope: t.pan_envelope,
                    realtime: t.realtime,
                    realtime_enabled: true,
                    spectrogram: t.spectrogram,
                    multi_view: false,
                    notes: t.notes,
                    kind: t.kind,
                })
                .collect(),
            markers: old.markers,
            next_track_id: old.next_track_id,
            metadata: old.metadata,
            tempo_points: old.tempo_points,
            master_realtime: Vec::new(),
            master_enabled: true,
        }
    }
}

/// Save a project in the native .ruaudacity format. Samples are stored
/// inside the file, so a project is a single self-contained file.
pub fn save_project(project: &Project, path: &Path) -> Result<(), String> {
    let file = ProjectFile {
        format_version: 3,
        project: project.clone(),
    };
    let body = bincode::serialize(&file).map_err(|e| format!("Serialize failed: {e}"))?;
    let mut bytes = Vec::with_capacity(MAGIC.len() + body.len());
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&body);
    std::fs::write(path, bytes).map_err(|e| format!("Cannot write {}: {e}", path.display()))
}

pub fn load_project(path: &Path) -> Result<Project, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    if bytes.len() < MAGIC.len() || &bytes[..MAGIC.len()] != MAGIC {
        return Err("Not a ruAudacity project file".to_string());
    }
    let body = &bytes[MAGIC.len()..];
    // The format version is the first bincode field: a little-endian
    // u32. Peek at it to pick the layout before deserializing.
    if body.len() < 4 {
        return Err("Project file is damaged: too short".to_string());
    }
    let version = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
    match version {
        3 => {
            let file: ProjectFile =
                bincode::deserialize(body).map_err(|e| format!("Project file is damaged: {e}"))?;
            Ok(file.project)
        }
        2 => {
            let file: LegacyProjectFile =
                bincode::deserialize(body).map_err(|e| format!("Project file is damaged: {e}"))?;
            Ok(file.project.into())
        }
        other => Err(format!("Unsupported project format version {other}")),
    }
}

/// A small synthesized multitrack demo: melody, bass, and noise hats.
/// Used for first-launch testing without any files.
pub fn demo_project() -> Project {
    let sr = 44_100;
    let mut project = Project::new(sr);
    project.name = "Demo Project".to_string();
    let bpm = 120.0f64;
    let beat = 60.0 / bpm;
    let bars = 4;
    let total_sec = beat * 4.0 * bars as f64;
    let frames = (total_sec * sr as f64) as usize;

    // Melody: A minor arpeggio plucks, one note per eighth, with a
    // short gap and exponential decay so the waveform reads as notes.
    let notes = [
        440.0f32, 523.25, 659.25, 880.0, 659.25, 523.25, 587.33, 440.0,
    ];
    let velocities = [1.0f32, 0.62, 0.85, 0.7, 0.92, 0.6, 0.8, 0.66];
    let mut melody = vec![0.0f32; frames];
    let eighth = (beat / 2.0 * sr as f64) as usize;
    for step in 0..(bars * 8) {
        let freq = notes[step % notes.len()];
        let vel = velocities[step % velocities.len()];
        let note_frames = (eighth as f64 * 0.9) as usize;
        let start = step * eighth;
        for i in 0..note_frames {
            if start + i >= frames {
                break;
            }
            let t = i as f64 / sr as f64;
            let env = 0.25 + 0.75 * (-2.0 * i as f64 / note_frames as f64).exp() as f32;
            let fundamental = (2.0 * std::f64::consts::PI * freq as f64 * t).sin() as f32;
            let harmonic = (2.0 * std::f64::consts::PI * freq as f64 * 2.0 * t).sin() as f32;
            melody[start + i] += (fundamental * 0.42 + harmonic * 0.13) * env * vel;
        }
    }
    let mut melody_track = Track::new(0, "Melody", vec![melody], sr);
    melody_track.gain_db = -3.0;
    project.add_track(melody_track);

    // Bass: one note per beat with gaps and a decaying envelope, so it
    // does not render as a solid block.
    let roots = [110.0f32, 87.31, 130.81, 98.0];
    let mut bass = vec![0.0f32; frames];
    let beat_frames = (beat * sr as f64) as usize;
    for bar in 0..bars {
        let root = roots[bar % roots.len()];
        let pattern = [root, root, root * 1.5, root * 2.0];
        for (b, freq) in pattern.iter().enumerate() {
            let start = (bar * 4 + b) * beat_frames;
            let note_frames = (beat_frames as f64 * 0.72) as usize;
            for i in 0..note_frames {
                if start + i >= frames {
                    break;
                }
                let t = i as f64 / sr as f64;
                let attack = (i as f32 / (0.008 * sr as f32)).min(1.0);
                let decay = 0.16 + 0.84 * (-3.0 * i as f64 / note_frames as f64).exp() as f32;
                let release = ((note_frames - i) as f32 / (0.03 * sr as f32)).min(1.0);
                let fundamental = (2.0 * std::f64::consts::PI * *freq as f64 * t).sin() as f32;
                let harmonic = (2.0 * std::f64::consts::PI * *freq as f64 * 2.0 * t).sin() as f32;
                bass[start + i] += (fundamental * 0.5 + harmonic * 0.12) * attack * decay * release;
            }
        }
    }
    let mut bass_track = Track::new(0, "Bass", vec![bass], sr);
    bass_track.gain_db = -6.0;
    project.add_track(bass_track);

    // Hats: short high-passed noise bursts, louder on offbeats.
    let mut hats = vec![0.0f32; frames];
    let burst = white_noise(sr, 0.045, 0.4, 12345);
    for step in 0..(bars * 8) {
        let start = step * eighth;
        let vel = if step % 2 == 1 { 1.0 } else { 0.45 };
        let mut prev = 0.0f32;
        for (i, s) in burst.iter().enumerate() {
            if start + i >= frames {
                break;
            }
            let hp = s - prev * 0.72;
            prev = *s;
            let env = (-4.5 * i as f64 / burst.len() as f64).exp() as f32;
            hats[start + i] += hp * env * vel;
        }
    }
    let mut hat_track = Track::new(0, "Hats", vec![hats], sr);
    hat_track.gain_db = -10.0;
    hat_track.pan = 0.3;
    project.add_track(hat_track);

    project.markers = vec![
        Marker {
            time_sec: 0.0,
            label: "Intro".to_string(),
        },
        Marker {
            time_sec: beat * 8.0,
            label: "Halfway".to_string(),
        },
    ];
    project
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_round_trip() {
        let mut project = demo_project();
        project.tracks[0].mute = true;
        project.tracks[1].pan = -0.5;
        let path = std::env::temp_dir().join(format!(
            "ruaudacity-test-{}-project.ruaudacity",
            std::process::id()
        ));
        save_project(&project, &path).unwrap();
        let loaded = load_project(&path).unwrap();
        assert_eq!(loaded.name, project.name);
        assert_eq!(loaded.sample_rate, project.sample_rate);
        assert_eq!(loaded.tracks.len(), 3);
        assert_eq!(loaded.markers.len(), 2);
        assert_eq!(loaded.markers[1].label, "Halfway");
        assert!(loaded.tracks[0].mute);
        assert!((loaded.tracks[1].pan + 0.5).abs() < 1e-6);
        assert_eq!(loaded.tracks[0].channels[0], project.tracks[0].channels[0]);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn legacy_v2_project_loads_with_master_defaults() {
        // A version 2 file, as written before the master stack
        // existed, must still open with the new fields defaulted.
        let legacy = LegacyProjectFile {
            format_version: 2,
            project: LegacyProject {
                name: "Old".to_string(),
                sample_rate: 44_100,
                tracks: vec![LegacyTrack {
                    id: 1,
                    name: "Voice".to_string(),
                    channels: vec![vec![0.1, -0.1]],
                    sample_rate: 44_100,
                    gain_db: 0.0,
                    pan: 0.0,
                    mute: false,
                    solo: false,
                    offset_frames: 0,
                    clips: Vec::new(),
                    gain_envelope: Vec::new(),
                    pan_envelope: Vec::new(),
                    realtime: vec![RealtimeSlot {
                        name: "Reverb".to_string(),
                        params: vec![0.6, 0.3],
                        bypass: false,
                    }],
                    spectrogram: false,
                    notes: Vec::new(),
                    kind: TrackKind::Wave,
                }],
                markers: Vec::new(),
                next_track_id: 2,
                metadata: MetadataData::default(),
                tempo_points: Vec::new(),
            },
        };
        let path = std::env::temp_dir().join(format!(
            "ruaudacity-test-{}-legacy.ruaudacity",
            std::process::id()
        ));
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&bincode::serialize(&legacy).unwrap());
        std::fs::write(&path, bytes).unwrap();
        let loaded = load_project(&path).unwrap();
        assert_eq!(loaded.name, "Old");
        assert_eq!(loaded.tracks[0].realtime.len(), 1);
        assert!(loaded.tracks[0].realtime_enabled);
        assert!(!loaded.tracks[0].multi_view);
        assert!(loaded.master_realtime.is_empty());
        assert!(loaded.master_enabled);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn demo_project_shape() {
        let p = demo_project();
        assert_eq!(p.tracks.len(), 3);
        assert!((p.duration_sec() - 8.0).abs() < 0.01);
        for t in &p.tracks {
            assert!(t.peak() > 0.1, "track {} is silent", t.name);
        }
    }
}
