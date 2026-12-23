use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::generate::{tone, white_noise, Waveform};
use crate::model::{Marker, Project, Track};

const MAGIC: &[u8; 8] = b"RUAUD001";

#[derive(Serialize, Deserialize)]
struct ProjectFile {
    format_version: u32,
    project: Project,
}

/// Save a project in the native .ruaudacity format. Samples are stored
/// inside the file, so a project is a single self-contained file.
pub fn save_project(project: &Project, path: &Path) -> Result<(), String> {
    let file = ProjectFile {
        format_version: 1,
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
    let file: ProjectFile = bincode::deserialize(&bytes[MAGIC.len()..])
        .map_err(|e| format!("Project file is damaged: {e}"))?;
    if file.format_version != 1 {
        return Err(format!(
            "Unsupported project format version {}",
            file.format_version
        ));
    }
    Ok(file.project)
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

    // Melody: A minor arpeggio, one note per eighth.
    let notes = [
        440.0f32, 523.25, 659.25, 880.0, 659.25, 523.25, 587.33, 440.0,
    ];
    let mut melody = vec![0.0f32; frames];
    let eighth = (beat / 2.0 * sr as f64) as usize;
    for step in 0..(bars * 8) {
        let freq = notes[step % notes.len()];
        let note = tone(Waveform::Triangle, freq, sr, beat / 2.0, 0.45);
        let start = step * eighth;
        for (i, s) in note.iter().enumerate() {
            if start + i < frames {
                let env = 1.0 - (i as f32 / note.len() as f32) * 0.6;
                melody[start + i] += s * env;
            }
        }
    }
    let mut melody_track = Track::new(0, "Melody", vec![melody], sr);
    melody_track.gain_db = -3.0;
    project.add_track(melody_track);

    // Bass: root notes per bar.
    let roots = [110.0f32, 87.31, 130.81, 98.0];
    let mut bass = vec![0.0f32; frames];
    let bar_frames = (beat * 4.0 * sr as f64) as usize;
    for (bar, root) in roots.iter().enumerate().take(bars) {
        let note = tone(Waveform::Sine, *root, sr, beat * 4.0, 0.6);
        let start = bar * bar_frames;
        for (i, s) in note.iter().enumerate() {
            if start + i < frames {
                bass[start + i] += s;
            }
        }
    }
    let mut bass_track = Track::new(0, "Bass", vec![bass], sr);
    bass_track.gain_db = -6.0;
    project.add_track(bass_track);

    // Hats: short filtered-feeling noise bursts on offbeats.
    let mut hats = vec![0.0f32; frames];
    let burst = white_noise(sr, 0.05, 0.35, 12345);
    for step in 0..(bars * 8) {
        if step % 2 == 1 {
            let start = step * eighth;
            for (i, s) in burst.iter().enumerate() {
                if start + i < frames {
                    let env = 1.0 - i as f32 / burst.len() as f32;
                    hats[start + i] += s * env;
                }
            }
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
    fn demo_project_shape() {
        let p = demo_project();
        assert_eq!(p.tracks.len(), 3);
        assert!((p.duration_sec() - 8.0).abs() < 0.01);
        for t in &p.tracks {
            assert!(t.peak() > 0.1, "track {} is silent", t.name);
        }
    }
}
