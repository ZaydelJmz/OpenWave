#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio_engine;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use audio_engine::AudioEngine;
use ruaudacity_core::advanced::{Macro, Preferences, RecentFiles, Theme};
use ruaudacity_core::compat::{self, PluginInfo, UpdateStatus};
use ruaudacity_core::dsp::{self, CompressorParams};
use ruaudacity_core::dsp_extra;
use ruaudacity_core::effects::{apply_effect, Effect};
use ruaudacity_core::effects2::{self, FadeDirection};
use ruaudacity_core::encode::{self, ExportOptions};
use ruaudacity_core::generate::{chirp, silence, tone, white_noise, Waveform};
use ruaudacity_core::io::{audio_file_info, load_audio_file, WavBitDepth};
use ruaudacity_core::metadata::Metadata;
use ruaudacity_core::midi;
use ruaudacity_core::mix::{mixdown, stats};
use ruaudacity_core::model::{ClipData, Marker, NoteData, Project, RealtimeSlot, Track, TrackKind};
use ruaudacity_core::nyquist::{self, NyquistPlugin, NyquistResult, PluginType, Sound};
use ruaudacity_core::peaks::{column_peak, compute_peaks, PeakBucket, PEAK_BUCKET};
use ruaudacity_core::spectral::{self, NoiseProfile, NoiseReductionParams, Spectrogram};
use ruaudacity_core::{demo_project, edit, load_project, save_project};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const LOGO_PNG: &[u8] = include_bytes!("../../../assets/logo-256.png");

fn decode_logo() -> Option<(Vec<u8>, u32, u32)> {
    let decoder = png::Decoder::new(std::io::Cursor::new(LOGO_PNG));
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    buf.truncate(info.buffer_size());
    Some((buf, info.width, info.height))
}

fn window_icon() -> Option<std::sync::Arc<egui::IconData>> {
    let (rgba, width, height) = decode_logo()?;
    Some(std::sync::Arc::new(egui::IconData {
        rgba,
        width,
        height,
    }))
}

/// Release builds use the Windows GUI subsystem so double-clicking the
/// exe does not open a console window. CLI commands still need to print
/// when run from a terminal, so attach to the parent console first.
/// Must run before any println!/eprintln! so std picks up the console
/// handles. No-op on other platforms and in debug builds.
fn attach_parent_console_for_cli(first_arg: Option<&str>) {
    #[cfg(all(windows, not(debug_assertions)))]
    {
        const CLI_COMMANDS: [&str; 11] = [
            "--version",
            "-V",
            "version",
            "--help",
            "-h",
            "help",
            "info",
            "convert",
            "script",
            "plugins",
            "update-check",
        ];
        // "nyquist" and "demo" are CLI too; "--demo" is GUI.
        let is_cli =
            first_arg.is_some_and(|a| CLI_COMMANDS.contains(&a) || a == "nyquist" || a == "demo");
        if is_cli {
            // SAFETY: AttachConsole is a plain kernel32 call with a
            // constant argument (ATTACH_PARENT_PROCESS = -1). Failure
            // (no parent console) is harmless: output is discarded,
            // same as any GUI-subsystem program.
            unsafe {
                extern "system" {
                    fn AttachConsole(process_id: u32) -> i32;
                }
                AttachConsole(u32::MAX);
            }
        }
    }
    #[cfg(not(all(windows, not(debug_assertions))))]
    let _ = first_arg;
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    attach_parent_console_for_cli(args.first().map(String::as_str));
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
                let ext = Path::new(path)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if ext == "aup3" || ext == "aup4" {
                    let result = if ext == "aup3" {
                        compat::import_aup3_with_report(Path::new(path))
                    } else {
                        compat::import_aup4_with_report(Path::new(path))
                    };
                    match result {
                        Ok((project, report)) => {
                            println!("Project: {}", project.name);
                            println!("Sample rate: {} Hz", project.sample_rate);
                            println!("Tracks: {}", project.tracks.len());
                            println!("Labels: {}", project.markers.len());
                            println!("Duration: {:.3} s", project.duration_sec());
                            println!("Report: {report:?}");
                        }
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    }
                    return;
                }
                if ext == "mid" || ext == "midi" {
                    match midi::parse_midi_file(Path::new(path)) {
                        Ok(tracks) => {
                            for track in &tracks {
                                println!(
                                    "{}: {} notes, {:.3} s",
                                    track.name,
                                    track.notes.len(),
                                    track.duration_sec()
                                );
                            }
                        }
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    }
                    return;
                }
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
                    eprintln!("Usage: ruaudacity convert <in> <out.wav|mp3|flac|ogg|aiff>");
                    std::process::exit(2);
                };
                match load_any_audio(Path::new(input)).and_then(|track| {
                    encode::export_audio(
                        Path::new(output),
                        &track.channels,
                        track.sample_rate,
                        &Metadata::default(),
                        &ExportOptions::default(),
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
            "script" => {
                let Some(path) = args.get(1) else {
                    eprintln!("Usage: ruaudacity script <file>");
                    std::process::exit(2);
                };
                let text = match std::fs::read_to_string(path) {
                    Ok(t) => t,
                    Err(e) => {
                        eprintln!("Cannot read script: {e}");
                        std::process::exit(1);
                    }
                };
                let mut project = demo_project();
                match ruaudacity_core::advanced::run_script(&mut project, &text) {
                    Ok(lines) => {
                        for line in lines {
                            println!("{line}");
                        }
                    }
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "plugins" => {
                plugins_command(&args[1..]);
                return;
            }
            "update-check" => {
                match compat::check_for_updates() {
                    Ok(UpdateStatus::UpToDate { current, latest }) => {
                        println!("ruAudacity {current} is up to date (latest {latest}).")
                    }
                    Ok(UpdateStatus::UpdateAvailable {
                        current,
                        latest,
                        release_url,
                    }) => println!(
                        "Update available: {current} -> {latest} {}",
                        release_url.as_deref().unwrap_or("")
                    ),
                    Err(e) => {
                        eprintln!("Update check failed: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "nyquist" => {
                let (Some(input), Some(output)) = (args.get(1), args.get(2)) else {
                    eprintln!("Usage: ruaudacity nyquist <plugin.ny> <out.wav>");
                    std::process::exit(2);
                };
                let source = match std::fs::read_to_string(input) {
                    Ok(t) => t,
                    Err(e) => {
                        eprintln!("Cannot read plugin: {e}");
                        std::process::exit(1);
                    }
                };
                let plugin = match nyquist::parse_plugin(&source) {
                    Ok(p) => p,
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(1);
                    }
                };
                println!("Plugin: {} ({})", plugin.name, plugin.plugin_type.as_str());
                match nyquist::run_plugin(&plugin, &[], None, None, 44_100) {
                    Ok(NyquistResult::Sound(sound)) => {
                        match encode::export_audio(
                            Path::new(output),
                            &sound.channels,
                            sound.sample_rate,
                            &Metadata::default(),
                            &ExportOptions::default(),
                        ) {
                            Ok(()) => println!("Wrote {output}"),
                            Err(e) => {
                                eprintln!("{e}");
                                std::process::exit(1);
                            }
                        }
                    }
                    Ok(other) => println!("Result: {other:?}"),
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
                let channels = deinterleave(&mix);
                match encode::export_audio(
                    Path::new(output),
                    &channels,
                    project.sample_rate,
                    &Metadata::default(),
                    &ExportOptions::default(),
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
            .with_icon(window_icon().unwrap_or_default())
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([900.0, 560.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        "ruAudacity",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_visuals(light_visuals());
            apply_ui_style(&cc.egui_ctx);
            let mut app = RuAudacityApp::default();
            if load_demo {
                app.load_demo();
            }
            if let Some(path) = open_path {
                app.show_home = false;
                app.open_path(&path);
            }
            if std::env::var("RUAUDACITY_EDITOR").is_ok_and(|v| v == "1") {
                app.show_home = false;
            }
            if std::env::var("RUAUDACITY_FX").is_ok_and(|v| v == "1") {
                app.show_home = false;
                app.show_fx_sidebar = true;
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
    println!("  ruaudacity convert <in> <out.wav|mp3|flac|ogg|aiff>");
    println!("  ruaudacity demo <out.wav>   Render the demo project (any export format)");
    println!("  ruaudacity script <file>    Run macro/script commands headless");
    println!("  ruaudacity nyquist <plugin.ny> <out.wav>");
    println!("  ruaudacity plugins [list]   List VST3/CLAP/LV2/LADSPA/VST2 plugins");
    println!("  ruaudacity plugins describe <plugin-name-or-path>");
    println!(
        "  ruaudacity plugins process <plugin-name-or-path> <in.wav> <out.wav> [param=value ...]"
    );
    println!("  ruaudacity update-check     Check GitHub releases for updates");
    println!("  ruaudacity --version");
}

/// `ruaudacity plugins [list|describe|process ...]` — native plug-in
/// hosting (VST3/CLAP/LV2/LADSPA/VST2) via ruaudacity-plugin-host.
/// Bare `ruaudacity plugins` keeps the old behaviour: list what the
/// standard folders contain.
fn plugins_command(args: &[String]) {
    use ruaudacity_plugin_host as host;
    let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
    match sub {
        "list" => {
            let (plugins, errors) = host::scan_plugins_detailed();
            if plugins.is_empty() {
                println!("No VST3, CLAP, LV2, LADSPA, or VST2 plugins found in standard folders.");
            }
            for plugin in &plugins {
                println!(
                    "{} [{}] {}",
                    plugin.name,
                    plugin.format.label(),
                    plugin.path.display()
                );
            }
            for error in &errors {
                eprintln!("scan: {error}");
            }
        }
        "describe" => {
            let Some(query) = args.get(1) else {
                eprintln!("Usage: ruaudacity plugins describe <plugin-name-or-path>");
                std::process::exit(2);
            };
            let plugin = find_host_plugin(query);
            match host::describe_plugin(&plugin) {
                Ok(described) => {
                    println!(
                        "{} [{}] {}",
                        described.name,
                        described.format.label(),
                        described.path.display()
                    );
                    println!("ID: {}", described.unique_id);
                    if !described.vendor.is_empty() {
                        println!("Vendor: {}", described.vendor);
                    }
                    for param in &described.parameters {
                        println!(
                            "  {} = {} ({}..={} {})",
                            param.name, param.default, param.min, param.max, param.units
                        );
                    }
                }
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
        "process" => {
            let (Some(query), Some(input), Some(output)) = (args.get(1), args.get(2), args.get(3))
            else {
                eprintln!(
                    "Usage: ruaudacity plugins process <plugin-name-or-path> <in.wav> <out.wav> [param=value ...]"
                );
                std::process::exit(2);
            };
            let params = match host::parse_params(&args[4..]) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(2);
                }
            };
            let plugin = find_host_plugin(query);
            let track = match load_any_audio(Path::new(input)) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            };
            let channels = track.channels.len().max(1);
            let frames = track.channels.first().map(|c| c.len()).unwrap_or(0);
            let mut interleaved = Vec::with_capacity(frames * channels);
            for f in 0..frames {
                for channel in &track.channels {
                    interleaved.push(channel.get(f).copied().unwrap_or(0.0));
                }
            }
            match host::process_file_or_buffer(
                &plugin,
                &interleaved,
                channels as u32,
                track.sample_rate,
                &params,
            ) {
                Ok((out, latency)) => {
                    let out_frames = out.len() / channels;
                    let mut planar = vec![Vec::with_capacity(out_frames); channels];
                    for frame in out.chunks_exact(channels) {
                        for (c, sample) in frame.iter().enumerate() {
                            planar[c].push(*sample);
                        }
                    }
                    match encode::export_audio(
                        Path::new(output),
                        &planar,
                        track.sample_rate,
                        &Metadata::default(),
                        &ExportOptions::default(),
                    ) {
                        Ok(()) => println!(
                            "Processed {} [{}] -> {output} ({out_frames} frames, latency {latency} samples)",
                            plugin.name,
                            plugin.format.label()
                        ),
                        Err(e) => {
                            eprintln!("{e}");
                            std::process::exit(1);
                        }
                    }
                }
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
        other => {
            eprintln!("Unknown plugins subcommand '{other}'. Use list, describe, or process.");
            std::process::exit(2);
        }
    }
}

/// Resolve a plug-in by name/id from the standard folders, or directly
/// from a path to a plug-in file/bundle (first plug-in inside it, or
/// `path#unique-id` to pick one from a multi-plug-in bundle).
fn find_host_plugin(query: &str) -> ruaudacity_plugin_host::PluginInfo {
    use ruaudacity_plugin_host as host;
    let (path_part, id_part) = match query.rsplit_once('#') {
        Some((p, id)) if Path::new(p).exists() => (p, Some(id)),
        _ => (query, None),
    };
    let path = Path::new(path_part);
    if path.exists() {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let formats: &[host::PluginFormat] = match ext.as_str() {
            "vst3" => &[host::PluginFormat::Vst3],
            "clap" => &[host::PluginFormat::Clap],
            "lv2" => &[host::PluginFormat::Lv2],
            "vst" => &[host::PluginFormat::Vst2],
            _ => &[
                host::PluginFormat::Ladspa,
                host::PluginFormat::Vst2,
                host::PluginFormat::Clap,
                host::PluginFormat::Vst3,
            ],
        };
        for format in formats {
            if let Ok(plugins) = host::enumerate_path(path, *format) {
                if let Some(id) = id_part {
                    if let Some(plugin) = host::find_plugin(&plugins, id) {
                        return plugin.clone();
                    }
                } else if let Some(plugin) = plugins.into_iter().next() {
                    return plugin;
                }
            }
        }
        eprintln!("No supported plugin found at {path_part}");
        std::process::exit(1);
    }
    let plugins = host::list_plugins();
    match host::find_plugin(&plugins, query) {
        Some(plugin) => plugin.clone(),
        None => {
            eprintln!(
                "Plugin '{query}' not found in standard folders ({} scanned).",
                plugins.len()
            );
            std::process::exit(1);
        }
    }
}

fn light_visuals() -> egui::Visuals {
    let mut visuals = egui::Visuals::light();
    visuals.panel_fill = egui::Color32::from_rgb(242, 242, 242);
    visuals.window_fill = egui::Color32::WHITE;
    visuals.extreme_bg_color = egui::Color32::WHITE;
    visuals.faint_bg_color = egui::Color32::from_rgb(246, 246, 246);
    visuals.widgets.noninteractive.bg_fill = egui::Color32::from_rgb(242, 242, 242);
    visuals.widgets.noninteractive.bg_stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(190, 190, 190));
    visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(238, 238, 238);
    visuals.widgets.inactive.weak_bg_fill = egui::Color32::from_rgb(238, 238, 238);
    visuals.widgets.inactive.bg_stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(165, 165, 165));
    visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(220, 232, 250);
    visuals.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(220, 232, 250);
    visuals.widgets.active.bg_fill = egui::Color32::from_rgb(185, 210, 245);
    visuals.widgets.active.weak_bg_fill = egui::Color32::from_rgb(185, 210, 245);
    // Menu and list highlight: solid blue with white text, as in the
    // reference menus (white rows, blue selection).
    visuals.selection.bg_fill = egui::Color32::from_rgb(38, 110, 200);
    visuals.selection.stroke = egui::Stroke::new(1.0_f32, egui::Color32::WHITE);
    visuals.window_stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(170, 170, 170));
    visuals
}

/// Small UI typography and tight spacing, matching the reference
/// editor: ~11-12 px menu and toolbar text, compact rows.
fn apply_ui_style(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.text_styles = [
        (egui::TextStyle::Small, egui::FontId::proportional(10.5)),
        (egui::TextStyle::Body, egui::FontId::proportional(12.0)),
        (egui::TextStyle::Button, egui::FontId::proportional(12.0)),
        (egui::TextStyle::Heading, egui::FontId::proportional(16.0)),
        (egui::TextStyle::Monospace, egui::FontId::monospace(12.0)),
    ]
    .into();
    style.spacing.item_spacing = egui::vec2(4.0, 3.0);
    style.spacing.button_padding = egui::vec2(6.0, 3.0);
    style.spacing.interact_size = egui::vec2(36.0, 20.0);
    style.spacing.menu_margin = egui::Margin::same(4.0);
    ctx.set_style(style);
}

fn deinterleave(interleaved: &[f32]) -> Vec<Vec<f32>> {
    let mut left = Vec::with_capacity(interleaved.len() / 2);
    let mut right = Vec::with_capacity(interleaved.len() / 2);
    for pair in interleaved.as_chunks::<2>().0 {
        left.push(pair[0]);
        right.push(pair[1]);
    }
    vec![left, right]
}

fn load_any_audio(path: &Path) -> Result<Track, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "aiff" || ext == "aif" {
        if let Ok((channels, sample_rate)) = encode::import_aiff(path) {
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Audio")
                .to_string();
            return Ok(Track::new(0, name, channels, sample_rate));
        }
    }
    load_audio_file(path)
}

fn config_dir() -> PathBuf {
    Preferences::config_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from(".config/ruaudacity"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FileMode {
    OpenAudio,
    OpenProject,
    SaveProject,
    ExportMix,
    ExportTrack,
    ExportMultiple,
    SampleData,
    SaveMidi,
    MacroLoad,
    MacroSave,
    ImportRaw,
    ExportSelection,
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
    gains: [f32; 10],
    points: Vec<(f32, f32)>,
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
    Panel(&'static str),
    PluginEffect(PluginEffectDialog),
}

#[derive(Clone)]
struct PluginEffectDialog {
    plugin: ruaudacity_plugin_host::PluginInfo,
    values: Vec<f64>,
}

type PeakCache = HashMap<u64, (u64, Rc<Vec<Vec<PeakBucket>>>)>;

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
    prefs: Preferences,
    recent: RecentFiles,
    undo_labels: Vec<String>,
    redo_labels: Vec<String>,
    noise_profile: Option<NoiseProfile>,
    freq_selection: Option<(f32, f32)>,
    contrast_foreground: Option<(usize, usize)>,
    show_envelopes: bool,
    pan_envelope_mode: bool,
    spectrogram_cache: HashMap<u64, (u64, Spectrogram)>,
    macro_text: String,
    script_text: String,
    nyquist_code: String,
    nyquist_plugins: Vec<(NyquistPlugin, PathBuf)>,
    plugins: Vec<PluginInfo>,
    mp3_bitrate: u32,
    flac_level: u8,
    ogg_quality: f32,
    autosave_last: std::time::Instant,
    theme_applied: Option<Theme>,
    pref_category: usize,
    tempo_bpm: f64,
    shortcut_edit: String,
    show_home: bool,
    tool_mode: &'static str,
    time_sig_num: u32,
    time_sig_den: u32,
    snap_division: f64,
    play_speed: f32,
    collapsed_tracks: std::collections::HashSet<u64>,
    pinned_playhead: bool,
    db_waveform_scale: bool,
    zoom_toggle_prev: Option<f32>,
    home_search: String,
    overdub: bool,
    host_plugins: Vec<ruaudacity_plugin_host::PluginInfo>,
    host_scanned: bool,
    last_title: String,
    logo_texture: Option<egui::TextureHandle>,
    show_fx_sidebar: bool,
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
            prefs: {
                let mut prefs = Preferences::load();
                if !Preferences::config_path().exists() {
                    prefs.interface.theme = Theme::Light;
                }
                prefs
            },
            recent: RecentFiles::load_from_path(&config_dir().join("recent.txt"), 10)
                .unwrap_or_else(|_| RecentFiles::new(10)),
            undo_labels: Vec::new(),
            redo_labels: Vec::new(),
            noise_profile: None,
            freq_selection: None,
            contrast_foreground: None,
            show_envelopes: false,
            pan_envelope_mode: false,
            spectrogram_cache: HashMap::new(),
            macro_text: "# Macro: My Macro\nNormalize:PeakLevel=-1\n".to_string(),
            script_text: "select all\neffect Normalize\n".to_string(),
            nyquist_code: ";; Nyquist Prompt\n(osc 440 1.0)".to_string(),
            nyquist_plugins: scan_nyquist_plugins(),
            plugins: Vec::new(),
            mp3_bitrate: 192,
            flac_level: 5,
            ogg_quality: 3.0,
            autosave_last: std::time::Instant::now(),
            theme_applied: None,
            pref_category: 0,
            tempo_bpm: 120.0,
            shortcut_edit: String::new(),
            show_home: true,
            tool_mode: "Selection",
            time_sig_num: 4,
            time_sig_den: 4,
            snap_division: 0.125,
            play_speed: 1.0,
            collapsed_tracks: std::collections::HashSet::new(),
            pinned_playhead: false,
            db_waveform_scale: false,
            zoom_toggle_prev: None,
            home_search: String::new(),
            overdub: true,
            host_plugins: Vec::new(),
            host_scanned: false,
            last_title: String::new(),
            logo_texture: None,
            show_fx_sidebar: false,
        }
    }
}

fn scan_nyquist_plugins() -> Vec<(NyquistPlugin, PathBuf)> {
    let mut out = Vec::new();
    let mut dirs = vec![config_dir().join("plugins"), PathBuf::from("plugins")];
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share/ruaudacity/plugins"));
    }
    for dir in dirs {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("ny") {
                    if let Ok(source) = std::fs::read_to_string(&path) {
                        if let Ok(plugin) = nyquist::parse_plugin(&source) {
                            out.push((plugin, path));
                        }
                    }
                }
            }
        }
    }
    out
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
        self.show_home = false;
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
        if std::env::var("RUAUDACITY_SPECTROGRAM").is_ok_and(|v| v == "1") {
            if let Some(track) = self.project.tracks.first_mut() {
                track.spectrogram = true;
                track.realtime.push(RealtimeSlot {
                    name: "Reverb".to_string(),
                    params: vec![0.6, 0.3],
                    bypass: false,
                });
            }
            self.selection = Some((44100, 44100 * 3));
            self.freq_selection = Some((300.0, 3000.0));
            self.show_envelopes = true;
        }
        if std::env::var("RUAUDACITY_FX").is_ok_and(|v| v == "1") {
            if let Some(track) = self.project.tracks.first_mut() {
                if track.realtime.is_empty() {
                    track.realtime.push(RealtimeSlot {
                        name: "Reverb".to_string(),
                        params: vec![0.6, 0.3],
                        bypass: false,
                    });
                }
            }
            if self.project.master_realtime.is_empty() {
                self.project.master_realtime.push(RealtimeSlot {
                    name: "Limiter".to_string(),
                    params: vec![-1.0],
                    bypass: false,
                });
            }
        }
        self.status = "Demo project loaded. Press Play.".to_string();
    }

    fn open_path(&mut self, path: &Path) {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext == "aup3" || ext == "aup4" {
            let result = if ext == "aup3" {
                compat::import_aup3_with_report(path)
            } else {
                compat::import_aup4_with_report(path)
            };
            match result {
                Ok((project, report)) => {
                    self.snapshot();
                    self.project = project;
                    self.project_path = None;
                    self.dirty = true;
                    self.selected_track = self.project.tracks.first().map(|t| t.id);
                    self.selection = None;
                    self.playhead_frame = 0.0;
                    self.peak_cache.clear();
                    self.add_recent(path);
                    self.status = format!(
                        "Imported {} project: {} tracks. {report:?}",
                        ext.to_uppercase(),
                        self.project.tracks.len()
                    );
                }
                Err(e) => self.status = format!("{e}"),
            }
        } else if ext == "mid" || ext == "midi" {
            self.import_midi(path);
        } else if ext == "ruaudacity" {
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
                    self.add_recent(path);
                    self.status = format!("Opened project {}", path.display());
                }
                Err(e) => self.status = e,
            }
        } else {
            self.import_audio(path);
        }
    }

    fn import_audio(&mut self, path: &Path) {
        match load_any_audio(path) {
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
                if track.clips.is_empty() && track.frames() > 0 {
                    track.clips.push(ClipData {
                        id: 1,
                        name: name.clone(),
                        start_frames: 0,
                        length_frames: track.frames(),
                    });
                }
                let id = self.project.add_track(track);
                self.add_recent(path);
                self.selected_track = Some(id);
                self.dirty = true;
                self.status = format!("Imported {name}");
            }
            Err(e) => self.status = e,
        }
    }

    fn snapshot(&mut self) {
        self.snapshot_named("Edit");
    }

    fn snapshot_named(&mut self, label: &str) {
        self.undo_stack.push(self.project.clone());
        self.undo_labels.push(label.to_string());
        if self.undo_stack.len() > 60 {
            self.undo_stack.remove(0);
            self.undo_labels.remove(0);
        }
        self.redo_stack.clear();
        self.redo_labels.clear();
    }

    fn add_recent(&mut self, path: &Path) {
        self.recent.add(path.to_path_buf());
        let _ = self.recent.save_to_path(&config_dir().join("recent.txt"));
    }

    fn export_options(&self) -> ExportOptions {
        ExportOptions {
            mp3_bitrate_kbps: self.mp3_bitrate,
            flac_compression_level: self.flac_level,
            ogg_quality: self.ogg_quality,
            wav_bit_depth: self.export_depth,
        }
    }

    fn project_metadata(&self) -> Metadata {
        let m = &self.project.metadata;
        let opt = |v: &str| {
            if v.trim().is_empty() {
                None
            } else {
                Some(v.trim().to_string())
            }
        };
        Metadata {
            title: opt(&m.title),
            artist: opt(&m.artist),
            album: opt(&m.album),
            track_number: m.track_number.trim().parse().ok(),
            year: m.year.trim().parse().ok(),
            genre: opt(&m.genre),
            comments: opt(&m.comments),
        }
    }

    /// Apply one realtime slot (built-in effect or native plug-in) to
    /// a track in place. Bypass and stack power are handled by callers.
    #[allow(clippy::needless_range_loop)]
    fn apply_slot_to_track(track: &mut Track, slot: &RealtimeSlot) {
        if let Some(name) = slot.name.strip_prefix("Plugin: ") {
            static CACHE: std::sync::OnceLock<Vec<ruaudacity_plugin_host::PluginInfo>> =
                std::sync::OnceLock::new();
            let plugins = CACHE.get_or_init(ruaudacity_plugin_host::list_plugins);
            if let Some(plugin) = plugins.iter().find(|pl| pl.name == name) {
                if let Ok(described) = ruaudacity_plugin_host::describe_plugin(plugin) {
                    let params: Vec<(String, f64)> = described
                        .parameters
                        .iter()
                        .zip(slot.params.iter())
                        .map(|(p, v)| (p.name.clone(), *v as f64))
                        .collect();
                    let channels = track.channels.len().clamp(1, 2);
                    let frames = track.frames();
                    let mut interleaved = Vec::with_capacity(frames * channels);
                    for i in 0..frames {
                        for ch in 0..channels {
                            interleaved.push(track.channels[ch].get(i).copied().unwrap_or(0.0));
                        }
                    }
                    if let Ok((out, _latency)) = ruaudacity_plugin_host::process_file_or_buffer(
                        &described,
                        &interleaved,
                        channels as u32,
                        track.sample_rate,
                        &params,
                    ) {
                        for ch in 0..channels {
                            track.channels[ch] = out
                                .iter()
                                .skip(ch)
                                .step_by(channels)
                                .take(frames)
                                .copied()
                                .collect();
                        }
                    }
                }
            }
        } else if let Some(effect) = effect_from_slot(slot) {
            let frames = track.frames();
            apply_effect(track, (0, frames), effect);
        }
    }

    /// Project with each track's realtime stack rendered in, honoring
    /// per-slot bypass and the per-track power toggle.
    fn rendered_project(&self) -> Project {
        let mut project = self.project.clone();
        for track in &mut project.tracks {
            if !track.realtime_enabled {
                continue;
            }
            for slot in track.realtime.clone() {
                if !slot.bypass {
                    Self::apply_slot_to_track(track, &slot);
                }
            }
        }
        project
    }

    /// Mixdown with track stacks rendered and the master stack applied
    /// to the stereo mix itself, honoring bypass and master power.
    /// Playback and every mix export go through here so what is heard
    /// is what is exported.
    fn mix_rendered(&self, range: (usize, usize)) -> Vec<f32> {
        let project = self.rendered_project();
        let mix = mixdown(&project, range);
        if !self.project.master_enabled || self.project.master_realtime.is_empty() {
            return mix;
        }
        let channels = deinterleave(&mix);
        let mut master = Track::new(0, "Master", channels, self.project.sample_rate);
        for slot in self.project.master_realtime.clone() {
            if !slot.bypass {
                Self::apply_slot_to_track(&mut master, &slot);
            }
        }
        let frames = master.frames();
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            out.push(master.channels[0][i]);
            out.push(
                master
                    .channels
                    .get(1)
                    .map(|c| c[i])
                    .unwrap_or(master.channels[0][i]),
            );
        }
        out
    }

    fn import_midi(&mut self, path: &Path) {
        match midi::parse_midi_file(path) {
            Ok(note_tracks) => {
                self.snapshot_named("Import MIDI");
                let sr = self.project.sample_rate;
                let mut first = None;
                for note_track in note_tracks {
                    let channels = midi::render_notes(&note_track, sr);
                    let mut track = Track::new(0, note_track.name.clone(), channels, sr);
                    track.kind = TrackKind::Note;
                    track.notes = note_track
                        .notes
                        .iter()
                        .map(|n| NoteData {
                            start_sec: n.start_sec,
                            dur_sec: n.dur_sec,
                            pitch: n.pitch,
                            velocity: n.velocity,
                            channel: n.channel,
                        })
                        .collect();
                    let id = self.project.add_track(track);
                    if first.is_none() {
                        first = Some(id);
                    }
                }
                self.selected_track = first;
                self.dirty = true;
                self.add_recent(path);
                self.status = format!("Imported MIDI {}", path.display());
            }
            Err(e) => self.status = e,
        }
    }

    fn snap_frame(&self, frame: usize) -> usize {
        if !self.prefs.snap_enabled {
            return frame;
        }
        // Beat-grid snap from the bottom toolbar: tempo, time signature
        // note value and Snap division (1/8 = half a quarter-note beat).
        if self.tempo_bpm > 0.0 && self.snap_division > 0.0 {
            let beat_frames = self.project.sample_rate as f64 * 60.0 / self.tempo_bpm;
            let grid = beat_frames * 4.0 * self.snap_division;
            if grid >= 1.0 {
                let snapped = (frame as f64 / grid).round() * grid;
                let threshold = (self.project.sample_rate as f32 / self.px_per_sec * 8.0) as f64;
                if (snapped - frame as f64).abs() <= threshold.max(grid / 2.0) {
                    return snapped.max(0.0) as usize;
                }
            }
        }
        let threshold = (self.project.sample_rate as f32 / self.px_per_sec * 8.0) as usize;
        let mut candidates: Vec<usize> = Vec::new();
        for marker in &self.project.markers {
            candidates.push((marker.time_sec * self.project.sample_rate as f64) as usize);
        }
        for track in &self.project.tracks {
            candidates.push(track.offset_frames);
            candidates.push(track.end_frame());
            for clip in &track.clips {
                candidates.push(track.offset_frames + clip.start_frames);
                candidates.push(track.offset_frames + clip.start_frames + clip.length_frames);
            }
        }
        if let Some(best) = candidates
            .into_iter()
            .filter(|c| c.abs_diff(frame) <= threshold)
            .min_by_key(|c| c.abs_diff(frame))
        {
            return best;
        }
        // Zero crossing on the selected track.
        if let Some(track) = self.selected_track.and_then(|id| self.project.track(id)) {
            if let Some(ch) = track.channels.first() {
                let local = frame.saturating_sub(track.offset_frames);
                let lo = local.saturating_sub(threshold).min(ch.len());
                let hi = (local + threshold).min(ch.len().saturating_sub(1));
                let mut best: Option<usize> = None;
                for i in lo..hi {
                    if (ch[i] == 0.0 || ch[i].signum() != ch[i + 1].signum())
                        && best.is_none_or(|b| i.abs_diff(local) < b.abs_diff(local))
                    {
                        best = Some(i);
                    }
                }
                if let Some(i) = best {
                    return track.offset_frames + i;
                }
            }
        }
        frame
    }

    fn undo(&mut self) {
        if let Some(previous) = self.undo_stack.pop() {
            let label = self.undo_labels.pop().unwrap_or_else(|| "Edit".to_string());
            self.redo_labels.push(label);
            self.redo_stack.push(self.project.clone());
            self.project = previous;
            self.peak_cache.clear();
            self.dirty = true;
            self.status = "Undo".to_string();
        }
    }

    fn redo(&mut self) {
        if let Some(next) = self.redo_stack.pop() {
            let label = self.redo_labels.pop().unwrap_or_else(|| "Edit".to_string());
            self.undo_labels.push(label);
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
        let buffer = self.mix_rendered((0, 0));
        let start = match self.selection_range() {
            Some((start, _)) => start,
            None => self.playhead_frame as usize,
        };
        let loop_range = if self.loop_enabled {
            self.selection_range()
        } else {
            None
        };
        match self.engine.play_with_speed(
            buffer,
            self.project.sample_rate,
            start,
            loop_range,
            self.play_speed as f64,
        ) {
            Ok(()) => self.status = "Playing.".to_string(),
            Err(e) => self.status = e,
        }
    }

    fn stop(&mut self) {
        self.engine.stop();
        self.status = "Stopped.".to_string();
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
    fn split_clip_at_playhead(&mut self) {
        let Some(id) = self.selected_track else {
            return;
        };
        let Some(track) = self.project.track(id).cloned() else {
            return;
        };
        let at = (self.playhead_frame as usize).saturating_sub(track.offset_frames);
        if at == 0 || at >= track.frames() {
            self.status = "Move the playhead inside the track to split the clip".to_string();
            return;
        }
        self.snapshot_named("Split Clip");
        if let Some(track) = self.project.track_mut(id) {
            if track.clips.is_empty() {
                track.clips.push(ClipData {
                    id: 1,
                    name: track.name.clone(),
                    start_frames: 0,
                    length_frames: track.frames(),
                });
            }
            let mut new_clips = Vec::new();
            let mut next_id = track.clips.iter().map(|c| c.id).max().unwrap_or(0) + 1;
            for clip in track.clips.drain(..) {
                let end = clip.start_frames + clip.length_frames;
                if at > clip.start_frames && at < end {
                    new_clips.push(ClipData {
                        length_frames: at - clip.start_frames,
                        ..clip.clone()
                    });
                    new_clips.push(ClipData {
                        id: next_id,
                        name: format!("{} (2)", clip.name),
                        start_frames: at,
                        length_frames: end - at,
                    });
                    next_id += 1;
                } else {
                    new_clips.push(clip);
                }
            }
            track.clips = new_clips;
        }
        self.dirty = true;
        self.status = "Split clip at playhead".to_string();
    }

    fn trim_clip_to_playhead(&mut self, trim_start: bool) {
        let Some(id) = self.selected_track else {
            return;
        };
        let Some(track) = self.project.track(id).cloned() else {
            return;
        };
        let at = (self.playhead_frame as usize).saturating_sub(track.offset_frames);
        self.snapshot_named("Trim Clip");
        if let Some(track) = self.project.track_mut(id) {
            if trim_start {
                let cut = at.min(track.frames());
                for ch in &mut track.channels {
                    ch.drain(..cut);
                }
                track.offset_frames += cut;
                for clip in &mut track.clips {
                    clip.start_frames = clip.start_frames.saturating_sub(cut);
                    clip.length_frames = clip.length_frames.saturating_sub(cut);
                }
            } else {
                let keep = at.min(track.frames());
                for ch in &mut track.channels {
                    ch.truncate(keep);
                }
                for clip in &mut track.clips {
                    if clip.start_frames < keep {
                        clip.length_frames = clip.length_frames.min(keep - clip.start_frames);
                    } else {
                        clip.length_frames = 0;
                    }
                }
            }
            track.clips.retain(|c| c.length_frames > 0);
        }
        self.bump(id);
        self.status = "Trimmed clip".to_string();
    }

    fn recover_autosave(&mut self) {
        let path = config_dir().join("autosave.ruaudacity");
        match load_project(&path) {
            Ok(project) => {
                self.snapshot_named("Recover Autosave");
                self.project = project;
                self.selected_track = self.project.tracks.first().map(|t| t.id);
                self.peak_cache.clear();
                self.dirty = true;
                self.status = "Recovered autosave project".to_string();
            }
            Err(e) => self.status = format!("No autosave to recover: {e}"),
        }
    }

    fn run_nyquist_plugin(&mut self, name: &str) {
        let Some((plugin, _)) = self
            .nyquist_plugins
            .iter()
            .find(|(p, _)| p.name == name)
            .cloned()
        else {
            self.status = format!("Nyquist plug-in {name} not found");
            return;
        };
        let sr = self.project.sample_rate;
        let input = if plugin.plugin_type == PluginType::Process {
            self.selected_track
                .and_then(|id| self.project.track(id))
                .map(|track| {
                    let range = self.local_range(track);
                    Sound {
                        channels: track
                            .channels
                            .iter()
                            .map(|ch| ch[range.0..range.1].to_vec())
                            .collect(),
                        sample_rate: sr,
                    }
                })
        } else {
            None
        };
        let selection = self
            .selection_range()
            .map(|(a, b)| (a as f64 / sr as f64, b as f64 / sr as f64));
        match nyquist::run_plugin(&plugin, &[], input, selection, sr) {
            Ok(NyquistResult::Sound(sound)) => {
                self.snapshot_named(&format!("Nyquist {}", plugin.name));
                if plugin.plugin_type == PluginType::Process {
                    if let Some(id) = self.selected_track {
                        let range = self
                            .project
                            .track(id)
                            .map(|t| self.local_range(t))
                            .unwrap_or((0, 0));
                        if let Some(track) = self.project.track_mut(id) {
                            for (i, ch) in track.channels.iter_mut().enumerate() {
                                if let Some(src) =
                                    sound.channels.get(i).or_else(|| sound.channels.first())
                                {
                                    let n = src.len().min(range.1 - range.0);
                                    ch[range.0..range.0 + n].copy_from_slice(&src[..n]);
                                }
                            }
                        }
                        self.bump(id);
                    }
                } else {
                    let track = Track::new(0, plugin.name.clone(), sound.channels, sr);
                    let id = self.project.add_track(track);
                    self.selected_track = Some(id);
                    self.dirty = true;
                }
                self.status = format!("Ran Nyquist plug-in {}", plugin.name);
            }
            Ok(NyquistResult::Text(text)) => {
                self.dialog = Some(Dialog::Info(plugin.name.clone(), text));
            }
            Ok(other) => self.status = format!("Nyquist {} result: {other:?}", plugin.name),
            Err(e) => self.status = format!("Nyquist {} failed: {e}", plugin.name),
        }
    }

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
        if self.apply_new_effect(dialog) {
            return;
        }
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

    fn apply_new_effect(&mut self, dialog: &EffectDialog) -> bool {
        let kind = dialog.kind;
        if !matches!(
            kind,
            "Noise Reduction"
                | "Graphic EQ"
                | "Filter Curve EQ"
                | "Repair"
                | "Studio Fade Out"
                | "Adjustable Fade"
                | "Crossfade Clips"
                | "Crossfade Tracks"
                | "Delay"
                | "Legacy Compressor"
                | "Multiband Compressor"
                | "Lookahead Limiter"
                | "Spectral Delete"
                | "Spectral Filter"
                | "Loudness Normalization"
        ) {
            return false;
        }
        let ids = self.target_track_ids();
        if ids.is_empty() {
            self.status = "No track to process".to_string();
            return true;
        }
        if kind == "Noise Reduction" && self.noise_profile.is_none() {
            self.status = "Get Noise Profile first: select noise only, open Noise Reduction, click Get Noise Profile".to_string();
            return true;
        }
        if kind == "Crossfade Tracks" && self.project.tracks.len() < 2 {
            self.status = "Crossfade Tracks needs two tracks".to_string();
            return true;
        }
        self.snapshot_named(kind);
        let sr = self.project.sample_rate;
        if kind == "Crossfade Tracks" {
            let range = self
                .selection_range()
                .unwrap_or((0, self.project.total_frames()));
            let mut tracks: Vec<Vec<Vec<f32>>> = self
                .project
                .tracks
                .iter()
                .take(2)
                .map(|t| t.channels.clone())
                .collect();
            if tracks.len() == 2 {
                let (first, rest) = tracks.split_at_mut(1);
                effects2::crossfade_tracks(&mut first[0], &mut rest[0], range.0, range.1);
                for (track, channels) in self.project.tracks.iter_mut().take(2).zip(tracks) {
                    track.channels = channels;
                }
            }
            self.peak_cache.clear();
            self.dirty = true;
            self.status = "Applied Crossfade Tracks".to_string();
            return true;
        }
        for id in ids {
            let range = {
                let Some(track) = self.project.track(id) else {
                    continue;
                };
                self.local_range(track)
            };
            if let Some(track) = self.project.track_mut(id) {
                let mut segment: Vec<Vec<f32>> = track
                    .channels
                    .iter()
                    .map(|ch| ch[range.0..range.1].to_vec())
                    .collect();
                match kind {
                    "Noise Reduction" => {
                        if let Some(profile) = &self.noise_profile {
                            spectral::noise_reduction(
                                &mut segment,
                                sr,
                                profile,
                                NoiseReductionParams {
                                    reduction_db: dialog.a,
                                    sensitivity_db: dialog.b,
                                    freq_smoothing_bands: dialog.c.max(0.0) as usize,
                                    fft_size: 2048,
                                },
                            );
                        }
                    }
                    "Graphic EQ" => effects2::graphic_eq(&mut segment, sr, &dialog.gains),
                    "Filter Curve EQ" => {
                        if dialog.points.is_empty() {
                            // Fall back to the 3-band EQ handled by the old path.
                            let effect = Effect::Eq3Band {
                                low_db: dialog.a,
                                mid_db: dialog.b,
                                high_db: dialog.c,
                            };
                            apply_effect(track, range, effect);
                            self.bump(id);
                            continue;
                        }
                        effects2::filter_curve_eq(&mut segment, sr, &dialog.points);
                    }
                    "Repair" => {
                        let n = segment.first().map(|c| c.len()).unwrap_or(0);
                        effects2::repair(&mut segment, n / 4, (3 * n / 4).max(n / 4));
                    }
                    "Studio Fade Out" => {
                        let n = segment.first().map(|c| c.len()).unwrap_or(0);
                        effects2::studio_fade_out(&mut segment, 0, n);
                    }
                    "Adjustable Fade" => {
                        let n = segment.first().map(|c| c.len()).unwrap_or(0);
                        let direction = if dialog.b >= 0.5 {
                            FadeDirection::Out
                        } else {
                            FadeDirection::In
                        };
                        effects2::adjustable_fade(&mut segment, 0, n, direction, dialog.a.max(0.1));
                    }
                    "Crossfade Clips" => {
                        let n = segment.first().map(|c| c.len()).unwrap_or(0);
                        let fade = ((dialog.a.max(0.01) * sr as f32) as usize).min(n / 2);
                        if n > fade && fade > 0 {
                            let a: Vec<Vec<f32>> =
                                segment.iter().map(|ch| ch[..n - fade].to_vec()).collect();
                            let b: Vec<Vec<f32>> =
                                segment.iter().map(|ch| ch[fade..].to_vec()).collect();
                            segment = effects2::crossfade_clips(&a, &b, fade);
                        }
                    }
                    "Delay" => effects2::delay_effect(
                        &mut segment,
                        sr,
                        effects2::DelayParams {
                            delay_time_sec: dialog.a,
                            feedback: dialog.b,
                            mix: dialog.c,
                            pitch_change_semitones: 0.0,
                            max_repeats: 64,
                        },
                    ),
                    "Legacy Compressor" => effects2::legacy_compressor(
                        &mut segment,
                        sr,
                        effects2::LegacyCompressorParams {
                            threshold_db: dialog.a,
                            noise_floor_db: -40.0,
                            ratio: dialog.b,
                            attack_ms: 10.0,
                            release_ms: 100.0,
                            makeup_db: dialog.c,
                        },
                    ),
                    "Multiband Compressor" => effects2::multiband_compressor(
                        &mut segment,
                        sr,
                        200.0,
                        4000.0,
                        [CompressorParams {
                            threshold_db: dialog.a,
                            ratio: dialog.b,
                            ..Default::default()
                        }; 3],
                    ),
                    "Lookahead Limiter" => {
                        effects2::lookahead_limiter(&mut segment, sr, dialog.a, 5.0, 100.0)
                    }
                    "Spectral Delete" | "Spectral Filter" => {
                        let (low, high) = self
                            .freq_selection
                            .unwrap_or((dialog.a.min(dialog.b), dialog.a.max(dialog.b)));
                        let n = segment.first().map(|c| c.len()).unwrap_or(0);
                        if kind == "Spectral Delete" {
                            spectral::spectral_delete(&mut segment, sr, 0, n, low, high, 2048);
                        } else {
                            spectral::spectral_filter(
                                &mut segment,
                                sr,
                                0,
                                n,
                                low,
                                high,
                                dialog.c,
                                2048,
                            );
                        }
                    }
                    "Loudness Normalization" => {
                        spectral::loudness_normalize_lufs(&mut segment, sr, dialog.a, -1.0);
                    }
                    _ => {}
                }
                // Write segment back, resizing the track if length changed.
                let new_len = segment.first().map(|c| c.len()).unwrap_or(0);
                for (i, ch) in track.channels.iter_mut().enumerate() {
                    let src = segment
                        .get(i)
                        .or_else(|| segment.first())
                        .cloned()
                        .unwrap_or_default();
                    let tail: Vec<f32> = ch[range.1.min(ch.len())..].to_vec();
                    ch.truncate(range.0);
                    ch.extend_from_slice(&src);
                    ch.extend_from_slice(&tail);
                }
                let _ = new_len;
            }
            self.bump(id);
        }
        self.status = format!("Applied {kind}");
        true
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
            "Pluck" => effects2::pluck(sr, dialog.freq, dialog.duration, dialog.amplitude),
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
                self.add_recent(path);
                self.status = format!("Saved project {}", path.display());
            }
            Err(e) => self.status = e,
        }
    }

    fn import_raw(&mut self, path: &Path) {
        match std::fs::read(path) {
            Ok(bytes) => {
                let frames = bytes.len() / 4;
                let mut left = Vec::with_capacity(frames);
                let mut right = Vec::with_capacity(frames);
                for i in 0..frames {
                    let l = i16::from_le_bytes([bytes[i * 4], bytes[i * 4 + 1]]) as f32 / 32768.0;
                    let r =
                        i16::from_le_bytes([bytes[i * 4 + 2], bytes[i * 4 + 3]]) as f32 / 32768.0;
                    left.push(l);
                    right.push(r);
                }
                self.snapshot();
                let name = path
                    .file_stem()
                    .and_then(|n| n.to_str())
                    .unwrap_or("Raw")
                    .to_string();
                let mut track =
                    Track::new(0, name.clone(), vec![left, right], self.project.sample_rate);
                track.clips.push(ClipData {
                    id: 1,
                    name,
                    start_frames: 0,
                    length_frames: frames,
                });
                let id = self.project.add_track(track);
                self.selected_track = Some(id);
                self.show_home = false;
                self.dirty = true;
                self.status = format!(
                    "Imported raw 16-bit LE stereo, {frames} frames at {} Hz",
                    self.project.sample_rate
                );
            }
            Err(e) => self.status = format!("Import raw failed: {e}"),
        }
    }

    fn export_selection_to(&mut self, path: &Path) {
        let Some(range) = self.selection_range() else {
            self.status = "Select a range first, then Export Selection".to_string();
            return;
        };
        let mix = self.mix_rendered(range);
        let channels = deinterleave(&mix);
        match encode::export_audio(
            path,
            &channels,
            self.project.sample_rate,
            &self.project_metadata(),
            &self.export_options(),
        ) {
            Ok(()) => {
                self.add_recent(path);
                self.status = format!("Exported selection to {}", path.display());
            }
            Err(e) => self.status = e,
        }
    }

    #[allow(clippy::needless_range_loop)]
    fn apply_plugin_dialog(&mut self, dialog: &PluginEffectDialog) {
        let Some(id) = self
            .selected_track
            .or_else(|| self.project.tracks.first().map(|t| t.id))
        else {
            self.status = "No track to process".to_string();
            return;
        };
        let Some(track) = self.project.track(id).cloned() else {
            return;
        };
        let range = self.local_range(&track);
        let channels = track.channels.len().clamp(1, 2);
        let frames = range.1.saturating_sub(range.0);
        if frames == 0 {
            self.status = "Select audio first".to_string();
            return;
        }
        let mut interleaved = Vec::with_capacity(frames * channels);
        for i in range.0..range.1 {
            for ch in 0..channels {
                interleaved.push(track.channels[ch].get(i).copied().unwrap_or(0.0));
            }
        }
        let params: Vec<(String, f64)> = dialog
            .plugin
            .parameters
            .iter()
            .zip(dialog.values.iter())
            .map(|(p, v)| (p.name.clone(), *v))
            .collect();
        match ruaudacity_plugin_host::process_file_or_buffer(
            &dialog.plugin,
            &interleaved,
            channels as u32,
            track.sample_rate,
            &params,
        ) {
            Ok((out, latency)) => {
                self.snapshot_named("Native Plug-in");
                let out_frames = out.len() / channels;
                if let Some(track) = self.project.track_mut(id) {
                    for ch in 0..channels {
                        let rendered: Vec<f32> =
                            out.iter().skip(ch).step_by(channels).copied().collect();
                        track.channels[ch].splice(range.0..range.1, rendered);
                    }
                    for clip in &mut track.clips {
                        if clip.start_frames >= range.1 {
                            clip.start_frames = (clip.start_frames as i64 + out_frames as i64
                                - frames as i64)
                                .max(0) as usize;
                        }
                    }
                }
                self.bump(id);
                self.dirty = true;
                self.status = format!(
                    "Processed with [{}] {} (latency {latency} samples compensated, tail kept)",
                    dialog.plugin.format.label(),
                    dialog.plugin.name
                );
            }
            Err(e) => self.status = format!("Plug-in processing failed: {e}"),
        }
    }

    fn export_mix_to(&mut self, path: &Path) {
        let range = self.selection_range().unwrap_or((0, 0));
        let mix = self.mix_rendered(range);
        let channels = deinterleave(&mix);
        match encode::export_audio(
            path,
            &channels,
            self.project.sample_rate,
            &self.project_metadata(),
            &self.export_options(),
        ) {
            Ok(()) => {
                self.add_recent(path);
                self.status = format!("Exported mixdown to {}", path.display());
            }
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
        match encode::export_audio(
            path,
            &channels,
            track.sample_rate,
            &self.project_metadata(),
            &self.export_options(),
        ) {
            Ok(()) => {
                self.add_recent(path);
                self.status = format!("Exported track {} to {}", track.name, path.display());
            }
            Err(e) => self.status = e,
        }
    }

    fn export_multiple_to(&mut self, prefix_path: &Path) {
        let rendered = self.rendered_project();
        let dir = prefix_path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        let prefix = prefix_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("track-")
            .to_string();
        let mut count = 0;
        let mut errors = Vec::new();
        for track in &rendered.tracks {
            if track.kind == TrackKind::Time {
                continue;
            }
            let safe: String = track
                .name
                .chars()
                .map(|c| {
                    if c.is_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let path = dir.join(format!("{prefix}{safe}.wav"));
            match encode::export_audio(
                &path,
                &track.channels,
                track.sample_rate,
                &self.project_metadata(),
                &self.export_options(),
            ) {
                Ok(()) => count += 1,
                Err(e) => errors.push(e),
            }
        }
        // Also split by labels when present.
        if self.project.markers.len() >= 2 {
            let mix = self.mix_rendered((0, 0));
            let channels = deinterleave(&mix);
            let sr = self.project.sample_rate as f64;
            for pair in self.project.markers.windows(2) {
                let start = (pair[0].time_sec * sr) as usize;
                let end = ((pair[1].time_sec * sr) as usize).min(channels[0].len());
                if end > start {
                    let slice: Vec<Vec<f32>> =
                        channels.iter().map(|ch| ch[start..end].to_vec()).collect();
                    let safe: String = pair[0]
                        .label
                        .chars()
                        .map(|c| if c.is_alphanumeric() { c } else { '_' })
                        .collect();
                    let path = dir.join(format!("{prefix}label-{safe}.wav"));
                    if encode::export_audio(
                        &path,
                        &slice,
                        self.project.sample_rate,
                        &self.project_metadata(),
                        &self.export_options(),
                    )
                    .is_ok()
                    {
                        count += 1;
                    }
                }
            }
        }
        self.status = if errors.is_empty() {
            format!(
                "Export Multiple wrote {count} files with prefix {}",
                prefix_path.display()
            )
        } else {
            format!(
                "Export Multiple wrote {count} files, errors: {}",
                errors.join("; ")
            )
        };
    }

    fn export_sample_data_to(&mut self, path: &Path) {
        let Some(id) = self
            .selected_track
            .or_else(|| self.project.tracks.first().map(|t| t.id))
        else {
            self.status = "No track for Sample Data Export".to_string();
            return;
        };
        let Some(track) = self.project.track(id).cloned() else {
            return;
        };
        let range = self.local_range(&track);
        match compat::export_sample_data(&track.channels, track.sample_rate, range, path) {
            Ok(()) => self.status = format!("Wrote sample data to {}", path.display()),
            Err(e) => self.status = format!("{e}"),
        }
    }

    fn export_midi_to(&mut self, path: &Path) {
        let note_tracks: Vec<midi::NoteTrack> = self
            .project
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Note)
            .map(|t| {
                let mut nt = midi::NoteTrack::new(t.name.clone());
                nt.notes = t
                    .notes
                    .iter()
                    .map(|n| midi::Note {
                        start_sec: n.start_sec,
                        dur_sec: n.dur_sec,
                        pitch: n.pitch,
                        velocity: n.velocity,
                        channel: n.channel,
                    })
                    .collect();
                nt
            })
            .collect();
        if note_tracks.is_empty() {
            self.status = "No note tracks to export as MIDI. Import a .mid file first.".to_string();
            return;
        }
        match midi::write_midi_file(path, &note_tracks) {
            Ok(()) => {
                self.add_recent(path);
                self.status = format!("Exported MIDI to {}", path.display());
            }
            Err(e) => self.status = e,
        }
    }

    fn open_file_dialog(&mut self, mode: FileMode) {
        let dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let filename = match mode {
            FileMode::SaveProject => format!("{}.ruaudacity", self.project.name),
            FileMode::ExportMix => format!("{}.wav", self.project.name),
            FileMode::ExportTrack => "track.wav".to_string(),
            FileMode::ExportMultiple => format!("{}-", self.project.name),
            FileMode::SampleData => "sample-data.txt".to_string(),
            FileMode::SaveMidi => format!("{}.mid", self.project.name),
            FileMode::MacroSave => "macro.txt".to_string(),
            FileMode::ImportRaw => String::new(),
            FileMode::ExportSelection => "selection.wav".to_string(),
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
            "Noise Reduction" => (12.0, 6.0, 3.0),
            "Adjustable Fade" => (1.0, 1.0, 0.0),
            "Crossfade Clips" => (1.0, 0.0, 0.0),
            "Delay" => (0.5, 0.5, 1.0),
            "Legacy Compressor" => (-18.0, 4.0, 0.0),
            "Multiband Compressor" => (-18.0, 4.0, 0.0),
            "Lookahead Limiter" => (-1.0, 0.0, 0.0),
            "Spectral Delete" => (1000.0, 4000.0, 0.0),
            "Spectral Filter" => (1000.0, 4000.0, -12.0),
            _ => (0.0, 0.0, 0.0),
        };
        Dialog::Effect(EffectDialog {
            kind,
            a,
            b,
            c,
            gains: [0.0; 10],
            points: vec![
                (20.0, 0.0),
                (100.0, 0.0),
                (1000.0, 0.0),
                (8000.0, 0.0),
                (16000.0, 0.0),
            ],
        })
    }
}

fn effect_from_slot(slot: &RealtimeSlot) -> Option<Effect> {
    let p = |i: usize, default: f32| slot.params.get(i).copied().unwrap_or(default);
    Some(match slot.name.as_str() {
        "Amplify" => Effect::Amplify { db: p(0, 0.0) },
        "Normalize" => Effect::Normalize {
            target_db: p(0, -1.0),
        },
        "Compressor" => Effect::Compressor(CompressorParams {
            threshold_db: p(0, -18.0),
            ratio: p(1, 4.0),
            makeup_db: p(2, 0.0),
            ..Default::default()
        }),
        "Limiter" => Effect::Limiter {
            ceiling_db: p(0, -1.0),
        },
        "Noise Gate" => Effect::NoiseGate {
            threshold_db: p(0, -40.0),
        },
        "Echo" => Effect::Echo {
            delay_ms: p(0, 250.0),
            feedback: p(1, 0.4),
            mix: p(2, 0.3),
        },
        "Reverb" => Effect::Reverb {
            room_size: p(0, 0.6),
            mix: p(1, 0.3),
        },
        "Bass and Treble" => Effect::BassAndTreble {
            bass_db: p(0, 0.0),
            treble_db: p(1, 0.0),
        },
        "High-Pass Filter" => Effect::HighPass { freq: p(0, 100.0) },
        "Low-Pass Filter" => Effect::LowPass { freq: p(0, 8000.0) },
        "Distortion" => Effect::Distortion {
            drive_db: p(0, 12.0),
            mix: p(1, 0.7),
        },
        "Tremolo" => Effect::Tremolo {
            rate_hz: p(0, 5.0),
            depth: p(1, 0.5),
        },
        "Invert" => Effect::Invert,
        "Remove DC Offset" => Effect::RemoveDcOffset,
        _ => return None,
    })
}

const REALTIME_EFFECTS: &[(&str, &[f32])] = &[
    ("Amplify", &[0.0]),
    ("Normalize", &[-1.0]),
    ("Compressor", &[-18.0, 4.0, 0.0]),
    ("Limiter", &[-1.0]),
    ("Noise Gate", &[-40.0]),
    ("Echo", &[250.0, 0.4, 0.3]),
    ("Reverb", &[0.6, 0.3]),
    ("Bass and Treble", &[0.0, 0.0]),
    ("High-Pass Filter", &[100.0]),
    ("Low-Pass Filter", &[8000.0]),
    ("Distortion", &[12.0, 0.7]),
    ("Tremolo", &[5.0, 0.5]),
    ("Invert", &[]),
    ("Remove DC Offset", &[]),
];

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
        if self.theme_applied != Some(self.prefs.interface.theme) {
            let visuals = match self.prefs.interface.theme {
                Theme::Light => light_visuals(),
                Theme::Dark => egui::Visuals::dark(),
                Theme::HighContrast => {
                    let mut v = egui::Visuals::dark();
                    v.panel_fill = egui::Color32::BLACK;
                    v.window_fill = egui::Color32::BLACK;
                    v.override_text_color = Some(egui::Color32::WHITE);
                    v.widgets.inactive.bg_fill = egui::Color32::from_rgb(40, 40, 40);
                    v.widgets.hovered.bg_fill = egui::Color32::from_rgb(255, 255, 0);
                    v.selection.bg_fill = egui::Color32::from_rgb(0, 120, 255);
                    v
                }
            };
            ctx.set_visuals(visuals);
            apply_ui_style(ctx);
            self.theme_applied = Some(self.prefs.interface.theme);
            if config_dir().join("autosave.ruaudacity").exists() && self.project.tracks.is_empty() {
                self.status =
                    "Autosave found. Use Tools > Recover Autosave to restore it.".to_string();
            }
        }
        if self.prefs.autosave_minutes > 0
            && self.dirty
            && self.autosave_last.elapsed().as_secs() >= self.prefs.autosave_minutes as u64 * 60
        {
            let dir = config_dir();
            let _ = std::fs::create_dir_all(&dir);
            if save_project(&self.project, &dir.join("autosave.ruaudacity")).is_ok() {
                self.status = "Autosaved".to_string();
            }
            self.autosave_last = std::time::Instant::now();
        }
        self.handle_shortcuts(ctx);
        // Repaint on demand only. egui already repaints on input, so an
        // idle editor must schedule nothing; timed repaints exist solely
        // for transport progress, meter decay, and the autosave deadline.
        // Unconditional request_repaint here previously kept the whole
        // interface redrawing at full rate and burned about half a CPU
        // core while idle (see docs/BENCHMARKS.md).
        const TRANSPORT_FRAME: std::time::Duration = std::time::Duration::from_millis(33);
        if self.engine.is_playing() {
            self.playhead_frame = self.engine.position_frames();
            ctx.request_repaint_after(TRANSPORT_FRAME);
        }
        if self.engine.take_finished() {
            self.status = "Playback finished".to_string();
        }
        if self.engine.is_recording() {
            ctx.request_repaint_after(TRANSPORT_FRAME);
        }
        let (level_l, level_r) = if self.engine.is_recording() {
            let level = self.engine.recording_level();
            (level, level)
        } else {
            self.engine.levels()
        };
        self.meter_l = (self.meter_l * 0.85).max(level_l);
        self.meter_r = (self.meter_r * 0.85).max(level_r);
        if (self.meter_l > 0.001 || self.meter_r > 0.001)
            && !self.engine.is_playing()
            && !self.engine.is_recording()
        {
            // Meter fall-off after transport stops: animate the decay,
            // then snap to zero so the interface can go fully idle.
            ctx.request_repaint_after(TRANSPORT_FRAME);
            if self.meter_l <= 0.002 && self.meter_r <= 0.002 {
                self.meter_l = 0.0;
                self.meter_r = 0.0;
            }
        }
        if self.prefs.autosave_minutes > 0 && self.dirty {
            let interval = std::time::Duration::from_secs(self.prefs.autosave_minutes as u64 * 60);
            if let Some(remaining) = interval.checked_sub(self.autosave_last.elapsed()) {
                ctx.request_repaint_after(remaining.max(std::time::Duration::from_secs(1)));
            }
        }

        // Only touch the window title when it actually changes. Sending a
        // title command every frame generates window-system events that
        // schedule yet another frame, a self-sustaining repaint loop.
        let title = format!(
            "ruAudacity - {}{}",
            self.project.name,
            if self.dirty { " *" } else { "" }
        );
        if title != self.last_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.last_title = title;
        }

        self.menu_bar(ctx);
        if self.show_home {
            // The Home/Project tab row belongs to the Home screen only;
            // the editor matches the classic reference layout, with no
            // tab row and no right-side text buttons. Home stays
            // reachable through File > Home Screen.
            self.home_project_tabs(ctx);
            self.home_screen(ctx);
        } else {
            self.toolbar(ctx);
            self.bottom_bar(ctx);
            if self.show_fx_sidebar {
                self.realtime_sidebar(ctx);
            }
            self.timeline(ctx);
        }
        self.show_dialog(ctx);
    }
}

impl RuAudacityApp {
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        // Custom bindings from Preferences > Shortcuts, e.g. Play=F5.
        let custom: Vec<(String, String)> = self
            .prefs
            .shortcuts
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (action, binding) in custom {
            let parts: Vec<&str> = binding.split('+').map(|p| p.trim()).collect();
            let Some(key_name) = parts.last() else {
                continue;
            };
            let key = match key_name.to_ascii_uppercase().as_str() {
                "F1" => egui::Key::F1,
                "F2" => egui::Key::F2,
                "F3" => egui::Key::F3,
                "F4" => egui::Key::F4,
                "F5" => egui::Key::F5,
                "F6" => egui::Key::F6,
                "F7" => egui::Key::F7,
                "F8" => egui::Key::F8,
                "F9" => egui::Key::F9,
                "SPACE" => egui::Key::Space,
                "R" => egui::Key::R,
                "P" => egui::Key::P,
                _ => continue,
            };
            let need_ctrl = parts.iter().any(|p| p.eq_ignore_ascii_case("ctrl"));
            let pressed = ctx.input(|i| i.key_pressed(key) && (!need_ctrl || i.modifiers.ctrl));
            if pressed {
                match action.as_str() {
                    "Play" => self.play(),
                    "Record" => self.toggle_record(),
                    "Undo" => self.undo(),
                    "Redo" => self.redo(),
                    "Cut" => self.do_cut(),
                    "Copy" => self.do_copy(),
                    "Paste" => self.do_paste(),
                    "Delete" => self.do_delete(),
                    "SelectAll" => self.selection = Some((0, self.project.total_frames())),
                    "Save" => self.open_file_dialog(FileMode::SaveProject),
                    "Open" => self.open_file_dialog(FileMode::OpenAudio),
                    "Export" => self.open_file_dialog(FileMode::ExportMix),
                    _ => {}
                }
            }
        }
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
                    if ui.selectable_label(false, "New").clicked() {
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
                    if ui.selectable_label(false, "Home Screen").clicked() {
                        self.show_home = true;
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.selectable_label(false, "Open Audio...").clicked() {
                        self.open_file_dialog(FileMode::OpenAudio);
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Open Project...").clicked() {
                        self.open_file_dialog(FileMode::OpenProject);
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Load Demo Project").clicked() {
                        self.load_demo();
                        ui.close_menu();
                    }
                    ui.menu_button("Recent Files", |ui| {
                        let recent: Vec<PathBuf> = self.recent.list().to_vec();
                        if recent.is_empty() {
                            ui.label("No recent files");
                        }
                        for path in recent {
                            if ui.selectable_label(false, path.display().to_string()).clicked() {
                                self.open_path(&path);
                                ui.close_menu();
                            }
                        }
                    });
                    if ui.selectable_label(false, "Import Raw Data (16-bit LE stereo)...").clicked() {
                        self.open_file_dialog(FileMode::ImportRaw);
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Import MIDI...").clicked() {
                        self.open_file_dialog(FileMode::OpenAudio);
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.selectable_label(false, "Save Project").clicked() {
                        match self.project_path.clone() {
                            Some(path) => self.save_project_to(&path),
                            None => self.open_file_dialog(FileMode::SaveProject),
                        }
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Save Project As...").clicked() {
                        self.open_file_dialog(FileMode::SaveProject);
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.selectable_label(false, "Export Audio...").clicked() {
                        self.open_file_dialog(FileMode::ExportMix);
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Export Selected Track...").clicked() {
                        self.open_file_dialog(FileMode::ExportTrack);
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Export Selection...").clicked() {
                        self.open_file_dialog(FileMode::ExportSelection);
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Export Multiple...").clicked() {
                        self.open_file_dialog(FileMode::ExportMultiple);
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Export MIDI...").clicked() {
                        self.open_file_dialog(FileMode::SaveMidi);
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Metadata Editor...").clicked() {
                        self.dialog = Some(Dialog::Panel("Metadata"));
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.selectable_label(false, "Exit").clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
                ui.menu_button("Edit", |ui| {
                    if ui.selectable_label(false, "Undo").clicked() {
                        self.undo();
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Redo").clicked() {
                        self.redo();
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.selectable_label(false, "Cut").clicked() {
                        self.do_cut();
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Copy").clicked() {
                        self.do_copy();
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Paste").clicked() {
                        self.do_paste();
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Delete").clicked() {
                        self.do_delete();
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.selectable_label(false, "Trim Audio").clicked() {
                        self.do_trim();
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Silence Audio").clicked() {
                        self.do_silence_selection();
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Split").clicked() {
                        self.do_split();
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.selectable_label(false, "History...").clicked() {
                        self.dialog = Some(Dialog::Panel("History"));
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Preferences...").clicked() {
                        self.dialog = Some(Dialog::Panel("Preferences"));
                        ui.close_menu();
                    }
                });
                ui.menu_button("Select", |ui| {
                    if ui.selectable_label(false, "All").clicked() {
                        self.selection = Some((0, self.project.total_frames()));
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "None").clicked() {
                        self.selection = None;
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Start to Playhead").clicked() {
                        self.selection = Some((0, self.playhead_frame as usize));
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Playhead to End").clicked() {
                        self.selection =
                            Some((self.playhead_frame as usize, self.project.total_frames()));
                        ui.close_menu();
                    }
                });
                ui.menu_button("View", |ui| {
                    if ui.selectable_label(false, "Zoom In").clicked() {
                        self.px_per_sec = (self.px_per_sec * 1.5).min(4000.0);
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Zoom Out").clicked() {
                        self.px_per_sec = (self.px_per_sec / 1.5).max(2.0);
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Zoom to Fit").clicked() {
                        self.zoom_fit(1000.0);
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Zoom Toggle").clicked() {
                        match self.zoom_toggle_prev.take() {
                            Some(prev) => {
                                self.zoom_toggle_prev = Some(self.px_per_sec);
                                self.px_per_sec = prev;
                            }
                            None => {
                                self.zoom_toggle_prev = Some(self.px_per_sec);
                                self.px_per_sec = (self.px_per_sec * 4.0).min(4000.0);
                            }
                        }
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Fit Track Height").clicked() {
                        self.collapsed_tracks.clear();
                        self.status = "All tracks expanded to fit height".to_string();
                        ui.close_menu();
                    }
                    ui.checkbox(&mut self.db_waveform_scale, "Waveform dB Scale");
                    ui.checkbox(&mut self.pinned_playhead, "Pinned Playhead");
                    ui.separator();
                    ui.checkbox(&mut self.show_markers, "Show Markers");
                    ui.checkbox(&mut self.show_envelopes, "Show Envelopes (click waveform to add points)");
                    ui.checkbox(&mut self.pan_envelope_mode, "Pan Envelope Mode");
                    ui.checkbox(&mut self.prefs.snap_enabled, "Snap Guides");
                    if ui.selectable_label(false, "Spectrogram View (selected track)").clicked() {
                        if let Some(id) = self.selected_track {
                            if let Some(track) = self.project.track_mut(id) {
                                track.spectrogram = !track.spectrogram;
                            }
                            self.dirty = true;
                        }
                        ui.close_menu();
                    }
                    if ui
                        .selectable_label(self.show_fx_sidebar, "Realtime Effects")
                        .clicked()
                    {
                        self.show_fx_sidebar = !self.show_fx_sidebar;
                        ui.close_menu();
                    }
                });
                ui.menu_button("Transport", |ui| {
                    if ui.selectable_label(false, "Play (Space)").clicked() {
                        self.play();
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Pause (P)").clicked() {
                        self.engine.pause();
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Stop (Space)").clicked() {
                        self.stop();
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Record (R)").clicked() {
                        self.toggle_record();
                        ui.close_menu();
                    }
                    ui.separator();
                    ui.checkbox(&mut self.loop_enabled, "Loop Play (Shift+Space)");
                    ui.checkbox(&mut self.overdub, "Overdub (play other tracks while recording)");
                    ui.checkbox(&mut self.prefs.playback.software_playthrough, "Software Playthrough");
                    if ui.selectable_label(false, "Punch and Roll Record").clicked() {
                        let pre = (self.project.sample_rate as f64 * 2.0) as usize;
                        let start = (self.playhead_frame as usize).saturating_sub(pre);
                        self.selection = Some((start, self.playhead_frame as usize));
                        self.status = "Punch and roll: 2 s pre-roll selected, recording from playhead".to_string();
                        self.toggle_record();
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Scrub (drag ruler to scrub)").clicked() {
                        self.tool_mode = "Scrub";
                        self.status = "Scrub mode: drag on the ruler or waveform".to_string();
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Skip to Start (Home)").clicked() {
                        self.playhead_frame = 0.0;
                        self.scroll_sec = 0.0;
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Skip to End (End)").clicked() {
                        self.playhead_frame = self.project.total_frames() as f64;
                        ui.close_menu();
                    }
                });
                ui.menu_button("Tracks", |ui| {
                    if ui.selectable_label(false, "Add New Mono Track").clicked() {
                        self.snapshot();
                        let track =
                            Track::new(0, "Mono Track", vec![Vec::new()], self.project.sample_rate);
                        let id = self.project.add_track(track);
                        self.selected_track = Some(id);
                        self.dirty = true;
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Add New Stereo Track").clicked() {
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
                    if ui.selectable_label(false, "Duplicate Track").clicked() {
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
                    if ui.selectable_label(false, "Delete Track").clicked() {
                        if let Some(id) = self.selected_track.take() {
                            self.snapshot();
                            self.project.remove_track(id);
                            self.dirty = true;
                        }
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Mix and Render").clicked() {
                        if !self.project.tracks.is_empty() {
                            self.snapshot();
                            let mix = self.mix_rendered((0, 0));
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
                    if ui.selectable_label(false, "Add Time Track").clicked() {
                        self.snapshot_named("Add Time Track");
                        let mut track = Track::new(0, "Time Track", vec![Vec::new()], self.project.sample_rate);
                        track.kind = TrackKind::Time;
                        let id = self.project.add_track(track);
                        self.selected_track = Some(id);
                        self.dialog = Some(Dialog::Panel("Tempo"));
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Tempo Map...").clicked() {
                        self.dialog = Some(Dialog::Panel("Tempo"));
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Split Clip at Playhead").clicked() {
                        self.split_clip_at_playhead();
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Trim Clip Start to Playhead").clicked() {
                        self.trim_clip_to_playhead(true);
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Trim Clip End to Playhead").clicked() {
                        self.trim_clip_to_playhead(false);
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Rename Clip...").clicked() {
                        self.dialog = Some(Dialog::Panel("Clips"));
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Label Editor...").clicked() {
                        self.dialog = Some(Dialog::Panel("Labels"));
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.selectable_label(false, "Sort Tracks by Name").clicked() {
                        self.snapshot();
                        self.project.tracks.sort_by(|a, b| a.name.cmp(&b.name));
                        self.dirty = true;
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Align Tracks Start to Zero").clicked() {
                        self.snapshot();
                        for track in &mut self.project.tracks {
                            track.offset_frames = 0;
                            for clip in &mut track.clips {
                                clip.start_frames = 0;
                            }
                        }
                        self.dirty = true;
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Align Tracks End to End").clicked() {
                        self.snapshot();
                        let total = self.project.total_frames();
                        for track in &mut self.project.tracks {
                            let len = track.channels.iter().map(|c| c.len()).max().unwrap_or(0);
                            track.offset_frames = total.saturating_sub(len);
                        }
                        self.dirty = true;
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Join Clips (selected track)").clicked() {
                        if let Some(id) = self.selected_track {
                            self.snapshot();
                            if let Some(track) = self.project.track_mut(id) {
                                if track.clips.len() > 1 {
                                    let start = track.clips.iter().map(|c| c.start_frames).min().unwrap_or(0);
                                    let end = track.clips.iter().map(|c| c.start_frames + c.length_frames).max().unwrap_or(0);
                                    let name = track.clips[0].name.clone();
                                    track.clips = vec![ClipData { id: 1, name, start_frames: start, length_frames: end - start }];
                                }
                            }
                            self.dirty = true;
                        }
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Disjoin Clips at Silences (selected track)").clicked() {
                        if let Some(id) = self.selected_track {
                            self.snapshot();
                            if let Some(track) = self.project.track_mut(id) {
                                let ch = track.channels.first().cloned().unwrap_or_default();
                                let mut clips = Vec::new();
                                let mut start: Option<usize> = None;
                                let gap = (track.sample_rate as usize / 2).max(1);
                                let mut silent = 0usize;
                                for (i, v) in ch.iter().enumerate() {
                                    if v.abs() > 0.001 {
                                        if start.is_none() { start = Some(i); }
                                        silent = 0;
                                    } else if start.is_some() {
                                        silent += 1;
                                        if silent >= gap {
                                            let st = start.take().unwrap();
                                            clips.push(ClipData { id: clips.len() as u64 + 1, name: format!("{} {}", track.name, clips.len() + 1), start_frames: st, length_frames: i - silent - st });
                                            silent = 0;
                                        }
                                    }
                                }
                                if let Some(st) = start {
                                    clips.push(ClipData { id: clips.len() as u64 + 1, name: format!("{} {}", track.name, clips.len() + 1), start_frames: st, length_frames: ch.len() - st });
                                }
                                if !clips.is_empty() { track.clips = clips; }
                            }
                            self.dirty = true;
                        }
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Resample Track to Project Rate").clicked() {
                        if let Some(id) = self.selected_track {
                            self.snapshot();
                            let target = self.project.sample_rate;
                            if let Some(track) = self.project.track_mut(id) {
                                if track.sample_rate != target && track.sample_rate > 0 {
                                    let ratio = track.sample_rate as f64 / target as f64;
                                    for ch in &mut track.channels {
                                        *ch = dsp::resample(ch, ratio);
                                    }
                                    track.sample_rate = target;
                                }
                            }
                            self.bump(id);
                            self.dirty = true;
                        }
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.selectable_label(false, "Stereo to Mono").clicked() {
                        if let Some(id) = self.selected_track {
                            self.snapshot();
                            if let Some(track) = self.project.track_mut(id) {
                                apply_effect(track, (0, 0), Effect::StereoToMono);
                            }
                            self.bump(id);
                        }
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Mono to Stereo").clicked() {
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
                        "Pluck",
                        "Rhythm Track",
                        "Silence",
                        "Tone",
                    ] {
                        if ui.selectable_label(false, kind).clicked() {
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
                    let nyquist_names: Vec<String> = self.nyquist_plugins.iter()
                        .filter(|(plugin, _)| plugin.plugin_type == PluginType::Generate)
                        .map(|(plugin, _)| plugin.name.clone()).collect();
                    if !nyquist_names.is_empty() {
                        ui.separator();
                        for name in nyquist_names {
                            if ui.selectable_label(false, format!("Nyquist: {name}")).clicked() {
                                self.run_nyquist_plugin(&name);
                                ui.close_menu();
                            }
                        }
                    }
                });
                ui.menu_button("Effect", |ui| {
                    for kind in [
                        "Adjustable Fade",
                        "Amplify",
                        "Auto Duck",
                        "Bass and Treble",
                        "Change Pitch",
                        "Change Speed",
                        "Change Tempo",
                        "Click Removal",
                        "Clip Fix",
                        "Compressor",
                        "Crossfade Clips",
                        "Crossfade Tracks",
                        "Delay",
                        "Distortion",
                        "Echo",
                        "Fade In",
                        "Fade Out",
                        "Filter Curve EQ",
                        "Graphic EQ",
                        "High-Pass Filter",
                        "Invert",
                        "Legacy Compressor",
                        "Limiter",
                        "Lookahead Limiter",
                        "Loudness Normalization",
                        "Low-Pass Filter",
                        "Multiband Compressor",
                        "Noise Gate",
                        "Noise Reduction",
                        "Normalize",
                        "Notch Filter",
                        "Paulstretch",
                        "Phaser",
                        "Remove DC Offset",
                        "Repair",
                        "Repeat",
                        "Reverb",
                        "Reverse",
                        "Sliding Stretch",
                        "Spectral Delete",
                        "Spectral Filter",
                        "Studio Fade Out",
                        "Tremolo",
                        "Truncate Silence",
                        "Vocoder",
                        "Wahwah",
                    ] {
                        if ui.selectable_label(false, kind).clicked() {
                            if matches!(
                                kind,
                                "Fade In" | "Fade Out" | "Reverse" | "Invert" | "Remove DC Offset"
                            ) {
                                let dialog = EffectDialog {
                                    kind,
                                    a: 0.0,
                                    b: 0.0,
                                    c: 0.0,
                                    gains: [0.0; 10],
                                    points: Vec::new(),
                                };
                                self.apply_effect_dialog(&dialog);
                            } else {
                                self.dialog = Some(Self::effect_dialog(kind));
                            }
                            ui.close_menu();
                        }
                    }
                    let nyquist_names: Vec<String> = self.nyquist_plugins.iter()
                        .filter(|(plugin, _)| plugin.plugin_type == PluginType::Process)
                        .map(|(plugin, _)| plugin.name.clone()).collect();
                    if !nyquist_names.is_empty() {
                        ui.separator();
                        for name in nyquist_names {
                            if ui.selectable_label(false, format!("Nyquist: {name}")).clicked() {
                                self.run_nyquist_plugin(&name);
                                ui.close_menu();
                            }
                        }
                    }
                    ui.separator();
                    ui.menu_button("Native Plug-ins (VST3/CLAP/LV2/LADSPA/VST2)", |ui| {
                        if !self.host_scanned {
                            if ui.selectable_label(false, "Scan plug-in folders").clicked() {
                                self.host_plugins = ruaudacity_plugin_host::list_plugins();
                                self.host_scanned = true;
                                self.status = format!("Found {} native plug-ins", self.host_plugins.len());
                            }
                        } else if self.host_plugins.is_empty() {
                            ui.label("No native plug-ins found in standard folders.");
                        } else {
                            let plugins = self.host_plugins.clone();
                            egui::ScrollArea::vertical().max_height(400.0).show(ui, |ui| {
                                for plugin in &plugins {
                                    if ui.selectable_label(false, format!("[{}] {}", plugin.format.label(), plugin.name)).clicked() {
                                        match ruaudacity_plugin_host::describe_plugin(plugin) {
                                            Ok(described) => {
                                                let values = described.parameters.iter().map(|p| p.default).collect();
                                                self.dialog = Some(Dialog::PluginEffect(PluginEffectDialog { plugin: described, values }));
                                            }
                                            Err(e) => self.status = format!("Plug-in load failed: {e}"),
                                        }
                                        ui.close_menu();
                                    }
                                }
                            });
                        }
                    });
                    if ui.selectable_label(false, "Plugin Manager (CLAP/VST3/LV2)...").clicked() {
                        self.plugins = compat::scan_plugins();
                        self.dialog = Some(Dialog::Panel("Plugins"));
                        ui.close_menu();
                    }
                });
                ui.menu_button("Analyze", |ui| {
                    for kind in [
                        "Beat Finder",
                        "Contrast",
                        "Find Clipping",
                        "Plot Spectrum",
                        "Regular Interval Labels",
                        "Sample Data Export",
                        "Silence Finder",
                        "Sound Finder",
                    ] {
                        if ui.selectable_label(false, kind).clicked() {
                            if kind == "Plot Spectrum" {
                                self.dialog = Some(Dialog::Panel("PlotSpectrum"));
                            } else if kind == "Sample Data Export" {
                                self.open_file_dialog(FileMode::SampleData);
                            } else {
                                let text = self.analyze_action(kind);
                                self.dialog = Some(Dialog::Info(kind.to_string(), text));
                            }
                            ui.close_menu();
                        }
                    }
                    ui.separator();
                    if ui.selectable_label(false, "Set Contrast Foreground").clicked() {
                        self.contrast_foreground = self.selection_range();
                        self.status = "Contrast foreground selection stored. Select background, then Analyze > Contrast.".to_string();
                        ui.close_menu();
                    }
                });
                ui.menu_button("Tools", |ui| {
                    if ui.selectable_label(false, "Device Info").clicked() {
                        let text = self.engine.device_info();
                        self.dialog = Some(Dialog::Info("Device Info".to_string(), text));
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Add Label at Playhead\tCtrl+B").clicked() {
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
                    if ui.selectable_label(false, "Macros...").clicked() {
                        self.dialog = Some(Dialog::Panel("Macros"));
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Nyquist Prompt...").clicked() {
                        self.dialog = Some(Dialog::Panel("Nyquist"));
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Recover Autosave").clicked() {
                        self.recover_autosave();
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Reset Zoom and Selection").clicked() {
                        self.zoom_fit(1000.0);
                        self.selection = None;
                        ui.close_menu();
                    }
                });
                ui.menu_button("Help", |ui| {
                    if ui.selectable_label(false, "Keyboard Shortcuts").clicked() {
                        self.dialog = Some(Dialog::Shortcuts);
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Check for Updates").clicked() {
                        self.status = match compat::check_for_updates() {
                            Ok(UpdateStatus::UpToDate { current, latest }) => format!("ruAudacity {current} is up to date (latest {latest})."),
                            Ok(UpdateStatus::UpdateAvailable { current, latest, release_url }) => format!("Update available: {current} -> {latest}. {}", release_url.as_deref().unwrap_or("")),
                            Err(e) => format!("Update check failed (offline?): {e}"),
                        };
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "About ruAudacity").clicked() {
                        self.dialog = Some(Dialog::About);
                        ui.close_menu();
                    }
                });
            });
        });
    }
}

fn transport_button(ui: &mut egui::Ui, kind: &str, active: bool) -> egui::Response {
    let size = egui::vec2(50.0, 42.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let painter = ui.painter();
    let fill = if active {
        egui::Color32::from_rgb(205, 224, 248)
    } else if response.is_pointer_button_down_on() {
        egui::Color32::from_rgb(205, 218, 238)
    } else if response.hovered() {
        egui::Color32::from_rgb(232, 238, 248)
    } else {
        egui::Color32::from_rgb(240, 240, 240)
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
            let blue = egui::Color32::from_rgb(25, 25, 25);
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
                egui::Rect::from_center_size(c, egui::vec2(15.0, 15.0)),
                1.0,
                egui::Color32::from_rgb(25, 25, 25),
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
            painter.circle_filled(c, 9.0, egui::Color32::from_rgb(198, 96, 96));
        }
        "loop" => {
            let color = if active {
                egui::Color32::from_rgb(30, 120, 200)
            } else {
                egui::Color32::from_rgb(90, 90, 90)
            };
            let arc: Vec<egui::Pos2> = (0..=20)
                .map(|i| {
                    let a = -0.6 + i as f32 / 20.0 * 4.9;
                    c + egui::vec2(a.cos() * 9.0, a.sin() * 9.0)
                })
                .collect();
            painter.add(egui::Shape::line(arc, egui::Stroke::new(2.5_f32, color)));
            painter.add(egui::Shape::convex_polygon(
                vec![
                    c + egui::vec2(5.0, -14.0),
                    c + egui::vec2(13.0, -7.0),
                    c + egui::vec2(2.0, -6.0),
                ],
                color,
                egui::Stroke::NONE,
            ));
        }
        _ => {}
    }
    response
}

/// Draw one of ruAudacity's own toolbar pictograms with egui
/// primitives inside `rect`. Icons are original line drawings in the
/// classic editor style: selection I-beam, envelope, pencil, zoom
/// magnifiers, scissors, clipboard, and so on.
fn draw_icon(painter: &egui::Painter, rect: egui::Rect, kind: &str, ink: egui::Color32) {
    let c = rect.center();
    let u = rect.width().min(rect.height()) / 20.0;
    let stroke = egui::Stroke::new((1.6 * u).max(1.0), ink);
    let thin = egui::Stroke::new((1.2 * u).max(0.8), ink);
    let p = |x: f32, y: f32| c + egui::vec2(x * u, y * u);
    let line = |a: egui::Pos2, b: egui::Pos2, st: egui::Stroke| {
        painter.line_segment([a, b], st);
    };
    match kind {
        "selection" => {
            line(p(0.0, -7.0), p(0.0, 7.0), stroke);
            line(p(-4.0, -7.0), p(4.0, -7.0), stroke);
            line(p(-4.0, 7.0), p(4.0, 7.0), stroke);
        }
        "envelope" => {
            // Faint waveform under an envelope line with control points.
            let wave = vec![
                p(-8.0, 3.0),
                p(-5.0, -3.0),
                p(-2.0, 4.0),
                p(1.0, -4.0),
                p(4.0, 3.0),
                p(8.0, -2.0),
            ];
            painter.add(egui::Shape::line(
                wave,
                egui::Stroke::new((1.0 * u).max(0.7), egui::Color32::from_rgb(150, 150, 190)),
            ));
            let pts = vec![p(-8.0, 6.0), p(-3.0, -6.0), p(3.0, -6.0), p(8.0, 6.0)];
            painter.add(egui::Shape::line(pts.clone(), stroke));
            for pt in pts {
                painter.circle(pt, 1.7 * u, egui::Color32::WHITE, stroke);
            }
        }
        "draw" => {
            // Pencil, diagonal with a pointed tip.
            painter.add(egui::Shape::convex_polygon(
                vec![
                    p(-6.0, 6.0),
                    p(-3.5, 1.0),
                    p(4.0, -6.5),
                    p(6.5, -4.0),
                    p(-1.0, 3.5),
                ],
                ink,
                egui::Stroke::NONE,
            ));
            line(p(-7.0, 7.5), p(2.0, 7.5), thin);
        }
        "multi" => {
            for (dx, dy) in [
                (0.0, -7.0),
                (6.0, -3.5),
                (6.0, 3.5),
                (0.0, 7.0),
                (-6.0, 3.5),
                (-6.0, -3.5),
            ] {
                line(c, p(dx, dy), stroke);
            }
            painter.circle_filled(c, 1.6 * u, ink);
        }
        "zoom_in" | "zoom_out" | "zoom_fit" | "zoom_sel" => {
            painter.circle_stroke(p(-1.5, -1.5), 5.5 * u, stroke);
            line(p(2.5, 2.5), p(7.5, 7.5), stroke);
            match kind {
                "zoom_in" => {
                    line(p(-4.5, -1.5), p(1.5, -1.5), thin);
                    line(p(-1.5, -4.5), p(-1.5, 1.5), thin);
                }
                "zoom_out" => line(p(-4.5, -1.5), p(1.5, -1.5), thin),
                "zoom_fit" => {
                    line(p(-5.0, -1.5), p(2.0, -1.5), thin);
                    line(p(-5.0, -1.5), p(-3.2, -3.3), thin);
                    line(p(-5.0, -1.5), p(-3.2, 0.3), thin);
                    line(p(2.0, -1.5), p(0.2, -3.3), thin);
                    line(p(2.0, -1.5), p(0.2, 0.3), thin);
                }
                _ => {
                    line(p(-4.0, -4.5), p(-4.0, 1.5), thin);
                    line(p(1.0, -4.5), p(1.0, 1.5), thin);
                }
            }
        }
        "cut" => {
            painter.circle_stroke(p(-4.5, 5.0), 2.6 * u, stroke);
            painter.circle_stroke(p(4.5, 5.0), 2.6 * u, stroke);
            line(p(-3.5, 3.0), p(6.0, -7.0), stroke);
            line(p(3.5, 3.0), p(-6.0, -7.0), stroke);
        }
        "copy" => {
            let back = egui::Rect::from_min_size(p(-7.0, -7.0), egui::vec2(10.0 * u, 12.0 * u));
            let front = egui::Rect::from_min_size(p(-3.0, -3.0), egui::vec2(10.0 * u, 12.0 * u));
            painter.rect(back, 1.0, egui::Color32::WHITE, thin);
            painter.rect(front, 1.0, egui::Color32::WHITE, stroke);
        }
        "paste" => {
            let board = egui::Rect::from_center_size(c, egui::vec2(12.0 * u, 15.0 * u));
            painter.rect(board, 1.0, egui::Color32::WHITE, stroke);
            let clip = egui::Rect::from_center_size(p(0.0, -7.5), egui::vec2(6.0 * u, 3.5 * u));
            painter.rect(clip, 1.0, ink, egui::Stroke::NONE);
            line(p(-3.5, -1.0), p(3.5, -1.0), thin);
            line(p(-3.5, 2.5), p(3.5, 2.5), thin);
        }
        "trim" => {
            line(p(-7.0, -7.0), p(-7.0, 7.0), stroke);
            line(p(7.0, -7.0), p(7.0, 7.0), stroke);
            line(p(-4.0, 0.0), p(4.0, 0.0), thin);
            line(p(-4.0, 0.0), p(-1.5, -2.5), thin);
            line(p(-4.0, 0.0), p(-1.5, 2.5), thin);
            line(p(4.0, 0.0), p(1.5, -2.5), thin);
            line(p(4.0, 0.0), p(1.5, 2.5), thin);
        }
        "silence" => {
            line(p(-8.0, 0.0), p(-3.0, 0.0), thin);
            line(p(-3.0, 0.0), p(-1.5, -4.0), thin);
            line(p(-1.5, -4.0), p(0.0, 4.0), thin);
            line(p(0.0, 4.0), p(1.5, 0.0), thin);
            line(p(1.5, 0.0), p(8.0, 0.0), stroke);
        }
        "undo" | "redo" => {
            let dir = if kind == "undo" { -1.0 } else { 1.0 };
            let arc: Vec<egui::Pos2> = (0..=16)
                .map(|i| {
                    let a = -2.4 + i as f32 / 16.0 * 3.6;
                    c + egui::vec2(dir * a.cos() * 6.5 * u, a.sin() * 6.5 * u)
                })
                .collect();
            painter.add(egui::Shape::line(arc, stroke));
            let tip = p(dir * -6.5, -2.0);
            painter.add(egui::Shape::convex_polygon(
                vec![
                    tip,
                    tip + egui::vec2(dir * 5.0 * u, -u),
                    tip + egui::vec2(dir * 1.0 * u, 4.5 * u),
                ],
                ink,
                egui::Stroke::NONE,
            ));
        }
        "speaker" => {
            painter.add(egui::Shape::convex_polygon(
                vec![
                    p(-7.0, -2.5),
                    p(-3.5, -2.5),
                    p(1.0, -6.5),
                    p(1.0, 6.5),
                    p(-3.5, 2.5),
                    p(-7.0, 2.5),
                ],
                ink,
                egui::Stroke::NONE,
            ));
            for r in [4.0, 6.5] {
                let arc: Vec<egui::Pos2> = (0..=10)
                    .map(|i| {
                        let a = -0.9 + i as f32 / 10.0 * 1.8;
                        p(1.5, 0.0) + egui::vec2(a.cos() * r * u, a.sin() * r * u)
                    })
                    .collect();
                painter.add(egui::Shape::line(arc, thin));
            }
        }
        "mic" => {
            let body = egui::Rect::from_center_size(p(0.0, -2.5), egui::vec2(6.0 * u, 10.0 * u));
            painter.rect(body, 3.0 * u, ink, egui::Stroke::NONE);
            let arc: Vec<egui::Pos2> = (0..=12)
                .map(|i| {
                    let a = 0.15 + i as f32 / 12.0 * (std::f32::consts::PI - 0.3);
                    p(0.0, 0.5) + egui::vec2(a.cos() * 6.0 * u, a.sin() * 6.0 * u)
                })
                .collect();
            painter.add(egui::Shape::line(arc, thin));
            line(p(0.0, 6.5), p(0.0, 8.5), stroke);
        }
        "share" => {
            line(c, p(0.0, -7.0), stroke);
            line(p(0.0, -7.0), p(-3.5, -3.5), stroke);
            line(p(0.0, -7.0), p(3.5, -3.5), stroke);
            let tray = egui::Rect::from_min_size(p(-7.0, 1.0), egui::vec2(14.0 * u, 6.0 * u));
            painter.rect_stroke(tray, 1.0, stroke);
        }
        "effects" => {
            for (y, x) in [(-5.0, -2.0), (0.0, 3.0), (5.0, -4.0)] {
                line(p(-7.0, y), p(7.0, y), thin);
                painter.circle(p(x, y), 2.2 * u, egui::Color32::WHITE, stroke);
            }
        }
        "gear" => {
            painter.circle_stroke(c, 3.2 * u, stroke);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::PI / 4.0;
                let d = egui::vec2(a.cos(), a.sin());
                line(c + d * 4.5 * u, c + d * 7.0 * u, stroke);
            }
        }
        "power" => {
            let arc: Vec<egui::Pos2> = (0..=20)
                .map(|i| {
                    let a = -std::f32::consts::PI / 2.0
                        + 0.7
                        + i as f32 / 20.0 * (std::f32::consts::TAU - 1.4);
                    c + egui::vec2(a.cos() * 6.0 * u, a.sin() * 6.0 * u)
                })
                .collect();
            painter.add(egui::Shape::line(arc, stroke));
            line(p(0.0, -8.0), p(0.0, -1.0), stroke);
        }
        "chevron_down" => {
            line(p(-5.0, -2.5), p(0.0, 3.0), stroke);
            line(p(0.0, 3.0), p(5.0, -2.5), stroke);
        }
        "chevron_up" => {
            line(p(-5.0, 2.5), p(0.0, -3.0), stroke);
            line(p(0.0, -3.0), p(5.0, 2.5), stroke);
        }
        "x" => {
            line(p(-4.5, -4.5), p(4.5, 4.5), stroke);
            line(p(4.5, -4.5), p(-4.5, 4.5), stroke);
        }
        "dots" => {
            for dx in [-5.0, 0.0, 5.0] {
                painter.circle_filled(p(dx, 0.0), 1.5 * u, ink);
            }
        }
        "plus" => {
            line(p(-6.0, 0.0), p(6.0, 0.0), stroke);
            line(p(0.0, -6.0), p(0.0, 6.0), stroke);
        }
        _ => {}
    }
}

/// Small pictogram button with hover, pressed, and active states.
fn icon_button(ui: &mut egui::Ui, kind: &str, active: bool, size: egui::Vec2) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let painter = ui.painter();
    let (fill, border, ink) = if active {
        (
            egui::Color32::from_rgb(205, 224, 248),
            egui::Color32::from_rgb(70, 120, 190),
            egui::Color32::from_rgb(30, 60, 110),
        )
    } else if response.is_pointer_button_down_on() {
        (
            egui::Color32::from_rgb(205, 218, 238),
            egui::Color32::from_rgb(140, 140, 140),
            egui::Color32::from_rgb(40, 40, 40),
        )
    } else if response.hovered() {
        (
            egui::Color32::from_rgb(232, 238, 248),
            egui::Color32::from_rgb(150, 150, 150),
            egui::Color32::from_rgb(40, 40, 40),
        )
    } else {
        (
            egui::Color32::from_rgb(240, 240, 240),
            egui::Color32::from_rgb(175, 175, 175),
            egui::Color32::from_rgb(60, 60, 60),
        )
    };
    painter.rect(rect, 3.0, fill, egui::Stroke::new(1.0_f32, border));
    let icon_rect = egui::Rect::from_center_size(
        rect.center(),
        egui::vec2(rect.width().min(22.0), rect.height().min(22.0)),
    );
    draw_icon(painter, icon_rect, kind, ink);
    response
}

/// Pictogram button without a box, like the track panel close and
/// chevron in the reference. A light fill appears on hover only.
fn plain_icon_button(ui: &mut egui::Ui, kind: &str, size: egui::Vec2) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let painter = ui.painter();
    if response.hovered() {
        painter.rect_filled(rect, 3.0, egui::Color32::from_rgb(232, 238, 248));
    }
    draw_icon(
        painter,
        rect.shrink(2.0),
        kind,
        egui::Color32::from_rgb(70, 70, 80),
    );
    response
}

/// Wide button with a pictogram on the left and an 11 px label, like
/// Audio Setup, Share Audio, and Get Effects in the reference toolbar.
fn wide_icon_button(
    ui: &mut egui::Ui,
    kind: &str,
    label: &str,
    size: egui::Vec2,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let painter = ui.painter();
    let fill = if response.is_pointer_button_down_on() {
        egui::Color32::from_rgb(205, 218, 238)
    } else if response.hovered() {
        egui::Color32::from_rgb(232, 238, 248)
    } else {
        egui::Color32::from_rgb(240, 240, 240)
    };
    painter.rect(
        rect,
        3.0,
        fill,
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(165, 165, 165)),
    );
    let icon_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 13.0, rect.center().y),
        egui::vec2(18.0, 18.0),
    );
    draw_icon(
        painter,
        icon_rect,
        kind,
        egui::Color32::from_rgb(60, 60, 60),
    );
    painter.text(
        egui::pos2(rect.left() + 25.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(11.5),
        egui::Color32::from_rgb(35, 35, 35),
    );
    response
}

/// Power toggle for a realtime effect stack: green when on.
fn power_button(ui: &mut egui::Ui, on: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::click());
    let painter = ui.painter();
    let ink = if on {
        egui::Color32::from_rgb(35, 150, 70)
    } else {
        egui::Color32::from_rgb(150, 150, 150)
    };
    if response.hovered() {
        painter.circle_filled(rect.center(), 10.0, egui::Color32::from_rgb(232, 238, 248));
    }
    draw_icon(painter, rect.shrink(2.0), "power", ink);
    response
}

/// Audacity-style level meter: dB scale from -54 to 0, segmented
/// green/yellow/red bar. Unlit segments stay visible in dark shades so
/// the scale reads even at idle.
fn meter_bar(ui: &mut egui::Ui, label: &str, level: f32, width: f32, icon: &str) {
    ui.horizontal(|ui| {
        let (cell, _) = ui.allocate_exact_size(egui::vec2(24.0, 12.0), egui::Sense::hover());
        let painter = ui.painter();
        // Mic/speaker pictogram plus L/R label left of the bar.
        draw_icon(
            painter,
            egui::Rect::from_center_size(
                egui::pos2(cell.left() + 6.0, cell.center().y),
                egui::vec2(11.0, 11.0),
            ),
            icon,
            egui::Color32::from_rgb(90, 90, 90),
        );
        painter.text(
            egui::pos2(cell.left() + 14.0, cell.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(10.0),
            egui::Color32::from_rgb(70, 70, 70),
        );
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 11.0), egui::Sense::hover());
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
        let lit_frac = ((level_db + 54.0) / 54.0).clamp(0.0, 1.0);
        let segments = 48;
        let inner = rect.shrink(1.5);
        for i in 0..segments {
            let frac = i as f32 / segments as f32;
            let seg_db = -54.0 + frac * 54.0;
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
fn meter_scale(ui: &mut egui::Ui, width: f32) {
    ui.horizontal(|ui| {
        ui.allocate_exact_size(egui::vec2(24.0, 11.0), egui::Sense::hover());
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 11.0), egui::Sense::hover());
        let painter = ui.painter();
        for db in [
            -54.0f32, -48.0, -42.0, -36.0, -30.0, -24.0, -18.0, -12.0, -6.0, 0.0,
        ] {
            let frac = (db + 54.0) / 54.0;
            let x = rect.left() + frac * rect.width();
            painter.line_segment(
                [
                    egui::pos2(x, rect.bottom() - 3.0),
                    egui::pos2(x, rect.bottom()),
                ],
                egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(120, 120, 120)),
            );
            let align = if db == -54.0 {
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

/// Left-aligned label truncated with an ellipsis to fit `width`.
fn truncated_label(ui: &mut egui::Ui, width: f32, text: &str, size: f32, color: egui::Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 16.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let font = egui::FontId::proportional(size);
    let mut shown = text.to_string();
    while painter
        .layout_no_wrap(shown.clone(), font.clone(), color)
        .size()
        .x
        > width
        && shown.chars().count() > 1
    {
        shown.pop();
        if !shown.ends_with("...") {
            shown.push_str("...");
        } else {
            shown.truncate(shown.len() - 4);
            shown.push_str("...");
        }
    }
    painter.text(
        egui::pos2(rect.left(), rect.center().y),
        egui::Align2::LEFT_CENTER,
        shown,
        font,
        color,
    );
}

/// Compact slider with a visible groove and round thumb, for effect
/// parameters and play-at-speed. Returns true when changed.
fn mini_slider(
    ui: &mut egui::Ui,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    width: f32,
) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(width, 16.0), egui::Sense::click_and_drag());
    let (min, max) = (*range.start(), *range.end());
    let mut changed = false;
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
    let frac = ((*value - min) / (max - min)).clamp(0.0, 1.0);
    let thumb = egui::pos2(rect.left() + frac * rect.width(), rect.center().y);
    painter.circle(
        thumb,
        6.0,
        if response.hovered() || response.dragged() {
            egui::Color32::from_rgb(215, 228, 248)
        } else {
            egui::Color32::from_rgb(240, 240, 240)
        },
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(110, 110, 110)),
    );
    changed
}

/// Small bordered toggle button like Audacity's Mute and Solo.
fn track_toggle(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    active_fill: egui::Color32,
    width: f32,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 19.0), egui::Sense::click());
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
        let width = (ui.available_width() - 22.0).max(60.0);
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
            egui::vec2(13.0, 13.0),
        );
        let handle_fill = if response.hovered() || response.dragged() {
            egui::Color32::from_rgb(215, 228, 248)
        } else {
            egui::Color32::from_rgb(240, 240, 240)
        };
        painter.circle(
            handle.center(),
            6.5,
            handle_fill,
            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(110, 110, 110)),
        );
        ui.label(egui::RichText::new(right).size(10.0));
    });
    changed
}

impl RuAudacityApp {
    fn home_project_tabs(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("home_project_tabs").show(ctx, |ui| {
            ui.horizontal(|ui| {
                for (home, label) in [(true, "Home"), (false, "Project")] {
                    let active = self.show_home == home;
                    let text = egui::RichText::new(label).size(14.0);
                    let text = if active { text.strong() } else { text };
                    let fill = if active {
                        egui::Color32::from_rgb(232, 230, 250)
                    } else {
                        egui::Color32::TRANSPARENT
                    };
                    let btn = egui::Button::new(text).fill(fill).frame(active);
                    if ui.add_sized([72.0, 26.0], btn).clicked() {
                        self.show_home = home;
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    egui::ComboBox::from_id_salt("workspace_preset")
                        .selected_text("Modern")
                        .show_ui(ui, |ui| {
                            let _ = ui.selectable_label(true, "Modern");
                            let _ = ui.selectable_label(false, "Classic");
                        });
                    ui.label("Workspace");
                    if ui
                        .button("Share audio")
                        .on_hover_text("Export audio (no cloud in ruAudacity)")
                        .clicked()
                    {
                        self.open_file_dialog(FileMode::ExportMix);
                    }
                    if ui.button("Audio setup").clicked() {
                        self.pref_category = 0;
                        self.dialog = Some(Dialog::Panel("Preferences"));
                    }
                });
            });
        });
    }

    fn home_screen(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(220.0, ui.available_height()),
                    egui::Layout::top_down(egui::Align::LEFT),
                    |ui| {
                        ui.add_space(18.0);
                        ui.label(
                            egui::RichText::new("  Cloud account")
                                .size(14.0)
                                .color(egui::Color32::from_rgb(140, 140, 140)),
                        )
                        .on_hover_text("Cloud is not available in ruAudacity");
                        ui.add_space(14.0);
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(210.0, 34.0), egui::Sense::hover());
                        ui.painter()
                            .rect_filled(rect, 0.0, egui::Color32::from_rgb(238, 236, 252));
                        ui.painter().rect_filled(
                            egui::Rect::from_min_size(rect.left_top(), egui::vec2(3.0, 34.0)),
                            0.0,
                            egui::Color32::from_rgb(130, 120, 220),
                        );
                        ui.painter().text(
                            rect.left_center() + egui::vec2(34.0, 0.0),
                            egui::Align2::LEFT_CENTER,
                            "Project",
                            egui::FontId::proportional(14.0),
                            egui::Color32::from_rgb(30, 30, 30),
                        );
                    },
                );
                ui.separator();
                ui.vertical(|ui| {
                    ui.add_space(24.0);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Projects").size(30.0).strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_sized(
                                [220.0, 28.0],
                                egui::TextEdit::singleline(&mut self.home_search)
                                    .hint_text("Search"),
                            );
                        });
                    });
                    ui.add_space(18.0);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("New & recent").strong());
                        ui.label(
                            egui::RichText::new("Cloud projects")
                                .color(egui::Color32::from_rgb(140, 140, 140)),
                        );
                        ui.label(
                            egui::RichText::new("Cloud audio files")
                                .color(egui::Color32::from_rgb(140, 140, 140)),
                        );
                    });
                    ui.separator();
                    ui.add_space(22.0);
                    ui.horizontal_wrapped(|ui| {
                        // New project card.
                        ui.vertical(|ui| {
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(220.0, 130.0),
                                egui::Sense::click(),
                            );
                            ui.painter().rect(
                                rect,
                                4.0,
                                egui::Color32::WHITE,
                                egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(205, 205, 205)),
                            );
                            let c = rect.center();
                            let ink = egui::Color32::from_rgb(40, 40, 40);
                            ui.painter().line_segment(
                                [c + egui::vec2(-22.0, 0.0), c + egui::vec2(22.0, 0.0)],
                                egui::Stroke::new(2.0_f32, ink),
                            );
                            ui.painter().line_segment(
                                [c + egui::vec2(0.0, -22.0), c + egui::vec2(0.0, 22.0)],
                                egui::Stroke::new(2.0_f32, ink),
                            );
                            if resp.on_hover_text("Create a new empty project").clicked() {
                                self.snapshot();
                                self.project = Project::default();
                                self.project_path = None;
                                self.selected_track = None;
                                self.selection = None;
                                self.playhead_frame = 0.0;
                                self.peak_cache.clear();
                                self.dirty = false;
                                self.show_home = false;
                                self.status = "New project".to_string();
                            }
                            ui.label("New project");
                        });
                        ui.add_space(18.0);
                        ui.vertical(|ui| {
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(220.0, 130.0),
                                egui::Sense::click(),
                            );
                            ui.painter().rect(
                                rect,
                                4.0,
                                egui::Color32::WHITE,
                                egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(205, 205, 205)),
                            );
                            ui.painter().text(
                                rect.center(),
                                egui::Align2::CENTER_CENTER,
                                "Demo",
                                egui::FontId::proportional(22.0),
                                egui::Color32::from_rgb(90, 80, 180),
                            );
                            if resp.on_hover_text("Load the demo project").clicked() {
                                self.load_demo();
                            }
                            ui.label("Demo project");
                        });
                    });
                    let recent: Vec<PathBuf> = self.recent.list().to_vec();
                    if !recent.is_empty() {
                        ui.add_space(18.0);
                        ui.label(egui::RichText::new("Recent").strong());
                        for path in recent.iter().take(8) {
                            if ui.button(path.display().to_string()).clicked() {
                                self.show_home = false;
                                self.open_path(path);
                            }
                        }
                    }
                    ui.with_layout(egui::Layout::bottom_up(egui::Align::RIGHT), |ui| {
                        ui.horizontal(|ui| {
                            if ui
                                .add_sized([150.0, 32.0], egui::Button::new("Open other..."))
                                .clicked()
                            {
                                self.show_home = false;
                                self.open_file_dialog(FileMode::OpenAudio);
                            }
                            if ui
                                .add_sized([150.0, 32.0], egui::Button::new("New"))
                                .clicked()
                            {
                                self.snapshot();
                                self.project = Project::default();
                                self.show_home = false;
                                self.status = "New project".to_string();
                            }
                        });
                    });
                });
            });
        });
    }

    fn toolbar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("transport_toolbar")
            .frame(
                egui::Frame::default()
                    .fill(egui::Color32::from_rgb(242, 242, 242))
                    .inner_margin(egui::Margin::symmetric(6.0, 2.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    if transport_button(ui, "pause", self.engine.is_paused())
                        .on_hover_text("Pause (P)")
                        .clicked()
                    {
                        self.engine.pause();
                        self.status = if self.engine.is_paused() {
                            "Paused.".into()
                        } else {
                            "Playing.".into()
                        };
                    }
                    if transport_button(ui, "play", self.engine.is_playing())
                        .on_hover_text("Play (Space)")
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
                        .on_hover_text("Skip to Start (Home)")
                        .clicked()
                    {
                        self.playhead_frame = 0.0;
                        self.scroll_sec = 0.0;
                    }
                    if transport_button(ui, "skip_end", false)
                        .on_hover_text("Skip to End (End)")
                        .clicked()
                    {
                        self.playhead_frame = self.project.total_frames() as f64;
                    }
                    if transport_button(ui, "record", self.engine.is_recording())
                        .on_hover_text("Record (R)")
                        .clicked()
                    {
                        self.toggle_record();
                    }
                    if transport_button(ui, "loop", self.loop_enabled)
                        .on_hover_text("Loop Play (Shift+Space)")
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
                    // Tools grid 2x2: Selection, Envelope, Draw, Multi-tool.
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                        for row in [
                            [("Selection", "selection"), ("Envelope", "envelope")],
                            [("Draw", "draw"), ("Multi", "multi")],
                        ] {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 2.0;
                                for (mode, icon) in row {
                                    let active = self.tool_mode == mode;
                                    if icon_button(ui, icon, active, egui::vec2(25.0, 20.0))
                                        .on_hover_text(format!("{mode} Tool"))
                                        .clicked()
                                    {
                                        self.tool_mode = mode;
                                        self.show_envelopes = mode == "Envelope";
                                        self.status = format!("{mode} tool");
                                    }
                                }
                            });
                        }
                    });
                    // Zoom grid 2x2.
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            if icon_button(ui, "zoom_in", false, egui::vec2(25.0, 20.0))
                                .on_hover_text("Zoom In (Ctrl+1)")
                                .clicked()
                            {
                                self.px_per_sec = (self.px_per_sec * 1.5).min(4000.0);
                            }
                            if icon_button(ui, "zoom_out", false, egui::vec2(25.0, 20.0))
                                .on_hover_text("Zoom Out (Ctrl+3)")
                                .clicked()
                            {
                                self.px_per_sec = (self.px_per_sec / 1.5).max(2.0);
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            if icon_button(ui, "zoom_fit", false, egui::vec2(25.0, 20.0))
                                .on_hover_text("Zoom Fit (Ctrl+F)")
                                .clicked()
                            {
                                self.zoom_fit(ui.available_width().max(600.0));
                            }
                            if icon_button(ui, "zoom_sel", false, egui::vec2(25.0, 20.0))
                                .on_hover_text("Zoom to Selection")
                                .clicked()
                            {
                                if let Some((a, b)) = self.selection_range() {
                                    let secs = (b - a) as f32 / self.project.sample_rate as f32;
                                    if secs > 0.0 {
                                        self.px_per_sec = (600.0 / secs).clamp(2.0, 4000.0);
                                        self.scroll_sec =
                                            a as f32 / self.project.sample_rate as f32;
                                    }
                                }
                            }
                        });
                    });
                    ui.separator();
                    // Edit grid: cut, copy, paste, trim / silence, undo, redo.
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(2.0, 2.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            if icon_button(ui, "cut", false, egui::vec2(27.0, 20.0))
                                .on_hover_text("Cut (Ctrl+X)")
                                .clicked()
                            {
                                self.do_cut();
                            }
                            if icon_button(ui, "copy", false, egui::vec2(27.0, 20.0))
                                .on_hover_text("Copy (Ctrl+C)")
                                .clicked()
                            {
                                self.do_copy();
                            }
                            if icon_button(ui, "paste", false, egui::vec2(27.0, 20.0))
                                .on_hover_text("Paste (Ctrl+V)")
                                .clicked()
                            {
                                self.do_paste();
                            }
                            if icon_button(ui, "trim", false, egui::vec2(27.0, 20.0))
                                .on_hover_text("Trim Audio Outside Selection")
                                .clicked()
                            {
                                self.do_trim();
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            if icon_button(ui, "silence", false, egui::vec2(27.0, 20.0))
                                .on_hover_text("Silence Audio Selection")
                                .clicked()
                            {
                                self.do_silence_selection();
                            }
                            if icon_button(ui, "undo", false, egui::vec2(27.0, 20.0))
                                .on_hover_text("Undo (Ctrl+Z)")
                                .clicked()
                            {
                                self.undo();
                            }
                            if icon_button(ui, "redo", false, egui::vec2(27.0, 20.0))
                                .on_hover_text("Redo (Ctrl+Y)")
                                .clicked()
                            {
                                self.redo();
                            }
                            // Spacer keeps the grid rectangular.
                            ui.allocate_exact_size(egui::vec2(27.0, 20.0), egui::Sense::hover());
                        });
                    });
                    ui.separator();
                    if wide_icon_button(ui, "speaker", "Audio Setup", egui::vec2(104.0, 42.0))
                        .on_hover_text("Audio device preferences")
                        .clicked()
                    {
                        self.pref_category = 0;
                        self.dialog = Some(Dialog::Panel("Preferences"));
                    }
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        if wide_icon_button(ui, "share", "Share Audio", egui::vec2(112.0, 20.0))
                            .on_hover_text("Export audio (no cloud in ruAudacity)")
                            .clicked()
                        {
                            self.open_file_dialog(FileMode::ExportMix);
                        }
                        if wide_icon_button(ui, "effects", "Get Effects", egui::vec2(112.0, 20.0))
                            .on_hover_text("Plugin Manager")
                            .clicked()
                        {
                            self.plugins = compat::scan_plugins();
                            self.dialog = Some(Dialog::Panel("Plugins"));
                        }
                    });
                    // Meters pinned to the top-right, scale -54..0.
                    let meter_width = 238.0;
                    let used = 24.0 + meter_width;
                    let gap = (ui.available_width() - used).max(4.0);
                    ui.add_space(gap);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(0.0, 1.0);
                        meter_scale(ui, meter_width);
                        let (level_l, level_r) = if self.engine.is_recording() {
                            (self.meter_l, self.meter_l)
                        } else {
                            (self.meter_l, self.meter_r)
                        };
                        meter_bar(ui, "L", level_l, meter_width, "speaker");
                        meter_bar(ui, "R", level_r, meter_width, "mic");
                    });
                });
            });
    }

    fn bottom_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("selection_toolbar")
            .frame(
                egui::Frame::default()
                    .fill(egui::Color32::from_rgb(242, 242, 242))
                    .inner_margin(egui::Margin::symmetric(8.0, 4.0)),
            )
            .show(ctx, |ui| {
                let sr = self.project.sample_rate as f64;
                let (start, end) = match self.selection_range() {
                    Some((a, b)) => (a as f64 / sr, b as f64 / sr),
                    None => (self.playhead_frame / sr, self.playhead_frame / sr),
                };
                let clock = |sec: f64| {
                    let total = sec.max(0.0);
                    let h = (total / 3600.0) as u64;
                    let m = ((total / 60.0) as u64) % 60;
                    let s = (total as u64) % 60;
                    format!("{h:02} h {m:02} m {s:02} s")
                };
                let clock_ms = |sec: f64| {
                    let total = sec.max(0.0);
                    let h = (total / 3600.0) as u64;
                    let m = ((total / 60.0) as u64) % 60;
                    let s = total % 60.0;
                    format!("{h:02} h {m:02} m {s:06.3} s")
                };
                // Dark inset field with white segmented digits, as in
                // the reference clock and selection fields.
                let dark_field = |ui: &mut egui::Ui, size: egui::Vec2, text: String, px: f32| {
                    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                    let painter = ui.painter();
                    painter.rect(
                        rect,
                        3.0,
                        egui::Color32::from_rgb(24, 26, 40),
                        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(90, 94, 115)),
                    );
                    painter.text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        text,
                        egui::FontId::monospace(px),
                        egui::Color32::WHITE,
                    );
                };
                let label = |ui: &mut egui::Ui, text: &str| {
                    ui.label(
                        egui::RichText::new(text)
                            .size(10.5)
                            .color(egui::Color32::from_rgb(70, 70, 70)),
                    );
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        label(ui, "Tempo");
                        ui.add_sized(
                            [56.0, 24.0],
                            egui::DragValue::new(&mut self.tempo_bpm)
                                .range(20.0..=300.0)
                                .speed(1.0)
                                .fixed_decimals(0),
                        );
                    });
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        label(ui, "Time Signature");
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 3.0;
                            ui.add_sized(
                                [36.0, 24.0],
                                egui::DragValue::new(&mut self.time_sig_num).range(1..=16),
                            );
                            ui.label("/");
                            egui::ComboBox::from_id_salt("time_sig_den")
                                .selected_text(self.time_sig_den.to_string())
                                .width(46.0)
                                .show_ui(ui, |ui| {
                                    for den in [2u32, 4, 8, 16] {
                                        ui.selectable_value(
                                            &mut self.time_sig_den,
                                            den,
                                            den.to_string(),
                                        );
                                    }
                                });
                        });
                    });
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.checkbox(&mut self.prefs.snap_enabled, "Snap");
                        let snap_label = match self.snap_division {
                            d if (d - 1.0).abs() < 0.001 => "1/1",
                            d if (d - 0.5).abs() < 0.001 => "1/2",
                            d if (d - 0.25).abs() < 0.001 => "1/4",
                            d if (d - 0.125).abs() < 0.001 => "1/8",
                            d if (d - 0.0625).abs() < 0.001 => "1/16",
                            _ => "1/8",
                        };
                        egui::ComboBox::from_id_salt("snap_division")
                            .selected_text(snap_label)
                            .width(72.0)
                            .show_ui(ui, |ui| {
                                for (value, name) in [
                                    (1.0, "1/1"),
                                    (0.5, "1/2"),
                                    (0.25, "1/4"),
                                    (0.125, "1/8"),
                                    (0.0625, "1/16"),
                                ] {
                                    ui.selectable_value(&mut self.snap_division, value, name);
                                }
                            });
                    });
                    // Big dark clock, vertically centered in the bar.
                    ui.vertical(|ui| {
                        ui.add_space(4.0);
                        dark_field(
                            ui,
                            egui::vec2(216.0, 44.0),
                            clock(self.playhead_frame / sr),
                            25.0,
                        );
                    });
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        label(ui, "Selection");
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            dark_field(ui, egui::vec2(158.0, 24.0), clock_ms(start), 12.5);
                            dark_field(ui, egui::vec2(158.0, 24.0), clock_ms(end), 12.5);
                        });
                    });
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        label(ui, "Play-at-speed");
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            let (rect, response) = ui
                                .allocate_exact_size(egui::vec2(30.0, 24.0), egui::Sense::click());
                            let painter = ui.painter();
                            painter.rect(
                                rect,
                                3.0,
                                if response.hovered() {
                                    egui::Color32::from_rgb(232, 238, 248)
                                } else {
                                    egui::Color32::from_rgb(240, 240, 240)
                                },
                                egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(165, 165, 165)),
                            );
                            let c = rect.center();
                            painter.add(egui::Shape::convex_polygon(
                                vec![
                                    c + egui::vec2(-5.0, -7.0),
                                    c + egui::vec2(-5.0, 7.0),
                                    c + egui::vec2(7.0, 0.0),
                                ],
                                egui::Color32::from_rgb(30, 160, 60),
                                egui::Stroke::NONE,
                            ));
                            if response.on_hover_text("Play at selected speed").clicked() {
                                self.play();
                            }
                            ui.label("-");
                            mini_slider(ui, &mut self.play_speed, 0.25..=2.0, 104.0);
                            ui.label("+");
                            ui.monospace(format!("{:.2}x", self.play_speed));
                        });
                    });
                });
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(&self.status)
                            .size(11.0)
                            .color(egui::Color32::from_rgb(60, 60, 60)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "Actual Rate: {}",
                                self.project.sample_rate
                            ))
                            .size(11.0)
                            .color(egui::Color32::from_rgb(60, 60, 60)),
                        );
                    });
                });
            });
    }
}

impl RuAudacityApp {
    /// Add-effect menu shared by the track stack and the master
    /// stack: Built-in effects, native plug-ins by format, and
    /// Get more effects (opens the Plugin Manager). Returns the slot
    /// to push, if the user picked one.
    fn add_effect_menu(&mut self, ui: &mut egui::Ui) -> Option<RealtimeSlot> {
        let mut chosen: Option<RealtimeSlot> = None;
        // Stretch the menu button across the sidebar by widening its
        // horizontal padding, then restore the normal padding.
        let avail = ui.available_width();
        let saved_padding = ui.style().spacing.button_padding;
        ui.style_mut().spacing.button_padding = egui::vec2(((avail - 82.0) / 2.0).max(6.0), 4.0);
        ui.menu_button("+  Add effect", |ui| {
            ui.set_min_width(200.0);
            if !self.host_scanned {
                self.host_plugins = ruaudacity_plugin_host::list_plugins();
                self.host_scanned = true;
            }
            ui.menu_button("Built-in", |ui| {
                ui.set_min_width(190.0);
                for (name, params) in REALTIME_EFFECTS {
                    if ui.selectable_label(false, *name).clicked() {
                        chosen = Some(RealtimeSlot {
                            name: name.to_string(),
                            params: params.to_vec(),
                            bypass: false,
                        });
                        ui.close_menu();
                    }
                }
            });
            for (label, format) in [
                ("VST", ruaudacity_plugin_host::PluginFormat::Vst2),
                ("VST3", ruaudacity_plugin_host::PluginFormat::Vst3),
                ("CLAP", ruaudacity_plugin_host::PluginFormat::Clap),
                ("LV2", ruaudacity_plugin_host::PluginFormat::Lv2),
                ("LADSPA", ruaudacity_plugin_host::PluginFormat::Ladspa),
            ] {
                ui.menu_button(label, |ui| {
                    ui.set_min_width(200.0);
                    let plugins: Vec<ruaudacity_plugin_host::PluginInfo> = self
                        .host_plugins
                        .iter()
                        .filter(|plugin| plugin.format == format)
                        .cloned()
                        .collect();
                    if plugins.is_empty() {
                        ui.label(format!("No {label} plug-ins found"));
                    }
                    for plugin in &plugins {
                        if ui.selectable_label(false, &plugin.name).clicked() {
                            match ruaudacity_plugin_host::describe_plugin(plugin) {
                                Ok(described) => {
                                    chosen = Some(RealtimeSlot {
                                        name: format!("Plugin: {}", described.name),
                                        params: described
                                            .parameters
                                            .iter()
                                            .map(|param| param.default as f32)
                                            .collect(),
                                        bypass: false,
                                    });
                                }
                                Err(e) => {
                                    self.status = format!("Plug-in load failed: {e}");
                                }
                            }
                            ui.close_menu();
                        }
                    }
                });
            }
            ui.separator();
            if ui.selectable_label(false, "Get more effects...").clicked() {
                self.plugins = compat::scan_plugins();
                self.dialog = Some(Dialog::Panel("Plugins"));
                ui.close_menu();
            }
        });
        ui.style_mut().spacing.button_padding = saved_padding;
        chosen
    }

    /// One realtime stack list: bypass power, name, reorder, remove,
    /// and parameter sliders per slot. `master` selects the master
    /// stack instead of the selected track's stack.
    fn fx_slot_list(&mut self, ui: &mut egui::Ui, master: bool) {
        let slots: Vec<RealtimeSlot> = if master {
            self.project.master_realtime.clone()
        } else {
            self.selected_track
                .and_then(|id| self.project.track(id))
                .map(|track| track.realtime.clone())
                .unwrap_or_default()
        };
        if slots.is_empty() {
            ui.label(
                egui::RichText::new("No effects yet")
                    .size(11.0)
                    .color(egui::Color32::from_rgb(130, 130, 130)),
            );
            return;
        }
        let mut action: Option<(usize, &'static str)> = None;
        let mut param_edit: Option<(usize, usize, f32)> = None;
        for (i, slot) in slots.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                if power_button(ui, !slot.bypass)
                    .on_hover_text(if slot.bypass {
                        "Enable effect"
                    } else {
                        "Bypass effect"
                    })
                    .clicked()
                {
                    action = Some((i, "bypass"));
                }
                let name = slot.name.strip_prefix("Plugin: ").unwrap_or(&slot.name);
                truncated_label(
                    ui,
                    104.0,
                    name,
                    11.5,
                    if slot.bypass {
                        egui::Color32::from_rgb(150, 150, 150)
                    } else {
                        egui::Color32::from_rgb(35, 35, 35)
                    },
                );
                if plain_icon_button(ui, "chevron_up", egui::vec2(18.0, 18.0))
                    .on_hover_text("Move up")
                    .clicked()
                {
                    action = Some((i, "up"));
                }
                if plain_icon_button(ui, "chevron_down", egui::vec2(18.0, 18.0))
                    .on_hover_text("Move down")
                    .clicked()
                {
                    action = Some((i, "down"));
                }
                if plain_icon_button(ui, "x", egui::vec2(18.0, 18.0))
                    .on_hover_text("Remove effect")
                    .clicked()
                {
                    action = Some((i, "remove"));
                }
            });
            for (j, value) in slot.params.iter().enumerate() {
                let mut edited = *value;
                let span = (value.abs() * 2.0).max(2.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.add_space(24.0);
                    if mini_slider(ui, &mut edited, -span..=span, 118.0) {
                        param_edit = Some((i, j, edited));
                    }
                    ui.label(
                        egui::RichText::new(format!("{edited:.2}"))
                            .size(10.5)
                            .color(egui::Color32::from_rgb(80, 80, 80)),
                    );
                });
            }
        }
        if let Some((i, j, value)) = param_edit {
            let stack = if master {
                Some(&mut self.project.master_realtime)
            } else {
                self.selected_track
                    .and_then(|id| self.project.track_mut(id))
                    .map(|track| &mut track.realtime)
            };
            if let Some(stack) = stack {
                if let Some(param) = stack.get_mut(i).and_then(|slot| slot.params.get_mut(j)) {
                    *param = value;
                }
            }
            self.dirty = true;
        }
        if let Some((i, what)) = action {
            self.snapshot_named("Realtime Effects");
            let stack = if master {
                Some(&mut self.project.master_realtime)
            } else {
                self.selected_track
                    .and_then(|id| self.project.track_mut(id))
                    .map(|track| &mut track.realtime)
            };
            if let Some(stack) = stack {
                match what {
                    "bypass" => {
                        if let Some(slot) = stack.get_mut(i) {
                            slot.bypass = !slot.bypass;
                        }
                    }
                    "remove" => {
                        if i < stack.len() {
                            stack.remove(i);
                        }
                    }
                    "up" if i > 0 => stack.swap(i, i - 1),
                    "down" if i + 1 < stack.len() => stack.swap(i, i + 1),
                    _ => {}
                }
            }
            self.dirty = true;
        }
    }

    /// Realtime Effects left sidebar, as in the reference: power
    /// toggle, track name, Add effect menu, effect list with bypass,
    /// then the Master Effects section that applies to all tracks.
    fn realtime_sidebar(&mut self, ctx: &egui::Context) {
        let mut close = false;
        egui::SidePanel::left("realtime_effects_sidebar")
            .default_width(236.0)
            .width_range(210.0..=330.0)
            .frame(
                egui::Frame::default()
                    .fill(egui::Color32::from_rgb(246, 246, 246))
                    .inner_margin(egui::Margin::same(8.0)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                let track = self
                    .selected_track
                    .and_then(|id| self.project.track(id))
                    .cloned();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if let Some(track) = &track {
                        if power_button(ui, track.realtime_enabled)
                            .on_hover_text("Realtime effects on/off for this track")
                            .clicked()
                        {
                            self.snapshot_named("Realtime Effects Power");
                            if let Some(t) = self.project.track_mut(track.id) {
                                t.realtime_enabled = !t.realtime_enabled;
                            }
                            self.dirty = true;
                        }
                    }
                    ui.label(
                        egui::RichText::new("Realtime Effects")
                            .size(13.0)
                            .strong()
                            .color(egui::Color32::from_rgb(35, 35, 35)),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if plain_icon_button(ui, "x", egui::vec2(18.0, 18.0))
                            .on_hover_text("Close sidebar")
                            .clicked()
                        {
                            close = true;
                        }
                    });
                });
                ui.separator();
                match &track {
                    Some(track) => {
                        let name_width = ui.available_width();
                        truncated_label(
                            ui,
                            name_width,
                            &track.name,
                            12.0,
                            egui::Color32::from_rgb(50, 50, 60),
                        );
                        if let Some(slot) = self.add_effect_menu(ui) {
                            self.snapshot_named("Add Realtime Effect");
                            if let Some(t) = self.project.track_mut(track.id) {
                                t.realtime.push(slot);
                            }
                            self.dirty = true;
                        }
                        egui::ScrollArea::vertical()
                            .id_salt("fx_track_scroll")
                            .max_height(260.0)
                            .show(ui, |ui| {
                                self.fx_slot_list(ui, false);
                            });
                    }
                    None => {
                        ui.label(
                            egui::RichText::new("Select a track to edit its effects.")
                                .size(11.0)
                                .color(egui::Color32::from_rgb(120, 120, 120)),
                        );
                    }
                }
                ui.add_space(6.0);
                ui.separator();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if power_button(ui, self.project.master_enabled)
                        .on_hover_text("Master effects on/off")
                        .clicked()
                    {
                        self.snapshot_named("Master Effects Power");
                        self.project.master_enabled = !self.project.master_enabled;
                        self.dirty = true;
                    }
                    ui.label(
                        egui::RichText::new("Master Effects")
                            .size(13.0)
                            .strong()
                            .color(egui::Color32::from_rgb(35, 35, 35)),
                    );
                });
                ui.label(
                    egui::RichText::new("Applies to all tracks")
                        .size(11.0)
                        .color(egui::Color32::from_rgb(120, 120, 120)),
                );
                if let Some(slot) = self.add_effect_menu(ui) {
                    self.snapshot_named("Add Master Effect");
                    self.project.master_realtime.push(slot);
                    self.dirty = true;
                }
                egui::ScrollArea::vertical()
                    .id_salt("fx_master_scroll")
                    .show(ui, |ui| {
                        self.fx_slot_list(ui, true);
                    });
            });
        if close {
            self.show_fx_sidebar = false;
        }
    }
}

impl RuAudacityApp {
    fn channel_peaks(&mut self, track: &Track) -> Rc<Vec<Vec<PeakBucket>>> {
        let version = *self.track_versions.get(&track.id).unwrap_or(&0);
        if let Some((cached_version, peaks)) = self.peak_cache.get(&track.id) {
            if *cached_version == version {
                // Rc clone: sharing the cached peaks, not copying them.
                // This runs per track per frame; a deep clone here was a
                // measurable per-frame allocation on long tracks.
                return Rc::clone(peaks);
            }
        }
        let peaks = Rc::new(
            track
                .channels
                .iter()
                .map(|ch| compute_peaks(ch, PEAK_BUCKET))
                .collect::<Vec<Vec<PeakBucket>>>(),
        );
        self.peak_cache
            .insert(track.id, (version, Rc::clone(&peaks)));
        peaks
    }

    fn timeline(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::default()
                    .fill(egui::Color32::from_rgb(49, 51, 67))
                    .inner_margin(egui::Margin::ZERO),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                let header_width = 155.0;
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
                    let (hdr, _) = ui
                        .allocate_exact_size(egui::vec2(header_width, 24.0), egui::Sense::hover());
                    ui.painter()
                        .rect_filled(hdr, 0.0, egui::Color32::from_rgb(238, 238, 238));
                    // Ruler settings gear at the left, as in the reference.
                    draw_icon(
                        ui.painter(),
                        egui::Rect::from_center_size(
                            egui::pos2(hdr.left() + 12.0, hdr.center().y),
                            egui::vec2(15.0, 15.0),
                        ),
                        "gear",
                        egui::Color32::from_rgb(90, 90, 90),
                    );
                    let (rect, response) = ui.allocate_exact_size(
                        egui::vec2(wave_width, 24.0),
                        egui::Sense::click_and_drag(),
                    );
                    let painter = ui.painter_at(rect);
                    painter.rect_filled(rect, 0.0, egui::Color32::from_rgb(238, 238, 238));
                    let step_sec = if self.px_per_sec > 600.0 {
                        0.1
                    } else if self.px_per_sec > 260.0 {
                        0.5
                    } else if self.px_per_sec > 55.0 {
                        1.0
                    } else if self.px_per_sec > 22.0 {
                        2.0
                    } else if self.px_per_sec > 9.0 {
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
                                if step_sec >= 1.0 {
                                    format!("{t:.0}")
                                } else {
                                    format!("{t:.1}")
                                },
                                egui::FontId::proportional(10.0),
                                egui::Color32::from_rgb(60, 60, 60),
                            );
                        }
                        t += step_sec;
                    }
                    // Beat lines from the tempo map (time track).
                    {
                        let mut tempo = ruaudacity_core::advanced::TempoMap::default();
                        for point in &self.project.tempo_points {
                            tempo.add_point(point.time_sec, point.bpm);
                        }
                        let end_sec = self.scroll_sec as f64 + visible_sec as f64;
                        for beat in tempo.ruler_beat_positions(end_sec, 4) {
                            if beat.time_sec < self.scroll_sec as f64 {
                                continue;
                            }
                            let x = rect.left()
                                + ((beat.time_sec - self.scroll_sec as f64)
                                    * self.px_per_sec as f64)
                                    as f32;
                            if x >= rect.left() && x <= rect.right() {
                                painter.line_segment(
                                    [
                                        egui::pos2(
                                            x,
                                            rect.bottom()
                                                - if beat.is_downbeat { 12.0 } else { 6.0 },
                                        ),
                                        egui::pos2(x, rect.bottom()),
                                    ],
                                    egui::Stroke::new(
                                        1.0_f32,
                                        egui::Color32::from_rgb(170, 90, 40),
                                    ),
                                );
                            }
                        }
                    }
                    if response.clicked() || response.dragged() {
                        if let Some(pos) = response.interact_pointer_pos() {
                            let frame = scroll_frame + (pos.x - rect.left()) as f64 / px_per_frame;
                            self.playhead_frame = self.snap_frame(frame.max(0.0) as usize) as f64;
                        }
                    }
                    // Green playhead triangle on the ruler, Audacity style.
                    let ph_x =
                        rect.left() + ((self.playhead_frame - scroll_frame) * px_per_frame) as f32;
                    if ph_x >= rect.left() && ph_x <= rect.right() {
                        painter.add(egui::Shape::convex_polygon(
                            vec![
                                egui::pos2(ph_x - 6.0, rect.top() + 1.0),
                                egui::pos2(ph_x + 6.0, rect.top() + 1.0),
                                egui::pos2(ph_x, rect.top() + 11.0),
                            ],
                            egui::Color32::from_rgb(70, 170, 80),
                            egui::Stroke::NONE,
                        ));
                        painter.line_segment(
                            [
                                egui::pos2(ph_x, rect.top() + 11.0),
                                egui::pos2(ph_x, rect.bottom()),
                            ],
                            egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(40, 40, 40)),
                        );
                    }
                });

                // Label track row, Audacity style: thin track with flag labels,
                // shown only when labels exist. Adding is in the Tools menu
                // (Add Label at Playhead, Ctrl+B).
                if self.show_markers && !self.project.markers.is_empty() {
                    ui.horizontal(|ui| {
                        let (panel, _) = ui.allocate_exact_size(
                            egui::vec2(header_width, 20.0),
                            egui::Sense::hover(),
                        );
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
                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(wave_width, 20.0),
                            egui::Sense::hover(),
                        );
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
                                + ((marker.time_sec - self.scroll_sec as f64)
                                    * self.px_per_sec as f64)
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

                // Empty editor: plain dark slate track area, matching
                // the reference. Import/record/generate hints live in
                // the status bar and menus.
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
        let collapsed = self.collapsed_tracks.contains(&track_id);
        let row_height = if collapsed {
            44.0
        } else if channels > 1 {
            150.0
        } else {
            124.0
        };
        let selected = self.selected_track == Some(track_id);
        ui.horizontal(|ui| {
            // Track control panel.
            let (header_rect, header_response) =
                ui.allocate_exact_size(egui::vec2(header_width, row_height), egui::Sense::click());
            if header_response.clicked() {
                self.selected_track = Some(track_id);
            }
            let header_fill = if selected {
                egui::Color32::from_rgb(207, 220, 238)
            } else {
                egui::Color32::from_rgb(219, 228, 240)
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
                ui.spacing_mut().item_spacing.x = 2.0;
                if plain_icon_button(ui, "x", egui::vec2(16.0, 16.0))
                    .on_hover_text("Delete track")
                    .clicked()
                {
                    self.snapshot();
                    self.project.remove_track(track_id);
                    if self.selected_track == Some(track_id) {
                        self.selected_track = None;
                    }
                    self.dirty = true;
                }
                // Truncated track name fills the space between the
                // close button and the chevron / ... menu.
                let name_width = (header_width - 12.0 - 16.0 - 16.0 - 22.0 - 6.0).max(30.0);
                truncated_label(
                    ui,
                    name_width,
                    &track.name,
                    11.5,
                    egui::Color32::from_rgb(35, 35, 45),
                );
                if plain_icon_button(
                    ui,
                    if collapsed { "chevron_down" } else { "chevron_up" },
                    egui::vec2(16.0, 16.0),
                )
                .on_hover_text("Collapse/expand track")
                .clicked()
                {
                    if collapsed {
                        self.collapsed_tracks.remove(&track_id);
                    } else {
                        self.collapsed_tracks.insert(track_id);
                    }
                }
                ui.menu_button("...", |ui| {
                    ui.set_min_width(190.0);
                    if ui
                        .selectable_label(!track.spectrogram && !track.multi_view, "Waveform View")
                        .clicked()
                    {
                        if let Some(t) = self.project.track_mut(track_id) {
                            t.spectrogram = false;
                            t.multi_view = false;
                        }
                        self.dirty = true;
                        ui.close_menu();
                    }
                    if ui
                        .selectable_label(track.spectrogram && !track.multi_view, "Spectrogram View")
                        .clicked()
                    {
                        if let Some(t) = self.project.track_mut(track_id) {
                            t.spectrogram = true;
                            t.multi_view = false;
                        }
                        self.dirty = true;
                        ui.close_menu();
                    }
                    if ui.selectable_label(track.multi_view, "Multi-view").clicked() {
                        if let Some(t) = self.project.track_mut(track_id) {
                            t.multi_view = true;
                            t.spectrogram = false;
                        }
                        self.dirty = true;
                        ui.close_menu();
                    }
                    ui.separator();
                    if ui.button("Effects...").clicked() {
                        self.selected_track = Some(track_id);
                        self.show_fx_sidebar = true;
                        ui.close_menu();
                    }
                    if ui.button("Duplicate Track").clicked() {
                        self.snapshot();
                        if let Some(t) = self.project.track(track_id).cloned() {
                            let mut copy = t;
                            copy.id = 0;
                            copy.name = format!("{} copy", copy.name);
                            self.project.add_track(copy);
                        }
                        self.dirty = true;
                        ui.close_menu();
                    }
                    if ui.button("Delete Track").clicked() {
                        self.snapshot();
                        self.project.remove_track(track_id);
                        self.dirty = true;
                        ui.close_menu();
                    }
                });
            });
            if !collapsed {
            header_ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let half = (header_width - 12.0 - 4.0) / 2.0;
                if track_toggle(
                    ui,
                    "Mute",
                    track.mute,
                    egui::Color32::from_rgb(250, 205, 90),
                    half,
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
                    half,
                ) {
                    if let Some(t) = self.project.track_mut(track_id) {
                        t.solo = !t.solo;
                    }
                    self.dirty = true;
                }
            });
            // Full-width Effects button opens the realtime sidebar.
            // A blue dot marks a non-empty, powered stack.
            {
                let (rect, response) = header_ui.allocate_exact_size(
                    egui::vec2(header_width - 12.0, 20.0),
                    egui::Sense::click(),
                );
                let painter = header_ui.painter();
                let fill = if response.is_pointer_button_down_on() {
                    egui::Color32::from_rgb(205, 218, 238)
                } else if response.hovered() {
                    egui::Color32::from_rgb(238, 243, 252)
                } else {
                    egui::Color32::from_rgb(246, 246, 246)
                };
                painter.rect(
                    rect,
                    3.0,
                    fill,
                    egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(140, 140, 140)),
                );
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "Effects",
                    egui::FontId::proportional(11.5),
                    egui::Color32::from_rgb(35, 35, 35),
                );
                if track.realtime_enabled
                    && track.realtime.iter().any(|slot| !slot.bypass)
                {
                    painter.circle_filled(
                        egui::pos2(rect.right() - 10.0, rect.center().y),
                        3.0,
                        egui::Color32::from_rgb(38, 110, 200),
                    );
                }
                if response
                    .on_hover_text("Realtime effects stack")
                    .clicked()
                {
                    self.selected_track = Some(track_id);
                    self.show_fx_sidebar = true;
                }
            }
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
            }

            // Waveform.
            let (rect, response) = ui.allocate_exact_size(
                egui::vec2(wave_width, row_height),
                egui::Sense::click_and_drag(),
            );
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 0.0, egui::Color32::from_rgb(235, 242, 254));
            painter.rect_stroke(
                rect,
                0.0,
                egui::Stroke::new(
                    if selected { 1.5_f32 } else { 1.0_f32 },
                    if selected {
                        egui::Color32::BLACK
                    } else {
                        egui::Color32::from_rgb(150, 150, 180)
                    },
                ),
            );
            // Clip title inside the clip, top-left, with ... at top-right.
            painter.text(
                egui::pos2(rect.left() + 34.0, rect.top() + 3.0),
                egui::Align2::LEFT_TOP,
                &track.name,
                egui::FontId::proportional(11.0),
                egui::Color32::from_rgb(40, 40, 60),
            );
            painter.text(
                egui::pos2(rect.right() - 8.0, rect.top() + 3.0),
                egui::Align2::RIGHT_TOP,
                "...",
                egui::FontId::proportional(13.0),
                egui::Color32::from_rgb(40, 40, 60),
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

            if track.kind == TrackKind::Note {
                // Piano roll: pitch 24..96 mapped bottom to top.
                for note in &track.notes {
                    let x1 = x_at_frame(track.offset_frames as f64 + note.start_sec * track.sample_rate as f64);
                    let x2 = x_at_frame(track.offset_frames as f64 + (note.start_sec + note.dur_sec) * track.sample_rate as f64);
                    let frac = ((note.pitch as f32 - 24.0) / 72.0).clamp(0.0, 1.0);
                    let y = rect.bottom() - frac * rect.height();
                    if x2 > rect.left() && x1 < rect.right() {
                        painter.rect_filled(
                            egui::Rect::from_min_max(egui::pos2(x1.max(rect.left()), y - 3.0), egui::pos2(x2.min(rect.right()), y + 3.0)),
                            1.0,
                            egui::Color32::from_rgb(60, 140, 90),
                        );
                    }
                }
                painter.text(egui::pos2(rect.left() + 6.0, rect.top() + 6.0), egui::Align2::LEFT_TOP,
                    format!("Note track: {} notes", track.notes.len()), egui::FontId::proportional(11.0),
                    egui::Color32::from_rgb(60, 90, 60));
            } else if track.kind == TrackKind::Time {
                painter.text(egui::pos2(rect.left() + 6.0, rect.center().y), egui::Align2::LEFT_CENTER,
                    format!("Time track: {} tempo points. Edit in Tracks > Tempo Map.", self.project.tempo_points.len()),
                    egui::FontId::proportional(12.0), egui::Color32::from_rgb(140, 80, 30));
                for point in &self.project.tempo_points {
                    let x = x_at_frame(point.time_sec * self.project.sample_rate as f64);
                    if x >= rect.left() && x <= rect.right() {
                        painter.line_segment([egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                            egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(190, 100, 40)));
                        painter.text(egui::pos2(x + 3.0, rect.top() + 4.0), egui::Align2::LEFT_TOP,
                            format!("{:.0} BPM", point.bpm), egui::FontId::proportional(10.0),
                            egui::Color32::from_rgb(140, 80, 30));
                    }
                }
            } else if track.spectrogram || track.multi_view {
                // Multi-view: spectrogram in the bottom half, waveform
                // lanes (drawn below) in the top half.
                let spec_rect = if track.multi_view {
                    egui::Rect::from_min_max(
                        egui::pos2(rect.left(), rect.center().y),
                        rect.right_bottom(),
                    )
                } else {
                    rect
                };
                let version = *self.track_versions.get(&track_id).unwrap_or(&0);
                let needs = self.spectrogram_cache.get(&track_id).map(|(v, _)| *v != version).unwrap_or(true);
                if needs {
                    let mono: Vec<f32> = if track.channels.is_empty() { Vec::new() } else {
                        (0..track.frames()).map(|i| track.channels.iter().map(|ch| ch[i]).sum::<f32>() / track.channels.len() as f32).collect()
                    };
                    let spec = spectral::spectrogram(&mono, track.sample_rate, 2048, 512);
                    self.spectrogram_cache.insert(track_id, (version, spec));
                }
                if let Some((_, spec)) = self.spectrogram_cache.get(&track_id) {
                    let nyquist_hz = track.sample_rate as f32 / 2.0;
                    let rows = 48usize;
                    let mut x = spec_rect.left();
                    while x < spec_rect.right() {
                        let frame = ((frame_at_x(x) - track.offset_frames as f64) / spec.hop as f64).floor();
                        if frame >= 0.0 && (frame as usize) < spec.frames() {
                            let mags = &spec.magnitudes_db[frame as usize];
                            for row in 0..rows {
                                let frac = row as f32 / rows as f32;
                                let freq = (20.0f32.ln() + frac * (nyquist_hz.ln() - 20.0f32.ln())).exp();
                                let bin = ((freq / nyquist_hz) * (spec.bins() - 1) as f32) as usize;
                                let db = mags.get(bin).copied().unwrap_or(-120.0);
                                let t = ((db + 90.0) / 90.0).clamp(0.0, 1.0);
                                let color = egui::Color32::from_rgb(
                                    (t * 255.0) as u8,
                                    (t * t * 220.0) as u8,
                                    ((1.0 - t) * 180.0) as u8,
                                );
                                let cell_h = spec_rect.height() / rows as f32;
                                let y = spec_rect.bottom() - (row as f32 + 1.0) * cell_h;
                                painter.rect_filled(egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(2.0, cell_h + 1.0)), 0.0, color);
                            }
                        }
                        x += 2.0;
                    }
                    if let Some((low, high)) = self.freq_selection {
                        let y_of = |freq: f32| spec_rect.bottom() - ((freq.ln() - 20.0f32.ln()) / (nyquist_hz.ln() - 20.0f32.ln())).clamp(0.0, 1.0) * spec_rect.height();
                        painter.rect_stroke(
                            egui::Rect::from_min_max(egui::pos2(spec_rect.left(), y_of(high)), egui::pos2(spec_rect.right(), y_of(low))),
                            0.0, egui::Stroke::new(1.5_f32, egui::Color32::YELLOW));
                    }
                }
            }
            // Clip boundaries and names.
            for (clip_index, clip) in track.clips.iter().enumerate() {
                let x = x_at_frame((track.offset_frames + clip.start_frames) as f64);
                if x >= rect.left() && x <= rect.right() {
                    painter.line_segment([egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(120, 120, 160)));
                    // The first clip's name is the title inside the
                    // clip top-left; later clips are named at their
                    // boundary.
                    if clip_index > 0 {
                        painter.text(egui::pos2(x + 4.0, rect.top() + 3.0), egui::Align2::LEFT_TOP,
                            &clip.name, egui::FontId::proportional(10.5), egui::Color32::from_rgb(60, 60, 90));
                    }
                }
            }
            if let Some((sel_start, sel_end)) = self.selection_range() {
                let x1 = x_at_frame(sel_start as f64).clamp(rect.left(), rect.right());
                let x2 = x_at_frame(sel_end as f64).clamp(rect.left(), rect.right());
                if x2 > x1 {
                    painter.rect_filled(
                        egui::Rect::from_min_max(egui::pos2(x1, rect.top()), egui::pos2(x2, rect.bottom())),
                        0.0,
                        egui::Color32::from_rgba_unmultiplied(140, 175, 230, 55),
                    );
                }
            }
            // Automation envelopes.
            if self.show_envelopes {
                let points = if self.pan_envelope_mode { &track.pan_envelope } else { &track.gain_envelope };
                let y_of = |value: f32| {
                    if self.pan_envelope_mode {
                        rect.center().y - value.clamp(-1.0, 1.0) * rect.height() / 2.0
                    } else {
                        rect.bottom() - value.clamp(0.0, 2.0) / 2.0 * rect.height()
                    }
                };
                let mut line: Vec<egui::Pos2> = Vec::new();
                if points.is_empty() {
                    let y = y_of(if self.pan_envelope_mode { 0.0 } else { 1.0 });
                    line.push(egui::pos2(rect.left(), y));
                    line.push(egui::pos2(rect.right(), y));
                }
                for (frame, value) in points {
                    let x = x_at_frame((track.offset_frames + frame) as f64);
                    line.push(egui::pos2(x, y_of(*value)));
                    painter.circle_filled(egui::pos2(x, y_of(*value)), 4.0, egui::Color32::from_rgb(200, 60, 40));
                }
                painter.add(egui::Shape::line(line, egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(200, 60, 40))));
            }

            let peaks = if (track.spectrogram && !track.multi_view)
                || track.kind != TrackKind::Wave
            {
                Rc::new(Vec::new())
            } else {
                self.channel_peaks(&track)
            };
            let wave_rect = if track.multi_view {
                egui::Rect::from_min_max(rect.left_top(), egui::pos2(rect.right(), rect.center().y))
            } else {
                rect
            };
            let lane_height = wave_rect.height() / channels as f32;
            for (ch, channel_peaks) in peaks.iter().enumerate() {
                let lane_top = wave_rect.top() + lane_height * ch as f32;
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
                for (value, text) in [(1.0f32, "1"), (0.0, "0"), (-1.0, "-1")] {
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
                // One vertical line per pixel column: solid saturated
                // waveform on the pale clip background, white gaps at
                // silence, as sampled from the reference.
                let peak_color = egui::Color32::from_rgb(99, 98, 210);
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
                        painter.rect_filled(
                            egui::Rect::from_min_max(
                                egui::pos2(x, y_top),
                                egui::pos2(x + 1.0, y_bottom.max(y_top + 1.0)),
                            ),
                            0.0,
                            peak_color,
                        );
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

            let alt_down = ui.input(|i| i.modifiers.alt);
            if response.clicked() {
                self.selected_track = Some(track_id);
                if let Some(pos) = response.interact_pointer_pos() {
                    if self.show_envelopes {
                        let frame = (frame_at_x(pos.x) - track.offset_frames as f64).max(0.0) as usize;
                        let value = if self.pan_envelope_mode {
                            ((rect.center().y - pos.y) / (rect.height() / 2.0)).clamp(-1.0, 1.0)
                        } else {
                            ((rect.bottom() - pos.y) / rect.height() * 2.0).clamp(0.0, 2.0)
                        };
                        self.snapshot_named("Envelope Point");
                        if let Some(t) = self.project.track_mut(track_id) {
                            let points = if self.pan_envelope_mode { &mut t.pan_envelope } else { &mut t.gain_envelope };
                            if let Some(existing) = points.iter_mut().find(|(f, _)| f.abs_diff(frame) < track.sample_rate as usize / 20) {
                                *existing = (frame, value);
                            } else {
                                points.push((frame, value));
                                points.sort_by_key(|(f, _)| *f);
                            }
                        }
                        self.dirty = true;
                        self.status = "Envelope point added. Right-click waveform clears envelope points near the click.".to_string();
                    } else {
                        self.playhead_frame = self.snap_frame(frame_at_x(pos.x).max(0.0) as usize) as f64;
                        self.selection = None;
                    }
                }
            }
            if response.secondary_clicked() && self.show_envelopes {
                if let Some(pos) = response.interact_pointer_pos() {
                    let frame = (frame_at_x(pos.x) - track.offset_frames as f64).max(0.0) as usize;
                    self.snapshot_named("Delete Envelope Point");
                    if let Some(t) = self.project.track_mut(track_id) {
                        let points = if self.pan_envelope_mode { &mut t.pan_envelope } else { &mut t.gain_envelope };
                        points.retain(|(f, _)| f.abs_diff(frame) >= track.sample_rate as usize / 10);
                    }
                    self.dirty = true;
                }
            }
            if response.drag_started() {
                self.selected_track = Some(track_id);
                if let Some(pos) = response.interact_pointer_pos() {
                    let frame = self.snap_frame(frame_at_x(pos.x).max(0.0) as usize);
                    self.selection = Some((frame, frame));
                    self.playhead_frame = frame as f64;
                    if track.spectrogram {
                        let nyquist_hz = track.sample_rate as f32 / 2.0;
                        let frac = ((rect.bottom() - pos.y) / rect.height()).clamp(0.0, 1.0);
                        let freq = (20.0f32.ln() + frac * (nyquist_hz.ln() - 20.0f32.ln())).exp();
                        self.freq_selection = Some((freq, freq));
                    }
                }
            }
            if response.dragged() {
                if let Some(pos) = response.interact_pointer_pos() {
                    if alt_down {
                        // Move the whole track content (clip move).
                        let delta = response.drag_delta().x as f64 / px_per_frame;
                        if let Some(t) = self.project.track_mut(track_id) {
                            let new_offset = (t.offset_frames as f64 + delta).max(0.0);
                            t.offset_frames = new_offset as usize;
                        }
                        self.dirty = true;
                        self.status = "Moved clip (Alt+drag)".to_string();
                    } else {
                        let frame = self.snap_frame(frame_at_x(pos.x).max(0.0) as usize);
                        if let Some((start, _)) = self.selection {
                            self.selection = Some((start.min(frame), start.max(frame)));
                        }
                        if track.spectrogram {
                            let nyquist_hz = track.sample_rate as f32 / 2.0;
                            let frac = ((rect.bottom() - pos.y) / rect.height()).clamp(0.0, 1.0);
                            let freq = (20.0f32.ln() + frac * (nyquist_hz.ln() - 20.0f32.ln())).exp();
                            if let Some((start_freq, _)) = self.freq_selection {
                                self.freq_selection = Some((start_freq.min(freq), start_freq.max(freq)));
                                self.status = format!("Frequency selection {:.0} to {:.0} Hz. Use Effect > Spectral Delete/Filter.", start_freq.min(freq), start_freq.max(freq));
                            }
                        }
                    }
                }
            }
        });
        ui.add_space(4.0);
    }
}

impl RuAudacityApp {
    fn show_panel(&mut self, ctx: &egui::Context, panel: &'static str) -> bool {
        let mut open = true;
        egui::Window::new(panel)
            .open(&mut open)
            .default_width(560.0)
            .show(ctx, |ui| match panel {
                "Metadata" => {
                    let m = &mut self.project.metadata;
                    for (label, value) in [
                        ("Title", &mut m.title),
                        ("Artist", &mut m.artist),
                        ("Album", &mut m.album),
                        ("Track Number", &mut m.track_number),
                        ("Year", &mut m.year),
                        ("Genre", &mut m.genre),
                        ("Comments", &mut m.comments),
                    ] {
                        ui.horizontal(|ui| {
                            ui.label(label);
                            ui.text_edit_singleline(value);
                        });
                    }
                    ui.label("Written as ID3 tags in MP3 and Vorbis comments in FLAC/OGG exports.");
                    if ui.button("Done").clicked() {
                        self.dirty = true;
                        self.status = "Metadata updated".to_string();
                    }
                }
                "History" => {
                    ui.label("Click a step to jump to it.");
                    let undo_labels = self.undo_labels.clone();
                    let redo_labels = self.redo_labels.clone();
                    for (i, label) in undo_labels.iter().enumerate() {
                        if ui.button(format!("{}. {label}", i + 1)).clicked() {
                            let steps = undo_labels.len() - i;
                            for _ in 0..steps {
                                self.undo();
                            }
                        }
                    }
                    ui.strong("Current state");
                    for (i, label) in redo_labels.iter().rev().enumerate() {
                        if ui.button(format!("Redo: {label}")).clicked() {
                            for _ in 0..=i {
                                self.redo();
                            }
                        }
                    }
                    if undo_labels.is_empty() && redo_labels.is_empty() {
                        ui.label("No edits yet.");
                    }
                }
                "Labels" => {
                    let mut delete: Option<usize> = None;
                    for (i, marker) in self.project.markers.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut marker.time_sec).speed(0.1).suffix(" s"));
                            ui.text_edit_singleline(&mut marker.label);
                            if ui.button("Delete").clicked() {
                                delete = Some(i);
                            }
                        });
                    }
                    if let Some(i) = delete {
                        self.snapshot_named("Delete Label");
                        self.project.markers.remove(i);
                        self.dirty = true;
                    }
                    if ui.button("Add Label at Playhead").clicked() {
                        self.snapshot_named("Add Label");
                        self.project.markers.push(Marker {
                            time_sec: self.playhead_frame / self.project.sample_rate as f64,
                            label: format!("Label {}", self.project.markers.len() + 1),
                        });
                        self.dirty = true;
                    }
                    self.project.markers.sort_by(|a, b| a.time_sec.partial_cmp(&b.time_sec).unwrap_or(std::cmp::Ordering::Equal));
                }
                "Clips" => {
                    if let Some(id) = self.selected_track {
                        if let Some(track) = self.project.track_mut(id) {
                            if track.clips.is_empty() {
                                ui.label("No clips yet. Use Tracks > Split Clip at Playhead.");
                            }
                            for clip in &mut track.clips {
                                ui.horizontal(|ui| {
                                    ui.text_edit_singleline(&mut clip.name);
                                    ui.label(format!("start {:.2} s, length {:.2} s",
                                        clip.start_frames as f64 / track.sample_rate as f64,
                                        clip.length_frames as f64 / track.sample_rate as f64));
                                });
                            }
                        }
                    } else {
                        ui.label("Select a track first.");
                    }
                    ui.label("Alt+drag a clip in the timeline to move it. Trim from the Tracks menu.");
                }
                "Tempo" => {
                    ui.label("Tempo map points (time track). Beat lines appear on the ruler.");
                    let mut delete: Option<usize> = None;
                    let tempo_len = self.project.tempo_points.len();
                    for (i, point) in self.project.tempo_points.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut point.time_sec).speed(0.1).suffix(" s"));
                            ui.add(egui::DragValue::new(&mut point.bpm).speed(1.0).range(20.0..=300.0).suffix(" BPM"));
                            if ui.button("Delete").clicked() && tempo_len > 1 {
                                delete = Some(i);
                            }
                        });
                    }
                    if let Some(i) = delete {
                        self.project.tempo_points.remove(i);
                        self.dirty = true;
                    }
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut self.tempo_bpm).range(20.0..=300.0).suffix(" BPM"));
                        if ui.button("Add Point at Playhead").clicked() {
                            self.snapshot_named("Tempo Point");
                            self.project.tempo_points.push(ruaudacity_core::model::TempoPoint {
                                time_sec: self.playhead_frame / self.project.sample_rate as f64,
                                bpm: self.tempo_bpm,
                            });
                            self.project.tempo_points.sort_by(|a, b| a.time_sec.partial_cmp(&b.time_sec).unwrap_or(std::cmp::Ordering::Equal));
                            self.dirty = true;
                        }
                    });
                }
                "Realtime" => {
                    let Some(id) = self.selected_track else {
                        ui.label("Select a track first.");
                        return;
                    };
                    let track_name = self.project.track(id).map(|t| t.name.clone()).unwrap_or_default();
                    ui.heading(format!("Realtime effects: {track_name}"));
                    ui.label("Applied non-destructively in playback and export, in order.");
                    let mut action: Option<(usize, &str)> = None;
                    if let Some(track) = self.project.track_mut(id) {
                        for (i, slot) in track.realtime.iter_mut().enumerate() {
                            ui.horizontal(|ui| {
                                ui.checkbox(&mut slot.bypass, "Bypass");
                                ui.strong(&slot.name);
                                if ui.button("Up").clicked() { action = Some((i, "up")); }
                                if ui.button("Down").clicked() { action = Some((i, "down")); }
                                if ui.button("Remove").clicked() { action = Some((i, "remove")); }
                            });
                            for param in &mut slot.params {
                                ui.add(egui::Slider::new(param, -60.0..=60.0));
                            }
                        }
                        if track.realtime.is_empty() {
                            ui.label("No realtime effects yet.");
                        }
                    }
                    if let Some((i, what)) = action {
                        self.snapshot_named("Realtime Effects");
                        if let Some(track) = self.project.track_mut(id) {
                            match what {
                                "remove" => { track.realtime.remove(i); }
                                "up" if i > 0 => track.realtime.swap(i, i - 1),
                                "down" if i + 1 < track.realtime.len() => track.realtime.swap(i, i + 1),
                                _ => {}
                            }
                        }
                        self.dirty = true;
                    }
                    ui.separator();
                    ui.label("Add effect:");
                    ui.horizontal_wrapped(|ui| {
                        for (name, params) in REALTIME_EFFECTS {
                            if ui.button(*name).clicked() {
                                self.snapshot_named("Add Realtime Effect");
                                if let Some(track) = self.project.track_mut(id) {
                                    track.realtime.push(RealtimeSlot {
                                        name: name.to_string(),
                                        params: params.to_vec(),
                                        bypass: false,
                                    });
                                }
                                self.dirty = true;
                            }
                        }
                    });
                }
                "Macros" => {
                    ui.horizontal(|ui| {
                        if ui.button("Apply Fade Ends").clicked() {
                            self.snapshot_named("Macro Fade Ends");
                            match ruaudacity_core::advanced::apply_macro(&mut self.project, &ruaudacity_core::advanced::fade_ends()) {
                                Ok(log) => { self.peak_cache.clear(); self.status = log.join("; "); }
                                Err(e) => self.status = e,
                            }
                        }
                        if ui.button("Apply MP3 Conversion").clicked() {
                            self.snapshot_named("Macro MP3 Conversion");
                            match ruaudacity_core::advanced::apply_macro(&mut self.project, &ruaudacity_core::advanced::mp3_conversion()) {
                                Ok(log) => { self.peak_cache.clear(); self.status = log.join("; "); }
                                Err(e) => self.status = e,
                            }
                        }
                    });
                    ui.label("Macro (Audacity-like text format):");
                    ui.add(egui::TextEdit::multiline(&mut self.macro_text).desired_rows(6).code_editor());
                    ui.horizontal(|ui| {
                        if ui.button("Apply Macro").clicked() {
                            match Macro::from_text(&self.macro_text) {
                                Ok(mac) => {
                                    self.snapshot_named("Apply Macro");
                                    match ruaudacity_core::advanced::apply_macro(&mut self.project, &mac) {
                                        Ok(log) => { self.peak_cache.clear(); self.dirty = true; self.status = log.join("; "); }
                                        Err(e) => self.status = e,
                                    }
                                }
                                Err(e) => self.status = e,
                            }
                        }
                        if ui.button("Save Macro...").clicked() {
                            self.open_file_dialog(FileMode::MacroSave);
                        }
                        if ui.button("Load Macro...").clicked() {
                            self.open_file_dialog(FileMode::MacroLoad);
                        }
                    });
                    ui.separator();
                    ui.label("Script (same commands as: ruaudacity script <file>):");
                    ui.add(egui::TextEdit::multiline(&mut self.script_text).desired_rows(5).code_editor());
                    if ui.button("Run Script").clicked() {
                        self.snapshot_named("Run Script");
                        match ruaudacity_core::advanced::run_script(&mut self.project, &self.script_text.clone()) {
                            Ok(log) => { self.peak_cache.clear(); self.dirty = true; self.status = log.join("; "); }
                            Err(e) => self.status = e,
                        }
                    }
                }
                "Nyquist" => {
                    ui.label("Nyquist subset interpreter. Generate code creates a track; process code with *track* applies to the selected track selection.");
                    ui.add(egui::TextEdit::multiline(&mut self.nyquist_code).desired_rows(8).code_editor());
                    if ui.button("Run").clicked() {
                        let sr = self.project.sample_rate;
                        let input = self.selected_track.and_then(|id| self.project.track(id)).map(|track| {
                            let range = self.local_range(track);
                            Sound { channels: track.channels.iter().map(|ch| ch[range.0..range.1].to_vec()).collect(), sample_rate: sr }
                        });
                        match nyquist::run_nyquist(&self.nyquist_code.clone(), input, sr) {
                            Ok(NyquistResult::Sound(sound)) => {
                                self.snapshot_named("Nyquist Prompt");
                                let track = Track::new(0, "Nyquist", sound.channels, sr);
                                let id = self.project.add_track(track);
                                self.selected_track = Some(id);
                                self.dirty = true;
                                self.status = "Nyquist result added as a new track".to_string();
                            }
                            Ok(other) => self.status = format!("Nyquist result: {other:?}"),
                            Err(e) => self.status = format!("Nyquist failed: {e}"),
                        }
                    }
                    ui.separator();
                    ui.label(format!("Plug-ins found in {}: {}", config_dir().join("plugins").display(), self.nyquist_plugins.len()));
                    for (plugin, path) in self.nyquist_plugins.clone() {
                        ui.horizontal(|ui| {
                            ui.label(format!("{} ({})", plugin.name, plugin.plugin_type.as_str()));
                            ui.label(path.display().to_string());
                            if ui.button("Run").clicked() {
                                self.run_nyquist_plugin(&plugin.name);
                            }
                        });
                    }
                    if ui.button("Rescan Plug-ins").clicked() {
                        self.nyquist_plugins = scan_nyquist_plugins();
                    }
                }
                "Plugins" => {
                    ui.label("CLAP, VST3, LV2, LADSPA and VST2 plug-ins discovered in standard folders.");
                    ui.label("Native hosting processes audio in-process for VST3, CLAP, LV2, LADSPA and VST2. Audio Unit is macOS-only and Vamp is analysis-only; both report honestly instead of faking audio.");
                    if ui.button("Rescan").clicked() {
                        self.plugins = compat::scan_plugins();
                    }
                    if self.plugins.is_empty() {
                        ui.label("No plug-ins found.");
                    }
                    let plugins = self.plugins.clone();
                    for plugin in &plugins {
                        ui.separator();
                        ui.strong(format!("{} [{}]", plugin.name, plugin.format.label()));
                        ui.label(plugin.path.display().to_string());
                        for param in compat::plugin_parameters(plugin) {
                            ui.label(format!("  {} (default {:?})", param.name, param.default));
                        }
                        if ui.button(format!("Process Selection with {}", plugin.name)).clicked() {
                            let mut channels: Vec<Vec<f32>> = Vec::new();
                            match compat::process_plugin_offline(plugin, &mut channels, self.project.sample_rate) {
                                Ok(()) => self.status = "Plug-in processed selection".to_string(),
                                Err(e) => self.status = format!("{e}"),
                            }
                        }
                    }
                }
                "PlotSpectrum" => {
                    let Some(id) = self.selected_track.or_else(|| self.project.tracks.first().map(|t| t.id)) else {
                        ui.label("No track to analyze.");
                        return;
                    };
                    let Some(track) = self.project.track(id).cloned() else { return };
                    let range = self.local_range(&track);
                    let mono: Vec<f32> = if track.channels.is_empty() {
                        Vec::new()
                    } else {
                        (range.0..range.1).map(|i| track.channels.iter().map(|ch| ch[i]).sum::<f32>() / track.channels.len() as f32).collect()
                    };
                    let points = spectral::plot_spectrum(&mono, track.sample_rate, 4096, 240);
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(520.0, 260.0), egui::Sense::hover());
                    let painter = ui.painter();
                    painter.rect_filled(rect, 2.0, egui::Color32::from_rgb(250, 250, 250));
                    painter.rect_stroke(rect, 2.0, egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(150, 150, 150)));
                    for db in [0.0f32, -30.0, -60.0, -90.0] {
                        let y = rect.bottom() - (db + 100.0) / 100.0 * rect.height();
                        painter.line_segment([egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
                            egui::Stroke::new(0.5_f32, egui::Color32::from_rgb(210, 210, 210)));
                        painter.text(egui::pos2(rect.left() + 3.0, y), egui::Align2::LEFT_CENTER,
                            format!("{db:.0} dB"), egui::FontId::proportional(9.0), egui::Color32::from_rgb(90, 90, 90));
                    }
                    let nyquist_hz = track.sample_rate as f32 / 2.0;
                    for freq in [100.0f32, 1000.0, 10000.0] {
                        if freq < nyquist_hz {
                            let x = rect.left() + (freq.ln() - 20.0f32.ln()) / (nyquist_hz.ln() - 20.0f32.ln()) * rect.width();
                            painter.text(egui::pos2(x, rect.bottom() - 2.0), egui::Align2::CENTER_BOTTOM,
                                if freq >= 1000.0 { format!("{:.0}k", freq / 1000.0) } else { format!("{freq:.0}") },
                                egui::FontId::proportional(9.0), egui::Color32::from_rgb(90, 90, 90));
                        }
                    }
                    let line: Vec<egui::Pos2> = points.iter().map(|(freq, db)| {
                        let x = rect.left() + (freq.ln() - 20.0f32.ln()) / (nyquist_hz.ln() - 20.0f32.ln()) * rect.width();
                        let y = rect.bottom() - ((db + 100.0) / 100.0).clamp(0.0, 1.0) * rect.height();
                        egui::pos2(x, y)
                    }).collect();
                    painter.add(egui::Shape::line(line, egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(40, 90, 180))));
                    if let Some((freq, db)) = points.iter().max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal)) {
                        ui.label(format!("Peak: {freq:.1} Hz at {db:.1} dB"));
                    }
                }
                "Preferences" => {
                    let categories = ["Devices", "Playback", "Recording", "Quality", "Interface", "Tracks", "Import/Export", "Shortcuts"];
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            for (i, name) in categories.iter().enumerate() {
                                if ui.selectable_label(self.pref_category == i, *name).clicked() {
                                    self.pref_category = i;
                                }
                            }
                        });
                        ui.separator();
                        ui.vertical(|ui| {
                            match self.pref_category {
                                0 => {
                                    ui.label("Input device (empty = system default):");
                                    ui.text_edit_singleline(&mut self.prefs.devices.input_device);
                                    ui.label("Output device (empty = system default):");
                                    ui.text_edit_singleline(&mut self.prefs.devices.output_device);
                                }
                                1 => {
                                    ui.add(egui::Slider::new(&mut self.prefs.playback.buffer_ms, 10..=1000).text("Buffer (ms)"));
                                    ui.checkbox(&mut self.prefs.playback.software_playthrough, "Software playthrough");
                                }
                                2 => {
                                    ui.checkbox(&mut self.prefs.recording.sound_activated, "Sound activated recording");
                                    ui.add(egui::Slider::new(&mut self.prefs.recording.threshold_db, -80.0..=0.0).text("Threshold (dB)"));
                                }
                                3 => {
                                    ui.add(egui::Slider::new(&mut self.prefs.quality.default_sample_rate, 8000..=192000).text("Default sample rate (Hz)"));
                                }
                                4 => {
                                    ui.label("Theme:");
                                    for (theme, name) in [(Theme::Light, "Light"), (Theme::Dark, "Dark"), (Theme::HighContrast, "High Contrast")] {
                                        if ui.radio(self.prefs.interface.theme == theme, name).clicked() {
                                            self.prefs.interface.theme = theme;
                                            self.theme_applied = None;
                                        }
                                    }
                                    ui.label("Language:");
                                    ui.text_edit_singleline(&mut self.prefs.interface.language);
                                }
                                5 => {
                                    ui.checkbox(&mut self.prefs.tracks.show_spectrogram_default, "Show spectrogram by default");
                                    ui.add(egui::Slider::new(&mut self.prefs.tracks.waveform_db_range, 24.0..=96.0).text("Waveform dB range"));
                                    ui.checkbox(&mut self.prefs.snap_enabled, "Snap guides");
                                    ui.add(egui::Slider::new(&mut self.prefs.autosave_minutes, 0..=60).text("Autosave (minutes, 0 = off)"));
                                }
                                6 => {
                                    ui.add(egui::Slider::new(&mut self.prefs.import_export.export_bitrate_kbps, 64..=320).text("MP3 bitrate (kbps)"));
                                    ui.label("Export format follows the file extension: wav, mp3, flac, ogg, aiff.");
                                }
                                _ => {
                                    ui.label("One shortcut per line: Action=Key (for example Play=F5, Export=Ctrl+Shift+E).");
                                    if self.shortcut_edit.is_empty() && !self.prefs.shortcuts.is_empty() {
                                        self.shortcut_edit = self.prefs.shortcuts.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("\n");
                                    }
                                    ui.add(egui::TextEdit::multiline(&mut self.shortcut_edit).desired_rows(6).code_editor());
                                    ui.label("Actions: Play, Record, Undo, Redo, Cut, Copy, Paste, Delete, SelectAll, Save, Open, Export, Label.");
                                }
                            }
                        });
                    });
                    if ui.button("Save Preferences").clicked() {
                        self.prefs.shortcuts.clear();
                        for line in self.shortcut_edit.lines() {
                            if let Some((action, key)) = line.split_once('=') {
                                self.prefs.shortcuts.insert(action.trim().to_string(), key.trim().to_string());
                            }
                        }
                        self.mp3_bitrate = self.prefs.import_export.export_bitrate_kbps;
                        match self.prefs.save() {
                            Ok(()) => self.status = format!("Preferences saved to {}", Preferences::config_path().display()),
                            Err(e) => self.status = e,
                        }
                    }
                }
                _ => {
                    ui.label("Unknown panel.");
                }
            });
        open
    }
}

impl RuAudacityApp {
    fn show_dialog(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        if self.logo_texture.is_none() {
            if let Some((rgba, width, height)) = decode_logo() {
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [width as usize, height as usize],
                    &rgba,
                );
                self.logo_texture =
                    Some(ctx.load_texture("ruaudacity-logo", image, egui::TextureOptions::LINEAR));
            }
        }
        let logo_texture = self.logo_texture.clone();
        let mut keep_open = true;
        let mut reopen: Option<Dialog> = None;
        match dialog {
            Dialog::About => {
                egui::Window::new("About ruAudacity")
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        if let Some(texture) = &logo_texture {
                            ui.vertical_centered(|ui| {
                                ui.image((texture.id(), egui::vec2(96.0, 96.0)));
                            });
                        }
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
                let mut get_profile = false;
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
                                ui.add(egui::Slider::new(&mut effect.a, -36.0..=-6.0).text("Target loudness (LUFS)"));
                                ui.label("K-weighted LUFS (ITU-R BS.1770 style gating), ceiling -1 dBFS.");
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
                            "Noise Reduction" => {
                                ui.label("Step 1: select noise only, then Get Noise Profile. Step 2: select audio and Apply.");
                                if ui.button("Get Noise Profile").clicked() {
                                    get_profile = true;
                                }
                                ui.add(egui::Slider::new(&mut effect.a, 0.0..=48.0).text("Noise reduction (dB)"));
                                ui.add(egui::Slider::new(&mut effect.b, 0.0..=24.0).text("Sensitivity (dB)"));
                                ui.add(egui::Slider::new(&mut effect.c, 0.0..=12.0).text("Frequency smoothing (bands)"));
                            }
                            "Graphic EQ" => {
                                let bands = ["31", "62", "125", "250", "500", "1k", "2k", "4k", "8k", "16k"];
                                ui.horizontal(|ui| {
                                    for (i, band) in bands.iter().enumerate() {
                                        ui.vertical(|ui| {
                                            ui.add(egui::Slider::new(&mut effect.gains[i], -24.0..=24.0).vertical());
                                            ui.label(*band);
                                        });
                                    }
                                });
                            }
                            "Filter Curve EQ" => {
                                ui.label("Drag points to draw the EQ curve. Click to add a point.");
                                let (rect, response) = ui.allocate_exact_size(egui::vec2(460.0, 180.0), egui::Sense::click_and_drag());
                                let painter = ui.painter();
                                painter.rect_filled(rect, 2.0, egui::Color32::from_rgb(250, 250, 250));
                                painter.rect_stroke(rect, 2.0, egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(150, 150, 150)));
                                let zero_y = rect.center().y;
                                painter.line_segment([egui::pos2(rect.left(), zero_y), egui::pos2(rect.right(), zero_y)],
                                    egui::Stroke::new(0.5_f32, egui::Color32::from_rgb(180, 180, 180)));
                                let to_pos = |freq: f32, db: f32| {
                                    let x = rect.left() + (freq.ln() - 20.0f32.ln()) / (20000.0f32.ln() - 20.0f32.ln()) * rect.width();
                                    let y = zero_y - db / 24.0 * (rect.height() / 2.0);
                                    egui::pos2(x, y)
                                };
                                let line: Vec<egui::Pos2> = effect.points.iter().map(|(f, db)| to_pos(*f, *db)).collect();
                                painter.add(egui::Shape::line(line, egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(40, 90, 180))));
                                for (freq, db) in &effect.points {
                                    painter.circle_filled(to_pos(*freq, *db), 4.0, egui::Color32::from_rgb(200, 60, 40));
                                }
                                if response.dragged() || response.clicked() {
                                    if let Some(pos) = response.interact_pointer_pos() {
                                        let frac = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
                                        let freq = (20.0f32.ln() + frac * (20000.0f32.ln() - 20.0f32.ln())).exp();
                                        let db = ((zero_y - pos.y) / (rect.height() / 2.0) * 24.0).clamp(-24.0, 24.0);
                                        if let Some(point) = effect.points.iter_mut().min_by(|a, b| (a.0.ln() - freq.ln()).abs().partial_cmp(&(b.0.ln() - freq.ln()).abs()).unwrap_or(std::cmp::Ordering::Equal)) {
                                            if (point.0.ln() - freq.ln()).abs() < 0.35 {
                                                *point = (freq, db);
                                            } else if response.clicked() {
                                                effect.points.push((freq, db));
                                            }
                                        }
                                        effect.points.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
                                    }
                                }
                                ui.label(format!("{} points", effect.points.len()));
                            }
                            "Adjustable Fade" => {
                                ui.add(egui::Slider::new(&mut effect.a, 0.1..=4.0).text("Curve exponent"));
                                let mut fade_out = effect.b >= 0.5;
                                ui.checkbox(&mut fade_out, "Fade out (unchecked = fade in)");
                                effect.b = if fade_out { 1.0 } else { 0.0 };
                            }
                            "Crossfade Clips" => {
                                ui.add(egui::Slider::new(&mut effect.a, 0.05..=10.0).text("Crossfade length (seconds)"));
                            }
                            "Crossfade Tracks" => {
                                ui.label("Fades the first track out and the second track in over the selection.");
                            }
                            "Delay" => {
                                ui.add(egui::Slider::new(&mut effect.a, 0.05..=2.0).text("Delay time (seconds)"));
                                ui.add(egui::Slider::new(&mut effect.b, 0.0..=0.95).text("Feedback"));
                                ui.add(egui::Slider::new(&mut effect.c, 0.0..=1.0).text("Mix"));
                            }
                            "Legacy Compressor" | "Multiband Compressor" => {
                                ui.add(egui::Slider::new(&mut effect.a, -60.0..=0.0).text("Threshold (dB)"));
                                ui.add(egui::Slider::new(&mut effect.b, 1.0..=20.0).text("Ratio"));
                                ui.add(egui::Slider::new(&mut effect.c, 0.0..=24.0).text("Makeup gain (dB)"));
                            }
                            "Lookahead Limiter" => {
                                ui.add(egui::Slider::new(&mut effect.a, -24.0..=0.0).text("Ceiling (dB)"));
                            }
                            "Spectral Delete" | "Spectral Filter" => {
                                ui.label("Drag in a spectrogram view to select frequencies, or set the band here.");
                                ui.add(egui::Slider::new(&mut effect.a, 20.0..=16000.0).logarithmic(true).text("Low frequency (Hz)"));
                                ui.add(egui::Slider::new(&mut effect.b, 20.0..=20000.0).logarithmic(true).text("High frequency (Hz)"));
                                if effect.kind == "Spectral Filter" {
                                    ui.add(egui::Slider::new(&mut effect.c, -48.0..=24.0).text("Gain (dB)"));
                                }
                            }
                            "Repair" => {
                                ui.label("Interpolates over the middle of the selection. Select a short damaged region first.");
                            }
                            "Studio Fade Out" => {
                                ui.label("Exponential studio-style fade to silence over the selection.");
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
                if get_profile {
                    if let Some(id) = self
                        .selected_track
                        .or_else(|| self.project.tracks.first().map(|t| t.id))
                    {
                        if let Some(track) = self.project.track(id).cloned() {
                            let range = self.local_range(&track);
                            self.noise_profile = Some(spectral::estimate_noise_profile(
                                &track.channels,
                                track.sample_rate,
                                range.0,
                                range.1,
                                2048,
                            ));
                            self.status = "Noise profile captured. Now select the audio and Apply Noise Reduction.".to_string();
                        }
                    }
                    reopen = Some(Dialog::Effect(effect));
                } else if apply {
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
                        if generate.kind == "Pluck" {
                            ui.add(
                                egui::Slider::new(&mut generate.freq, 40.0..=2000.0)
                                    .logarithmic(true)
                                    .text("Pitch (Hz)"),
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
                    FileMode::ExportMultiple => "Export Multiple (file name prefix)",
                    FileMode::SampleData => "Sample Data Export",
                    FileMode::SaveMidi => "Export MIDI",
                    FileMode::MacroLoad => "Load Macro",
                    FileMode::MacroSave => "Save Macro",
                    FileMode::ImportRaw => "Import Raw Data (16-bit LE stereo, project rate)",
                    FileMode::ExportSelection => "Export Selection",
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
                                            matches!(
                                                ext.as_str(),
                                                "wav"
                                                    | "mp3"
                                                    | "flac"
                                                    | "ogg"
                                                    | "aiff"
                                                    | "aif"
                                                    | "m4a"
                                                    | "aac"
                                                    | "mid"
                                                    | "midi"
                                                    | "aup3"
                                                    | "aup4"
                                            )
                                        }
                                        FileMode::OpenProject => {
                                            matches!(ext.as_str(), "ruaudacity" | "aup3" | "aup4")
                                        }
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
                        if matches!(
                            file.mode,
                            FileMode::ExportMix
                                | FileMode::ExportTrack
                                | FileMode::ExportMultiple
                                | FileMode::ExportSelection
                        ) {
                            ui.label("Format follows the extension: .wav .mp3 .flac .ogg .aiff");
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
                            ui.add(
                                egui::Slider::new(&mut self.mp3_bitrate, 64..=320)
                                    .text("MP3 bitrate (kbps)"),
                            );
                            ui.add(
                                egui::Slider::new(&mut self.flac_level, 0..=8)
                                    .text("FLAC compression level"),
                            );
                            ui.add(
                                egui::Slider::new(&mut self.ogg_quality, -1.0..=10.0)
                                    .text("OGG quality"),
                            );
                        }
                        ui.horizontal(|ui| {
                            let confirm_label = match file.mode {
                                FileMode::OpenAudio
                                | FileMode::OpenProject
                                | FileMode::ImportRaw => "Open",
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
                        FileMode::ExportMultiple => self.export_multiple_to(&path),
                        FileMode::SampleData => self.export_sample_data_to(&path),
                        FileMode::SaveMidi => self.export_midi_to(&path),
                        FileMode::MacroSave => {
                            match Macro::from_text(&self.macro_text.clone())
                                .and_then(|mac| mac.save_to_path(&path))
                            {
                                Ok(()) => self.status = format!("Saved macro {}", path.display()),
                                Err(e) => self.status = e,
                            }
                        }
                        FileMode::ImportRaw => self.import_raw(&path),
                        FileMode::ExportSelection => self.export_selection_to(&path),
                        FileMode::MacroLoad => match Macro::load_from_path(&path) {
                            Ok(mac) => {
                                self.macro_text = mac.to_text();
                                self.dialog = Some(Dialog::Panel("Macros"));
                                self.status = format!("Loaded macro {}", mac.name);
                            }
                            Err(e) => self.status = e,
                        },
                    }
                } else if !cancel {
                    reopen = Some(Dialog::File(file));
                }
            }
            Dialog::PluginEffect(mut plugin_dialog) => {
                let mut apply = false;
                let mut cancel = false;
                let mut add_realtime = false;
                egui::Window::new(format!(
                    "[{}] {}",
                    plugin_dialog.plugin.format.label(),
                    plugin_dialog.plugin.name
                ))
                .collapsible(false)
                .resizable(true)
                .show(ctx, |ui| {
                    ui.label(plugin_dialog.plugin.path.display().to_string());
                    if plugin_dialog.plugin.parameters.is_empty() {
                        ui.label("This plug-in exposes no parameters.");
                    }
                    egui::ScrollArea::vertical()
                        .max_height(360.0)
                        .show(ui, |ui| {
                            for (param, value) in plugin_dialog
                                .plugin
                                .parameters
                                .iter()
                                .zip(plugin_dialog.values.iter_mut())
                            {
                                let label = if param.units.is_empty() {
                                    param.name.clone()
                                } else {
                                    format!("{} ({})", param.name, param.units)
                                };
                                ui.add(egui::Slider::new(value, param.min..=param.max).text(label));
                            }
                        });
                    ui.horizontal(|ui| {
                        if ui.button("Apply to Selection").clicked() {
                            apply = true;
                        }
                        if ui.button("Add to Realtime Stack").clicked() {
                            add_realtime = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                });
                if apply {
                    self.apply_plugin_dialog(&plugin_dialog);
                } else if add_realtime {
                    if let Some(id) = self.selected_track {
                        self.snapshot_named("Add Realtime Plug-in");
                        if let Some(track) = self.project.track_mut(id) {
                            track.realtime.push(RealtimeSlot {
                                name: format!("Plugin: {}", plugin_dialog.plugin.name),
                                params: plugin_dialog.values.iter().map(|v| *v as f32).collect(),
                                bypass: false,
                            });
                        }
                        self.dirty = true;
                        self.status = format!(
                            "Added {} to realtime stack (bypass in Effects sidebar)",
                            plugin_dialog.plugin.name
                        );
                    } else {
                        self.status = "Select a track first".to_string();
                    }
                } else if !cancel {
                    reopen = Some(Dialog::PluginEffect(plugin_dialog));
                }
            }
            Dialog::Panel("Realtime") => {
                // Realtime Effects is a left sidebar now, not a dialog.
                self.show_fx_sidebar = true;
            }
            Dialog::Panel(panel) => {
                if self.show_panel(ctx, panel) {
                    reopen = Some(Dialog::Panel(panel));
                }
            }
        }
        if self.dialog.is_none() {
            self.dialog = reopen;
        }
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
            "Beat Finder" => {
                let Some(id) = self
                    .selected_track
                    .or_else(|| self.project.tracks.first().map(|t| t.id))
                else {
                    return "No track to analyze".to_string();
                };
                let Some(track) = self.project.track(id).cloned() else {
                    return "No track to analyze".to_string();
                };
                let beats = effects2::beat_finder(
                    &track.channels,
                    track.sample_rate,
                    effects2::BeatFinderParams::default(),
                );
                self.snapshot_named("Beat Finder");
                let base = track.offset_frames as f64 / track.sample_rate as f64;
                for (i, beat) in beats.iter().enumerate() {
                    self.project.markers.push(Marker {
                        time_sec: base + beat,
                        label: format!("Beat {}", i + 1),
                    });
                }
                self.project
                    .markers
                    .sort_by(|a, b| a.time_sec.partial_cmp(&b.time_sec).unwrap());
                self.dirty = true;
                format!(
                    "Beat Finder found {} beats on {}. Labels added.",
                    beats.len(),
                    track.name
                )
            }
            "Contrast" => {
                if let Some(foreground) = self.contrast_foreground {
                    let background = self
                        .selection_range()
                        .unwrap_or((0, self.project.total_frames()));
                    let rendered = self.rendered_project();
                    let rms_of = |range: (usize, usize)| -> f32 {
                        let mix = mixdown(&rendered, range);
                        if mix.is_empty() {
                            return -90.0;
                        }
                        let mean = mix.iter().map(|s| s * s).sum::<f32>() / mix.len() as f32;
                        dsp::gain_to_db(mean.sqrt())
                    };
                    let fg = rms_of(foreground);
                    let bg = rms_of(background);
                    return format!("Foreground RMS {fg:.2} dB\nBackground RMS {bg:.2} dB\nContrast {:.2} dB (WCAG target for speech is about 20 dB)", fg - bg);
                }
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
