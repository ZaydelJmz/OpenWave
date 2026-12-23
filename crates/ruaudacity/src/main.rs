mod audio_engine;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use audio_engine::AudioEngine;
use ruaudacity_core::dsp::{self, CompressorParams};
use ruaudacity_core::dsp_extra;
use ruaudacity_core::effects::{apply_effect, Effect};
use ruaudacity_core::generate::{chirp, silence, tone, white_noise, Waveform};
use ruaudacity_core::io::{
    audio_file_info, load_audio_file, write_wav, write_wav_channels, WavBitDepth,
};
use ruaudacity_core::mix::{mixdown, stats};
use ruaudacity_core::model::{Marker, Project, Track};
use ruaudacity_core::peaks::{column_peak, compute_peaks, PeakBucket, PEAK_BUCKET};
use ruaudacity_core::{demo_project, edit, load_project, save_project};

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(first) = args.first() {
        match first.as_str() {
            "--version" | "-V" | "version" => {
                println!("ruAudacity {VERSION}");
                return;
            }
            "--help" | "-h" | "help" => {
                print_help();
                return;
            }
            "info" => {
                let Some(path) = args.get(1) else {
                    eprintln!("Usage: ruaudacity info <file>");
                    std::process::exit(2);
                };
                match audio_file_info(Path::new(path)) {
                    Ok(info) => {
                        println!("File: {}", info.path);
                        println!("Sample rate: {} Hz", info.sample_rate);
                        println!("Channels: {}", info.channels);
                        println!("Frames: {}", info.frames);
                        println!("Duration: {:.3} s", info.duration_sec);
                        println!(
                            "Peak: {:.4} ({:.2} dB)",
                            info.peak,
                            dsp::gain_to_db(info.peak)
                        );
                        println!("RMS: {:.4} ({:.2} dB)", info.rms, dsp::gain_to_db(info.rms));
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "convert" => {
                let (Some(input), Some(output)) = (args.get(1), args.get(2)) else {
                    eprintln!("Usage: ruaudacity convert <in> <out.wav>");
                    std::process::exit(2);
                };
                match load_audio_file(Path::new(input)).and_then(|track| {
                    write_wav_channels(
                        Path::new(output),
                        &track.channels,
                        track.sample_rate,
                        WavBitDepth::Int16,
                    )
                }) {
                    Ok(()) => println!("Wrote {output}"),
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "demo" => {
                let Some(output) = args.get(1) else {
                    eprintln!("Usage: ruaudacity demo <out.wav>");
                    std::process::exit(2);
                };
                let project = demo_project();
                let mix = mixdown(&project, (0, 0));
                match write_wav(
                    Path::new(output),
                    &mix,
                    2,
                    project.sample_rate,
                    WavBitDepth::Int16,
                ) {
                    Ok(()) => println!("Wrote demo mixdown to {output}"),
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            _ => {}
        }
    }

    let load_demo = args.iter().any(|a| a == "--demo")
        || std::env::var("RUAUDACITY_DEMO").is_ok_and(|v| v == "1");
    let open_path = args.iter().find(|a| !a.starts_with('-')).map(PathBuf::from);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ruAudacity")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([900.0, 560.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        "ruAudacity",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_visuals(light_visuals());
            let mut app = RuAudacityApp::default();
            if load_demo {
                app.load_demo();
            }
            if let Some(path) = open_path {
                app.open_path(&path);
            }
            Ok(Box::new(app))
        }),
    );
    if let Err(e) = result {
        eprintln!("ruAudacity failed to start: {e}");
        std::process::exit(1);
    }
}

fn print_help() {
    println!("ruAudacity {VERSION}");
    println!("An independent Rust reimplementation of the Audacity workflow, by AunuCore.");
    println!();
    println!("Usage:");
    println!("  ruaudacity                  Open the editor");
    println!("  ruaudacity --demo           Open the editor with the demo project");
    println!("  ruaudacity <file>           Open an audio or project file");
    println!("  ruaudacity info <file>      Print audio file information");
    println!("  ruaudacity convert <in> <out.wav>");
    println!("  ruaudacity demo <out.wav>   Render the demo project to WAV");
    println!("  ruaudacity --version");
}

fn light_visuals() -> egui::Visuals {
    let mut visuals = egui::Visuals::light();
    visuals.panel_fill = egui::Color32::from_rgb(238, 238, 238);
    visuals.window_fill = egui::Color32::from_rgb(245, 245, 245);
    visuals.extreme_bg_color = egui::Color32::WHITE;
    visuals.widgets.noninteractive.bg_fill = egui::Color32::from_rgb(238, 238, 238);
    visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(225, 225, 225);
    visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(210, 224, 245);
    visuals.widgets.active.bg_fill = egui::Color32::from_rgb(180, 205, 240);
    visuals.selection.bg_fill = egui::Color32::from_rgb(170, 200, 240);
    visuals
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FileMode {
    OpenAudio,
    OpenProject,
    SaveProject,
    ExportMix,
    ExportTrack,
}

struct FileDialog {
    mode: FileMode,
    dir: PathBuf,
    filename: String,
}

struct EffectDialog {
    kind: &'static str,
    a: f32,
    b: f32,
    c: f32,
}

struct GenerateDialog {
    kind: &'static str,
    waveform: usize,
    freq: f32,
    freq_end: f32,
    duration: f32,
    amplitude: f32,
    into_selection: bool,
    text: String,
}

enum Dialog {
    File(FileDialog),
    Effect(EffectDialog),
    Generate(GenerateDialog),
    About,
    Shortcuts,
    Info(String, String),
}

type PeakCache = HashMap<u64, (u64, Vec<Vec<PeakBucket>>)>;

struct RuAudacityApp {
    project: Project,
    project_path: Option<PathBuf>,
    dirty: bool,
    selected_track: Option<u64>,
    selection: Option<(usize, usize)>,
    playhead_frame: f64,
    loop_enabled: bool,
    px_per_sec: f32,
    scroll_sec: f32,
    show_markers: bool,
    clipboard: Option<Vec<Vec<f32>>>,
    undo_stack: Vec<Project>,
    redo_stack: Vec<Project>,
    status: String,
    engine: AudioEngine,
    dialog: Option<Dialog>,
    export_depth: WavBitDepth,
    peak_cache: PeakCache,
    track_versions: HashMap<u64, u64>,
    meter_l: f32,
    meter_r: f32,
}

impl Default for RuAudacityApp {
    fn default() -> Self {
        Self {
            project: Project::default(),
            project_path: None,
            dirty: false,
            selected_track: None,
            selection: None,
            playhead_frame: 0.0,
            loop_enabled: false,
            px_per_sec: 90.0,
            scroll_sec: 0.0,
            show_markers: true,
            clipboard: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            status: "Ready. Import audio, record, generate, or load the demo project.".to_string(),
            engine: AudioEngine::new(),
            dialog: None,
            export_depth: WavBitDepth::Int16,
            peak_cache: HashMap::new(),
            track_versions: HashMap::new(),
            meter_l: 0.0,
            meter_r: 0.0,
        }
    }
}

fn fmt_time(sec: f64) -> String {
    if !sec.is_finite() || sec < 0.0 {
        return "00:00:00.000".to_string();
    }
    let total_ms = (sec * 1000.0).round() as u64;
    let ms = total_ms % 1000;
    let s = (total_ms / 1000) % 60;
    let m = (total_ms / 60_000) % 60;
    let h = total_ms / 3_600_000;
    format!("{h:02}:{m:02}:{s:02}.{ms:03}")
}

impl RuAudacityApp {
    fn load_demo(&mut self) {
        self.project = demo_project();
        self.project_path = None;
        self.dirty = false;
        self.selected_track = self.project.tracks.first().map(|t| t.id);
        self.selection = None;
        self.playhead_frame = 0.0;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.peak_cache.clear();
        self.zoom_fit(1100.0);
        self.status = "Demo project loaded. Press Play.".to_string();
    }

    fn open_path(&mut self, path: &Path) {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext == "ruaudacity" {
            match load_project(path) {
                Ok(project) => {
                    self.project = project;
                    self.project_path = Some(path.to_path_buf());
                    self.dirty = false;
                    self.selected_track = self.project.tracks.first().map(|t| t.id);
                    self.selection = None;
                    self.playhead_frame = 0.0;
                    self.undo_stack.clear();
                    self.redo_stack.clear();
                    self.peak_cache.clear();
                    self.status = format!("Opened project {}", path.display());
                }
                Err(e) => self.status = e,
            }
        } else {
            self.import_audio(path);
        }
    }

    fn import_audio(&mut self, path: &Path) {
        match load_audio_file(path) {
            Ok(mut track) => {
                self.snapshot();
                if self.project.tracks.is_empty() {
                    self.project.sample_rate = track.sample_rate;
                } else if track.sample_rate != self.project.sample_rate {
                    let ratio = self.project.sample_rate as f64 / track.sample_rate as f64;
                    track.channels = track
                        .channels
                        .iter()
                        .map(|ch| dsp::resample(ch, ratio))
                        .collect();
                    track.sample_rate = self.project.sample_rate;
                }
                let name = track.name.clone();
                let id = self.project.add_track(track);
                self.selected_track = Some(id);
                self.dirty = true;
                self.status = format!("Imported {name}");
            }
            Err(e) => self.status = e,
        }
    }

    fn snapshot(&mut self) {
        self.undo_stack.push(self.project.clone());
        if self.undo_stack.len() > 40 {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    fn undo(&mut self) {
        if let Some(previous) = self.undo_stack.pop() {
            self.redo_stack.push(self.project.clone());
            self.project = previous;
            self.peak_cache.clear();
            self.dirty = true;
            self.status = "Undo".to_string();
        }
    }

    fn redo(&mut self) {
        if let Some(next) = self.redo_stack.pop() {
            self.undo_stack.push(self.project.clone());
            self.project = next;
            self.peak_cache.clear();
            self.dirty = true;
            self.status = "Redo".to_string();
        }
    }

    fn bump(&mut self, track_id: u64) {
        *self.track_versions.entry(track_id).or_insert(0) += 1;
        self.dirty = true;
    }

    fn selection_range(&self) -> Option<(usize, usize)> {
        self.selection.filter(|(a, b)| b > a)
    }

    /// Convert a timeline selection to a track-local range.
    fn local_range(&self, track: &Track) -> (usize, usize) {
        match self.selection_range() {
            Some((start, end)) => {
                let local_start = start
                    .saturating_sub(track.offset_frames)
                    .min(track.frames());
                let local_end = end.saturating_sub(track.offset_frames).min(track.frames());
                (local_start, local_end.max(local_start))
            }
            None => (0, track.frames()),
        }
    }

    fn target_track_ids(&self) -> Vec<u64> {
        if let Some(id) = self.selected_track {
            if self.project.track(id).is_some() {
                return vec![id];
            }
        }
        self.project.tracks.iter().map(|t| t.id).collect()
    }

    fn play(&mut self) {
        if self.project.tracks.is_empty() {
            self.status = "Nothing to play. Import audio or load the demo project.".to_string();
            return;
        }
        let buffer = mixdown(&self.project, (0, 0));
        let start = match self.selection_range() {
            Some((start, _)) => start,
            None => self.playhead_frame as usize,
        };
        let loop_range = if self.loop_enabled {
            self.selection_range()
        } else {
            None
        };
        match self
            .engine
            .play(buffer, self.project.sample_rate, start, loop_range)
        {
            Ok(()) => self.status = "Playing".to_string(),
            Err(e) => self.status = e,
        }
    }

    fn stop(&mut self) {
        self.engine.stop();
        self.status = "Stopped".to_string();
    }

    fn toggle_record(&mut self) {
        if self.engine.is_recording() {
            let name = format!("Recorded Track {}", self.project.tracks.len() + 1);
            match self.engine.stop_recording(name) {
                Ok(mut track) => {
                    self.snapshot();
                    if track.sample_rate != self.project.sample_rate {
                        let ratio = self.project.sample_rate as f64 / track.sample_rate as f64;
                        track.channels = track
                            .channels
                            .iter()
                            .map(|ch| dsp::resample(ch, ratio))
                            .collect();
                        track.sample_rate = self.project.sample_rate;
                    }
                    track.offset_frames = self.playhead_frame as usize;
                    let id = self.project.add_track(track);
                    self.selected_track = Some(id);
                    self.dirty = true;
                    self.status = "Recording added as a new track".to_string();
                }
                Err(e) => self.status = e,
            }
        } else {
            self.engine.stop();
            match self.engine.start_recording() {
                Ok(()) => self.status = "Recording. Press Record again to stop.".to_string(),
                Err(e) => self.status = e,
            }
        }
    }

    fn zoom_fit(&mut self, width_px: f32) {
        let duration = self.project.duration_sec().max(1.0);
        self.px_per_sec = (width_px / duration as f32).clamp(2.0, 2000.0);
        self.scroll_sec = 0.0;
    }
}

impl RuAudacityApp {
    fn do_cut(&mut self) {
        let Some(id) = self.selected_track else {
            return;
        };
        let Some(track) = self.project.track(id).cloned() else {
            return;
        };
        let range = self.local_range(&track);
        if range.0 == range.1 {
            return;
        }
        self.snapshot();
        if let Some(track) = self.project.track_mut(id) {
            self.clipboard = Some(edit::cut_range(track, range));
        }
        self.selection = None;
        self.bump(id);
        self.status = "Cut".to_string();
    }

    fn do_copy(&mut self) {
        let Some(id) = self.selected_track else {
            return;
        };
        let Some(track) = self.project.track(id) else {
            return;
        };
        let range = self.local_range(track);
        self.clipboard = Some(edit::copy_range(track, range));
        self.status = "Copied".to_string();
    }

    fn do_paste(&mut self) {
        let Some(clipboard) = self.clipboard.clone() else {
            self.status = "Clipboard is empty".to_string();
            return;
        };
        self.snapshot();
        if let Some(id) = self
            .selected_track
            .filter(|id| self.project.track(*id).is_some())
        {
            let at = {
                let track = self.project.track(id).unwrap();
                (self.playhead_frame as usize)
                    .saturating_sub(track.offset_frames)
                    .min(track.frames())
            };
            if let Some(track) = self.project.track_mut(id) {
                edit::paste_at(track, at, &clipboard);
            }
            self.bump(id);
        } else {
            let track = Track::new(0, "Pasted Audio", clipboard, self.project.sample_rate);
            let id = self.project.add_track(track);
            self.selected_track = Some(id);
        }
        self.dirty = true;
        self.status = "Pasted".to_string();
    }

    fn do_delete(&mut self) {
        let Some(id) = self.selected_track else {
            return;
        };
        let Some(track) = self.project.track(id).cloned() else {
            return;
        };
        let range = self.local_range(&track);
        if range.0 == range.1 {
            return;
        }
        self.snapshot();
        if let Some(track) = self.project.track_mut(id) {
            edit::delete_range(track, range);
        }
        self.selection = None;
        self.bump(id);
        self.status = "Deleted selection".to_string();
    }

    fn do_trim(&mut self) {
        let Some(id) = self.selected_track else {
            return;
        };
        let Some(track) = self.project.track(id).cloned() else {
            return;
        };
        if self.selection_range().is_none() {
            self.status = "Select audio first, then Trim".to_string();
            return;
        }
        let range = self.local_range(&track);
        self.snapshot();
        if let Some(track) = self.project.track_mut(id) {
            edit::trim_to_range(track, range);
        }
        self.selection = None;
        self.playhead_frame = 0.0;
        self.bump(id);
        self.status = "Trimmed to selection".to_string();
    }

    fn do_silence_selection(&mut self) {
        let ids = self.target_track_ids();
        self.snapshot();
        for id in ids {
            let range = {
                let Some(track) = self.project.track(id) else {
                    continue;
                };
                self.local_range(track)
            };
            if let Some(track) = self.project.track_mut(id) {
                edit::silence_range(track, range);
            }
            self.bump(id);
        }
        self.status = "Silenced selection".to_string();
    }

    fn do_split(&mut self) {
        let Some(id) = self.selected_track else {
            return;
        };
        let Some(track) = self.project.track(id).cloned() else {
            return;
        };
        let at = (self.playhead_frame as usize).saturating_sub(track.offset_frames);
        if at == 0 || at >= track.frames() {
            self.status = "Move the playhead inside the track to split".to_string();
            return;
        }
        self.snapshot();
        let new_id = self.project.alloc_id();
        let right = {
            let track = self.project.track_mut(id).unwrap();
            edit::split_at(track, at, new_id)
        };
        self.project.add_track(right);
        self.bump(id);
        self.dirty = true;
        self.status = "Split track at playhead".to_string();
    }

    fn apply_effect_dialog(&mut self, dialog: &EffectDialog) {
        let effect = match dialog.kind {
            "Amplify" => Effect::Amplify { db: dialog.a },
            "Normalize" => Effect::Normalize {
                target_db: dialog.a,
            },
            "Fade In" => Effect::FadeIn,
            "Fade Out" => Effect::FadeOut,
            "Reverse" => Effect::Reverse,
            "Invert" => Effect::Invert,
            "Change Speed" => Effect::ChangeSpeed {
                factor: dialog.a as f64,
            },
            "Change Pitch" => Effect::PitchShift {
                semitones: dialog.a as f64,
            },
            "Filter Curve EQ" => Effect::Eq3Band {
                low_db: dialog.a,
                mid_db: dialog.b,
                high_db: dialog.c,
            },
            "Compressor" => Effect::Compressor(CompressorParams {
                threshold_db: dialog.a,
                ratio: dialog.b,
                makeup_db: dialog.c,
                ..Default::default()
            }),
            "Limiter" => Effect::Limiter {
                ceiling_db: dialog.a,
            },
            "Noise Gate" => Effect::NoiseGate {
                threshold_db: dialog.a,
            },
            "Echo" => Effect::Echo {
                delay_ms: dialog.a,
                feedback: dialog.b,
                mix: dialog.c,
            },
            "Reverb" => Effect::Reverb {
                room_size: dialog.a,
                mix: dialog.b,
            },
            "Remove DC Offset" => Effect::RemoveDcOffset,
            "Bass and Treble" => Effect::BassAndTreble {
                bass_db: dialog.a,
                treble_db: dialog.b,
            },
            "Loudness Normalization" => Effect::LoudnessNormalize {
                target_db: dialog.a,
            },
            "Truncate Silence" => Effect::TruncateSilence {
                threshold_db: dialog.a,
                max_silence_sec: dialog.b as f64,
            },
            "Repeat" => Effect::Repeat {
                count: dialog.a.max(1.0) as usize,
            },
            "Click Removal" => Effect::ClickRemoval {
                threshold: dialog.a,
            },
            "Clip Fix" => Effect::ClipFix {
                threshold: dialog.a,
            },
            "Distortion" => Effect::Distortion {
                drive_db: dialog.a,
                mix: dialog.b,
            },
            "Phaser" => Effect::Phaser {
                rate_hz: dialog.a,
                depth: dialog.b,
                feedback: dialog.c,
            },
            "Wahwah" => Effect::Wahwah {
                rate_hz: dialog.a,
                depth: dialog.b,
            },
            "Vocoder" => Effect::Vocoder {
                carrier_hz: dialog.a,
            },
            "Paulstretch" => Effect::Paulstretch {
                factor: dialog.a as f64,
            },
            "Change Tempo" => Effect::ChangeTempo {
                percent: dialog.a as f64,
            },
            "Sliding Stretch" => Effect::SlidingStretch {
                tempo_percent: dialog.a as f64,
                semitones: dialog.b as f64,
            },
            "Tremolo" => Effect::Tremolo {
                rate_hz: dialog.a,
                depth: dialog.b,
            },
            "High-Pass Filter" => Effect::HighPass { freq: dialog.a },
            "Low-Pass Filter" => Effect::LowPass { freq: dialog.a },
            "Notch Filter" => Effect::Notch { freq: dialog.a },
            "Auto Duck" => {
                self.apply_auto_duck(dialog.a, dialog.b);
                return;
            }
            _ => return,
        };
        let ids = self.target_track_ids();
        if ids.is_empty() {
            self.status = "No track to process".to_string();
            return;
        }
        self.snapshot();
        for id in ids {
            let range = {
                let Some(track) = self.project.track(id) else {
                    continue;
                };
                self.local_range(track)
            };
            if let Some(track) = self.project.track_mut(id) {
                apply_effect(track, range, effect);
            }
            self.bump(id);
        }
        self.status = format!("Applied {}", effect.name());
    }

    fn apply_generate(&mut self, dialog: &GenerateDialog) {
        let sr = self.project.sample_rate;
        let samples = match dialog.kind {
            "Tone" => {
                let waveform = match dialog.waveform {
                    1 => Waveform::Square,
                    2 => Waveform::Sawtooth,
                    3 => Waveform::Triangle,
                    _ => Waveform::Sine,
                };
                tone(
                    waveform,
                    dialog.freq,
                    sr,
                    dialog.duration as f64,
                    dialog.amplitude,
                )
            }
            "Noise" => white_noise(sr, dialog.duration as f64, dialog.amplitude, 0xA0D10),
            "Silence" => silence(sr, dialog.duration as f64),
            "Chirp" => chirp(
                dialog.freq,
                dialog.freq_end,
                sr,
                dialog.duration as f64,
                dialog.amplitude,
            ),
            "DTMF Tones" => dsp_extra::dtmf(&dialog.text, sr, 0.2, 0.1, dialog.amplitude),
            "Rhythm Track" => dsp_extra::rhythm_track(
                sr,
                dialog.freq as f64,
                4,
                (dialog.duration as usize).max(1),
                dialog.amplitude,
            ),
            _ => return,
        };
        self.snapshot();
        if dialog.into_selection {
            if let Some(id) = self
                .selected_track
                .filter(|id| self.project.track(*id).is_some())
            {
                let range = {
                    let track = self.project.track(id).unwrap();
                    self.local_range(track)
                };
                if let Some(track) = self.project.track_mut(id) {
                    if range.0 != range.1 {
                        edit::delete_range(track, range);
                    }
                    edit::paste_at(track, range.0, &[samples]);
                }
                self.bump(id);
                self.status = format!("Generated {} into selection", dialog.kind);
                return;
            }
        }
        let mut track = Track::new(0, dialog.kind, vec![samples], sr);
        track.offset_frames = self.playhead_frame as usize;
        let id = self.project.add_track(track);
        self.selected_track = Some(id);
        self.dirty = true;
        self.status = format!("Generated {} as a new track", dialog.kind);
    }

    fn analyze_text(&self, kind: &str) -> String {
        let ids = self.target_track_ids();
        let mut lines = Vec::new();
        for id in ids {
            let Some(track) = self.project.track(id) else {
                continue;
            };
            let range = self.local_range(track);
            let flat: Vec<f32> = track
                .channels
                .iter()
                .flat_map(|ch| ch[range.0..range.1].iter().copied())
                .collect();
            let s = stats(&flat);
            match kind {
                "Find Clipping" => {
                    let mut times = Vec::new();
                    if let Some(ch) = track.channels.first() {
                        for (i, sample) in ch[range.0..range.1].iter().enumerate() {
                            if sample.abs() >= 0.999 && times.len() < 10 {
                                times.push(fmt_time(
                                    (range.0 + i) as f64 / track.sample_rate as f64,
                                ));
                            }
                        }
                    }
                    lines.push(format!(
                        "{}: {} clipping samples. First at: {}",
                        track.name,
                        s.clipping_samples,
                        if times.is_empty() {
                            "none".to_string()
                        } else {
                            times.join(", ")
                        }
                    ));
                }
                "Plot Spectrum" => {
                    let mono: Vec<f32> = if track.channels.is_empty() {
                        Vec::new()
                    } else {
                        (range.0..range.1)
                            .map(|i| {
                                track.channels.iter().map(|ch| ch[i]).sum::<f32>()
                                    / track.channels.len() as f32
                            })
                            .collect()
                    };
                    let peaks = spectrum_peaks(&mono, track.sample_rate, 5);
                    lines.push(format!("{}: strongest frequencies", track.name));
                    for (freq, mag_db) in peaks {
                        lines.push(format!("  {freq:.1} Hz at {mag_db:.1} dB"));
                    }
                }
                _ => {
                    lines.push(format!(
                        "{}: peak {:.2} dB, RMS {:.2} dB, DC offset {:.5}, clipping {} samples",
                        track.name, s.peak_db, s.rms_db, s.dc_offset, s.clipping_samples
                    ));
                }
            }
        }
        if lines.is_empty() {
            "No track to analyze".to_string()
        } else {
            lines.join("\n")
        }
    }

    fn save_project_to(&mut self, path: &Path) {
        match save_project(&self.project, path) {
            Ok(()) => {
                self.project_path = Some(path.to_path_buf());
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    self.project.name = stem.to_string();
                }
                self.dirty = false;
                self.status = format!("Saved project {}", path.display());
            }
            Err(e) => self.status = e,
        }
    }

    fn export_mix_to(&mut self, path: &Path) {
        let range = self.selection_range().unwrap_or((0, 0));
        let mix = mixdown(&self.project, range);
        match write_wav(path, &mix, 2, self.project.sample_rate, self.export_depth) {
            Ok(()) => self.status = format!("Exported mixdown to {}", path.display()),
            Err(e) => self.status = e,
        }
    }

    fn export_track_to(&mut self, path: &Path) {
        let Some(id) = self.selected_track else {
            self.status = "Select a track to export".to_string();
            return;
        };
        let Some(track) = self.project.track(id).cloned() else {
            return;
        };
        let range = self.local_range(&track);
        let channels: Vec<Vec<f32>> = track
            .channels
            .iter()
            .map(|ch| ch[range.0..range.1].to_vec())
            .collect();
        match write_wav_channels(path, &channels, track.sample_rate, self.export_depth) {
            Ok(()) => self.status = format!("Exported track {} to {}", track.name, path.display()),
            Err(e) => self.status = e,
        }
    }

    fn open_file_dialog(&mut self, mode: FileMode) {
        let dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let filename = match mode {
            FileMode::SaveProject => format!("{}.ruaudacity", self.project.name),
            FileMode::ExportMix => format!("{}.wav", self.project.name),
            FileMode::ExportTrack => "track.wav".to_string(),
            _ => String::new(),
        };
        self.dialog = Some(Dialog::File(FileDialog {
            mode,
            dir,
            filename,
        }));
    }

    fn effect_dialog(kind: &'static str) -> Dialog {
        let (a, b, c) = match kind {
            "Amplify" => (3.0, 0.0, 0.0),
            "Normalize" => (-1.0, 0.0, 0.0),
            "Change Speed" => (1.25, 0.0, 0.0),
            "Change Pitch" => (2.0, 0.0, 0.0),
            "Filter Curve EQ" => (0.0, 0.0, 0.0),
            "Compressor" => (-18.0, 4.0, 0.0),
            "Limiter" => (-1.0, 0.0, 0.0),
            "Noise Gate" => (-40.0, 0.0, 0.0),
            "Echo" => (250.0, 0.4, 0.3),
            "Reverb" => (0.6, 0.3, 0.0),
            "Auto Duck" => (-20.0, 12.0, 0.0),
            "Bass and Treble" => (0.0, 0.0, 0.0),
            "Change Tempo" => (10.0, 0.0, 0.0),
            "Click Removal" => (0.3, 0.0, 0.0),
            "Clip Fix" => (0.99, 0.0, 0.0),
            "Distortion" => (12.0, 0.7, 0.0),
            "High-Pass Filter" => (100.0, 0.0, 0.0),
            "Loudness Normalization" => (-16.0, 0.0, 0.0),
            "Low-Pass Filter" => (8000.0, 0.0, 0.0),
            "Notch Filter" => (60.0, 0.0, 0.0),
            "Paulstretch" => (8.0, 0.0, 0.0),
            "Phaser" => (0.5, 0.8, 0.5),
            "Repeat" => (1.0, 0.0, 0.0),
            "Sliding Stretch" => (10.0, 2.0, 0.0),
            "Tremolo" => (5.0, 0.5, 0.0),
            "Truncate Silence" => (-40.0, 0.5, 0.0),
            "Vocoder" => (110.0, 0.0, 0.0),
            "Wahwah" => (1.0, 0.8, 0.0),
            _ => (0.0, 0.0, 0.0),
        };
        Dialog::Effect(EffectDialog { kind, a, b, c })
    }
}

/// Top magnitude peaks from a 4096 point FFT of the first window.
fn spectrum_peaks(samples: &[f32], sample_rate: u32, count: usize) -> Vec<(f64, f32)> {
    let n = 4096usize;
    if samples.len() < 64 {
        return Vec::new();
    }
    let mut re = vec![0.0f64; n];
    let mut im = vec![0.0f64; n];
    for i in 0..n.min(samples.len()) {
        let window = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / n as f64).cos();
        re[i] = samples[i] as f64 * window;
    }
    // Iterative radix-2 FFT.
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2usize;
    while len <= n {
        let angle = -2.0 * std::f64::consts::PI / len as f64;
        let (wlen_re, wlen_im) = (angle.cos(), angle.sin());
        for start in (0..n).step_by(len) {
            let (mut w_re, mut w_im) = (1.0f64, 0.0f64);
            for k in 0..len / 2 {
                let u_re = re[start + k];
                let u_im = im[start + k];
                let v_re = re[start + k + len / 2] * w_re - im[start + k + len / 2] * w_im;
                let v_im = re[start + k + len / 2] * w_im + im[start + k + len / 2] * w_re;
                re[start + k] = u_re + v_re;
                im[start + k] = u_im + v_im;
                re[start + k + len / 2] = u_re - v_re;
                im[start + k + len / 2] = u_im - v_im;
                let next_re = w_re * wlen_re - w_im * wlen_im;
                w_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_re;
            }
        }
        len <<= 1;
    }
    let mut bins: Vec<(f64, f32)> = (1..n / 2)
        .map(|bin| {
            let mag = (re[bin] * re[bin] + im[bin] * im[bin]).sqrt() / n as f64;
            (
                bin as f64 * sample_rate as f64 / n as f64,
                dsp::gain_to_db(mag as f32),
            )
        })
        .collect();
    bins.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let mut peaks: Vec<(f64, f32)> = Vec::new();
    for bin in bins {
        if peaks.iter().all(|(f, _)| (f - bin.0).abs() > 50.0) {
            peaks.push(bin);
            if peaks.len() >= count {
                break;
            }
        }
    }
    peaks
}

impl eframe::App for RuAudacityApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_shortcuts(ctx);
        if self.engine.is_playing() {
            self.playhead_frame = self.engine.position_frames();
            ctx.request_repaint();
        }
        if self.engine.take_finished() {
            self.status = "Playback finished".to_string();
        }
        if self.engine.is_recording() {
            ctx.request_repaint();
        }
        let (level_l, level_r) = if self.engine.is_recording() {
            let level = self.engine.recording_level();
            (level, level)
        } else {
            self.engine.levels()
        };
        self.meter_l = (self.meter_l * 0.85).max(level_l);
        self.meter_r = (self.meter_r * 0.85).max(level_r);
        if self.meter_l > 0.001 || self.meter_r > 0.001 {
            ctx.request_repaint();
        }

        let title = format!(
            "ruAudacity - {}{}",
            self.project.name,
            if self.dirty { " *" } else { "" }
        );
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));

        self.menu_bar(ctx);
        self.toolbar(ctx);
        self.bottom_bar(ctx);
        self.timeline(ctx);
        self.show_dialog(ctx);
    }
}

impl RuAudacityApp {
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let text_focused = ctx.memory(|m| m.focused().is_some());
        let (
            space,
            ctrl_z,
            ctrl_y,
            ctrl_x,
            ctrl_c,
            ctrl_v,
            delete,
            ctrl_a,
            ctrl_s,
            ctrl_o,
            ctrl_e,
            home,
            end,
            ctrl_b,
        ) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Space),
                i.modifiers.ctrl && i.key_pressed(egui::Key::Z),
                i.modifiers.ctrl && i.key_pressed(egui::Key::Y),
                i.modifiers.ctrl && i.key_pressed(egui::Key::X),
                i.modifiers.ctrl && i.key_pressed(egui::Key::C),
                i.modifiers.ctrl && i.key_pressed(egui::Key::V),
                i.key_pressed(egui::Key::Delete),
                i.modifiers.ctrl && i.key_pressed(egui::Key::A),
                i.modifiers.ctrl && i.key_pressed(egui::Key::S),
                i.modifiers.ctrl && i.key_pressed(egui::Key::O),
                i.modifiers.ctrl && i.key_pressed(egui::Key::E),
                i.key_pressed(egui::Key::Home),
                i.key_pressed(egui::Key::End),
                i.modifiers.ctrl && i.key_pressed(egui::Key::B),
            )
        });
        if ctrl_z {
            self.undo();
        }
        if ctrl_y {
            self.redo();
        }
        if ctrl_x {
            self.do_cut();
        }
        if ctrl_c {
            self.do_copy();
        }
        if ctrl_v {
            self.do_paste();
        }
        if ctrl_a {
            self.selection = Some((0, self.project.total_frames()));
        }
        if ctrl_s {
            match self.project_path.clone() {
                Some(path) => self.save_project_to(&path),
                None => self.open_file_dialog(FileMode::SaveProject),
            }
        }
        if ctrl_o {
            self.open_file_dialog(FileMode::OpenAudio);
        }
        if ctrl_e {
            self.open_file_dialog(FileMode::ExportMix);
        }
        if ctrl_b {
            self.snapshot();
            let label = format!("Label {}", self.project.markers.len() + 1);
            self.project.markers.push(Marker {
                time_sec: self.playhead_frame / self.project.sample_rate as f64,
                label,
            });
            self.project
                .markers
                .sort_by(|a, b| a.time_sec.partial_cmp(&b.time_sec).unwrap());
            self.dirty = true;
            self.status = "Label added at playhead".to_string();
        }
        if text_focused {
            return;
        }
        if space {
            if self.engine.is_playing() || self.engine.is_paused() {
                self.engine.pause();
                self.status = if self.engine.is_paused() {
                    "Paused".into()
                } else {
                    "Playing".into()
                };
            } else {
                self.play();
            }
        }
        if delete {
            self.do_delete();
        }
        if home {
            self.playhead_frame = 0.0;
            self.scroll_sec = 0.0;
        }
        if end {
            self.playhead_frame = self.project.total_frames() as f64;
        }
    }

    fn menu_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("menu_bar").show(ctx, |ui| {
            egui::menu::bar(ui, |ui| {
                ui.menu_button("File", |ui| {
                    if ui.button("New").clicked() {
                        self.snapshot();
                        self.project = Project::default();
                        self.project_path = None;
                        self.selected_track = None;
                        self.selection = None;
                        self.playhead_frame = 0.0;
                        self.peak_cache.clear();
                        self.dirty = false;
                        self.status = "New project".to_string();
                        ui.close_menu();
                    }
                    if ui.button("Open Audio...").clicked() {
                        self.open_file_dialog(FileMode::OpenAudio);
                        ui.close_menu();
                    }
                    if ui.button("Open Project...").clicked() {
                        self.open_file_dialog(FileMode::OpenProject);
                        ui.close_menu();
                    }
                    if ui.button("Load Demo Project").clicked() {
                        self.load_demo();
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.button("Save Project").clicked() {
                        match self.project_path.clone() {
                            Some(path) => self.save_project_to(&path),
                            None => self.open_file_dialog(FileMode::SaveProject),
                        }
                        ui.close_menu();
                    }
                    if ui.button("Save Project As...").clicked() {
                        self.open_file_dialog(FileMode::SaveProject);
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.button("Export Audio...").clicked() {
                        self.open_file_dialog(FileMode::ExportMix);
                        ui.close_menu();
                    }
                    if ui.button("Export Selected Track...").clicked() {
                        self.open_file_dialog(FileMode::ExportTrack);
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.button("Exit").clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
                ui.menu_button("Edit", |ui| {
                    if ui.button("Undo").clicked() {
                        self.undo();
                        ui.close_menu();
                    }
                    if ui.button("Redo").clicked() {
                        self.redo();
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.button("Cut").clicked() {
                        self.do_cut();
                        ui.close_menu();
                    }
                    if ui.button("Copy").clicked() {
                        self.do_copy();
                        ui.close_menu();
                    }
                    if ui.button("Paste").clicked() {
                        self.do_paste();
                        ui.close_menu();
                    }
                    if ui.button("Delete").clicked() {
                        self.do_delete();
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.button("Trim Audio").clicked() {
                        self.do_trim();
                        ui.close_menu();
                    }
                    if ui.button("Silence Audio").clicked() {
                        self.do_silence_selection();
                        ui.close_menu();
                    }
                    if ui.button("Split").clicked() {
                        self.do_split();
                        ui.close_menu();
                    }
                });
                ui.menu_button("Select", |ui| {
                    if ui.button("All").clicked() {
                        self.selection = Some((0, self.project.total_frames()));
                        ui.close_menu();
                    }
                    if ui.button("None").clicked() {
                        self.selection = None;
                        ui.close_menu();
                    }
                    if ui.button("Start to Playhead").clicked() {
                        self.selection = Some((0, self.playhead_frame as usize));
                        ui.close_menu();
                    }
                    if ui.button("Playhead to End").clicked() {
                        self.selection =
                            Some((self.playhead_frame as usize, self.project.total_frames()));
                        ui.close_menu();
                    }
                });
                ui.menu_button("View", |ui| {
                    if ui.button("Zoom In").clicked() {
                        self.px_per_sec = (self.px_per_sec * 1.5).min(4000.0);
                        ui.close_menu();
                    }
                    if ui.button("Zoom Out").clicked() {
                        self.px_per_sec = (self.px_per_sec / 1.5).max(2.0);
                        ui.close_menu();
                    }
                    if ui.button("Zoom to Fit").clicked() {
                        self.zoom_fit(1000.0);
                        ui.close_menu();
                    }
                    ui.separator();
                    ui.checkbox(&mut self.show_markers, "Show Markers");
                });
                ui.menu_button("Transport", |ui| {
                    if ui.button("Play (Space)").clicked() {
                        self.play();
                        ui.close_menu();
                    }
                    if ui.button("Pause (P)").clicked() {
                        self.engine.pause();
                        ui.close_menu();
                    }
                    if ui.button("Stop (Space)").clicked() {
                        self.stop();
                        ui.close_menu();
                    }
                    if ui.button("Record (R)").clicked() {
                        self.toggle_record();
                        ui.close_menu();
                    }
                    ui.separator();
                    ui.checkbox(&mut self.loop_enabled, "Loop Play (Shift+Space)");
                    if ui.button("Skip to Start (Home)").clicked() {
                        self.playhead_frame = 0.0;
                        self.scroll_sec = 0.0;
                        ui.close_menu();
                    }
                    if ui.button("Skip to End (End)").clicked() {
                        self.playhead_frame = self.project.total_frames() as f64;
                        ui.close_menu();
                    }
                });
                ui.menu_button("Tracks", |ui| {
                    if ui.button("Add New Mono Track").clicked() {
                        self.snapshot();
                        let track =
                            Track::new(0, "Mono Track", vec![Vec::new()], self.project.sample_rate);
                        let id = self.project.add_track(track);
                        self.selected_track = Some(id);
                        self.dirty = true;
                        ui.close_menu();
                    }
                    if ui.button("Add New Stereo Track").clicked() {
                        self.snapshot();
                        let track = Track::new(
                            0,
                            "Stereo Track",
                            vec![Vec::new(), Vec::new()],
                            self.project.sample_rate,
                        );
                        let id = self.project.add_track(track);
                        self.selected_track = Some(id);
                        self.dirty = true;
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.button("Duplicate Track").clicked() {
                        if let Some(id) = self.selected_track {
                            if let Some(track) = self.project.track(id).cloned() {
                                self.snapshot();
                                let mut copy = track;
                                copy.id = 0;
                                copy.name = format!("{} copy", copy.name);
                                let new_id = self.project.add_track(copy);
                                self.selected_track = Some(new_id);
                                self.dirty = true;
                            }
                        }
                        ui.close_menu();
                    }
                    if ui.button("Delete Track").clicked() {
                        if let Some(id) = self.selected_track.take() {
                            self.snapshot();
                            self.project.remove_track(id);
                            self.dirty = true;
                        }
                        ui.close_menu();
                    }
                    if ui.button("Mix and Render").clicked() {
                        if !self.project.tracks.is_empty() {
                            self.snapshot();
                            let mix = mixdown(&self.project, (0, 0));
                            let frames = mix.len() / 2;
                            let mut left = Vec::with_capacity(frames);
                            let mut right = Vec::with_capacity(frames);
                            for frame in mix.as_chunks::<2>().0 {
                                left.push(frame[0]);
                                right.push(frame[1]);
                            }
                            let track =
                                Track::new(0, "Mix", vec![left, right], self.project.sample_rate);
                            self.project.tracks.clear();
                            let id = self.project.add_track(track);
                            self.selected_track = Some(id);
                            self.peak_cache.clear();
                            self.dirty = true;
                            self.status = "Mixed and rendered to one stereo track".to_string();
                        }
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.button("Stereo to Mono").clicked() {
                        if let Some(id) = self.selected_track {
                            self.snapshot();
                            if let Some(track) = self.project.track_mut(id) {
                                apply_effect(track, (0, 0), Effect::StereoToMono);
                            }
                            self.bump(id);
                        }
                        ui.close_menu();
                    }
                    if ui.button("Mono to Stereo").clicked() {
                        if let Some(id) = self.selected_track {
                            self.snapshot();
                            if let Some(track) = self.project.track_mut(id) {
                                apply_effect(track, (0, 0), Effect::MonoToStereo);
                            }
                            self.bump(id);
                        }
                        ui.close_menu();
                    }
                });
                ui.menu_button("Generate", |ui| {
                    for kind in [
                        "Chirp",
                        "DTMF Tones",
                        "Noise",
                        "Rhythm Track",
                        "Silence",
                        "Tone",
                    ] {
                        if ui.button(kind).clicked() {
                            self.dialog = Some(Dialog::Generate(GenerateDialog {
                                kind,
                                waveform: 0,
                                freq: 440.0,
                                freq_end: 880.0,
                                duration: 2.0,
                                amplitude: 0.8,
                                into_selection: self.selection_range().is_some(),
                                text: "1234567890".to_string(),
                            }));
                            ui.close_menu();
                        }
                    }
                });
                ui.menu_button("Effect", |ui| {
                    for kind in [
                        "Amplify",
                        "Auto Duck",
                        "Bass and Treble",
                        "Change Pitch",
                        "Change Speed",
                        "Change Tempo",
                        "Click Removal",
                        "Clip Fix",
                        "Compressor",
                        "Distortion",
                        "Echo",
                        "Fade In",
                        "Fade Out",
                        "Filter Curve EQ",
                        "High-Pass Filter",
                        "Invert",
                        "Limiter",
                        "Loudness Normalization",
                        "Low-Pass Filter",
                        "Noise Gate",
                        "Normalize",
                        "Notch Filter",
                        "Paulstretch",
                        "Phaser",
                        "Remove DC Offset",
                        "Repeat",
                        "Reverb",
                        "Reverse",
                        "Sliding Stretch",
                        "Tremolo",
                        "Truncate Silence",
                        "Vocoder",
                        "Wahwah",
                    ] {
                        if ui.button(kind).clicked() {
                            if matches!(
                                kind,
                                "Fade In" | "Fade Out" | "Reverse" | "Invert" | "Remove DC Offset"
                            ) {
                                let dialog = EffectDialog {
                                    kind,
                                    a: 0.0,
                                    b: 0.0,
                                    c: 0.0,
                                };
                                self.apply_effect_dialog(&dialog);
                            } else {
                                self.dialog = Some(Self::effect_dialog(kind));
                            }
                            ui.close_menu();
                        }
                    }
                });
                ui.menu_button("Analyze", |ui| {
                    for kind in [
                        "Contrast",
                        "Find Clipping",
                        "Plot Spectrum",
                        "Regular Interval Labels",
                        "Silence Finder",
                        "Sound Finder",
                    ] {
                        if ui.button(kind).clicked() {
                            let text = self.analyze_action(kind);
                            self.dialog = Some(Dialog::Info(kind.to_string(), text));
                            ui.close_menu();
                        }
                    }
                });
                ui.menu_button("Tools", |ui| {
                    if ui.button("Device Info").clicked() {
                        let text = self.engine.device_info();
                        self.dialog = Some(Dialog::Info("Device Info".to_string(), text));
                        ui.close_menu();
                    }
                    if ui.button("Add Label at Playhead\tCtrl+B").clicked() {
                        let label = format!("Label {}", self.project.markers.len() + 1);
                        self.snapshot();
                        self.project.markers.push(Marker {
                            time_sec: self.playhead_frame / self.project.sample_rate as f64,
                            label,
                        });
                        self.project
                            .markers
                            .sort_by(|a, b| a.time_sec.partial_cmp(&b.time_sec).unwrap());
                        self.dirty = true;
                        ui.close_menu();
                    }
                    if ui.button("Reset Zoom and Selection").clicked() {
                        self.zoom_fit(1000.0);
                        self.selection = None;
                        ui.close_menu();
                    }
                });
                ui.menu_button("Help", |ui| {
                    if ui.button("Keyboard Shortcuts").clicked() {
                        self.dialog = Some(Dialog::Shortcuts);
                        ui.close_menu();
                    }
                    if ui.button("About ruAudacity").clicked() {
                        self.dialog = Some(Dialog::About);
                        ui.close_menu();
                    }
                });
            });
        });
    }
}

fn transport_button(ui: &mut egui::Ui, kind: &str, active: bool) -> egui::Response {
    let size = egui::vec2(44.0, 38.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let painter = ui.painter();
    let fill = if active {
        egui::Color32::from_rgb(200, 220, 248)
    } else if response.hovered() {
        egui::Color32::from_rgb(220, 232, 250)
    } else {
        egui::Color32::from_rgb(242, 242, 242)
    };
    let border = if active {
        egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(70, 120, 190))
    } else {
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(150, 150, 150))
    };
    painter.rect(rect, 4.0, fill, border);
    let c = rect.center();
    match kind {
        "pause" => {
            let blue = egui::Color32::from_rgb(40, 90, 180);
            painter.rect_filled(
                egui::Rect::from_min_size(c + egui::vec2(-8.0, -9.0), egui::vec2(6.0, 18.0)),
                1.0,
                blue,
            );
            painter.rect_filled(
                egui::Rect::from_min_size(c + egui::vec2(2.0, -9.0), egui::vec2(6.0, 18.0)),
                1.0,
                blue,
            );
        }
        "play" => {
            let green = egui::Color32::from_rgb(30, 160, 60);
            painter.add(egui::Shape::convex_polygon(
                vec![
                    c + egui::vec2(-7.0, -10.0),
                    c + egui::vec2(-7.0, 10.0),
                    c + egui::vec2(10.0, 0.0),
                ],
                green,
                egui::Stroke::NONE,
            ));
        }
        "stop" => {
            painter.rect_filled(
                egui::Rect::from_center_size(c, egui::vec2(16.0, 16.0)),
                1.0,
                egui::Color32::from_rgb(235, 190, 40),
            );
        }
        "skip_start" => {
            let color = egui::Color32::from_rgb(70, 70, 70);
            painter.rect_filled(
                egui::Rect::from_min_size(c + egui::vec2(-11.0, -9.0), egui::vec2(4.0, 18.0)),
                0.0,
                color,
            );
            painter.add(egui::Shape::convex_polygon(
                vec![
                    c + egui::vec2(9.0, -9.0),
                    c + egui::vec2(9.0, 9.0),
                    c + egui::vec2(-6.0, 0.0),
                ],
                color,
                egui::Stroke::NONE,
            ));
        }
        "skip_end" => {
            let color = egui::Color32::from_rgb(70, 70, 70);
            painter.add(egui::Shape::convex_polygon(
                vec![
                    c + egui::vec2(-9.0, -9.0),
                    c + egui::vec2(-9.0, 9.0),
                    c + egui::vec2(6.0, 0.0),
                ],
                color,
                egui::Stroke::NONE,
            ));
            painter.rect_filled(
                egui::Rect::from_min_size(c + egui::vec2(7.0, -9.0), egui::vec2(4.0, 18.0)),
                0.0,
                color,
            );
        }
        "record" => {
            painter.circle_filled(c, 9.0, egui::Color32::from_rgb(210, 40, 40));
        }
        "loop" => {
            let color = if active {
                egui::Color32::from_rgb(30, 120, 200)
            } else {
                egui::Color32::from_rgb(90, 90, 90)
            };
            painter.circle_stroke(c, 9.0, egui::Stroke::new(2.5_f32, color));
            painter.add(egui::Shape::convex_polygon(
                vec![
                    c + egui::vec2(6.0, -13.0),
                    c + egui::vec2(13.0, -6.0),
                    c + egui::vec2(3.0, -5.0),
                ],
                color,
                egui::Stroke::NONE,
            ));
        }
        _ => {}
    }
    response
}

/// Audacity-style level meter: dB scale from -60 to 0, segmented
/// green/yellow/red bar. Unlit segments stay visible in dark shades so
/// the scale reads even at idle.
fn meter_bar(ui: &mut egui::Ui, label: &str, level: f32) {
    ui.horizontal(|ui| {
        ui.allocate_exact_size(egui::vec2(10.0, 12.0), egui::Sense::hover());
        let painter = ui.painter();
        // L/R label sits in the allocated cell to the left of the bar.
        let label_rect = ui.min_rect();
        painter.text(
            egui::pos2(label_rect.left() + 1.0, label_rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(10.0),
            egui::Color32::from_rgb(70, 70, 70),
        );
        let width = 190.0;
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 12.0), egui::Sense::hover());
        let painter = ui.painter();
        painter.rect(
            rect,
            1.0,
            egui::Color32::from_rgb(38, 38, 38),
            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(110, 110, 110)),
        );
        // Level in dB mapped onto the -60..0 scale.
        let level_db = if level > 0.000_01 {
            20.0 * level.log10()
        } else {
            -90.0
        };
        let lit_frac = ((level_db + 60.0) / 60.0).clamp(0.0, 1.0);
        let segments = 48;
        let inner = rect.shrink(1.5);
        for i in 0..segments {
            let frac = i as f32 / segments as f32;
            let seg_db = -60.0 + frac * 60.0;
            let lit = frac < lit_frac;
            let color = if seg_db > -6.0 {
                if lit {
                    egui::Color32::from_rgb(235, 55, 45)
                } else {
                    egui::Color32::from_rgb(85, 32, 30)
                }
            } else if seg_db > -18.0 {
                if lit {
                    egui::Color32::from_rgb(245, 215, 45)
                } else {
                    egui::Color32::from_rgb(88, 80, 30)
                }
            } else if lit {
                egui::Color32::from_rgb(70, 215, 90)
            } else {
                egui::Color32::from_rgb(30, 75, 42)
            };
            let x = inner.left() + frac * inner.width();
            let w = inner.width() / segments as f32 - 1.0;
            painter.rect_filled(
                egui::Rect::from_min_size(
                    egui::pos2(x, inner.top()),
                    egui::vec2(w, inner.height()),
                ),
                0.0,
                color,
            );
        }
    });
}

/// dB tick labels aligned with the meter bars below them.
fn meter_scale(ui: &mut egui::Ui) {
    ui.horizontal(|ui| {
        ui.allocate_exact_size(egui::vec2(10.0, 11.0), egui::Sense::hover());
        let width = 190.0;
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 11.0), egui::Sense::hover());
        let painter = ui.painter();
        for db in [-60.0f32, -45.0, -30.0, -18.0, -12.0, -6.0, 0.0] {
            let frac = (db + 60.0) / 60.0;
            let x = rect.left() + frac * rect.width();
            painter.line_segment(
                [
                    egui::pos2(x, rect.bottom() - 3.0),
                    egui::pos2(x, rect.bottom()),
                ],
                egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(120, 120, 120)),
            );
            let align = if db == -60.0 {
                egui::Align2::LEFT_BOTTOM
            } else if db == 0.0 {
                egui::Align2::RIGHT_BOTTOM
            } else {
                egui::Align2::CENTER_BOTTOM
            };
            painter.text(
                egui::pos2(x, rect.bottom() - 3.0),
                align,
                format!("{db:.0}"),
                egui::FontId::proportional(8.5),
                egui::Color32::from_rgb(90, 90, 90),
            );
        }
    });
}

/// Small bordered toggle button like Audacity's Mute and Solo.
fn track_toggle(ui: &mut egui::Ui, label: &str, active: bool, active_fill: egui::Color32) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(52.0, 18.0), egui::Sense::click());
    let painter = ui.painter();
    let fill = if active {
        active_fill
    } else if response.hovered() {
        egui::Color32::from_rgb(238, 242, 250)
    } else {
        egui::Color32::from_rgb(246, 246, 246)
    };
    painter.rect(
        rect,
        2.0,
        fill,
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(140, 140, 140)),
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(11.0),
        egui::Color32::from_rgb(35, 35, 35),
    );
    response.clicked()
}

/// Audacity-style track gain/pan slider: end labels, visible groove with
/// center tick, and a rectangular handle. Returns true when changed.
fn track_slider(
    ui: &mut egui::Ui,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    left: &str,
    right: &str,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.allocate_exact_size(egui::vec2(9.0, 16.0), egui::Sense::hover());
        let left_rect = ui.min_rect();
        ui.painter().text(
            egui::pos2(left_rect.left(), left_rect.center().y),
            egui::Align2::LEFT_CENTER,
            left,
            egui::FontId::proportional(10.0),
            egui::Color32::from_rgb(70, 70, 70),
        );
        let width = 118.0;
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(width, 16.0), egui::Sense::click_and_drag());
        let (min, max) = (*range.start(), *range.end());
        if response.dragged() || response.clicked() {
            if let Some(pos) = response.interact_pointer_pos() {
                let frac = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
                *value = min + frac * (max - min);
                changed = true;
            }
        }
        let painter = ui.painter();
        let groove = egui::Rect::from_center_size(rect.center(), egui::vec2(width, 4.0));
        painter.rect(
            groove,
            2.0,
            egui::Color32::from_rgb(205, 205, 205),
            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(150, 150, 150)),
        );
        // Center tick.
        let center_x = rect.center().x;
        painter.line_segment(
            [
                egui::pos2(center_x, rect.center().y - 5.0),
                egui::pos2(center_x, rect.center().y + 5.0),
            ],
            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(130, 130, 130)),
        );
        let frac = ((*value - min) / (max - min)).clamp(0.0, 1.0);
        let handle_x = rect.left() + frac * rect.width();
        let handle = egui::Rect::from_center_size(
            egui::pos2(handle_x, rect.center().y),
            egui::vec2(9.0, 14.0),
        );
        let handle_fill = if response.hovered() || response.dragged() {
            egui::Color32::from_rgb(215, 228, 248)
        } else {
            egui::Color32::from_rgb(240, 240, 240)
        };
        painter.rect(
            handle,
            2.0,
            handle_fill,
            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(110, 110, 110)),
        );
        painter.line_segment(
            [
                egui::pos2(handle_x, handle.top() + 2.0),
                egui::pos2(handle_x, handle.bottom() - 2.0),
            ],
            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(150, 150, 150)),
        );
        ui.label(egui::RichText::new(right).size(10.0));
    });
    changed
}

impl RuAudacityApp {
    fn toolbar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("transport_toolbar").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if transport_button(ui, "pause", self.engine.is_paused())
                    .on_hover_text("Pause")
                    .clicked()
                {
                    self.engine.pause();
                    self.status = if self.engine.is_paused() {
                        "Paused".into()
                    } else {
                        "Playing".into()
                    };
                }
                if transport_button(ui, "play", self.engine.is_playing())
                    .on_hover_text("Play")
                    .clicked()
                {
                    self.play();
                }
                if transport_button(ui, "stop", false)
                    .on_hover_text("Stop")
                    .clicked()
                {
                    self.stop();
                }
                if transport_button(ui, "skip_start", false)
                    .on_hover_text("Skip to Start")
                    .clicked()
                {
                    self.playhead_frame = 0.0;
                    self.scroll_sec = 0.0;
                }
                if transport_button(ui, "skip_end", false)
                    .on_hover_text("Skip to End")
                    .clicked()
                {
                    self.playhead_frame = self.project.total_frames() as f64;
                }
                if transport_button(ui, "record", self.engine.is_recording())
                    .on_hover_text("Record")
                    .clicked()
                {
                    self.toggle_record();
                }
                if transport_button(ui, "loop", self.loop_enabled)
                    .on_hover_text("Loop Selection")
                    .clicked()
                {
                    self.loop_enabled = !self.loop_enabled;
                    self.status = if self.loop_enabled {
                        "Loop on".into()
                    } else {
                        "Loop off".into()
                    };
                }
                ui.separator();
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label("Output:");
                        ui.label(egui::RichText::new(&self.engine.output_name).small());
                    });
                    ui.horizontal(|ui| {
                        ui.label("Input:");
                        ui.label(egui::RichText::new(&self.engine.input_name).small());
                    });
                });
                ui.separator();
                ui.vertical(|ui| {
                    meter_scale(ui);
                    meter_bar(ui, "L", self.meter_l);
                    meter_bar(ui, "R", self.meter_r);
                });
                ui.separator();
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label("Project Rate:");
                        let mut rate = self.project.sample_rate;
                        egui::ComboBox::from_id_salt("project_rate")
                            .selected_text(format!("{rate} Hz"))
                            .show_ui(ui, |ui| {
                                for option in [
                                    8_000u32, 16_000, 22_050, 32_000, 44_100, 48_000, 88_200,
                                    96_000,
                                ] {
                                    ui.selectable_value(&mut rate, option, format!("{option} Hz"));
                                }
                            });
                        if rate != self.project.sample_rate {
                            self.project.sample_rate = rate;
                            self.dirty = true;
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button("Zoom In").clicked() {
                            self.px_per_sec = (self.px_per_sec * 1.5).min(4000.0);
                        }
                        if ui.button("Zoom Out").clicked() {
                            self.px_per_sec = (self.px_per_sec / 1.5).max(2.0);
                        }
                        if ui.button("Zoom Fit").clicked() {
                            self.zoom_fit(ui.available_width().max(600.0));
                        }
                    });
                });
            });
            ui.add_space(4.0);
        });
    }

    fn bottom_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("selection_toolbar").show(ctx, |ui| {
            ui.add_space(3.0);
            let sr = self.project.sample_rate as f64;
            let (start, end) = match self.selection_range() {
                Some((a, b)) => (a as f64 / sr, b as f64 / sr),
                None => (self.playhead_frame / sr, self.playhead_frame / sr),
            };
            ui.horizontal(|ui| {
                ui.label("Selection Start:");
                ui.monospace(fmt_time(start));
                ui.label("End:");
                ui.monospace(fmt_time(end));
                ui.label("Length:");
                ui.monospace(fmt_time(end - start));
                ui.separator();
                ui.label("Playhead:");
                ui.monospace(fmt_time(self.playhead_frame / sr));
                ui.separator();
                ui.label(format!("Project Rate: {} Hz", self.project.sample_rate));
                ui.label(format!("Tracks: {}", self.project.tracks.len()));
            });
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(&self.status).small());
            });
            ui.add_space(3.0);
        });
    }
}

impl RuAudacityApp {
    fn channel_peaks(&mut self, track: &Track) -> Vec<Vec<PeakBucket>> {
        let version = *self.track_versions.get(&track.id).unwrap_or(&0);
        if let Some((cached_version, peaks)) = self.peak_cache.get(&track.id) {
            if *cached_version == version {
                return peaks.clone();
            }
        }
        let peaks: Vec<Vec<PeakBucket>> = track
            .channels
            .iter()
            .map(|ch| compute_peaks(ch, PEAK_BUCKET))
            .collect();
        self.peak_cache.insert(track.id, (version, peaks.clone()));
        peaks
    }

    fn timeline(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            let header_width = 180.0;
            let total_width = ui.available_width();
            let wave_width = (total_width - header_width).max(200.0);
            let duration = self.project.duration_sec().max(10.0);
            let visible_sec = wave_width / self.px_per_sec;
            let max_scroll = (duration as f32 - visible_sec).max(0.0);
            self.scroll_sec = self.scroll_sec.clamp(0.0, max_scroll.max(0.0) + 5.0);
            let sr = self.project.sample_rate as f64;
            let px_per_frame = self.px_per_sec as f64 / sr;
            let scroll_frame = self.scroll_sec as f64 * sr;

            // Time ruler.
            ui.horizontal(|ui| {
                ui.allocate_exact_size(egui::vec2(header_width, 24.0), egui::Sense::hover());
                let (rect, response) = ui.allocate_exact_size(
                    egui::vec2(wave_width, 24.0),
                    egui::Sense::click_and_drag(),
                );
                let painter = ui.painter_at(rect);
                painter.rect_filled(rect, 0.0, egui::Color32::from_rgb(232, 232, 232));
                let step_sec = if self.px_per_sec > 400.0 {
                    0.1
                } else if self.px_per_sec > 120.0 {
                    0.5
                } else if self.px_per_sec > 40.0 {
                    1.0
                } else if self.px_per_sec > 12.0 {
                    5.0
                } else {
                    10.0
                };
                let first = (self.scroll_sec as f64 / step_sec).floor() * step_sec;
                let mut t = first;
                while t < self.scroll_sec as f64 + visible_sec as f64 + step_sec {
                    let x = rect.left()
                        + ((t - self.scroll_sec as f64) * self.px_per_sec as f64) as f32;
                    if x >= rect.left() && x <= rect.right() {
                        painter.line_segment(
                            [
                                egui::pos2(x, rect.bottom() - 7.0),
                                egui::pos2(x, rect.bottom()),
                            ],
                            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(120, 120, 120)),
                        );
                        painter.text(
                            egui::pos2(x + 3.0, rect.top() + 3.0),
                            egui::Align2::LEFT_TOP,
                            fmt_time(t),
                            egui::FontId::proportional(10.0),
                            egui::Color32::from_rgb(60, 60, 60),
                        );
                    }
                    t += step_sec;
                }
                if response.clicked() || response.dragged() {
                    if let Some(pos) = response.interact_pointer_pos() {
                        let frame = scroll_frame + (pos.x - rect.left()) as f64 / px_per_frame;
                        self.playhead_frame = frame.max(0.0);
                    }
                }
            });

            // Label track row, Audacity style: thin track with flag labels,
            // shown only when labels exist. Adding is in the Tools menu
            // (Add Label at Playhead, Ctrl+B).
            if self.show_markers && !self.project.markers.is_empty() {
                ui.horizontal(|ui| {
                    let (panel, _) = ui
                        .allocate_exact_size(egui::vec2(header_width, 20.0), egui::Sense::hover());
                    let painter = ui.painter_at(panel);
                    painter.rect(
                        panel,
                        0.0,
                        egui::Color32::from_rgb(228, 228, 228),
                        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(170, 170, 170)),
                    );
                    painter.text(
                        egui::pos2(panel.left() + 6.0, panel.center().y),
                        egui::Align2::LEFT_CENTER,
                        "Labels",
                        egui::FontId::proportional(11.0),
                        egui::Color32::from_rgb(60, 60, 60),
                    );
                    let (rect, _) =
                        ui.allocate_exact_size(egui::vec2(wave_width, 20.0), egui::Sense::hover());
                    let painter = ui.painter_at(rect);
                    painter.rect_filled(rect, 0.0, egui::Color32::from_rgb(252, 252, 250));
                    painter.rect_stroke(
                        rect,
                        0.0,
                        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(190, 190, 190)),
                    );
                    let markers = self.project.markers.clone();
                    let mut jump_to: Option<f64> = None;
                    for marker in &markers {
                        let x = rect.left()
                            + ((marker.time_sec - self.scroll_sec as f64) * self.px_per_sec as f64)
                                as f32;
                        if x < rect.left() - 80.0 || x > rect.right() {
                            continue;
                        }
                        painter.line_segment(
                            [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(150, 120, 40)),
                        );
                        // Flag: small triangle plus bordered label tag.
                        painter.add(egui::Shape::convex_polygon(
                            vec![
                                egui::pos2(x, rect.top() + 2.0),
                                egui::pos2(x + 7.0, rect.top() + 6.0),
                                egui::pos2(x, rect.top() + 10.0),
                            ],
                            egui::Color32::from_rgb(200, 160, 60),
                            egui::Stroke::NONE,
                        ));
                        let tag_width = 14.0 + marker.label.len() as f32 * 6.0;
                        let tag = egui::Rect::from_min_size(
                            egui::pos2(x + 8.0, rect.top() + 2.0),
                            egui::vec2(tag_width, 15.0),
                        );
                        painter.rect(
                            tag,
                            2.0,
                            egui::Color32::from_rgb(250, 243, 214),
                            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(180, 150, 80)),
                        );
                        painter.text(
                            egui::pos2(tag.left() + 5.0, tag.center().y),
                            egui::Align2::LEFT_CENTER,
                            &marker.label,
                            egui::FontId::proportional(10.5),
                            egui::Color32::from_rgb(90, 70, 20),
                        );
                        let hit = egui::Rect::from_min_max(
                            egui::pos2(x, rect.top()),
                            egui::pos2(tag.right(), rect.bottom()),
                        );
                        if ui
                            .interact(
                                hit,
                                ui.id().with(("label", marker.time_sec.to_bits())),
                                egui::Sense::click(),
                            )
                            .on_hover_text("Jump to label")
                            .clicked()
                        {
                            jump_to = Some(marker.time_sec);
                        }
                    }
                    if let Some(t) = jump_to {
                        self.playhead_frame = t * sr;
                        self.scroll_sec = (t as f32 - 1.0).max(0.0);
                    }
                });
            }

            if self.project.tracks.is_empty() {
                ui.add_space(40.0);
                ui.vertical_centered(|ui| {
                    ui.heading("ruAudacity");
                    ui.label("Import audio with Ctrl+O, record with the red button,");
                    ui.label("generate a tone from the Generate menu, or load the demo project.");
                    if ui.button("Load Demo Project").clicked() {
                        self.load_demo();
                    }
                });
            }

            let track_ids: Vec<u64> = self.project.tracks.iter().map(|t| t.id).collect();
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for track_id in track_ids {
                        self.track_row(
                            ui,
                            track_id,
                            header_width,
                            wave_width,
                            scroll_frame,
                            px_per_frame,
                        );
                    }
                });

            // Horizontal scrollbar.
            ui.horizontal(|ui| {
                ui.allocate_exact_size(egui::vec2(header_width, 16.0), egui::Sense::hover());
                let mut scroll = self.scroll_sec;
                let slider = egui::Slider::new(&mut scroll, 0.0..=(max_scroll + 5.0).max(0.1))
                    .show_value(false);
                if ui.add_sized([wave_width, 16.0], slider).changed() {
                    self.scroll_sec = scroll;
                }
            });
        });
    }

    fn track_row(
        &mut self,
        ui: &mut egui::Ui,
        track_id: u64,
        header_width: f32,
        wave_width: f32,
        scroll_frame: f64,
        px_per_frame: f64,
    ) {
        let Some(track) = self.project.track(track_id).cloned() else {
            return;
        };
        let channels = track.channel_count().max(1);
        let row_height = if channels > 1 { 132.0 } else { 104.0 };
        let selected = self.selected_track == Some(track_id);
        ui.horizontal(|ui| {
            // Track control panel.
            let (header_rect, header_response) =
                ui.allocate_exact_size(egui::vec2(header_width, row_height), egui::Sense::click());
            if header_response.clicked() {
                self.selected_track = Some(track_id);
            }
            let header_fill = if selected {
                egui::Color32::from_rgb(205, 220, 242)
            } else {
                egui::Color32::from_rgb(228, 228, 228)
            };
            ui.painter().rect(
                header_rect,
                0.0,
                header_fill,
                egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(170, 170, 170)),
            );
            let mut header_ui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(header_rect.shrink(6.0))
                    .layout(egui::Layout::top_down(egui::Align::LEFT)),
            );
            header_ui.horizontal(|ui| {
                ui.label(egui::RichText::new(&track.name).strong().size(13.0));
                let spacer = (header_width - 40.0 - track.name.len() as f32 * 7.5).max(4.0);
                ui.add_space(spacer);
                let (x_rect, x_resp) =
                    ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::click());
                let painter = ui.painter();
                painter.rect(
                    x_rect,
                    2.0,
                    if x_resp.hovered() {
                        egui::Color32::from_rgb(245, 220, 220)
                    } else {
                        egui::Color32::from_rgb(246, 246, 246)
                    },
                    egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(140, 140, 140)),
                );
                painter.text(
                    x_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "x",
                    egui::FontId::proportional(11.0),
                    egui::Color32::from_rgb(60, 60, 60),
                );
                if x_resp.on_hover_text("Delete track").clicked() {
                    self.snapshot();
                    self.project.remove_track(track_id);
                    if self.selected_track == Some(track_id) {
                        self.selected_track = None;
                    }
                    self.dirty = true;
                }
            });
            header_ui.label(
                egui::RichText::new(format!(
                    "{} Hz, {}",
                    track.sample_rate,
                    if channels > 1 { "Stereo" } else { "Mono" }
                ))
                .small()
                .color(egui::Color32::from_rgb(90, 90, 90)),
            );
            header_ui.horizontal(|ui| {
                if track_toggle(
                    ui,
                    "Mute",
                    track.mute,
                    egui::Color32::from_rgb(250, 205, 90),
                ) {
                    if let Some(t) = self.project.track_mut(track_id) {
                        t.mute = !t.mute;
                    }
                    self.dirty = true;
                }
                if track_toggle(
                    ui,
                    "Solo",
                    track.solo,
                    egui::Color32::from_rgb(150, 220, 150),
                ) {
                    if let Some(t) = self.project.track_mut(track_id) {
                        t.solo = !t.solo;
                    }
                    self.dirty = true;
                }
            });
            let mut gain = track.gain_db;
            if track_slider(&mut header_ui, &mut gain, -36.0..=36.0, "-", "+") {
                if let Some(t) = self.project.track_mut(track_id) {
                    t.gain_db = gain;
                }
                self.dirty = true;
            }
            let mut pan = track.pan;
            if track_slider(&mut header_ui, &mut pan, -1.0..=1.0, "L", "R") {
                if let Some(t) = self.project.track_mut(track_id) {
                    t.pan = pan;
                }
                self.dirty = true;
            }

            // Waveform.
            let (rect, response) = ui.allocate_exact_size(
                egui::vec2(wave_width, row_height),
                egui::Sense::click_and_drag(),
            );
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 0.0, egui::Color32::from_rgb(250, 250, 250));
            painter.rect_stroke(
                rect,
                0.0,
                egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(180, 180, 180)),
            );
            let frame_at_x =
                |x: f32| -> f64 { scroll_frame + (x - rect.left()) as f64 / px_per_frame };
            let x_at_frame = |frame: f64| -> f32 {
                rect.left() + ((frame - scroll_frame) * px_per_frame) as f32
            };

            // Selection highlight.
            if let Some((sel_start, sel_end)) = self.selection_range() {
                let x1 = x_at_frame(sel_start as f64).clamp(rect.left(), rect.right());
                let x2 = x_at_frame(sel_end as f64).clamp(rect.left(), rect.right());
                if x2 > x1 {
                    painter.rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(x1, rect.top()),
                            egui::pos2(x2, rect.bottom()),
                        ),
                        0.0,
                        egui::Color32::from_rgba_unmultiplied(140, 175, 230, 90),
                    );
                }
            }

            let peaks = self.channel_peaks(&track);
            let lane_height = rect.height() / channels as f32;
            for (ch, channel_peaks) in peaks.iter().enumerate() {
                let lane_top = rect.top() + lane_height * ch as f32;
                let center_y = lane_top + lane_height / 2.0;
                if ch > 0 {
                    painter.line_segment(
                        [
                            egui::pos2(rect.left(), lane_top),
                            egui::pos2(rect.right(), lane_top),
                        ],
                        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(190, 190, 190)),
                    );
                }
                let amp = lane_height / 2.0 - 4.0;
                // Amplitude scale at the left edge, like Audacity.
                for (value, text) in [
                    (1.0f32, "1.0"),
                    (0.5, "0.5"),
                    (0.0, "0"),
                    (-0.5, "-0.5"),
                    (-1.0, "-1.0"),
                ] {
                    let y = center_y - value * amp;
                    painter.line_segment(
                        [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
                        egui::Stroke::new(
                            1.0_f32,
                            if value == 0.0 {
                                egui::Color32::from_rgb(185, 195, 212)
                            } else {
                                egui::Color32::from_rgb(228, 232, 240)
                            },
                        ),
                    );
                    painter.text(
                        egui::pos2(rect.left() + 3.0, y),
                        egui::Align2::LEFT_CENTER,
                        text,
                        egui::FontId::proportional(8.5),
                        egui::Color32::from_rgb(140, 150, 165),
                    );
                }
                // One vertical line per pixel column: light blue peak
                // span with a darker blue RMS span inside, Audacity style.
                let peak_color = egui::Color32::from_rgb(150, 180, 228);
                let rms_color = egui::Color32::from_rgb(55, 95, 175);
                let mut x = rect.left();
                while x < rect.right() {
                    let frame_start = frame_at_x(x) - track.offset_frames as f64;
                    let frame_end = frame_at_x(x + 1.0) - track.offset_frames as f64;
                    if let Some(col) = column_peak(
                        channel_peaks,
                        PEAK_BUCKET,
                        frame_start,
                        frame_end,
                        track.frames(),
                    ) {
                        let y_top = center_y - col.max.clamp(-1.0, 1.0) * amp;
                        let y_bottom = center_y - col.min.clamp(-1.0, 1.0) * amp;
                        painter.line_segment(
                            [
                                egui::pos2(x, y_top),
                                egui::pos2(x, y_bottom.max(y_top + 1.0)),
                            ],
                            egui::Stroke::new(1.0_f32, peak_color),
                        );
                        let rms = col.rms.clamp(0.0, 1.0) * amp;
                        if rms > 0.5 {
                            painter.line_segment(
                                [egui::pos2(x, center_y - rms), egui::pos2(x, center_y + rms)],
                                egui::Stroke::new(1.0_f32, rms_color),
                            );
                        }
                    }
                    x += 1.0;
                }
            }

            // Playhead.
            let playhead_x = x_at_frame(self.playhead_frame);
            if playhead_x >= rect.left() && playhead_x <= rect.right() {
                painter.line_segment(
                    [
                        egui::pos2(playhead_x, rect.top()),
                        egui::pos2(playhead_x, rect.bottom()),
                    ],
                    egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(30, 30, 30)),
                );
            }

            if response.clicked() {
                self.selected_track = Some(track_id);
                if let Some(pos) = response.interact_pointer_pos() {
                    self.playhead_frame = frame_at_x(pos.x).max(0.0);
                    self.selection = None;
                }
            }
            if response.drag_started() {
                self.selected_track = Some(track_id);
                if let Some(pos) = response.interact_pointer_pos() {
                    let frame = frame_at_x(pos.x).max(0.0) as usize;
                    self.selection = Some((frame, frame));
                    self.playhead_frame = frame as f64;
                }
            }
            if response.dragged() {
                if let Some(pos) = response.interact_pointer_pos() {
                    let frame = frame_at_x(pos.x).max(0.0) as usize;
                    if let Some((start, _)) = self.selection {
                        self.selection = Some((start.min(frame), start.max(frame)));
                    }
                }
            }
        });
        ui.add_space(4.0);
    }
}

impl RuAudacityApp {
    fn show_dialog(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        let mut keep_open = true;
        let mut reopen: Option<Dialog> = None;
        match dialog {
            Dialog::About => {
                egui::Window::new("About ruAudacity")
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        ui.heading("ruAudacity");
                        ui.label(format!("Version {VERSION}"));
                        ui.label("An independent Rust reimplementation of the Audacity workflow, by AunuCore.");
                        ui.label("Multitrack recording and editing, effects, generate, analyze,");
                        ui.label(
                            "WAV, MP3, FLAC and OGG import, WAV export, native project files.",
                        );
                        ui.separator();
                        ui.label("ruAudacity is not affiliated with Audacity or Muse Group.");
                        ui.label("Audacity is a trademark of Muse Group. No Audacity code,");
                        ui.label("icons, or artwork are used in this program.");
                        ui.label("Licensed under GPL-3.0-or-later.");
                        if ui.button("Close").clicked() {
                            keep_open = false;
                        }
                    });
                if keep_open {
                    reopen = Some(Dialog::About);
                }
            }
            Dialog::Shortcuts => {
                egui::Window::new("Keyboard Shortcuts")
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        for (key, action) in [
                            ("Space", "Play or Pause"),
                            ("Ctrl+Z / Ctrl+Y", "Undo / Redo"),
                            ("Ctrl+X / Ctrl+C / Ctrl+V", "Cut / Copy / Paste"),
                            ("Delete", "Delete selection"),
                            ("Ctrl+A", "Select all"),
                            ("Ctrl+S", "Save project"),
                            ("Ctrl+O", "Open audio"),
                            ("Ctrl+E", "Export audio"),
                            ("Home / End", "Skip to start / end"),
                            ("Ctrl+B", "Add label at playhead"),
                        ] {
                            ui.horizontal(|ui| {
                                ui.monospace(key);
                                ui.label(action);
                            });
                        }
                        if ui.button("Close").clicked() {
                            keep_open = false;
                        }
                    });
                if keep_open {
                    reopen = Some(Dialog::Shortcuts);
                }
            }
            Dialog::Info(title, text) => {
                let mut close = false;
                egui::Window::new(&title)
                    .collapsible(false)
                    .show(ctx, |ui| {
                        ui.label(egui::RichText::new(&text).monospace());
                        if ui.button("Close").clicked() {
                            close = true;
                        }
                    });
                if !close {
                    reopen = Some(Dialog::Info(title, text));
                }
            }
            Dialog::Effect(mut effect) => {
                let mut apply = false;
                let mut cancel = false;
                egui::Window::new(effect.kind)
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        match effect.kind {
                            "Amplify" => {
                                ui.add(egui::Slider::new(&mut effect.a, -36.0..=36.0).text("Amplification (dB)"));
                            }
                            "Normalize" => {
                                ui.add(egui::Slider::new(&mut effect.a, -24.0..=0.0).text("Normalize peak to (dB)"));
                            }
                            "Change Speed" => {
                                ui.add(egui::Slider::new(&mut effect.a, 0.25..=4.0).text("Speed factor"));
                                ui.label("2.0 is twice as fast and half as long. Pitch changes with speed.");
                            }
                            "Change Pitch" => {
                                ui.add(egui::Slider::new(&mut effect.a, -12.0..=12.0).text("Semitones"));
                                ui.label("Basic WSOLA pitch shift. Expect artifacts on dense mixes.");
                            }
                            "Filter Curve EQ" => {
                                ui.add(egui::Slider::new(&mut effect.a, -24.0..=24.0).text("Low shelf 200 Hz (dB)"));
                                ui.add(egui::Slider::new(&mut effect.b, -24.0..=24.0).text("Mid 1 kHz (dB)"));
                                ui.add(egui::Slider::new(&mut effect.c, -24.0..=24.0).text("High shelf 4 kHz (dB)"));
                            }
                            "Compressor" => {
                                ui.add(egui::Slider::new(&mut effect.a, -60.0..=0.0).text("Threshold (dB)"));
                                ui.add(egui::Slider::new(&mut effect.b, 1.0..=20.0).text("Ratio"));
                                ui.add(egui::Slider::new(&mut effect.c, 0.0..=24.0).text("Makeup gain (dB)"));
                            }
                            "Limiter" => {
                                ui.add(egui::Slider::new(&mut effect.a, -24.0..=0.0).text("Ceiling (dB)"));
                            }
                            "Noise Gate" => {
                                ui.add(egui::Slider::new(&mut effect.a, -80.0..=0.0).text("Threshold (dB)"));
                            }
                            "Echo" => {
                                ui.add(egui::Slider::new(&mut effect.a, 10.0..=2000.0).text("Delay (ms)"));
                                ui.add(egui::Slider::new(&mut effect.b, 0.0..=0.9).text("Feedback"));
                                ui.add(egui::Slider::new(&mut effect.c, 0.0..=1.0).text("Mix"));
                            }
                            "Reverb" => {
                                ui.add(egui::Slider::new(&mut effect.a, 0.0..=1.0).text("Room size"));
                                ui.add(egui::Slider::new(&mut effect.b, 0.0..=1.0).text("Mix"));
                            }
                            "Auto Duck" => {
                                ui.label("Ducks the selected track when other tracks are loud.");
                                ui.add(egui::Slider::new(&mut effect.a, -60.0..=0.0).text("Threshold (dB)"));
                                ui.add(egui::Slider::new(&mut effect.b, 0.0..=36.0).text("Duck amount (dB)"));
                            }
                            "Bass and Treble" => {
                                ui.add(egui::Slider::new(&mut effect.a, -24.0..=24.0).text("Bass (dB)"));
                                ui.add(egui::Slider::new(&mut effect.b, -24.0..=24.0).text("Treble (dB)"));
                            }
                            "Change Tempo" => {
                                ui.add(egui::Slider::new(&mut effect.a, -90.0..=200.0).text("Tempo change (%)"));
                                ui.label("Pitch stays the same. Basic WSOLA quality.");
                            }
                            "Click Removal" => {
                                ui.add(egui::Slider::new(&mut effect.a, 0.05..=1.0).text("Threshold"));
                            }
                            "Clip Fix" => {
                                ui.add(egui::Slider::new(&mut effect.a, 0.5..=1.0).text("Clip threshold"));
                            }
                            "Distortion" => {
                                ui.add(egui::Slider::new(&mut effect.a, 0.0..=40.0).text("Drive (dB)"));
                                ui.add(egui::Slider::new(&mut effect.b, 0.0..=1.0).text("Mix"));
                            }
                            "High-Pass Filter" | "Low-Pass Filter" | "Notch Filter" => {
                                ui.add(egui::Slider::new(&mut effect.a, 20.0..=16000.0).logarithmic(true).text("Frequency (Hz)"));
                            }
                            "Loudness Normalization" => {
                                ui.add(egui::Slider::new(&mut effect.a, -36.0..=-6.0).text("Target loudness (dB)"));
                                ui.label("RMS based approximation, not certified LUFS.");
                            }
                            "Paulstretch" => {
                                ui.add(egui::Slider::new(&mut effect.a, 1.0..=64.0).text("Stretch factor"));
                            }
                            "Phaser" => {
                                ui.add(egui::Slider::new(&mut effect.a, 0.05..=5.0).text("Rate (Hz)"));
                                ui.add(egui::Slider::new(&mut effect.b, 0.0..=1.0).text("Depth"));
                                ui.add(egui::Slider::new(&mut effect.c, 0.0..=0.9).text("Feedback"));
                            }
                            "Repeat" => {
                                ui.add(egui::Slider::new(&mut effect.a, 1.0..=32.0).text("Additional repeats"));
                            }
                            "Sliding Stretch" => {
                                ui.add(egui::Slider::new(&mut effect.a, -90.0..=200.0).text("Tempo change (%)"));
                                ui.add(egui::Slider::new(&mut effect.b, -12.0..=12.0).text("Pitch change (semitones)"));
                            }
                            "Tremolo" => {
                                ui.add(egui::Slider::new(&mut effect.a, 0.1..=20.0).text("Rate (Hz)"));
                                ui.add(egui::Slider::new(&mut effect.b, 0.0..=1.0).text("Depth"));
                            }
                            "Truncate Silence" => {
                                ui.add(egui::Slider::new(&mut effect.a, -80.0..=-10.0).text("Silence threshold (dB)"));
                                ui.add(egui::Slider::new(&mut effect.b, 0.05..=5.0).text("Max silence (seconds)"));
                            }
                            "Vocoder" => {
                                ui.add(egui::Slider::new(&mut effect.a, 40.0..=400.0).text("Carrier frequency (Hz)"));
                            }
                            "Wahwah" => {
                                ui.add(egui::Slider::new(&mut effect.a, 0.05..=5.0).text("Rate (Hz)"));
                                ui.add(egui::Slider::new(&mut effect.b, 0.0..=1.0).text("Depth"));
                            }
                            _ => {}
                        }
                        ui.horizontal(|ui| {
                            if ui.button("Apply").clicked() {
                                apply = true;
                            }
                            if ui.button("Cancel").clicked() {
                                cancel = true;
                            }
                        });
                    });
                if apply {
                    self.apply_effect_dialog(&effect);
                } else if !cancel {
                    reopen = Some(Dialog::Effect(effect));
                }
            }
            Dialog::Generate(mut generate) => {
                let mut apply = false;
                let mut cancel = false;
                egui::Window::new(format!("Generate {}", generate.kind))
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        if generate.kind == "Tone" {
                            egui::ComboBox::from_label("Waveform")
                                .selected_text(
                                    ["Sine", "Square", "Sawtooth", "Triangle"][generate.waveform],
                                )
                                .show_ui(ui, |ui| {
                                    for (i, name) in ["Sine", "Square", "Sawtooth", "Triangle"]
                                        .iter()
                                        .enumerate()
                                    {
                                        ui.selectable_value(&mut generate.waveform, i, *name);
                                    }
                                });
                            ui.add(
                                egui::Slider::new(&mut generate.freq, 20.0..=8000.0)
                                    .logarithmic(true)
                                    .text("Frequency (Hz)"),
                            );
                        }
                        if generate.kind == "Chirp" {
                            ui.add(
                                egui::Slider::new(&mut generate.freq, 20.0..=8000.0)
                                    .logarithmic(true)
                                    .text("Start frequency (Hz)"),
                            );
                            ui.add(
                                egui::Slider::new(&mut generate.freq_end, 20.0..=16000.0)
                                    .logarithmic(true)
                                    .text("End frequency (Hz)"),
                            );
                        }
                        if generate.kind == "DTMF Tones" {
                            ui.horizontal(|ui| {
                                ui.label("Sequence:");
                                ui.text_edit_singleline(&mut generate.text);
                            });
                        }
                        if generate.kind == "Rhythm Track" {
                            ui.add(
                                egui::Slider::new(&mut generate.freq, 30.0..=300.0)
                                    .text("Tempo (BPM)"),
                            );
                            ui.add(
                                egui::Slider::new(&mut generate.duration, 1.0..=64.0).text("Bars"),
                            );
                        } else if generate.kind != "DTMF Tones" {
                            ui.add(
                                egui::Slider::new(&mut generate.duration, 0.1..=60.0)
                                    .text("Duration (seconds)"),
                            );
                        }
                        if generate.kind != "Silence" {
                            ui.add(
                                egui::Slider::new(&mut generate.amplitude, 0.0..=1.0)
                                    .text("Amplitude"),
                            );
                        }
                        ui.checkbox(&mut generate.into_selection, "Insert into selection");
                        ui.horizontal(|ui| {
                            if ui.button("Generate").clicked() {
                                apply = true;
                            }
                            if ui.button("Cancel").clicked() {
                                cancel = true;
                            }
                        });
                    });
                if apply {
                    self.apply_generate(&generate);
                } else if !cancel {
                    reopen = Some(Dialog::Generate(generate));
                }
            }
            Dialog::File(mut file) => {
                let title = match file.mode {
                    FileMode::OpenAudio => "Open Audio",
                    FileMode::OpenProject => "Open Project",
                    FileMode::SaveProject => "Save Project",
                    FileMode::ExportMix => "Export Audio",
                    FileMode::ExportTrack => "Export Selected Track",
                };
                let mut confirm = false;
                let mut cancel = false;
                egui::Window::new(title)
                    .collapsible(false)
                    .default_width(560.0)
                    .show(ctx, |ui| {
                        ui.horizontal(|ui| {
                            if ui.button("Up").clicked() {
                                if let Some(parent) = file.dir.parent() {
                                    file.dir = parent.to_path_buf();
                                }
                            }
                            ui.label(file.dir.display().to_string());
                        });
                        let mut entries: Vec<(bool, String, PathBuf)> = Vec::new();
                        if let Ok(read) = std::fs::read_dir(&file.dir) {
                            for entry in read.flatten() {
                                let path = entry.path();
                                let is_dir = path.is_dir();
                                let name = entry.file_name().to_string_lossy().to_string();
                                if name.starts_with('.') {
                                    continue;
                                }
                                if !is_dir {
                                    let ext = path
                                        .extension()
                                        .and_then(|e| e.to_str())
                                        .unwrap_or("")
                                        .to_ascii_lowercase();
                                    let wanted = match file.mode {
                                        FileMode::OpenAudio => {
                                            matches!(ext.as_str(), "wav" | "mp3" | "flac" | "ogg")
                                        }
                                        FileMode::OpenProject => ext == "ruaudacity",
                                        _ => true,
                                    };
                                    if !wanted {
                                        continue;
                                    }
                                }
                                entries.push((is_dir, name, path));
                            }
                        }
                        entries.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                        egui::ScrollArea::vertical()
                            .max_height(300.0)
                            .show(ui, |ui| {
                                for (is_dir, name, path) in entries {
                                    let label = if is_dir {
                                        format!("[{name}]")
                                    } else {
                                        name.clone()
                                    };
                                    let response =
                                        ui.selectable_label(file.filename == name, label);
                                    if response.clicked() {
                                        if is_dir {
                                            file.dir = path;
                                        } else {
                                            file.filename = name.clone();
                                        }
                                    }
                                    if response.double_clicked() && !is_dir {
                                        file.filename = name;
                                        confirm = true;
                                    }
                                }
                            });
                        ui.horizontal(|ui| {
                            ui.label("File name:");
                            ui.text_edit_singleline(&mut file.filename);
                        });
                        if matches!(file.mode, FileMode::ExportMix | FileMode::ExportTrack) {
                            ui.horizontal(|ui| {
                                ui.label("WAV format:");
                                for depth in
                                    [WavBitDepth::Int16, WavBitDepth::Int24, WavBitDepth::Float32]
                                {
                                    ui.selectable_value(
                                        &mut self.export_depth,
                                        depth,
                                        depth.label(),
                                    );
                                }
                            });
                        }
                        ui.horizontal(|ui| {
                            let confirm_label = match file.mode {
                                FileMode::OpenAudio | FileMode::OpenProject => "Open",
                                FileMode::SaveProject => "Save",
                                _ => "Export",
                            };
                            if ui.button(confirm_label).clicked() {
                                confirm = true;
                            }
                            if ui.button("Cancel").clicked() {
                                cancel = true;
                            }
                        });
                    });
                if confirm && !file.filename.trim().is_empty() {
                    let path = file.dir.join(file.filename.trim());
                    match file.mode {
                        FileMode::OpenAudio => self.import_audio(&path),
                        FileMode::OpenProject => self.open_path(&path),
                        FileMode::SaveProject => {
                            let path = if path.extension().is_some() {
                                path
                            } else {
                                path.with_extension("ruaudacity")
                            };
                            self.save_project_to(&path);
                        }
                        FileMode::ExportMix => self.export_mix_to(&path),
                        FileMode::ExportTrack => self.export_track_to(&path),
                    }
                } else if !cancel {
                    reopen = Some(Dialog::File(file));
                }
            }
        }
        self.dialog = reopen;
    }
}

impl RuAudacityApp {
    fn apply_auto_duck(&mut self, threshold_db: f32, duck_db: f32) {
        let Some(id) = self.selected_track else {
            self.status = "Select the track to duck".to_string();
            return;
        };
        // Control signal: mono mix of every other audible track.
        let frames = self.project.total_frames();
        let mut control = vec![0.0f32; frames];
        for track in &self.project.tracks {
            if track.id == id || track.mute {
                continue;
            }
            for (i, s) in track.channels.first().into_iter().flatten().enumerate() {
                let pos = track.offset_frames + i;
                if pos < frames {
                    control[pos] += s;
                }
            }
        }
        self.snapshot();
        let range = {
            let Some(track) = self.project.track(id) else {
                return;
            };
            self.local_range(track)
        };
        let sr = self.project.sample_rate;
        if let Some(track) = self.project.track_mut(id) {
            let offset = track.offset_frames;
            for ch in &mut track.channels {
                let control_slice: Vec<f32> = (range.0..range.1)
                    .map(|i| control.get(offset + i).copied().unwrap_or(0.0))
                    .collect();
                dsp_extra::auto_duck(
                    &mut ch[range.0..range.1],
                    &control_slice,
                    sr,
                    threshold_db,
                    duck_db,
                );
            }
        }
        self.bump(id);
        self.status = "Applied Auto Duck".to_string();
    }

    fn analyze_action(&mut self, kind: &str) -> String {
        match kind {
            "Contrast" => {
                let ids = self.target_track_ids();
                let mut lines = Vec::new();
                for id in ids {
                    let Some(track) = self.project.track(id) else {
                        continue;
                    };
                    let range = self.local_range(track);
                    let flat: Vec<f32> = track
                        .channels
                        .iter()
                        .flat_map(|ch| ch[range.0..range.1].iter().copied())
                        .collect();
                    let s = stats(&flat);
                    lines.push(format!(
                        "{}: RMS {:.2} dB, peak {:.2} dB. Foreground to background contrast needs a separate background selection, RMS is reported here.",
                        track.name, s.rms_db, s.peak_db
                    ));
                }
                if lines.is_empty() {
                    "No track to analyze".to_string()
                } else {
                    lines.join("\n")
                }
            }
            "Silence Finder" | "Sound Finder" => {
                let Some(id) = self
                    .selected_track
                    .or_else(|| self.project.tracks.first().map(|t| t.id))
                else {
                    return "No track to analyze".to_string();
                };
                let Some(track) = self.project.track(id).cloned() else {
                    return "No track to analyze".to_string();
                };
                let mono: Vec<f32> = if track.channels.is_empty() {
                    Vec::new()
                } else {
                    (0..track.frames())
                        .map(|i| {
                            track.channels.iter().map(|ch| ch[i]).sum::<f32>()
                                / track.channels.len() as f32
                        })
                        .collect()
                };
                let regions = if kind == "Silence Finder" {
                    dsp_extra::find_silences(&mono, track.sample_rate, -40.0, 0.5)
                } else {
                    dsp_extra::find_sounds(&mono, track.sample_rate, -40.0, 0.5)
                };
                self.snapshot();
                let base = track.offset_frames as f64 / track.sample_rate as f64;
                for (i, (start, _end)) in regions.iter().enumerate() {
                    self.project.markers.push(Marker {
                        time_sec: base + start,
                        label: format!(
                            "{} {}",
                            if kind == "Silence Finder" {
                                "Silence"
                            } else {
                                "Sound"
                            },
                            i + 1
                        ),
                    });
                }
                self.project
                    .markers
                    .sort_by(|a, b| a.time_sec.partial_cmp(&b.time_sec).unwrap());
                self.dirty = true;
                format!(
                    "Created {} labels on {}. Threshold -40 dB, minimum silence 0.5 s.",
                    regions.len(),
                    track.name
                )
            }
            "Regular Interval Labels" => {
                let duration = self.project.duration_sec();
                if duration <= 0.0 {
                    return "Project is empty".to_string();
                }
                self.snapshot();
                let interval = 5.0;
                let mut count = 0;
                let mut t = 0.0;
                while t < duration {
                    count += 1;
                    self.project.markers.push(Marker {
                        time_sec: t,
                        label: format!("Interval {count}"),
                    });
                    t += interval;
                }
                self.project
                    .markers
                    .sort_by(|a, b| a.time_sec.partial_cmp(&b.time_sec).unwrap());
                self.dirty = true;
                format!("Created {count} labels every {interval:.0} seconds")
            }
            _ => self.analyze_text(kind),
        }
    }
}
