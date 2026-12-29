#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio_engine;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use audio_engine::{AudioEngine, PlayTrack, RecordMode};
use ruaudacity_core::advanced::{Macro, Preferences, RecentFiles, Theme};
use ruaudacity_core::compat::{self, PluginInfo};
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
use ruaudacity_core::quick_fix::{self, QuickFixPreset};
use ruaudacity_core::spectral::{self, NoiseProfile, NoiseReductionParams, Spectrogram};
use ruaudacity_core::{demo_project, edit, load_project, save_project};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const MOD_KEY: &str = if cfg!(target_os = "macos") {
    "Cmd"
} else {
    "Ctrl"
};
const MAX_PX_PER_SEC: f32 = 44_100.0;
const PRECISION_ZOOM_PX_PER_SEC: f32 = 250.0;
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
                println!("OpenWave {VERSION}");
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
                println!("Update checks are disabled in this custom macOS build.");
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
            .with_title("OpenWave")
            .with_icon(window_icon().unwrap_or_default())
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([900.0, 560.0]),
        ..Default::default()
    };
    let result = eframe::run_native(
        "OpenWave",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_visuals(dark_visuals());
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
        eprintln!("OpenWave failed to start: {e}");
        std::process::exit(1);
    }
}

fn print_help() {
    println!("OpenWave {VERSION} — maintained by ZaydelJmz.");
    println!("Based on ruAudacity by AunuCore (GPL-3.0-or-later).");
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
    println!("  ruaudacity update-check     (Disabled in this custom macOS build)");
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

fn dark_visuals() -> egui::Visuals {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = egui::Color32::from_rgb(30, 32, 40);
    visuals.window_fill = egui::Color32::from_rgb(34, 37, 46);
    visuals.extreme_bg_color = egui::Color32::from_rgb(20, 22, 28);
    visuals.faint_bg_color = egui::Color32::from_rgb(40, 44, 54);
    visuals.override_text_color = Some(egui::Color32::from_rgb(228, 232, 240));
    visuals.widgets.noninteractive.bg_fill = egui::Color32::from_rgb(34, 37, 46);
    visuals.widgets.noninteractive.bg_stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(58, 63, 76));
    visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(48, 52, 64);
    visuals.widgets.inactive.weak_bg_fill = egui::Color32::from_rgb(48, 52, 64);
    visuals.widgets.inactive.bg_stroke =
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(72, 78, 94));
    visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(64, 72, 92);
    visuals.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(64, 72, 92);
    visuals.widgets.active.bg_fill = egui::Color32::from_rgb(72, 118, 195);
    visuals.widgets.active.weak_bg_fill = egui::Color32::from_rgb(72, 118, 195);
    visuals.selection.bg_fill = egui::Color32::from_rgb(58, 124, 220);
    visuals.selection.stroke = egui::Stroke::new(1.0_f32, egui::Color32::WHITE);
    visuals.window_stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(72, 78, 94));
    visuals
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingAction {
    Close,
    NewProject,
    OpenProject,
    LoadDemo,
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
    ConfirmUnsaved(PendingAction),
    ConfirmOverwrite(PathBuf, FileMode),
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
    spectrogram_tex_cache: HashMap<u64, (u64, egui::TextureHandle)>,
    last_rec_tenth: u64,
    play_start_frame: usize,
    selection_anchor: Option<usize>,
    drag_cursor_frame: Option<usize>,
    allow_close: bool,
    recording_used_overdub: bool,
    clip_move_track: Option<u64>,
    slider_undo_armed: Option<(u64, &'static str)>,
}

impl Default for RuAudacityApp {
    fn default() -> Self {
        let prefs = {
            let mut prefs = Preferences::load();
            if !Preferences::config_path().exists() {
                prefs.interface.theme = Theme::Dark;
            }
            prefs
        };
        let mut engine = AudioEngine::new();
        engine.set_preferred_devices(&prefs.devices.input_device, &prefs.devices.output_device);
        if let Ok(raw) = std::fs::read_to_string(config_dir().join("record_mode")) {
            engine.set_record_mode(RecordMode::from_key(&raw));
        }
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
            engine,
            dialog: None,
            export_depth: WavBitDepth::Int16,
            peak_cache: HashMap::new(),
            track_versions: HashMap::new(),
            meter_l: 0.0,
            meter_r: 0.0,
            prefs,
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
            spectrogram_tex_cache: HashMap::new(),
            last_rec_tenth: u64::MAX,
            play_start_frame: 0,
            selection_anchor: None,
            drag_cursor_frame: None,
            allow_close: false,
            recording_used_overdub: false,
            clip_move_track: None,
            slider_undo_armed: None,
        }
    }
}

fn scan_nyquist_plugins() -> Vec<(NyquistPlugin, PathBuf)> {
    let mut out = Vec::new();
    let mut dirs = vec![config_dir().join("plugins"), PathBuf::from("plugins")];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            // Inside a macOS .app bundle: Contents/MacOS/ruaudacity -> Contents/Resources/plugins
            dirs.push(parent.join("../Resources/plugins"));
        }
    }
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
        self.play_start_frame = 0;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.peak_cache.clear();
        self.spectrogram_tex_cache.clear();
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
                    self.play_start_frame = 0;
                    self.peak_cache.clear();
                    self.spectrogram_tex_cache.clear();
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
                    self.play_start_frame = 0;
                    self.undo_stack.clear();
                    self.redo_stack.clear();
                    self.peak_cache.clear();
                    self.spectrogram_tex_cache.clear();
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
        } else if slot.name == "AI Noise Reduction (RNNoise)" {
            let strength = slot.params.first().copied().unwrap_or(0.85).clamp(0.0, 1.0);
            quick_fix::ai_denoise_channels(&mut track.channels, track.sample_rate, strength);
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
        // High-zoom precision mode (like original Audacity) and default
        // free selection never lock the cursor to coarse beat blocks.
        if !self.prefs.snap_enabled || self.px_per_sec >= PRECISION_ZOOM_PX_PER_SEC {
            return frame;
        }
        let threshold_f = (self.project.sample_rate as f32 / self.px_per_sec * 8.0) as f64;
        // Beat-grid snap from the bottom toolbar: only attract when the
        // pointer is close to a grid line (within the pixel threshold).
        if self.tempo_bpm > 0.0 && self.snap_division > 0.0 {
            let beat_frames = self.project.sample_rate as f64 * 60.0 / self.tempo_bpm;
            let grid = beat_frames * 4.0 * self.snap_division;
            if grid >= 1.0 {
                let snapped = (frame as f64 / grid).round() * grid;
                if (snapped - frame as f64).abs() <= threshold_f {
                    return snapped.max(0.0) as usize;
                }
            }
        }
        let threshold = threshold_f as usize;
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
            self.spectrogram_tex_cache.clear();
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
            self.spectrogram_tex_cache.clear();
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
        if self.engine.is_recording() {
            self.status = "Stop recording before playing.".to_string();
            return;
        }
        if self.project.tracks.is_empty() {
            self.status = "Nothing to play. Import audio or load the demo project.".to_string();
            return;
        }
        if self.engine.is_paused() {
            self.engine.pause();
            self.status = "Playing.".to_string();
            return;
        }
        let has_master_fx = self.project.master_enabled
            && self.project.master_realtime.iter().any(|slot| !slot.bypass);
        let loop_range = if self.loop_enabled {
            self.selection_range()
        } else {
            None
        };
        if has_master_fx {
            let buffer = self.mix_rendered((0, 0));
            let mix_frames = buffer.len() / 2;
            if mix_frames == 0 {
                self.status = "Nothing to play (track is empty).".to_string();
                return;
            }
            let start = match self.selection_range() {
                Some((sel_start, sel_end)) if sel_end > sel_start && sel_start < mix_frames => {
                    sel_start
                }
                _ => {
                    let cur = self.playhead_frame.max(0.0) as usize;
                    if cur < mix_frames {
                        cur
                    } else if self.play_start_frame < mix_frames {
                        self.play_start_frame
                    } else {
                        0
                    }
                }
            };
            self.play_start_frame = start;
            self.playhead_frame = start as f64;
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
        } else {
            let project = self.rendered_project();
            let mix_frames = project.total_frames();
            if mix_frames == 0 {
                self.status = "Nothing to play (track is empty).".to_string();
                return;
            }
            let start = match self.selection_range() {
                Some((sel_start, sel_end)) if sel_end > sel_start && sel_start < mix_frames => {
                    sel_start
                }
                _ => {
                    let cur = self.playhead_frame.max(0.0) as usize;
                    if cur < mix_frames {
                        cur
                    } else if self.play_start_frame < mix_frames {
                        self.play_start_frame
                    } else {
                        0
                    }
                }
            };
            let play_tracks: Vec<PlayTrack> = project
                .tracks
                .into_iter()
                .map(|t| PlayTrack {
                    id: t.id,
                    channels: t.channels,
                    offset_frames: t.offset_frames,
                    gain_db: t.gain_db,
                    pan: t.pan,
                    mute: t.mute,
                    solo: t.solo,
                    gain_envelope: t.gain_envelope,
                    pan_envelope: t.pan_envelope,
                })
                .collect();
            self.play_start_frame = start;
            self.playhead_frame = start as f64;
            match self.engine.play_tracks(
                play_tracks,
                self.project.sample_rate,
                start,
                loop_range,
                self.play_speed as f64,
            ) {
                Ok(()) => self.status = "Playing.".to_string(),
                Err(e) => self.status = e,
            }
        }
    }

    fn stop(&mut self) {
        if self.engine.is_recording() {
            self.toggle_record();
            return;
        }
        let was_active = self.engine.is_playing() || self.engine.is_paused();
        self.engine.stop();
        if was_active {
            self.playhead_frame = self.play_start_frame as f64;
        }
        self.status = "Stopped.".to_string();
    }

    fn start_backing_playback(&mut self, start_frame: usize) -> Result<(), String> {
        let total = self.project.total_frames();
        if total == 0 || start_frame >= total {
            return Ok(());
        }
        let has_master_fx = self.project.master_enabled
            && self.project.master_realtime.iter().any(|slot| !slot.bypass);
        if has_master_fx {
            let buffer = self.mix_rendered((0, 0));
            self.engine
                .play_with_speed(buffer, self.project.sample_rate, start_frame, None, 1.0)
        } else {
            let project = self.rendered_project();
            let play_tracks: Vec<PlayTrack> = project
                .tracks
                .into_iter()
                .map(|t| PlayTrack {
                    id: t.id,
                    channels: t.channels,
                    offset_frames: t.offset_frames,
                    gain_db: t.gain_db,
                    pan: t.pan,
                    mute: t.mute,
                    solo: t.solo,
                    gain_envelope: t.gain_envelope,
                    pan_envelope: t.pan_envelope,
                })
                .collect();
            self.engine.play_tracks(
                play_tracks,
                self.project.sample_rate,
                start_frame,
                None,
                1.0,
            )
        }
    }

    fn toggle_record(&mut self) {
        if self.engine.is_recording() {
            // Stop overdub backing playback alongside the recording stream.
            self.engine.stop();
            let start_frame = self.engine.recording_start_frame();
            let used_overdub = self.recording_used_overdub;
            self.recording_used_overdub = false;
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
                    let offset = if used_overdub {
                        let shift_frames = (self.prefs.recording.latency_compensation_ms as f64
                            * self.project.sample_rate as f64
                            / 1000.0)
                            .round() as i64;
                        (start_frame as i64 + shift_frames).max(0) as usize
                    } else {
                        start_frame
                    };
                    track.offset_frames = offset;
                    let end_frame = track.end_frame();
                    let id = self.project.add_track(track);
                    self.selected_track = Some(id);
                    self.play_start_frame = offset;
                    self.playhead_frame = end_frame as f64;
                    self.dirty = true;
                    if used_overdub && self.prefs.recording.latency_compensation_ms.abs() >= 0.5 {
                        self.status = format!(
                            "Recording added (latency compensated by {:+.0} ms)",
                            self.prefs.recording.latency_compensation_ms
                        );
                    } else {
                        self.status = "Recording added as a new track".to_string();
                    }
                }
                Err(e) => self.status = e,
            }
        } else {
            self.engine.stop();
            self.recording_used_overdub = false;
            // Original Audacity behavior: with no tracks yet, the first
            // recording always starts at 00:00.000.
            let is_first = self.project.tracks.is_empty();
            let start_frame = if is_first {
                0
            } else {
                self.playhead_frame.max(0.0) as usize
            };
            let total_before = self.project.total_frames();
            match self.engine.start_recording(start_frame) {
                Ok(()) => {
                    self.selection = None;
                    self.selection_anchor = None;
                    self.drag_cursor_frame = None;
                    self.playhead_frame = start_frame as f64;
                    self.play_start_frame = start_frame;
                    if is_first {
                        self.scroll_sec = 0.0;
                    }
                    if self.overdub && !is_first && start_frame < total_before {
                        if let Err(e) = self.start_backing_playback(start_frame) {
                            self.status = format!("Recording (overdub playback failed: {e})");
                        } else {
                            self.recording_used_overdub = true;
                            self.status =
                                "Recording with overdub playback... Press Record or Stop to finish."
                                    .to_string();
                        }
                    } else if self.overdub && !is_first && start_frame >= total_before {
                        self.status =
                            "Recording after end of existing tracks (press Home / click 00:00 first to overdub)."
                                .to_string();
                    } else {
                        self.status = "Recording... Press Record or Stop to finish.".to_string();
                    }
                }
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
        if self.engine.is_recording() {
            self.status = "Stop recording before editing tracks.".to_string();
            return;
        }
        let Some(id) = self.selected_track else {
            return;
        };
        let Some(track) = self.project.track(id).cloned() else {
            return;
        };
        let Some((sel_start, sel_end)) = self.selection_range() else {
            self.status = "Select a range on the waveform first, then Cut.".to_string();
            return;
        };
        let range = self.local_range(&track);
        if range.0 == range.1 {
            self.status =
                "Selection does not overlap the selected track. Click the track with audio."
                    .to_string();
            return;
        }
        if self.engine.is_playing() || self.engine.is_paused() {
            self.engine.stop();
        }
        let cut_pos = sel_start.min(sel_end);
        self.snapshot_named("Cut Selection");
        if let Some(track) = self.project.track_mut(id) {
            self.clipboard = Some(edit::cut_range(track, range));
        }
        let total = self.project.total_frames();
        self.selection = None;
        self.selection_anchor = None;
        self.playhead_frame = cut_pos.min(total) as f64;
        self.play_start_frame = cut_pos.min(total);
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
        if self.engine.is_recording() {
            self.status = "Stop recording before editing tracks.".to_string();
            return;
        }
        let Some(clipboard) = self.clipboard.clone() else {
            self.status = "Clipboard is empty".to_string();
            return;
        };
        if self.engine.is_playing() || self.engine.is_paused() {
            self.engine.stop();
        }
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
        if self.engine.is_recording() {
            self.status = "Stop recording before editing tracks.".to_string();
            return;
        }
        let Some(id) = self
            .selected_track
            .or_else(|| self.project.tracks.first().map(|t| t.id))
        else {
            return;
        };
        let Some(track) = self.project.track(id).cloned() else {
            return;
        };
        let Some((sel_start, sel_end)) = self.selection_range() else {
            self.status =
                "Select a range on the waveform first, then press Delete/Backspace".to_string();
            return;
        };
        if sel_start == sel_end {
            return;
        }
        let range = self.local_range(&track);
        if range.0 == range.1 {
            self.status =
                "Selection does not overlap the selected track. Click the track with audio."
                    .to_string();
            return;
        }
        if self.engine.is_playing() || self.engine.is_paused() {
            self.engine.stop();
        }
        self.snapshot_named("Delete Selection");
        if let Some(track) = self.project.track_mut(id) {
            edit::delete_range(track, range);
        }
        let total = self.project.total_frames();
        let next_pos = sel_start.min(total);
        self.selection = None;
        self.selection_anchor = None;
        self.playhead_frame = next_pos as f64;
        self.play_start_frame = next_pos;
        self.bump(id);
        self.status = "Deleted selection".to_string();
    }

    fn do_trim(&mut self) {
        if self.engine.is_recording() {
            self.status = "Stop recording before editing tracks.".to_string();
            return;
        }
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
        if range.0 == range.1 {
            self.status =
                "Selection does not overlap the selected track. Click the track with audio."
                    .to_string();
            return;
        }
        if self.engine.is_playing() || self.engine.is_paused() {
            self.engine.stop();
        }
        self.snapshot_named("Trim to Selection");
        let mut new_offset = track.offset_frames + range.0;
        if let Some(track) = self.project.track_mut(id) {
            edit::trim_to_range(track, range);
            new_offset = track.offset_frames;
        }
        self.selection = None;
        self.selection_anchor = None;
        self.playhead_frame = new_offset as f64;
        self.play_start_frame = new_offset;
        self.bump(id);
        self.status = "Trimmed to selection".to_string();
    }

    fn do_silence_selection(&mut self) {
        if self.engine.is_recording() {
            self.status = "Stop recording before editing tracks.".to_string();
            return;
        }
        if self.engine.is_playing() || self.engine.is_paused() {
            self.engine.stop();
        }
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
        if self.engine.is_recording() {
            self.status = "Stop recording before splitting tracks.".to_string();
            return;
        }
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
        if self.engine.is_playing() || self.engine.is_paused() {
            self.engine.stop();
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

    fn do_join_clips(&mut self) {
        let Some(id) = self.selected_track else {
            self.status = "Select a track first to join clips".to_string();
            return;
        };
        let has_multi = self.project.track(id).is_some_and(|t| t.clips.len() > 1);
        if !has_multi {
            self.status = "Track has nothing to join (need 2+ clips)".to_string();
            return;
        }
        self.snapshot_named("Join Clips");
        if let Some(track) = self.project.track_mut(id) {
            let start = track
                .clips
                .iter()
                .map(|c| c.start_frames)
                .min()
                .unwrap_or(0);
            let end = track
                .clips
                .iter()
                .map(|c| c.start_frames + c.length_frames)
                .max()
                .unwrap_or(0);
            let name = track.clips[0].name.clone();
            track.clips = vec![ClipData {
                id: 1,
                name,
                start_frames: start,
                length_frames: end - start,
            }];
        }
        self.dirty = true;
        self.status = "Joined clips on selected track".to_string();
    }

    fn preview_effect_dialog(&mut self, dialog: &EffectDialog) {
        if self.engine.is_recording() {
            self.status = "Stop recording before previewing effects.".to_string();
            return;
        }
        let Some(id) = self
            .selected_track
            .or_else(|| self.project.tracks.first().map(|t| t.id))
        else {
            self.status = "No track to preview".to_string();
            return;
        };
        let Some(orig) = self.project.track(id).cloned() else {
            return;
        };
        if orig.kind != TrackKind::Wave || orig.frames() == 0 {
            self.status = "Nothing to preview on selected track".to_string();
            return;
        }
        let sr = orig.sample_rate.max(1);
        let max_len = (sr as usize) * 5;
        let (s, e) = match self.selection_range() {
            Some(_) => {
                let r = self.local_range(&orig);
                if r.0 == r.1 {
                    self.status = "Selection does not overlap the selected track.".to_string();
                    return;
                }
                (r.0, r.1.min(r.0 + max_len))
            }
            None => {
                let start = (self.playhead_frame.max(0.0) as usize)
                    .saturating_sub(orig.offset_frames)
                    .min(orig.frames().saturating_sub(1));
                (start, (start + max_len).min(orig.frames()))
            }
        };
        if e <= s {
            return;
        }
        let mut temp = Track::new(
            orig.id,
            orig.name.clone(),
            orig.channels.iter().map(|ch| ch[s..e].to_vec()).collect(),
            sr,
        );
        temp.gain_db = orig.gain_db;
        temp.pan = orig.pan;

        let kind = dialog.kind;
        let n = temp.frames();
        let mut handled = true;
        match kind {
            "AI Noise Reduction (RNNoise)" => {
                quick_fix::ai_denoise_channels(&mut temp.channels, sr, dialog.a.clamp(0.0, 1.0));
            }
            "Noise Reduction" => {
                if let Some(profile) = &self.noise_profile {
                    spectral::noise_reduction(
                        &mut temp.channels,
                        sr,
                        profile,
                        NoiseReductionParams {
                            reduction_db: dialog.a,
                            sensitivity_db: dialog.b,
                            freq_smoothing_bands: dialog.c.max(0.0) as usize,
                            fft_size: 2048,
                        },
                    );
                } else {
                    self.status =
                        "Capture a noise profile first to preview Noise Reduction.".to_string();
                    return;
                }
            }
            "Graphic EQ" => effects2::graphic_eq(&mut temp.channels, sr, &dialog.gains),
            "Filter Curve EQ" => {
                if dialog.points.is_empty() {
                    apply_effect(
                        &mut temp,
                        (0, n),
                        Effect::Eq3Band {
                            low_db: dialog.a,
                            mid_db: dialog.b,
                            high_db: dialog.c,
                        },
                    );
                } else {
                    effects2::filter_curve_eq(&mut temp.channels, sr, &dialog.points);
                }
            }
            "Repair" => effects2::repair(&mut temp.channels, 0, n),
            "Studio Fade Out" => effects2::studio_fade_out(&mut temp.channels, 0, n),
            "Adjustable Fade" => {
                let dir = if dialog.b >= 0.5 {
                    FadeDirection::Out
                } else {
                    FadeDirection::In
                };
                effects2::adjustable_fade(&mut temp.channels, 0, n, dir, dialog.a.max(0.1));
            }
            "Delay" => effects2::delay_effect(
                &mut temp.channels,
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
                &mut temp.channels,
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
                &mut temp.channels,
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
                effects2::lookahead_limiter(&mut temp.channels, sr, dialog.a, 5.0, 100.0)
            }
            "Spectral Delete" => {
                let (low, high) = self
                    .freq_selection
                    .unwrap_or((dialog.a.min(dialog.b), dialog.a.max(dialog.b)));
                spectral::spectral_delete(&mut temp.channels, sr, 0, n, low, high, 2048);
            }
            "Spectral Filter" => {
                let (low, high) = self
                    .freq_selection
                    .unwrap_or((dialog.a.min(dialog.b), dialog.a.max(dialog.b)));
                spectral::spectral_filter(&mut temp.channels, sr, 0, n, low, high, dialog.c, 2048);
            }
            "Loudness Normalization" => {
                spectral::loudness_normalize_lufs(&mut temp.channels, sr, dialog.a, -1.0);
            }
            _ => handled = false,
        }
        if !handled {
            let effect = match kind {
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
                "Tremolo" => Effect::Tremolo {
                    rate_hz: dialog.a,
                    depth: dialog.b,
                },
                "High-Pass Filter" => Effect::HighPass { freq: dialog.a },
                "Low-Pass Filter" => Effect::LowPass { freq: dialog.a },
                "Notch Filter" => Effect::Notch { freq: dialog.a },
                _ => {
                    self.status = format!("Preview not available for {kind}");
                    return;
                }
            };
            apply_effect(&mut temp, (0, n), effect);
        }
        let preview_track = PlayTrack {
            id: temp.id,
            channels: temp.channels,
            offset_frames: 0,
            gain_db: temp.gain_db,
            pan: temp.pan,
            mute: false,
            solo: false,
            gain_envelope: Vec::new(),
            pan_envelope: Vec::new(),
        };
        match self
            .engine
            .play_tracks(vec![preview_track], sr, 0, None, 1.0)
        {
            Ok(()) => {
                self.status = format!(
                    "Previewing {kind} ({:.1} s) — project unchanged until you click Apply.",
                    (e - s) as f64 / sr as f64
                );
            }
            Err(err) => self.status = err,
        }
    }

    fn execute_file_action(&mut self, mode: FileMode, path: &Path) {
        match mode {
            FileMode::OpenAudio => self.import_audio(path),
            FileMode::OpenProject => self.open_path(path),
            FileMode::SaveProject => {
                let path = if path.extension().is_some() {
                    path.to_path_buf()
                } else {
                    path.with_extension("ruaudacity")
                };
                self.save_project_to(&path);
            }
            FileMode::ExportMix => self.export_mix_to(path),
            FileMode::ExportTrack => self.export_track_to(path),
            FileMode::ExportMultiple => self.export_multiple_to(path),
            FileMode::SampleData => self.export_sample_data_to(path),
            FileMode::SaveMidi => self.export_midi_to(path),
            FileMode::MacroSave => {
                match Macro::from_text(&self.macro_text.clone())
                    .and_then(|mac| mac.save_to_path(path))
                {
                    Ok(()) => self.status = format!("Saved macro {}", path.display()),
                    Err(e) => self.status = e,
                }
            }
            FileMode::ImportRaw => self.import_raw(path),
            FileMode::ExportSelection => self.export_selection_to(path),
            FileMode::MacroLoad => match Macro::load_from_path(path) {
                Ok(mac) => {
                    self.macro_text = mac.to_text();
                    self.dialog = Some(Dialog::Panel("Macros"));
                    self.status = format!("Loaded macro {}", mac.name);
                }
                Err(e) => self.status = e,
            },
        }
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
        if self.engine.is_recording() {
            self.status = "Stop recording before applying effects.".to_string();
            return;
        }
        let ids = self.target_track_ids();
        if ids.is_empty() {
            self.status = "No track to process".to_string();
            return;
        }
        let has_selection = self.selection_range().is_some();
        let mut applied = 0usize;
        let mut skipped_non_overlap = 0usize;
        if self.engine.is_playing() || self.engine.is_paused() {
            self.engine.stop();
        }
        self.snapshot_named(effect.name());
        for id in ids {
            let range = {
                let Some(track) = self.project.track(id) else {
                    continue;
                };
                self.local_range(track)
            };
            if has_selection && range.0 == range.1 {
                skipped_non_overlap += 1;
                continue;
            }
            if let Some(track) = self.project.track_mut(id) {
                apply_effect(track, range, effect);
                applied += 1;
            }
            self.bump(id);
        }
        if applied == 0 && skipped_non_overlap > 0 {
            self.status =
                "Selection does not overlap the selected track. Click the track with audio."
                    .to_string();
        } else if has_selection {
            self.status = format!("Applied {} to selection", effect.name());
        } else {
            self.status = format!("Applied {} to entire track", effect.name());
        }
    }

    fn apply_new_effect(&mut self, dialog: &EffectDialog) -> bool {
        let kind = dialog.kind;
        if !matches!(
            kind,
            "AI Noise Reduction (RNNoise)"
                | "Noise Reduction"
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
        if self.engine.is_recording() {
            self.status = "Stop recording before applying effects.".to_string();
            return true;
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
        if kind == "Repair" {
            let max_repair_frames = (self.project.sample_rate as usize).max(1) / 2;
            match self.selection_range() {
                None => {
                    self.status =
                        "Repair needs a short selection (click or drag over a click/dropout, up to 0.5 s). For background noise, use Quick Fix > Clean Voice (AI - RNNoise)."
                            .to_string();
                    return true;
                }
                Some((s, e)) if e.saturating_sub(s) > max_repair_frames => {
                    self.status =
                        "Selection is too long for Repair (max 0.5 s). For full-track noise cleanup, use Quick Fix > Clean Voice (AI - RNNoise) or Auto Noise Reduction."
                            .to_string();
                    return true;
                }
                _ => {}
            }
        }
        if self.engine.is_playing() || self.engine.is_paused() {
            self.engine.stop();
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
            self.spectrogram_tex_cache.clear();
            self.dirty = true;
            self.status = "Applied Crossfade Tracks".to_string();
            return true;
        }
        let has_selection = self.selection_range().is_some();
        let mut applied = 0usize;
        for id in ids {
            let range = {
                let Some(track) = self.project.track(id) else {
                    continue;
                };
                self.local_range(track)
            };
            if has_selection && range.0 == range.1 {
                continue;
            }
            if kind == "Repair" {
                if let Some(track) = self.project.track_mut(id) {
                    effects2::repair(&mut track.channels, range.0, range.1);
                    applied += 1;
                }
                self.bump(id);
                continue;
            }
            if let Some(track) = self.project.track_mut(id) {
                let mut segment: Vec<Vec<f32>> = track
                    .channels
                    .iter()
                    .map(|ch| ch[range.0..range.1].to_vec())
                    .collect();
                match kind {
                    "AI Noise Reduction (RNNoise)" => {
                        quick_fix::ai_denoise_channels(&mut segment, sr, dialog.a.clamp(0.0, 1.0));
                    }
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
                applied += 1;
            }
            self.bump(id);
        }
        if applied == 0 && has_selection {
            self.status =
                "Selection does not overlap the selected track. Click the track with audio."
                    .to_string();
        } else {
            self.status = format!("Applied {kind}");
        }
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

    fn perform_pending_action(&mut self, ctx: &egui::Context, action: PendingAction) {
        self.engine.stop();
        match action {
            PendingAction::Close => {
                self.dirty = false;
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            PendingAction::NewProject => {
                self.snapshot();
                self.project = Project::default();
                self.project_path = None;
                self.selected_track = None;
                self.selection = None;
                self.selection_anchor = None;
                self.playhead_frame = 0.0;
                self.play_start_frame = 0;
                self.scroll_sec = 0.0;
                self.peak_cache.clear();
                self.spectrogram_tex_cache.clear();
                self.dirty = false;
                self.status = "New project".to_string();
            }
            PendingAction::OpenProject => {
                self.open_file_dialog(FileMode::OpenProject);
            }
            PendingAction::LoadDemo => {
                self.load_demo();
            }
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

    fn run_quick_fix(&mut self, preset: QuickFixPreset) {
        if self.engine.is_recording() {
            self.status = "Stop recording before applying Quick Fix.".to_string();
            return;
        }
        let ids = self.target_track_ids();
        if ids.is_empty() {
            self.status = "No track to process. Record or import audio first.".to_string();
            return;
        }
        if self.engine.is_playing() || self.engine.is_paused() {
            self.engine.stop();
        }
        let has_selection = self.selection_range().is_some();
        self.snapshot_named(preset.label());
        let mut applied = 0usize;
        let mut last_err: Option<String> = None;
        for id in ids {
            let range = {
                let Some(track) = self.project.track(id) else {
                    continue;
                };
                if track.kind != TrackKind::Wave {
                    continue;
                }
                self.local_range(track)
            };
            if has_selection && range.0 == range.1 {
                continue;
            }
            if let Some(track) = self.project.track_mut(id) {
                match quick_fix::apply_quick_fix(track, range, preset) {
                    Ok(_) => applied += 1,
                    Err(e) => last_err = Some(e),
                }
            }
            self.bump(id);
        }
        if applied > 0 {
            self.peak_cache.clear();
            self.spectrogram_tex_cache.clear();
            self.dirty = true;
            self.status = format!("Applied Quick Fix: {} ({applied} track(s))", preset.label());
        } else if has_selection {
            self.status =
                "Selection does not overlap the selected track. Click the track with audio."
                    .to_string();
        } else if let Some(e) = last_err {
            self.status = e;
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

    /// Render one track's audio over local `range` with its realtime effect
    /// stack, track gain, gain/pan automation envelopes, and pan applied.
    /// Keeps mono tracks mono when centered, and promotes to stereo when
    /// panned off-center so exported stems match playback.
    fn render_track_channels(track: &Track, range: (usize, usize)) -> Vec<Vec<f32>> {
        let mut rendered = track.clone();
        if rendered.realtime_enabled {
            for slot in rendered.realtime.clone() {
                if !slot.bypass {
                    Self::apply_slot_to_track(&mut rendered, &slot);
                }
            }
        }
        let frames_total = rendered.frames();
        let start = range.0.min(frames_total);
        let end = range.1.min(frames_total).max(start);
        let len = end - start;
        let base_gain = dsp::db_to_gain(rendered.gain_db);
        let has_pan = rendered.pan.abs() > 0.0001 || !rendered.pan_envelope.is_empty();

        if rendered.channels.len() == 1 && !has_pan {
            let mut ch = Vec::with_capacity(len);
            for src in start..end {
                let env_gain = ruaudacity_core::mix::envelope_value(&rendered.gain_envelope, src)
                    .unwrap_or(1.0);
                ch.push(rendered.channels[0][src] * base_gain * env_gain);
            }
            vec![ch]
        } else {
            let mut left = Vec::with_capacity(len);
            let mut right = Vec::with_capacity(len);
            for src in start..end {
                let env_gain = ruaudacity_core::mix::envelope_value(&rendered.gain_envelope, src)
                    .unwrap_or(1.0);
                let pan = ruaudacity_core::mix::envelope_value(&rendered.pan_envelope, src)
                    .unwrap_or(rendered.pan)
                    .clamp(-1.0, 1.0);
                let (pan_r, pan_l) = ((pan + 1.0) * std::f32::consts::FRAC_PI_4).sin_cos();
                let g = base_gain * env_gain;
                let s0 = rendered.channels.first().map(|c| c[src]).unwrap_or(0.0);
                let s1 = rendered.channels.get(1).map(|c| c[src]).unwrap_or(s0);
                left.push(s0 * g * pan_l * std::f32::consts::SQRT_2);
                right.push(s1 * g * pan_r * std::f32::consts::SQRT_2);
            }
            vec![left, right]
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
        let channels = Self::render_track_channels(&track, range);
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
        for track in &self.project.tracks {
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
            let channels = Self::render_track_channels(track, (0, track.frames()));
            match encode::export_audio(
                &path,
                &channels,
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
        let mut dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        if dir == Path::new("/") {
            if let Ok(home) = std::env::var("HOME") {
                let docs = PathBuf::from(&home).join("Documents");
                dir = if docs.is_dir() {
                    docs
                } else {
                    PathBuf::from(home)
                };
            }
        }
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
            "AI Noise Reduction (RNNoise)" => (0.85, 0.0, 0.0),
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
    ("AI Noise Reduction (RNNoise)", &[0.85]),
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
                Theme::Dark => dark_visuals(),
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
        // Handle drag-and-drop file imports anywhere on the window.
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped.is_empty() {
            for path in dropped {
                self.open_path(&path);
            }
            self.show_home = false;
        }
        if ctx.input(|i| i.viewport().close_requested()) && self.dirty && !self.allow_close {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.dialog = Some(Dialog::ConfirmUnsaved(PendingAction::Close));
        }
        const TRANSPORT_FRAME: std::time::Duration = std::time::Duration::from_millis(16);
        if self.engine.is_recording() {
            if let Some(err) = self.engine.take_recording_error() {
                self.status = err;
            }
            if self.engine.take_finished() {
                // Backing overdub playback finished; keep recording cleanly.
                self.engine.stop();
            }
            let elapsed = self.engine.recording_elapsed_sec();
            let sr = self.project.sample_rate as f64;
            self.playhead_frame = self.engine.recording_start_frame() as f64 + elapsed * sr;
            let tenth = (elapsed * 10.0).floor() as u64;
            if tenth != self.last_rec_tenth {
                self.last_rec_tenth = tenth;
                let mins = (elapsed / 60.0) as u64;
                let secs = elapsed % 60.0;
                let mode_tag = if self.engine.is_playing() {
                    " (overdub)"
                } else {
                    ""
                };
                self.status = format!(
                    "Recording{mode_tag} {mins:02}:{secs:04.1} — {} ({} ch, {} Hz). Press Record or Stop to finish.",
                    self.engine.input_name,
                    self.engine.recording_channels(),
                    self.engine.recording_sample_rate()
                );
            }
            ctx.request_repaint_after(TRANSPORT_FRAME);
        } else {
            self.last_rec_tenth = u64::MAX;
            if self.engine.is_playing() {
                self.playhead_frame = self.engine.position_frames();
                ctx.request_repaint_after(TRANSPORT_FRAME);
            }
            if self.engine.take_finished() {
                self.engine.stop();
                self.playhead_frame = self.play_start_frame as f64;
                self.status = "Playback finished".to_string();
            }
            if self.engine.is_monitoring() {
                if let Some(err) = self.engine.take_recording_error() {
                    self.engine.stop_monitoring();
                    self.status = err;
                } else {
                    ctx.request_repaint_after(TRANSPORT_FRAME);
                }
            }
        }
        let (level_l, level_r) = if self.engine.is_recording() {
            self.engine.recording_levels()
        } else if self.engine.is_playing() {
            self.engine.levels()
        } else if self.engine.is_monitoring() {
            self.engine.monitor_levels()
        } else {
            (0.0, 0.0)
        };
        self.meter_l = (self.meter_l * 0.85).max(level_l);
        self.meter_r = (self.meter_r * 0.85).max(level_r);
        if (self.meter_l > 0.001 || self.meter_r > 0.001)
            && !self.engine.is_playing()
            && !self.engine.is_recording()
            && !self.engine.is_monitoring()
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
            "OpenWave - {}{}",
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
        if ctx.memory(|m| m.focused().is_some()) {
            return;
        }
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
            let need_cmd = parts
                .iter()
                .any(|p| p.eq_ignore_ascii_case("cmd") || p.eq_ignore_ascii_case("command"));
            let need_ctrl = parts.iter().any(|p| p.eq_ignore_ascii_case("ctrl"));
            let pressed = ctx.input(|i| {
                let mod_ok = if need_cmd {
                    i.modifiers.command
                } else if need_ctrl {
                    i.modifiers.command || i.modifiers.ctrl
                } else {
                    true
                };
                i.key_pressed(key) && mod_ok
            });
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
            key_r,
            key_p,
            cmd_l,
            shift_space,
            zoom_in_key,
            zoom_out_key,
            zoom_fit_key,
            cmd_j,
        ) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::Space) && !i.modifiers.shift,
                i.modifiers.command && i.key_pressed(egui::Key::Z),
                i.modifiers.command && i.key_pressed(egui::Key::Y),
                i.modifiers.command && i.key_pressed(egui::Key::X),
                i.modifiers.command && i.key_pressed(egui::Key::C),
                i.modifiers.command && i.key_pressed(egui::Key::V),
                i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace),
                i.modifiers.command && i.key_pressed(egui::Key::A),
                i.modifiers.command && i.key_pressed(egui::Key::S),
                i.modifiers.command && i.key_pressed(egui::Key::O),
                i.modifiers.command && i.key_pressed(egui::Key::E),
                i.key_pressed(egui::Key::Home),
                i.key_pressed(egui::Key::End),
                i.modifiers.command && i.key_pressed(egui::Key::B),
                !i.modifiers.command
                    && !i.modifiers.ctrl
                    && !i.modifiers.alt
                    && i.key_pressed(egui::Key::R),
                !i.modifiers.command
                    && !i.modifiers.ctrl
                    && !i.modifiers.alt
                    && i.key_pressed(egui::Key::P),
                i.modifiers.command && i.key_pressed(egui::Key::L),
                i.modifiers.shift && i.key_pressed(egui::Key::Space),
                i.modifiers.command && i.key_pressed(egui::Key::Num1),
                i.modifiers.command && i.key_pressed(egui::Key::Num3),
                i.modifiers.command && i.key_pressed(egui::Key::F),
                i.modifiers.command && i.key_pressed(egui::Key::J),
            )
        });
        if cmd_j {
            self.do_join_clips();
        }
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
        if space {
            if self.engine.is_recording() || self.engine.is_playing() || self.engine.is_paused() {
                self.stop();
            } else {
                self.play();
            }
        }
        if shift_space {
            self.loop_enabled = !self.loop_enabled;
            if self.loop_enabled && !self.engine.is_playing() && !self.engine.is_recording() {
                self.play();
            } else {
                self.status = if self.loop_enabled {
                    "Loop on".into()
                } else {
                    "Loop off".into()
                };
            }
        }
        if key_p && (self.engine.is_playing() || self.engine.is_paused()) {
            self.engine.pause();
            self.status = if self.engine.is_paused() {
                "Paused".into()
            } else {
                "Playing.".into()
            };
        }
        if delete {
            self.do_delete();
        }
        if cmd_l {
            self.do_silence_selection();
        }
        if home {
            self.playhead_frame = 0.0;
            self.play_start_frame = 0;
            self.scroll_sec = 0.0;
        }
        if end {
            let e = self.project.total_frames();
            self.playhead_frame = e as f64;
            self.play_start_frame = e;
        }
        if key_r {
            self.toggle_record();
        }
        if zoom_in_key {
            self.px_per_sec = (self.px_per_sec * 1.5).min(MAX_PX_PER_SEC);
        }
        if zoom_out_key {
            self.px_per_sec = (self.px_per_sec / 1.5).max(2.0);
        }
        if zoom_fit_key {
            self.zoom_fit(1080.0);
        }
    }

    fn menu_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("menu_bar").show(ctx, |ui| {
            egui::menu::bar(ui, |ui| {
                ui.menu_button("File", |ui| {
                    if ui.selectable_label(false, "New").clicked() {
                        if self.dirty {
                            self.dialog = Some(Dialog::ConfirmUnsaved(PendingAction::NewProject));
                        } else {
                            self.perform_pending_action(ctx, PendingAction::NewProject);
                        }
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
                        if self.dirty {
                            self.dialog = Some(Dialog::ConfirmUnsaved(PendingAction::OpenProject));
                        } else {
                            self.open_file_dialog(FileMode::OpenProject);
                        }
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Load Demo Project").clicked() {
                        if self.dirty {
                            self.dialog = Some(Dialog::ConfirmUnsaved(PendingAction::LoadDemo));
                        } else {
                            self.load_demo();
                        }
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
                        if self.dirty {
                            self.dialog = Some(Dialog::ConfirmUnsaved(PendingAction::Close));
                        } else {
                            self.allow_close = true;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        ui.close_menu();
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
                        self.engine.refresh_devices();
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
                        self.px_per_sec = (self.px_per_sec * 1.5).min(MAX_PX_PER_SEC);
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
                                self.px_per_sec = (self.px_per_sec * 4.0).min(MAX_PX_PER_SEC);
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
                        self.play_start_frame = 0;
                        self.scroll_sec = 0.0;
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Skip to End (End)").clicked() {
                        let e = self.project.total_frames();
                        self.playhead_frame = e as f64;
                        self.play_start_frame = e;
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
                    if ui.selectable_label(false, "Align Track Ends").clicked() {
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
                        self.do_join_clips();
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
                                    let ratio = target as f64 / track.sample_rate as f64;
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
                    if ui.selectable_label(false, "Stereo to Mono (Mix to Center)").clicked() {
                        if let Some(id) = self.selected_track {
                            let is_stereo = self
                                .project
                                .track(id)
                                .is_some_and(|t| t.channel_count() > 1);
                            if is_stereo {
                                self.snapshot();
                                if let Some(track) = self.project.track_mut(id) {
                                    apply_effect(track, (0, 0), Effect::StereoToMono);
                                }
                                self.bump(id);
                                self.status = "Converted stereo track to centered mono (both ears)".to_string();
                            } else {
                                self.status = "Selected track is already mono".to_string();
                            }
                        }
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, "Mono to Stereo (Duplicate to L+R)").clicked() {
                        if let Some(id) = self.selected_track {
                            let is_mono = self
                                .project
                                .track(id)
                                .is_some_and(|t| t.channel_count() == 1);
                            if is_mono {
                                self.snapshot();
                                if let Some(track) = self.project.track_mut(id) {
                                    apply_effect(track, (0, 0), Effect::MonoToStereo);
                                }
                                self.bump(id);
                                self.status = "Converted mono track to stereo (L+R)".to_string();
                            } else {
                                self.status = "Selected track is already stereo".to_string();
                            }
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
                    ui.menu_button("Quick Fix (1-Click)", |ui| {
                        for preset in QuickFixPreset::ALL {
                            if ui
                                .selectable_label(false, preset.label())
                                .on_hover_text(preset.description())
                                .clicked()
                            {
                                self.run_quick_fix(preset);
                                ui.close_menu();
                            }
                        }
                    });
                    ui.separator();
                    for kind in [
                        "Adjustable Fade",
                        "AI Noise Reduction (RNNoise)",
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
                        self.engine.refresh_devices();
                        let text = self.engine.device_info();
                        self.dialog = Some(Dialog::Info("Device Info".to_string(), text));
                        ui.close_menu();
                    }
                    if ui.selectable_label(false, format!("Add Label at Playhead\t{MOD_KEY}+B")).clicked() {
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
                    if ui.selectable_label(false, "About OpenWave").clicked() {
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
    let dark = ui.visuals().dark_mode;
    let fill = if active && kind == "record" {
        if dark {
            egui::Color32::from_rgb(125, 36, 36)
        } else {
            egui::Color32::from_rgb(255, 210, 210)
        }
    } else if active {
        if dark {
            egui::Color32::from_rgb(54, 88, 140)
        } else {
            egui::Color32::from_rgb(205, 224, 248)
        }
    } else if response.is_pointer_button_down_on() {
        if dark {
            egui::Color32::from_rgb(66, 76, 98)
        } else {
            egui::Color32::from_rgb(205, 218, 238)
        }
    } else if response.hovered() {
        if dark {
            egui::Color32::from_rgb(58, 64, 80)
        } else {
            egui::Color32::from_rgb(232, 238, 248)
        }
    } else if dark {
        egui::Color32::from_rgb(44, 48, 59)
    } else {
        egui::Color32::from_rgb(240, 240, 240)
    };
    let border = if active && kind == "record" {
        egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(235, 70, 70))
    } else if active {
        egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(90, 155, 240))
    } else if dark {
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(76, 82, 98))
    } else {
        egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(150, 150, 150))
    };
    painter.rect(rect, 4.0, fill, border);
    let c = rect.center();
    let ink = if dark {
        egui::Color32::from_rgb(225, 230, 240)
    } else {
        egui::Color32::from_rgb(25, 25, 25)
    };
    match kind {
        "pause" => {
            let blue = ink;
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
            let green = if dark {
                egui::Color32::from_rgb(70, 210, 105)
            } else {
                egui::Color32::from_rgb(30, 160, 60)
            };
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
                ink,
            );
        }
        "skip_start" => {
            let color = if dark {
                egui::Color32::from_rgb(198, 204, 218)
            } else {
                egui::Color32::from_rgb(70, 70, 70)
            };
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
            let color = if dark {
                egui::Color32::from_rgb(198, 204, 218)
            } else {
                egui::Color32::from_rgb(70, 70, 70)
            };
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
            let color = if active {
                egui::Color32::from_rgb(220, 35, 35)
            } else {
                egui::Color32::from_rgb(198, 96, 96)
            };
            painter.circle_filled(c, 9.0, color);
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
    let dark = ui.visuals().dark_mode;
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let painter = ui.painter();
    let (fill, border, ink) = if dark {
        if active {
            (
                egui::Color32::from_rgb(54, 88, 140),
                egui::Color32::from_rgb(90, 155, 240),
                egui::Color32::from_rgb(235, 242, 255),
            )
        } else if response.is_pointer_button_down_on() {
            (
                egui::Color32::from_rgb(66, 76, 98),
                egui::Color32::from_rgb(90, 98, 118),
                egui::Color32::from_rgb(230, 234, 244),
            )
        } else if response.hovered() {
            (
                egui::Color32::from_rgb(58, 64, 80),
                egui::Color32::from_rgb(90, 98, 118),
                egui::Color32::from_rgb(230, 234, 244),
            )
        } else {
            (
                egui::Color32::from_rgb(44, 48, 59),
                egui::Color32::from_rgb(76, 82, 98),
                egui::Color32::from_rgb(205, 212, 224),
            )
        }
    } else if active {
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
    let dark = ui.visuals().dark_mode;
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let painter = ui.painter();
    if response.hovered() {
        painter.rect_filled(
            rect,
            3.0,
            if dark {
                egui::Color32::from_rgb(64, 72, 92)
            } else {
                egui::Color32::from_rgb(232, 238, 248)
            },
        );
    }
    draw_icon(
        painter,
        rect.shrink(2.0),
        kind,
        if dark {
            egui::Color32::from_rgb(205, 212, 224)
        } else {
            egui::Color32::from_rgb(70, 70, 80)
        },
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
    let dark = ui.visuals().dark_mode;
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let painter = ui.painter();
    let fill = if dark {
        if response.is_pointer_button_down_on() {
            egui::Color32::from_rgb(66, 76, 98)
        } else if response.hovered() {
            egui::Color32::from_rgb(58, 64, 80)
        } else {
            egui::Color32::from_rgb(44, 48, 59)
        }
    } else if response.is_pointer_button_down_on() {
        egui::Color32::from_rgb(205, 218, 238)
    } else if response.hovered() {
        egui::Color32::from_rgb(232, 238, 248)
    } else {
        egui::Color32::from_rgb(240, 240, 240)
    };
    let border = if dark {
        egui::Color32::from_rgb(76, 82, 98)
    } else {
        egui::Color32::from_rgb(165, 165, 165)
    };
    let ink = if dark {
        egui::Color32::from_rgb(220, 226, 236)
    } else {
        egui::Color32::from_rgb(35, 35, 35)
    };
    painter.rect(rect, 3.0, fill, egui::Stroke::new(1.0_f32, border));
    let icon_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 13.0, rect.center().y),
        egui::vec2(18.0, 18.0),
    );
    draw_icon(painter, icon_rect, kind, ink);
    painter.text(
        egui::pos2(rect.left() + 25.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(11.5),
        ink,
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
    let shown = if painter
        .layout_no_wrap(text.to_string(), font.clone(), color)
        .size()
        .x
        <= width
    {
        text.to_string()
    } else {
        let chars: Vec<char> = text.chars().collect();
        let mut lo = 0usize;
        let mut hi = chars.len();
        let mut best = String::from("...");
        while lo <= hi {
            let mid = (lo + hi) / 2;
            let mut candidate: String = chars[..mid].iter().collect();
            candidate.push_str("...");
            if painter
                .layout_no_wrap(candidate.clone(), font.clone(), color)
                .size()
                .x
                <= width
            {
                best = candidate;
                lo = mid + 1;
            } else if mid == 0 {
                break;
            } else {
                hi = mid - 1;
            }
        }
        best
    };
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
    let dark = ui.visuals().dark_mode;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 19.0), egui::Sense::click());
    let painter = ui.painter();
    let fill = if active {
        active_fill
    } else if dark {
        if response.hovered() {
            egui::Color32::from_rgb(64, 72, 92)
        } else {
            egui::Color32::from_rgb(52, 56, 68)
        }
    } else if response.hovered() {
        egui::Color32::from_rgb(238, 242, 250)
    } else {
        egui::Color32::from_rgb(246, 246, 246)
    };
    let text_color = if active || !dark {
        egui::Color32::from_rgb(28, 28, 32)
    } else {
        egui::Color32::from_rgb(220, 226, 236)
    };
    painter.rect(
        rect,
        2.0,
        fill,
        egui::Stroke::new(
            1.0_f32,
            if dark {
                egui::Color32::from_rgb(78, 84, 100)
            } else {
                egui::Color32::from_rgb(140, 140, 140)
            },
        ),
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(11.0),
        text_color,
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
    let dark = ui.visuals().dark_mode;
    let text_color = if dark {
        egui::Color32::from_rgb(205, 212, 228)
    } else {
        egui::Color32::from_rgb(70, 70, 70)
    };
    ui.horizontal(|ui| {
        ui.allocate_exact_size(egui::vec2(9.0, 16.0), egui::Sense::hover());
        let left_rect = ui.min_rect();
        ui.painter().text(
            egui::pos2(left_rect.left(), left_rect.center().y),
            egui::Align2::LEFT_CENTER,
            left,
            egui::FontId::proportional(10.0),
            text_color,
        );
        let width = (ui.available_width() - 22.0).max(60.0);
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(width, 16.0), egui::Sense::click_and_drag());
        let (min, max) = (*range.start(), *range.end());
        if response.double_clicked() {
            *value = (min + max) * 0.5;
            changed = true;
        } else if response.dragged() || response.clicked() {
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
            if dark {
                egui::Color32::from_rgb(60, 66, 82)
            } else {
                egui::Color32::from_rgb(205, 205, 205)
            },
            egui::Stroke::new(
                1.0_f32,
                if dark {
                    egui::Color32::from_rgb(90, 98, 120)
                } else {
                    egui::Color32::from_rgb(150, 150, 150)
                },
            ),
        );
        // Center tick.
        let center_x = rect.center().x;
        painter.line_segment(
            [
                egui::pos2(center_x, rect.center().y - 5.0),
                egui::pos2(center_x, rect.center().y + 5.0),
            ],
            egui::Stroke::new(
                1.0_f32,
                if dark {
                    egui::Color32::from_rgb(130, 140, 165)
                } else {
                    egui::Color32::from_rgb(130, 130, 130)
                },
            ),
        );
        let frac = ((*value - min) / (max - min)).clamp(0.0, 1.0);
        let handle_x = rect.left() + frac * rect.width();
        let handle = egui::Rect::from_center_size(
            egui::pos2(handle_x, rect.center().y),
            egui::vec2(13.0, 13.0),
        );
        let handle_fill = if response.hovered() || response.dragged() {
            if dark {
                egui::Color32::from_rgb(130, 165, 235)
            } else {
                egui::Color32::from_rgb(215, 228, 248)
            }
        } else if dark {
            egui::Color32::from_rgb(190, 198, 215)
        } else {
            egui::Color32::from_rgb(240, 240, 240)
        };
        painter.circle(
            handle.center(),
            6.5,
            handle_fill,
            egui::Stroke::new(
                1.0_f32,
                if dark {
                    egui::Color32::from_rgb(45, 50, 62)
                } else {
                    egui::Color32::from_rgb(110, 110, 110)
                },
            ),
        );
        ui.label(egui::RichText::new(right).size(10.0).color(text_color));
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
                        .on_hover_text("Export audio (local only in OpenWave)")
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
                        .on_hover_text("Cloud is not available in OpenWave");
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
        let dark = ctx.style().visuals.dark_mode;
        let bar_fill = if dark {
            egui::Color32::from_rgb(32, 35, 44)
        } else {
            egui::Color32::from_rgb(242, 242, 242)
        };
        let muted_text = if dark {
            egui::Color32::from_rgb(185, 192, 206)
        } else {
            egui::Color32::from_rgb(70, 70, 80)
        };
        egui::TopBottomPanel::top("transport_toolbar")
            .frame(
                egui::Frame::default()
                    .fill(bar_fill)
                    .inner_margin(egui::Margin::symmetric(6.0, 2.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    if transport_button(ui, "pause", self.engine.is_paused())
                        .on_hover_text("Pause (P)")
                        .clicked()
                    {
                        if self.engine.is_playing() || self.engine.is_paused() {
                            self.engine.pause();
                            self.status = if self.engine.is_paused() {
                                "Paused.".into()
                            } else {
                                "Playing.".into()
                            };
                        }
                    }
                    if transport_button(ui, "play", self.engine.is_playing())
                        .on_hover_text("Play / Stop (Space)")
                        .clicked()
                    {
                        self.play();
                    }
                    if transport_button(ui, "stop", false)
                        .on_hover_text("Stop (Space) — returns to marker")
                        .clicked()
                    {
                        self.stop();
                    }
                    if transport_button(ui, "skip_start", false)
                        .on_hover_text("Skip to Start (Home)")
                        .clicked()
                    {
                        self.playhead_frame = 0.0;
                        self.play_start_frame = 0;
                        self.scroll_sec = 0.0;
                    }
                    if transport_button(ui, "skip_end", false)
                        .on_hover_text("Skip to End (End)")
                        .clicked()
                    {
                        let e = self.project.total_frames();
                        self.playhead_frame = e as f64;
                        self.play_start_frame = e;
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
                                .on_hover_text(format!("Zoom In ({MOD_KEY}+1)"))
                                .clicked()
                            {
                                self.px_per_sec = (self.px_per_sec * 1.5).min(MAX_PX_PER_SEC);
                            }
                            if icon_button(ui, "zoom_out", false, egui::vec2(25.0, 20.0))
                                .on_hover_text(format!("Zoom Out ({MOD_KEY}+3)"))
                                .clicked()
                            {
                                self.px_per_sec = (self.px_per_sec / 1.5).max(2.0);
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            if icon_button(ui, "zoom_fit", false, egui::vec2(25.0, 20.0))
                                .on_hover_text(format!("Zoom Fit ({MOD_KEY}+F)"))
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
                                        self.px_per_sec = (600.0 / secs).clamp(2.0, MAX_PX_PER_SEC);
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
                                .on_hover_text(format!("Cut ({MOD_KEY}+X)"))
                                .clicked()
                            {
                                self.do_cut();
                            }
                            if icon_button(ui, "copy", false, egui::vec2(27.0, 20.0))
                                .on_hover_text(format!("Copy ({MOD_KEY}+C)"))
                                .clicked()
                            {
                                self.do_copy();
                            }
                            if icon_button(ui, "paste", false, egui::vec2(27.0, 20.0))
                                .on_hover_text(format!("Paste ({MOD_KEY}+V)"))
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
                                .on_hover_text(format!("Undo ({MOD_KEY}+Z)"))
                                .clicked()
                            {
                                self.undo();
                            }
                            if icon_button(ui, "redo", false, egui::vec2(27.0, 20.0))
                                .on_hover_text(format!("Redo ({MOD_KEY}+Y)"))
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
                        self.engine.refresh_devices();
                        self.pref_category = 0;
                        self.dialog = Some(Dialog::Panel("Preferences"));
                    }
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(
                            egui::RichText::new("Rec Mode")
                                .size(10.0)
                                .color(egui::Color32::from_rgb(70, 70, 80)),
                        )
                        .on_hover_text(
                            "Stereo keeps L+R separate. Mono (L)/(R) records one mic centered in both ears.",
                        );
                        let mut mode = self.engine.record_mode();
                        let prev_mode = mode;
                        egui::ComboBox::from_id_salt("toolbar_record_mode")
                            .selected_text(mode.short_label())
                            .width(78.0)
                            .show_ui(ui, |ui| {
                                for m in RecordMode::ALL {
                                    ui.selectable_value(&mut mode, m, m.label());
                                }
                            });
                        if mode != prev_mode {
                            self.engine.set_record_mode(mode);
                            let dir = config_dir();
                            let _ = std::fs::create_dir_all(&dir);
                            let _ = std::fs::write(dir.join("record_mode"), mode.as_key());
                            self.status = format!("Recording mode: {}", mode.label());
                        }
                    });
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        if wide_icon_button(ui, "share", "Share Audio", egui::vec2(112.0, 20.0))
                            .on_hover_text("Export audio (local only in OpenWave)")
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
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(
                            egui::RichText::new("Quick Fix")
                                .size(10.0)
                                .color(muted_text),
                        );
                        egui::ComboBox::from_id_salt("toolbar_quick_fix")
                            .selected_text("Quick Fix...")
                            .width(96.0)
                            .show_ui(ui, |ui| {
                                for preset in QuickFixPreset::ALL {
                                    if ui
                                        .selectable_label(false, preset.label())
                                        .on_hover_text(preset.description())
                                        .clicked()
                                    {
                                        self.run_quick_fix(preset);
                                    }
                                }
                            });
                    });
                    // Meters pinned to the top-right, scale -54..0, with live
                    // pre-recording input monitor toggle.
                    let avail = ui.available_width();
                    let meter_width = (avail - 74.0).clamp(100.0, 238.0);
                    let gap = (avail - (70.0 + meter_width)).max(4.0);
                    ui.add_space(gap);
                    let mon_active = self.engine.is_monitoring();
                    let mon_btn = ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("Mon").size(10.5).color(if mon_active {
                                    egui::Color32::WHITE
                                } else {
                                    muted_text
                                }),
                            )
                            .fill(if mon_active {
                                egui::Color32::from_rgb(200, 60, 55)
                            } else if dark {
                                egui::Color32::from_rgb(46, 50, 62)
                            } else {
                                egui::Color32::from_rgb(225, 228, 234)
                            })
                            .min_size(egui::vec2(38.0, 32.0)),
                        )
                        .on_hover_text("Toggle live input level monitor before recording");
                    if mon_btn.clicked() {
                        if mon_active {
                            self.engine.stop_monitoring();
                            self.status = "Input monitoring stopped".to_string();
                        } else {
                            match self.engine.start_monitoring() {
                                Ok(()) => {
                                    self.status = format!(
                                        "Monitoring input: {} (click Mon again to stop)",
                                        self.engine.input_name
                                    );
                                }
                                Err(e) => self.status = e,
                            }
                        }
                    }
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(0.0, 1.0);
                        meter_scale(ui, meter_width);
                        let (level_l, level_r) = (self.meter_l, self.meter_r);
                        meter_bar(ui, "L", level_l, meter_width, "speaker");
                        meter_bar(ui, "R", level_r, meter_width, "mic");
                    });
                });
            });
    }

    fn bottom_bar(&mut self, ctx: &egui::Context) {
        let dark = ctx.style().visuals.dark_mode;
        let bar_fill = if dark {
            egui::Color32::from_rgb(32, 35, 44)
        } else {
            egui::Color32::from_rgb(242, 242, 242)
        };
        egui::TopBottomPanel::bottom("selection_toolbar")
            .frame(
                egui::Frame::default()
                    .fill(bar_fill)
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
                    let status_color = if ctx.style().visuals.dark_mode {
                        egui::Color32::from_rgb(198, 204, 218)
                    } else {
                        egui::Color32::from_rgb(60, 60, 60)
                    };
                    ui.label(
                        egui::RichText::new(&self.status)
                            .size(11.0)
                            .color(status_color),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "Actual Rate: {}",
                                self.project.sample_rate
                            ))
                            .size(11.0)
                            .color(status_color),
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
                let range = if slot.name == "AI Noise Reduction (RNNoise)" {
                    0.0..=1.0
                } else {
                    let span = (value.abs() * 2.0).max(2.0);
                    -span..=span
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.add_space(24.0);
                    if mini_slider(ui, &mut edited, range, 118.0) {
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
        let dark = ctx.style().visuals.dark_mode;
        egui::SidePanel::left("realtime_effects_sidebar")
            .default_width(236.0)
            .width_range(210.0..=330.0)
            .frame(
                egui::Frame::default()
                    .fill(if dark {
                        egui::Color32::from_rgb(34, 37, 46)
                    } else {
                        egui::Color32::from_rgb(246, 246, 246)
                    })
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
                            .color(if dark {
                                egui::Color32::from_rgb(228, 232, 240)
                            } else {
                                egui::Color32::from_rgb(35, 35, 35)
                            }),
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
    fn ensure_peaks(&mut self, track_id: u64) -> Rc<Vec<Vec<PeakBucket>>> {
        let version = *self.track_versions.get(&track_id).unwrap_or(&0);
        if let Some((cached_version, peaks)) = self.peak_cache.get(&track_id) {
            if *cached_version == version {
                return Rc::clone(peaks);
            }
        }
        let Some(track) = self.project.tracks.iter().find(|t| t.id == track_id) else {
            return Rc::new(Vec::new());
        };
        let peaks = Rc::new(
            track
                .channels
                .iter()
                .map(|ch| compute_peaks(ch, PEAK_BUCKET))
                .collect::<Vec<Vec<PeakBucket>>>(),
        );
        self.peak_cache
            .insert(track_id, (version, Rc::clone(&peaks)));
        peaks
    }

    fn ensure_spectrogram_tex(
        &mut self,
        ctx: &egui::Context,
        track_id: u64,
    ) -> Option<(egui::TextureId, usize, u32)> {
        let version = *self.track_versions.get(&track_id).unwrap_or(&0);
        let needs_spec = self
            .spectrogram_cache
            .get(&track_id)
            .map(|(v, _)| *v != version)
            .unwrap_or(true);
        if needs_spec {
            let track = self.project.tracks.iter().find(|t| t.id == track_id)?;
            let mono: Vec<f32> = if track.channels.is_empty() {
                Vec::new()
            } else {
                let n = track.frames();
                let inv = 1.0 / track.channels.len() as f32;
                (0..n)
                    .map(|i| track.channels.iter().map(|ch| ch[i]).sum::<f32>() * inv)
                    .collect()
            };
            let spec = spectral::spectrogram(&mono, track.sample_rate, 2048, 512);
            self.spectrogram_cache.insert(track_id, (version, spec));
            self.spectrogram_tex_cache.remove(&track_id);
        }
        let (_, spec) = self.spectrogram_cache.get(&track_id)?;
        let frames = spec.frames();
        let hop = spec.hop;
        let sample_rate = spec.sample_rate;
        let needs_tex = self
            .spectrogram_tex_cache
            .get(&track_id)
            .map(|(v, _)| *v != version)
            .unwrap_or(true);
        if needs_tex && frames > 0 && spec.bins() > 1 {
            let rows = 96usize;
            let tex_w = frames.min(4096);
            let nyquist_hz = sample_rate as f32 / 2.0;
            let log_min = 20.0f32.ln();
            let log_span = nyquist_hz.ln() - log_min;
            let bins_max = (spec.bins() - 1) as f32;
            let mut pixels = vec![egui::Color32::BLACK; tex_w * rows];
            for col in 0..tex_w {
                let f = col * frames / tex_w;
                let mags = &spec.magnitudes_db[f];
                for row in 0..rows {
                    let frac = (rows - 1 - row) as f32 / rows as f32;
                    let freq = (log_min + frac * log_span).exp();
                    let bin = ((freq / nyquist_hz) * bins_max) as usize;
                    let db = mags.get(bin).copied().unwrap_or(-120.0);
                    let t = ((db + 90.0) / 90.0).clamp(0.0, 1.0);
                    pixels[row * tex_w + col] = egui::Color32::from_rgb(
                        (t * 255.0) as u8,
                        (t * t * 220.0) as u8,
                        ((1.0 - t) * 180.0) as u8,
                    );
                }
            }
            let image = egui::ColorImage {
                size: [tex_w, rows],
                pixels,
            };
            let tex = ctx.load_texture(
                format!("spectrogram-{track_id}"),
                image,
                egui::TextureOptions::LINEAR,
            );
            self.spectrogram_tex_cache.insert(track_id, (version, tex));
        }
        self.spectrogram_tex_cache
            .get(&track_id)
            .map(|(_, tex)| (tex.id(), frames * hop, sample_rate))
    }

    fn timeline(&mut self, ctx: &egui::Context) {
        let dark = ctx.style().visuals.dark_mode;
        let bg_fill = if dark {
            egui::Color32::from_rgb(20, 22, 28)
        } else {
            egui::Color32::from_rgb(49, 51, 67)
        };
        let ruler_fill = if dark {
            egui::Color32::from_rgb(38, 41, 52)
        } else {
            egui::Color32::from_rgb(238, 238, 238)
        };
        let ruler_tick = if dark {
            egui::Color32::from_rgb(130, 138, 154)
        } else {
            egui::Color32::from_rgb(120, 120, 120)
        };
        let ruler_text = if dark {
            egui::Color32::from_rgb(208, 214, 226)
        } else {
            egui::Color32::from_rgb(60, 60, 60)
        };
        egui::CentralPanel::default()
            .frame(
                egui::Frame::default()
                    .fill(bg_fill)
                    .inner_margin(egui::Margin::ZERO),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
                let header_width = 155.0;
                let total_width = ui.available_width();
                let wave_width = (total_width - header_width).max(200.0);
                let sr = self.project.sample_rate as f64;
                // Native trackpad horizontal scroll & pinch / Cmd+scroll zoom
                // anchored at the cursor position.
                let panel_rect = ui.max_rect();
                let (scroll_delta, zoom_delta, cmd, shift, hover_pos) = ctx.input(|i| {
                    (
                        i.smooth_scroll_delta,
                        i.zoom_delta(),
                        i.modifiers.command,
                        i.modifiers.shift,
                        i.pointer.hover_pos(),
                    )
                });
                let over_wave = hover_pos.is_some_and(|p| {
                    panel_rect.contains(p) && p.x > panel_rect.left() + header_width
                });
                if over_wave {
                    let cursor_x = hover_pos
                        .map(|p| (p.x - (panel_rect.left() + header_width)).max(0.0))
                        .unwrap_or(wave_width * 0.5);
                    let zoom_factor = if (zoom_delta - 1.0).abs() > 0.001 {
                        Some(zoom_delta)
                    } else if cmd && scroll_delta.y.abs() > 0.1 {
                        Some((scroll_delta.y * 0.005).exp().clamp(0.5, 2.0))
                    } else {
                        None
                    };
                    if let Some(factor) = zoom_factor {
                        let anchor_sec = self.scroll_sec + cursor_x / self.px_per_sec;
                        let new_pps = (self.px_per_sec * factor).clamp(2.0, MAX_PX_PER_SEC);
                        self.px_per_sec = new_pps;
                        self.scroll_sec = (anchor_sec - cursor_x / new_pps).max(0.0);
                    } else if scroll_delta.x.abs() > 0.1 {
                        self.scroll_sec =
                            (self.scroll_sec - scroll_delta.x / self.px_per_sec).max(0.0);
                    } else if shift && scroll_delta.y.abs() > 0.1 {
                        self.scroll_sec =
                            (self.scroll_sec - scroll_delta.y / self.px_per_sec).max(0.0);
                    }
                }
                let rec_end_sec = if self.engine.is_recording() {
                    self.playhead_frame / sr + 2.0
                } else {
                    0.0
                };
                let duration = self.project.duration_sec().max(rec_end_sec).max(10.0);
                let visible_sec = wave_width / self.px_per_sec;
                let max_scroll = (duration as f32 - visible_sec).max(0.0);
                if self.engine.is_recording() {
                    let ph_sec = (self.playhead_frame / sr) as f32;
                    if ph_sec > self.scroll_sec + visible_sec * 0.92 {
                        self.scroll_sec = (ph_sec - visible_sec * 0.75).max(0.0);
                    }
                }
                self.scroll_sec = self.scroll_sec.clamp(0.0, max_scroll.max(0.0) + 5.0);
                let px_per_frame = self.px_per_sec as f64 / sr;
                let scroll_frame = self.scroll_sec as f64 * sr;

                // Time ruler.
                ui.horizontal(|ui| {
                    let (hdr, _) = ui
                        .allocate_exact_size(egui::vec2(header_width, 24.0), egui::Sense::hover());
                    ui.painter().rect_filled(hdr, 0.0, ruler_fill);
                    // Ruler settings gear at the left, as in the reference.
                    draw_icon(
                        ui.painter(),
                        egui::Rect::from_center_size(
                            egui::pos2(hdr.left() + 12.0, hdr.center().y),
                            egui::vec2(15.0, 15.0),
                        ),
                        "gear",
                        ruler_text,
                    );
                    let (rect, response) = ui.allocate_exact_size(
                        egui::vec2(wave_width, 24.0),
                        egui::Sense::click_and_drag(),
                    );
                    let painter = ui.painter_at(rect);
                    painter.rect_filled(rect, 0.0, ruler_fill);
                    let step_sec = if self.px_per_sec > 30_000.0 {
                        0.001
                    } else if self.px_per_sec > 12_000.0 {
                        0.005
                    } else if self.px_per_sec > 5_000.0 {
                        0.01
                    } else if self.px_per_sec > 2_000.0 {
                        0.02
                    } else if self.px_per_sec > 1_000.0 {
                        0.05
                    } else if self.px_per_sec > 600.0 {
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
                                egui::Stroke::new(1.0_f32, ruler_tick),
                            );
                            painter.text(
                                egui::pos2(x + 3.0, rect.top() + 3.0),
                                egui::Align2::LEFT_TOP,
                                if step_sec >= 1.0 {
                                    format!("{t:.0}")
                                } else if step_sec >= 0.1 {
                                    format!("{t:.1}")
                                } else if step_sec >= 0.01 {
                                    format!("{t:.2}")
                                } else {
                                    format!("{t:.3}")
                                },
                                egui::FontId::proportional(10.0),
                                ruler_text,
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
                            let f = self.snap_frame(frame.max(0.0) as usize);
                            self.playhead_frame = f as f64;
                            self.play_start_frame = f;
                        }
                    }
                    // Selection range highlight on the time ruler (Audacity style).
                    if let Some((sel_start, sel_end)) = self.selection_range() {
                        if sel_end > sel_start {
                            let sx1 = (rect.left()
                                + ((sel_start as f64 - scroll_frame) * px_per_frame) as f32)
                                .clamp(rect.left(), rect.right());
                            let sx2 = (rect.left()
                                + ((sel_end as f64 - scroll_frame) * px_per_frame) as f32)
                                .clamp(rect.left(), rect.right());
                            if sx2 > sx1 {
                                painter.rect_filled(
                                    egui::Rect::from_min_max(
                                        egui::pos2(sx1, rect.top()),
                                        egui::pos2(sx2, rect.bottom()),
                                    ),
                                    0.0,
                                    egui::Color32::from_rgba_unmultiplied(65, 140, 245, 120),
                                );
                                let edge = egui::Stroke::new(
                                    2.0_f32,
                                    egui::Color32::from_rgb(100, 185, 255),
                                );
                                painter.line_segment(
                                    [egui::pos2(sx1, rect.top()), egui::pos2(sx1, rect.bottom())],
                                    edge,
                                );
                                painter.line_segment(
                                    [egui::pos2(sx2, rect.top()), egui::pos2(sx2, rect.bottom())],
                                    edge,
                                );
                            }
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
                            let f = (t * sr).max(0.0);
                            self.playhead_frame = f;
                            self.play_start_frame = f as usize;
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
                        if self.engine.is_recording() {
                            self.recording_track_row(
                                ui,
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
        // Extract only lightweight metadata — never clone raw audio samples
        // (track.channels) per frame!
        let (
            name,
            channels,
            sample_rate,
            frames,
            offset_frames,
            kind,
            mute,
            solo,
            gain_db,
            pan_val,
            spectrogram,
            multi_view,
            realtime_active,
            clips,
            notes,
            gain_envelope,
            pan_envelope,
        ) = {
            let Some(t) = self.project.track(track_id) else {
                return;
            };
            (
                t.name.clone(),
                t.channel_count().max(1),
                t.sample_rate,
                t.frames(),
                t.offset_frames,
                t.kind,
                t.mute,
                t.solo,
                t.gain_db,
                t.pan,
                t.spectrogram,
                t.multi_view,
                t.realtime_enabled && t.realtime.iter().any(|slot| !slot.bypass),
                t.clips.clone(),
                t.notes.clone(),
                t.gain_envelope.clone(),
                t.pan_envelope.clone(),
            )
        };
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
            let dark = ui.visuals().dark_mode;
            let header_fill = if dark {
                if selected {
                    egui::Color32::from_rgb(52, 62, 82)
                } else {
                    egui::Color32::from_rgb(42, 46, 58)
                }
            } else if selected {
                egui::Color32::from_rgb(207, 220, 238)
            } else {
                egui::Color32::from_rgb(219, 228, 240)
            };
            let header_border = if dark {
                egui::Color32::from_rgb(72, 78, 96)
            } else {
                egui::Color32::from_rgb(170, 170, 170)
            };
            ui.painter().rect(
                header_rect,
                0.0,
                header_fill,
                egui::Stroke::new(1.0_f32, header_border),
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
                    &name,
                    11.5,
                    if dark {
                        egui::Color32::from_rgb(230, 234, 244)
                    } else {
                        egui::Color32::from_rgb(35, 35, 45)
                    },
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
                        .selectable_label(!spectrogram && !multi_view, "Waveform View")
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
                        .selectable_label(spectrogram && !multi_view, "Spectrogram View")
                        .clicked()
                    {
                        if let Some(t) = self.project.track_mut(track_id) {
                            t.spectrogram = true;
                            t.multi_view = false;
                        }
                        self.dirty = true;
                        ui.close_menu();
                    }
                    if ui.selectable_label(multi_view, "Multi-view").clicked() {
                        if let Some(t) = self.project.track_mut(track_id) {
                            t.multi_view = true;
                            t.spectrogram = false;
                        }
                        self.dirty = true;
                        ui.close_menu();
                    }
                    ui.separator();
                    if channels > 1 {
                        if ui
                            .button("Mix Stereo to Mono (Both Ears)")
                            .on_hover_text("Averages L+R into 1 centered mono channel heard in both ears")
                            .clicked()
                        {
                            self.snapshot();
                            if let Some(t) = self.project.track_mut(track_id) {
                                apply_effect(t, (0, 0), Effect::StereoToMono);
                            }
                            self.bump(track_id);
                            self.status = "Mixed stereo track to centered mono (both ears)".to_string();
                            ui.close_menu();
                        }
                        if ui
                            .button("Left Channel to Mono (Both Ears)")
                            .on_hover_text("Keeps only Left (Ch 1) and centers it so you hear it in both ears")
                            .clicked()
                        {
                            self.snapshot();
                            if let Some(t) = self.project.track_mut(track_id) {
                                if let Some(left) = t.channels.first().cloned() {
                                    t.channels = vec![left];
                                }
                            }
                            self.bump(track_id);
                            self.status = "Kept Left channel as centered mono (both ears)".to_string();
                            ui.close_menu();
                        }
                        if ui
                            .button("Right Channel to Mono (Both Ears)")
                            .on_hover_text("Keeps only Right (Ch 2) and centers it so you hear it in both ears")
                            .clicked()
                        {
                            self.snapshot();
                            if let Some(t) = self.project.track_mut(track_id) {
                                if let Some(right) = t.channels.get(1).cloned() {
                                    t.channels = vec![right];
                                }
                            }
                            self.bump(track_id);
                            self.status = "Kept Right channel as centered mono (both ears)".to_string();
                            ui.close_menu();
                        }
                        if ui
                            .button("Split Stereo to 2 Mono Tracks")
                            .on_hover_text("Separates L and R into two independent centered mono tracks")
                            .clicked()
                        {
                            self.snapshot();
                            if let Some(orig) = self.project.track(track_id).cloned() {
                                let right_ch = orig.channels.get(1).cloned();
                                if let Some(t) = self.project.track_mut(track_id) {
                                    if let Some(left) = t.channels.first().cloned() {
                                        t.channels = vec![left];
                                        t.name = format!("{} (L)", orig.name);
                                        t.pan = 0.0;
                                    }
                                }
                                if let Some(right) = right_ch {
                                    let mut rt = Track::new(
                                        0,
                                        format!("{} (R)", orig.name),
                                        vec![right],
                                        orig.sample_rate,
                                    );
                                    rt.offset_frames = orig.offset_frames;
                                    rt.gain_db = orig.gain_db;
                                    self.project.add_track(rt);
                                }
                            }
                            self.bump(track_id);
                            self.dirty = true;
                            self.status = "Split stereo track into 2 centered mono tracks".to_string();
                            ui.close_menu();
                        }
                    } else if ui
                        .button("Mono to Stereo (Duplicate L+R)")
                        .on_hover_text("Duplicates this mono channel into Left and Right")
                        .clicked()
                    {
                        self.snapshot();
                        if let Some(t) = self.project.track_mut(track_id) {
                            apply_effect(t, (0, 0), Effect::MonoToStereo);
                        }
                        self.bump(track_id);
                        self.status = "Duplicated mono track to stereo (L+R)".to_string();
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
                    mute,
                    egui::Color32::from_rgb(250, 205, 90),
                    half,
                ) {
                    self.snapshot_named("Toggle Mute");
                    if let Some(t) = self.project.track_mut(track_id) {
                        t.mute = !t.mute;
                        self.engine
                            .update_track_mix(t.id, t.gain_db, t.pan, t.mute, t.solo);
                    }
                    self.dirty = true;
                }
                if track_toggle(
                    ui,
                    "Solo",
                    solo,
                    egui::Color32::from_rgb(150, 220, 150),
                    half,
                ) {
                    self.snapshot_named("Toggle Solo");
                    if let Some(t) = self.project.track_mut(track_id) {
                        t.solo = !t.solo;
                        self.engine
                            .update_track_mix(t.id, t.gain_db, t.pan, t.mute, t.solo);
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
                let fill = if dark {
                    if response.is_pointer_button_down_on() {
                        egui::Color32::from_rgb(66, 76, 98)
                    } else if response.hovered() {
                        egui::Color32::from_rgb(60, 68, 86)
                    } else {
                        egui::Color32::from_rgb(52, 56, 68)
                    }
                } else if response.is_pointer_button_down_on() {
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
                    egui::Stroke::new(
                        1.0_f32,
                        if dark {
                            egui::Color32::from_rgb(78, 84, 100)
                        } else {
                            egui::Color32::from_rgb(140, 140, 140)
                        },
                    ),
                );
                painter.text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "Effects",
                    egui::FontId::proportional(11.5),
                    if dark {
                        egui::Color32::from_rgb(225, 230, 240)
                    } else {
                        egui::Color32::from_rgb(35, 35, 35)
                    },
                );
                if realtime_active {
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
            let mut gain = gain_db;
            if track_slider(&mut header_ui, &mut gain, -36.0..=36.0, "-", "+") {
                if self.slider_undo_armed != Some((track_id, "gain")) {
                    self.snapshot_named("Track Gain");
                    self.slider_undo_armed = Some((track_id, "gain"));
                }
                if let Some(t) = self.project.track_mut(track_id) {
                    t.gain_db = gain;
                    self.engine
                        .update_track_mix(t.id, t.gain_db, t.pan, t.mute, t.solo);
                }
                self.dirty = true;
                self.status = format!("{name}: gain {gain:+.1} dB (double-click to reset)");
            } else if !ui.input(|i| i.pointer.any_down())
                && self.slider_undo_armed == Some((track_id, "gain"))
            {
                self.slider_undo_armed = None;
            }
            let mut pan = pan_val;
            if track_slider(&mut header_ui, &mut pan, -1.0..=1.0, "L", "R") {
                if self.slider_undo_armed != Some((track_id, "pan")) {
                    self.snapshot_named("Track Pan");
                    self.slider_undo_armed = Some((track_id, "pan"));
                }
                if let Some(t) = self.project.track_mut(track_id) {
                    t.pan = pan;
                    self.engine
                        .update_track_mix(t.id, t.gain_db, t.pan, t.mute, t.solo);
                }
                self.dirty = true;
                let pan_label = if pan.abs() < 0.02 {
                    "Center".to_string()
                } else if pan < 0.0 {
                    format!("{:.0}% L", -pan * 100.0)
                } else {
                    format!("{:.0}% R", pan * 100.0)
                };
                self.status = format!("{name}: pan {pan_label} (double-click to reset)");
            } else if !ui.input(|i| i.pointer.any_down())
                && self.slider_undo_armed == Some((track_id, "pan"))
            {
                self.slider_undo_armed = None;
            }
            }

            // Waveform.
            let (rect, response) = ui.allocate_exact_size(
                egui::vec2(wave_width, row_height),
                egui::Sense::click_and_drag(),
            );
            let painter = ui.painter_at(rect);
            let wave_bg = if dark {
                egui::Color32::from_rgb(28, 32, 44)
            } else {
                egui::Color32::from_rgb(235, 242, 254)
            };
            let wave_border = if selected {
                if dark {
                    egui::Color32::from_rgb(110, 175, 255)
                } else {
                    egui::Color32::BLACK
                }
            } else if dark {
                egui::Color32::from_rgb(56, 62, 78)
            } else {
                egui::Color32::from_rgb(150, 150, 180)
            };
            let title_ink = if dark {
                egui::Color32::from_rgb(218, 224, 238)
            } else {
                egui::Color32::from_rgb(40, 40, 60)
            };
            painter.rect_filled(rect, 0.0, wave_bg);
            painter.rect_stroke(
                rect,
                0.0,
                egui::Stroke::new(if selected { 1.5_f32 } else { 1.0_f32 }, wave_border),
            );
            // Clip title inside the clip, top-left, with ... at top-right.
            let title_display = if gain_db.abs() >= 0.1 {
                format!("{name}  ({gain_db:+.1} dB)")
            } else {
                name.clone()
            };
            painter.text(
                egui::pos2(rect.left() + 34.0, rect.top() + 3.0),
                egui::Align2::LEFT_TOP,
                &title_display,
                egui::FontId::proportional(11.0),
                title_ink,
            );
            painter.text(
                egui::pos2(rect.right() - 8.0, rect.top() + 3.0),
                egui::Align2::RIGHT_TOP,
                "...",
                egui::FontId::proportional(13.0),
                title_ink,
            );
            let frame_at_x =
                |x: f32| -> f64 { scroll_frame + (x - rect.left()) as f64 / px_per_frame };
            let x_at_frame = |frame: f64| -> f32 {
                rect.left() + ((frame - scroll_frame) * px_per_frame) as f32
            };

            if kind == TrackKind::Note {
                // Piano roll: pitch 24..96 mapped bottom to top.
                for note in &notes {
                    let x1 = x_at_frame(offset_frames as f64 + note.start_sec * sample_rate as f64);
                    let x2 = x_at_frame(offset_frames as f64 + (note.start_sec + note.dur_sec) * sample_rate as f64);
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
                    format!("Note track: {} notes", notes.len()), egui::FontId::proportional(11.0),
                    egui::Color32::from_rgb(60, 90, 60));
            } else if kind == TrackKind::Time {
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
            } else if spectrogram || multi_view {
                // Multi-view: spectrogram in the bottom half, waveform
                // lanes (drawn below) in the top half.
                let spec_rect = if multi_view {
                    egui::Rect::from_min_max(
                        egui::pos2(rect.left(), rect.center().y),
                        rect.right_bottom(),
                    )
                } else {
                    rect
                };
                if let Some((tex_id, spec_frames, spec_sr)) =
                    self.ensure_spectrogram_tex(ui.ctx(), track_id)
                {
                    let nyquist_hz = spec_sr as f32 / 2.0;
                    let full_x0 = x_at_frame(offset_frames as f64);
                    let full_x1 = x_at_frame((offset_frames + spec_frames) as f64);
                    if full_x1 > spec_rect.left() && full_x0 < spec_rect.right() {
                        let vis_x0 = full_x0.max(spec_rect.left());
                        let vis_x1 = full_x1.min(spec_rect.right());
                        let span = (full_x1 - full_x0).max(1.0);
                        let u0 = ((vis_x0 - full_x0) / span).clamp(0.0, 1.0);
                        let u1 = ((vis_x1 - full_x0) / span).clamp(0.0, 1.0);
                        let dst = egui::Rect::from_min_max(
                            egui::pos2(vis_x0, spec_rect.top()),
                            egui::pos2(vis_x1, spec_rect.bottom()),
                        );
                        let uv = egui::Rect::from_min_max(egui::pos2(u0, 0.0), egui::pos2(u1, 1.0));
                        painter.image(tex_id, dst, uv, egui::Color32::WHITE);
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
            for (clip_index, clip) in clips.iter().enumerate() {
                let x = x_at_frame((offset_frames + clip.start_frames) as f64);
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
                if sel_end > sel_start {
                    let x1 = x_at_frame(sel_start as f64).clamp(rect.left(), rect.right());
                    let x2 = x_at_frame(sel_end as f64).clamp(rect.left(), rect.right());
                    if x2 > x1 {
                        // Vivid highlight on the active track, subtle guide
                        // band on other tracks (like original Audacity).
                        let fill = if selected {
                            if dark {
                                egui::Color32::from_rgba_unmultiplied(70, 145, 255, 110)
                            } else {
                                egui::Color32::from_rgba_unmultiplied(60, 130, 235, 95)
                            }
                        } else if dark {
                            egui::Color32::from_rgba_unmultiplied(90, 130, 200, 32)
                        } else {
                            egui::Color32::from_rgba_unmultiplied(100, 140, 210, 28)
                        };
                        painter.rect_filled(
                            egui::Rect::from_min_max(egui::pos2(x1, rect.top()), egui::pos2(x2, rect.bottom())),
                            0.0,
                            fill,
                        );
                        let edge_stroke = if selected {
                            egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(95, 180, 255))
                        } else {
                            egui::Stroke::new(1.0_f32, egui::Color32::from_rgba_unmultiplied(95, 180, 255, 90))
                        };
                        painter.line_segment([egui::pos2(x1, rect.top()), egui::pos2(x1, rect.bottom())], edge_stroke);
                        painter.line_segment([egui::pos2(x2, rect.top()), egui::pos2(x2, rect.bottom())], edge_stroke);
                    }
                }
            }
            // Automation envelopes.
            if self.show_envelopes {
                let points = if self.pan_envelope_mode { &pan_envelope } else { &gain_envelope };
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
                    let x = x_at_frame((offset_frames + frame) as f64);
                    line.push(egui::pos2(x, y_of(*value)));
                    painter.circle_filled(egui::pos2(x, y_of(*value)), 4.0, egui::Color32::from_rgb(200, 60, 40));
                }
                painter.add(egui::Shape::line(line, egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(200, 60, 40))));
            }

            let peaks = if (spectrogram && !multi_view) || kind != TrackKind::Wave {
                Rc::new(Vec::new())
            } else {
                self.ensure_peaks(track_id)
            };
            let wave_rect = if multi_view {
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
                            if dark {
                                if value == 0.0 {
                                    egui::Color32::from_rgb(76, 86, 110)
                                } else {
                                    egui::Color32::from_rgb(46, 52, 68)
                                }
                            } else if value == 0.0 {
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
                        if dark {
                            egui::Color32::from_rgb(148, 158, 180)
                        } else {
                            egui::Color32::from_rgb(140, 150, 165)
                        },
                    );
                }
                let peak_color = if dark {
                    egui::Color32::from_rgb(122, 138, 255)
                } else {
                    egui::Color32::from_rgb(99, 98, 210)
                };
                let clip_color = egui::Color32::from_rgb(245, 95, 95);
                let visual_gain = dsp::db_to_gain(gain_db);
                let frames_per_px = 1.0 / px_per_frame.max(1e-9);
                if frames_per_px < PEAK_BUCKET as f64 {
                    // High-zoom precision rendering directly from samples
                    // (no 256-sample staircase blocks).
                    if let Some(raw) = self
                        .project
                        .track(track_id)
                        .and_then(|t| t.channels.get(ch))
                    {
                        if frames_per_px <= 1.0 {
                            let f0 = ((frame_at_x(rect.left()) - offset_frames as f64).floor()
                                as isize
                                - 1)
                                .max(0) as usize;
                            let f1 = ((frame_at_x(rect.right()) - offset_frames as f64).ceil()
                                as usize
                                + 2)
                                .min(raw.len());
                            if f1 > f0 {
                                let pts: Vec<(egui::Pos2, bool)> = (f0..f1)
                                    .map(|i| {
                                        let x = x_at_frame((offset_frames + i) as f64);
                                        let v = raw[i] * visual_gain;
                                        let clipped = v.abs() > 1.0;
                                        let y = center_y - v.clamp(-1.0, 1.0) * amp;
                                        (egui::pos2(x, y), clipped)
                                    })
                                    .collect();
                                let line_pts: Vec<egui::Pos2> =
                                    pts.iter().map(|(p, _)| *p).collect();
                                if line_pts.len() >= 2 {
                                    painter.add(egui::Shape::line(
                                        line_pts,
                                        egui::Stroke::new(1.5_f32, peak_color),
                                    ));
                                }
                                if px_per_frame >= 4.0 {
                                    for (p, clipped) in pts {
                                        painter.circle_filled(
                                            p,
                                            2.5,
                                            if clipped { clip_color } else { peak_color },
                                        );
                                    }
                                }
                            }
                        } else {
                            let mut x = rect.left();
                            while x < rect.right() {
                                let fs = frame_at_x(x) - offset_frames as f64;
                                let fe = frame_at_x(x + 1.0) - offset_frames as f64;
                                if fe > 0.0 && fs < raw.len() as f64 {
                                    let i0 = fs.floor().max(0.0) as usize;
                                    let i1 = (fe.ceil() as usize).max(i0 + 1).min(raw.len());
                                    if i0 < i1 {
                                        let mut min_v = raw[i0];
                                        let mut max_v = raw[i0];
                                        for &s in &raw[i0 + 1..i1] {
                                            if s < min_v {
                                                min_v = s;
                                            }
                                            if s > max_v {
                                                max_v = s;
                                            }
                                        }
                                        let s_min = min_v * visual_gain;
                                        let s_max = max_v * visual_gain;
                                        let clipped = s_max > 1.0 || s_min < -1.0;
                                        let y_top = center_y - s_max.clamp(-1.0, 1.0) * amp;
                                        let y_bottom = center_y - s_min.clamp(-1.0, 1.0) * amp;
                                        painter.rect_filled(
                                            egui::Rect::from_min_max(
                                                egui::pos2(x, y_top),
                                                egui::pos2(x + 1.0, y_bottom.max(y_top + 1.0)),
                                            ),
                                            0.0,
                                            if clipped { clip_color } else { peak_color },
                                        );
                                    }
                                }
                                x += 1.0;
                            }
                        }
                    }
                } else {
                    let mut x = rect.left();
                    while x < rect.right() {
                        let frame_start = frame_at_x(x) - offset_frames as f64;
                        let frame_end = frame_at_x(x + 1.0) - offset_frames as f64;
                        if let Some(col) = column_peak(
                            channel_peaks,
                            PEAK_BUCKET,
                            frame_start,
                            frame_end,
                            frames,
                        ) {
                            let s_min = col.min * visual_gain;
                            let s_max = col.max * visual_gain;
                            let clipped = s_max > 1.0 || s_min < -1.0;
                            let y_top = center_y - s_max.clamp(-1.0, 1.0) * amp;
                            let y_bottom = center_y - s_min.clamp(-1.0, 1.0) * amp;
                            painter.rect_filled(
                                egui::Rect::from_min_max(
                                    egui::pos2(x, y_top),
                                    egui::pos2(x + 1.0, y_bottom.max(y_top + 1.0)),
                                ),
                                0.0,
                                if clipped { clip_color } else { peak_color },
                            );
                        }
                        x += 1.0;
                    }
                }
            }

            // Subtle edit cursor anchor showing where Stop/Space returns.
            if self.engine.is_playing() || self.engine.is_paused() {
                let anchor_x = x_at_frame(self.play_start_frame as f64);
                if anchor_x >= rect.left() && anchor_x <= rect.right() {
                    painter.line_segment(
                        [
                            egui::pos2(anchor_x, rect.top()),
                            egui::pos2(anchor_x, rect.bottom()),
                        ],
                        egui::Stroke::new(
                            1.0_f32,
                            egui::Color32::from_rgba_unmultiplied(40, 80, 160, 140),
                        ),
                    );
                }
            }
            // Playhead (and live selection cursor arrow while dragging!).
            let playhead_x = x_at_frame(self.playhead_frame);
            if playhead_x >= rect.left() && playhead_x <= rect.right() {
                painter.line_segment(
                    [
                        egui::pos2(playhead_x, rect.top()),
                        egui::pos2(playhead_x, rect.bottom()),
                    ],
                    egui::Stroke::new(
                        1.5_f32,
                        if dark {
                            egui::Color32::from_rgb(235, 240, 250)
                        } else {
                            egui::Color32::from_rgb(30, 30, 30)
                        },
                    ),
                );
            }
            if let Some(drag_f) = self.drag_cursor_frame {
                let dx = x_at_frame(drag_f as f64);
                if dx >= rect.left() && dx <= rect.right() {
                    let accent = egui::Color32::from_rgb(115, 200, 255);
                    painter.line_segment(
                        [egui::pos2(dx, rect.top()), egui::pos2(dx, rect.bottom())],
                        egui::Stroke::new(2.0_f32, accent),
                    );
                    painter.add(egui::Shape::convex_polygon(
                        vec![
                            egui::pos2(dx - 6.0, rect.top() + 1.0),
                            egui::pos2(dx + 6.0, rect.top() + 1.0),
                            egui::pos2(dx, rect.top() + 10.0),
                        ],
                        accent,
                        egui::Stroke::NONE,
                    ));
                    if let Some((s, e)) = self.selection_range() {
                        let dur = (e.saturating_sub(s)) as f64 / self.project.sample_rate.max(1) as f64;
                        let badge = format!("{dur:.2} s");
                        let tx = (dx + 8.0).min(rect.right() - 56.0);
                        let ty = rect.top() + 18.0;
                        let brect = egui::Rect::from_min_size(egui::pos2(tx, ty), egui::vec2(52.0, 18.0));
                        painter.rect_filled(brect, 3.0, egui::Color32::from_rgba_unmultiplied(18, 28, 46, 220));
                        painter.rect_stroke(brect, 3.0, egui::Stroke::new(1.0_f32, accent));
                        painter.text(
                            brect.center(),
                            egui::Align2::CENTER_CENTER,
                            badge,
                            egui::FontId::monospace(10.0),
                            egui::Color32::WHITE,
                        );
                    }
                }
            }

            let alt_down = ui.input(|i| i.modifiers.alt);
            let shift_down = ui.input(|i| i.modifiers.shift);
            let title_bar_h = 18.0;
            if !self.show_envelopes {
                if let Some(hp) = response.hover_pos() {
                    let in_title_bar = hp.y <= rect.top() + title_bar_h;
                    let near_edge = self.selection_range().is_some_and(|(s, e)| {
                        let x1 = x_at_frame(s as f64);
                        let x2 = x_at_frame(e as f64);
                        (hp.x - x1).abs() < 7.0 || (hp.x - x2).abs() < 7.0
                    });
                    ui.ctx().set_cursor_icon(if self.clip_move_track == Some(track_id) {
                        egui::CursorIcon::Grabbing
                    } else if near_edge {
                        egui::CursorIcon::ResizeHorizontal
                    } else if alt_down || in_title_bar {
                        egui::CursorIcon::Grab
                    } else {
                        egui::CursorIcon::Text
                    });
                }
            }
            if response.double_clicked() && !self.show_envelopes {
                self.selected_track = Some(track_id);
                let s = offset_frames;
                let e = offset_frames + frames;
                self.selection = Some((s, e));
                self.selection_anchor = Some(s);
                self.playhead_frame = s as f64;
                self.play_start_frame = s;
                self.status = "Selected entire track".to_string();
            } else if response.clicked() {
                self.selected_track = Some(track_id);
                if let Some(pos) = response.interact_pointer_pos() {
                    if self.show_envelopes {
                        let frame = (frame_at_x(pos.x) - offset_frames as f64).max(0.0) as usize;
                        let value = if self.pan_envelope_mode {
                            ((rect.center().y - pos.y) / (rect.height() / 2.0)).clamp(-1.0, 1.0)
                        } else {
                            ((rect.bottom() - pos.y) / rect.height() * 2.0).clamp(0.0, 2.0)
                        };
                        self.snapshot_named("Envelope Point");
                        if let Some(t) = self.project.track_mut(track_id) {
                            let points = if self.pan_envelope_mode { &mut t.pan_envelope } else { &mut t.gain_envelope };
                            if let Some(existing) = points.iter_mut().find(|(f, _)| f.abs_diff(frame) < sample_rate as usize / 20) {
                                *existing = (frame, value);
                            } else {
                                points.push((frame, value));
                                points.sort_by_key(|(f, _)| *f);
                            }
                        }
                        self.dirty = true;
                        self.status = "Envelope point added. Right-click waveform clears envelope points near the click.".to_string();
                    } else if shift_down {
                        let f = self.snap_frame(frame_at_x(pos.x).max(0.0) as usize);
                        let (s, e) = match self.selection_range() {
                            Some((cur_s, cur_e)) => {
                                if f.abs_diff(cur_s) <= f.abs_diff(cur_e) {
                                    (f.min(cur_e), f.max(cur_e))
                                } else {
                                    (f.min(cur_s), f.max(cur_s))
                                }
                            }
                            None => {
                                let anchor = self.playhead_frame.max(0.0) as usize;
                                (anchor.min(f), anchor.max(f))
                            }
                        };
                        self.selection = Some((s, e));
                        self.selection_anchor = Some(s);
                        self.playhead_frame = s as f64;
                        self.play_start_frame = s;
                    } else {
                        let f = self.snap_frame(frame_at_x(pos.x).max(0.0) as usize);
                        self.playhead_frame = f as f64;
                        self.play_start_frame = f;
                        self.selection = None;
                        self.selection_anchor = None;
                    }
                }
            }
            if response.secondary_clicked() && self.show_envelopes {
                if let Some(pos) = response.interact_pointer_pos() {
                    let frame = (frame_at_x(pos.x) - offset_frames as f64).max(0.0) as usize;
                    self.snapshot_named("Delete Envelope Point");
                    if let Some(t) = self.project.track_mut(track_id) {
                        let points = if self.pan_envelope_mode { &mut t.pan_envelope } else { &mut t.gain_envelope };
                        points.retain(|(f, _)| f.abs_diff(frame) >= sample_rate as usize / 10);
                    }
                    self.dirty = true;
                }
            }
            if response.drag_started() && !self.show_envelopes {
                self.selected_track = Some(track_id);
                if let Some(pos) = response.interact_pointer_pos() {
                    let in_title_bar = pos.y <= rect.top() + title_bar_h;
                    if alt_down || in_title_bar {
                        self.snapshot_named("Move Clip");
                        self.clip_move_track = Some(track_id);
                    } else {
                        let frame = self.snap_frame(frame_at_x(pos.x).max(0.0) as usize);
                        let resized = self.selection_range().and_then(|(s, e)| {
                            let x1 = x_at_frame(s as f64);
                            let x2 = x_at_frame(e as f64);
                            if (pos.x - x1).abs() < 7.0 {
                                Some(e)
                            } else if (pos.x - x2).abs() < 7.0 {
                                Some(s)
                            } else {
                                None
                            }
                        });
                        let anchor = resized.unwrap_or(frame);
                        self.selection_anchor = Some(anchor);
                        self.selection = Some((anchor.min(frame), anchor.max(frame)));
                        self.playhead_frame = anchor.min(frame) as f64;
                        self.play_start_frame = anchor.min(frame);
                        if spectrogram {
                            let nyquist_hz = sample_rate as f32 / 2.0;
                            let frac = ((rect.bottom() - pos.y) / rect.height()).clamp(0.0, 1.0);
                            let freq =
                                (20.0f32.ln() + frac * (nyquist_hz.ln() - 20.0f32.ln())).exp();
                            self.freq_selection = Some((freq, freq));
                        }
                    }
                }
            }
            if response.dragged() {
                if let Some(pos) = response.interact_pointer_pos() {
                    if self.clip_move_track == Some(track_id) || alt_down {
                        // Move the whole track content (drag title bar or Alt+drag).
                        let delta = response.drag_delta().x as f64 / px_per_frame;
                        if let Some(t) = self.project.track_mut(track_id) {
                            let new_offset = (t.offset_frames as f64 + delta).max(0.0);
                            t.offset_frames = new_offset as usize;
                        }
                        self.dirty = true;
                        self.status = "Moved clip".to_string();
                    } else if !self.show_envelopes {
                        let frame = self.snap_frame(frame_at_x(pos.x).max(0.0) as usize);
                        let anchor = self.selection_anchor.unwrap_or(frame);
                        let s = anchor.min(frame);
                        let e = anchor.max(frame);
                        self.selection = Some((s, e));
                        self.playhead_frame = s as f64;
                        self.play_start_frame = s;
                        self.drag_cursor_frame = Some(frame);
                        if spectrogram {
                            let nyquist_hz = sample_rate as f32 / 2.0;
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
            if response.drag_stopped() {
                self.drag_cursor_frame = None;
                self.clip_move_track = None;
            }
        });
        ui.add_space(4.0);
    }

    fn recording_track_row(
        &mut self,
        ui: &mut egui::Ui,
        header_width: f32,
        wave_width: f32,
        scroll_frame: f64,
        px_per_frame: f64,
    ) {
        let row_h = 96.0;
        let proj_sr = self.project.sample_rate as f64;
        let rec_sr = self.engine.recording_sample_rate().max(1) as f64;
        let rec_ch = self.engine.recording_channels();
        let start_frame = self.engine.recording_start_frame() as f64;
        let elapsed = self.engine.recording_elapsed_sec();
        let playhead_frame = self.playhead_frame;

        ui.horizontal(|ui| {
            let (hdr, _) =
                ui.allocate_exact_size(egui::vec2(header_width, row_h), egui::Sense::hover());
            let hp = ui.painter_at(hdr);
            hp.rect_filled(hdr, 0.0, egui::Color32::from_rgb(245, 224, 224));
            hp.rect_stroke(
                hdr,
                0.0,
                egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(210, 75, 75)),
            );
            hp.circle_filled(
                egui::pos2(hdr.left() + 18.0, hdr.top() + 20.0),
                6.0,
                egui::Color32::from_rgb(220, 35, 35),
            );
            hp.text(
                egui::pos2(hdr.left() + 30.0, hdr.top() + 20.0),
                egui::Align2::LEFT_CENTER,
                "RECORDING",
                egui::FontId::proportional(12.5),
                egui::Color32::from_rgb(165, 25, 25),
            );
            let mins = (elapsed / 60.0) as u64;
            let secs = elapsed % 60.0;
            hp.text(
                egui::pos2(hdr.left() + 12.0, hdr.top() + 46.0),
                egui::Align2::LEFT_CENTER,
                format!("{mins:02}:{secs:04.1}"),
                egui::FontId::monospace(14.0),
                egui::Color32::from_rgb(45, 20, 20),
            );
            hp.text(
                egui::pos2(hdr.left() + 12.0, hdr.top() + 70.0),
                egui::Align2::LEFT_CENTER,
                format!("{rec_ch} ch · {} Hz", self.engine.recording_sample_rate()),
                egui::FontId::proportional(10.5),
                egui::Color32::from_rgb(100, 60, 60),
            );

            let (rect, _) =
                ui.allocate_exact_size(egui::vec2(wave_width, row_h), egui::Sense::hover());
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 0.0, egui::Color32::from_rgb(66, 44, 48));
            painter.line_segment(
                [
                    egui::pos2(rect.left(), rect.center().y),
                    egui::pos2(rect.right(), rect.center().y),
                ],
                egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(110, 75, 80)),
            );

            let (peaks, bucket) = self.engine.recording_peaks();
            let bucket_proj_frames = bucket as f64 * (proj_sr / rec_sr);
            let mid_y = rect.center().y;
            let half_h = rect.height() * 0.44;
            let stroke = egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(245, 110, 110));
            let cols = rect.width().ceil().max(1.0) as usize;
            let mut col_min = vec![0.0f32; cols];
            let mut col_max = vec![0.0f32; cols];
            let mut col_hit = vec![false; cols];
            for (i, &(min_v, max_v)) in peaks.iter().enumerate() {
                let f = start_frame + i as f64 * bucket_proj_frames;
                let xf = (f - scroll_frame) * px_per_frame;
                if xf < 0.0 || xf >= cols as f64 {
                    continue;
                }
                let c = xf as usize;
                if !col_hit[c] {
                    col_hit[c] = true;
                    col_min[c] = min_v;
                    col_max[c] = max_v;
                } else {
                    if min_v < col_min[c] {
                        col_min[c] = min_v;
                    }
                    if max_v > col_max[c] {
                        col_max[c] = max_v;
                    }
                }
            }
            for c in 0..cols {
                if !col_hit[c] {
                    continue;
                }
                let x = rect.left() + c as f32;
                let y0 = mid_y - col_max[c].clamp(-1.0, 1.0) * half_h;
                let y1 = mid_y - col_min[c].clamp(-1.0, 1.0) * half_h;
                painter.line_segment([egui::pos2(x, y0), egui::pos2(x, y1)], stroke);
            }

            let ph_x = rect.left() + ((playhead_frame - scroll_frame) * px_per_frame) as f32;
            if ph_x >= rect.left() && ph_x <= rect.right() {
                painter.line_segment(
                    [
                        egui::pos2(ph_x, rect.top()),
                        egui::pos2(ph_x, rect.bottom()),
                    ],
                    egui::Stroke::new(2.0_f32, egui::Color32::from_rgb(255, 90, 90)),
                );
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
                                    let default_in_label = format!(
                                        "System default ({})",
                                        self.engine.default_input_name
                                    );
                                    let selected_in = if self.prefs.devices.input_device.is_empty() {
                                        default_in_label.as_str()
                                    } else {
                                        self.prefs.devices.input_device.as_str()
                                    };
                                    let mut changed = false;
                                    ui.label("Input device:");
                                    egui::ComboBox::from_id_salt("pref_input_device")
                                        .selected_text(selected_in)
                                        .width(340.0)
                                        .show_ui(ui, |ui| {
                                            if ui
                                                .selectable_value(
                                                    &mut self.prefs.devices.input_device,
                                                    String::new(),
                                                    &default_in_label,
                                                )
                                                .changed()
                                            {
                                                changed = true;
                                            }
                                            for name in self.engine.input_devices.clone() {
                                                if ui
                                                    .selectable_value(
                                                        &mut self.prefs.devices.input_device,
                                                        name.clone(),
                                                        name,
                                                    )
                                                    .changed()
                                                {
                                                    changed = true;
                                                }
                                            }
                                        });
                                    ui.add_space(6.0);
                                    let default_out_label = format!(
                                        "System default ({})",
                                        self.engine.default_output_name
                                    );
                                    let selected_out = if self.prefs.devices.output_device.is_empty() {
                                        default_out_label.as_str()
                                    } else {
                                        self.prefs.devices.output_device.as_str()
                                    };
                                    ui.label("Output device:");
                                    egui::ComboBox::from_id_salt("pref_output_device")
                                        .selected_text(selected_out)
                                        .width(340.0)
                                        .show_ui(ui, |ui| {
                                            if ui
                                                .selectable_value(
                                                    &mut self.prefs.devices.output_device,
                                                    String::new(),
                                                    &default_out_label,
                                                )
                                                .changed()
                                            {
                                                changed = true;
                                            }
                                            for name in self.engine.output_devices.clone() {
                                                if ui
                                                    .selectable_value(
                                                        &mut self.prefs.devices.output_device,
                                                        name.clone(),
                                                        name,
                                                    )
                                                    .changed()
                                                {
                                                    changed = true;
                                                }
                                            }
                                        });
                                    if changed {
                                        self.engine.stop_monitoring();
                                        self.engine.set_preferred_devices(
                                            &self.prefs.devices.input_device,
                                            &self.prefs.devices.output_device,
                                        );
                                        if self.engine.is_playing() || self.engine.is_paused() {
                                            self.engine.stop();
                                        }
                                        self.status = format!(
                                            "Audio devices set — Output: {}, Input: {}",
                                            self.engine.output_name, self.engine.input_name
                                        );
                                    }
                                    ui.add_space(6.0);
                                    ui.label("Recording channels:");
                                    let mut mode = self.engine.record_mode();
                                    let prev_mode = mode;
                                    egui::ComboBox::from_id_salt("pref_record_mode")
                                        .selected_text(mode.label())
                                        .width(340.0)
                                        .show_ui(ui, |ui| {
                                            for m in RecordMode::ALL {
                                                ui.selectable_value(&mut mode, m, m.label());
                                            }
                                        });
                                    if mode != prev_mode {
                                        self.engine.set_record_mode(mode);
                                        let dir = config_dir();
                                        let _ = std::fs::create_dir_all(&dir);
                                        let _ = std::fs::write(dir.join("record_mode"), mode.as_key());
                                        self.status = format!("Recording mode: {}", mode.label());
                                    }
                                    ui.add_space(6.0);
                                    if ui.button("Refresh Devices").clicked() {
                                        self.engine.refresh_devices();
                                        self.status = format!(
                                            "Found {} output and {} input audio device(s)",
                                            self.engine.output_devices.len(),
                                            self.engine.input_devices.len()
                                        );
                                    }
                                }
                                1 => {
                                    ui.add(egui::Slider::new(&mut self.prefs.playback.buffer_ms, 10..=1000).text("Buffer (ms)"));
                                    ui.checkbox(&mut self.prefs.playback.software_playthrough, "Software playthrough");
                                }
                                2 => {
                                    ui.checkbox(&mut self.prefs.recording.sound_activated, "Sound activated recording");
                                    ui.add(egui::Slider::new(&mut self.prefs.recording.threshold_db, -80.0..=0.0).text("Threshold (dB)"));
                                    ui.add_space(6.0);
                                    ui.add(
                                        egui::Slider::new(
                                            &mut self.prefs.recording.latency_compensation_ms,
                                            -500.0..=500.0,
                                        )
                                        .suffix(" ms")
                                        .text("Overdub latency compensation"),
                                    )
                                    .on_hover_text(
                                        "Negative values shift newly overdubbed tracks earlier to compensate for USB/Bluetooth audio latency.",
                                    );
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
                                    ui.label(format!("One shortcut per line: Action=Key (for example Play=F5, Export={MOD_KEY}+Shift+E)."));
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
                        self.engine.set_preferred_devices(
                            &self.prefs.devices.input_device,
                            &self.prefs.devices.output_device,
                        );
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
            Dialog::ConfirmOverwrite(path, mode) => {
                let mut overwrite = false;
                let mut cancel = false;
                egui::Window::new("Confirm Overwrite")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.label(format!(
                            "\"{}\" already exists. Do you want to replace it?",
                            path.file_name().and_then(|s| s.to_str()).unwrap_or("file")
                        ));
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("Overwrite").clicked() {
                                overwrite = true;
                            }
                            if ui.button("Cancel").clicked() {
                                cancel = true;
                            }
                        });
                    });
                if overwrite {
                    self.execute_file_action(mode, &path);
                } else if !cancel {
                    reopen = Some(Dialog::ConfirmOverwrite(path, mode));
                }
            }
            Dialog::About => {
                egui::Window::new("About OpenWave")
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        if let Some(texture) = &logo_texture {
                            ui.vertical_centered(|ui| {
                                ui.image((texture.id(), egui::vec2(96.0, 96.0)));
                            });
                        }
                        ui.heading("OpenWave");
                        ui.label(format!("Version {VERSION}"));
                        ui.label(
                            "Fast, offline multitrack audio editor for macOS, Windows, and Linux.",
                        );
                        ui.label(
                            "Live overdub recording, real-time mix preview, offline RNNoise AI",
                        );
                        ui.label(
                            "denoising, effects preview, WAV/MP3/FLAC/OGG/AIFF import & export.",
                        );
                        ui.separator();
                        ui.label("Maintained by ZaydelJmz (github.com/ZaydelJmz/OpenWave).");
                        ui.label("Based on ruAudacity by AunuCore (GPL-3.0-or-later).");
                        ui.label("OpenWave is not affiliated with Audacity or Muse Group.");
                        ui.label("Licensed under GPL-3.0-or-later.");
                        if ui.button("Close").clicked() {
                            keep_open = false;
                        }
                    });
                if keep_open {
                    reopen = Some(Dialog::About);
                }
            }
            Dialog::ConfirmUnsaved(action) => {
                let mut save = false;
                let mut discard = false;
                let mut cancel = false;
                let label = match action {
                    PendingAction::Close => "closing OpenWave",
                    PendingAction::NewProject => "creating a new project",
                    PendingAction::OpenProject => "opening another project",
                    PendingAction::LoadDemo => "loading the demo project",
                };
                egui::Window::new("Unsaved Changes")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.label(format!(
                            "Save changes to \"{}\" before {label}?",
                            self.project.name
                        ));
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("Save").clicked() {
                                save = true;
                            }
                            if ui.button("Don't Save").clicked() {
                                discard = true;
                            }
                            if ui.button("Cancel").clicked() {
                                cancel = true;
                            }
                        });
                    });
                if save {
                    if let Some(path) = self.project_path.clone() {
                        self.save_project_to(&path);
                        if !self.dirty {
                            self.perform_pending_action(ctx, action);
                        }
                    } else {
                        self.open_file_dialog(FileMode::SaveProject);
                        return;
                    }
                } else if discard {
                    self.perform_pending_action(ctx, action);
                } else if !cancel {
                    reopen = Some(Dialog::ConfirmUnsaved(action));
                }
            }
            Dialog::Shortcuts => {
                egui::Window::new("Keyboard Shortcuts")
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        let undo_redo = format!("{MOD_KEY}+Z / {MOD_KEY}+Y");
                        let cut_copy_paste = format!("{MOD_KEY}+X / {MOD_KEY}+C / {MOD_KEY}+V");
                        let silence = format!("{MOD_KEY}+L");
                        let sel_all = format!("{MOD_KEY}+A");
                        let save = format!("{MOD_KEY}+S");
                        let open = format!("{MOD_KEY}+O");
                        let export = format!("{MOD_KEY}+E");
                        let add_label = format!("{MOD_KEY}+B");
                        for (key, action) in [
                            ("Space", "Play or Stop (returns to marker)"),
                            ("P", "Pause or Resume in place"),
                            (undo_redo.as_str(), "Undo / Redo"),
                            (cut_copy_paste.as_str(), "Cut / Copy / Paste"),
                            ("Delete / Backspace", "Delete selection (ripple)"),
                            (silence.as_str(), "Silence selection"),
                            (sel_all.as_str(), "Select all"),
                            (save.as_str(), "Save project"),
                            (open.as_str(), "Open audio"),
                            (export.as_str(), "Export audio"),
                            ("Home / End", "Skip to start / end"),
                            (add_label.as_str(), "Add label at playhead"),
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
                            "AI Noise Reduction (RNNoise)" => {
                                ui.label("100% offline neural voice denoiser (RNNoise).");
                                ui.label("Best for removing fan, AC, keyboard, and constant hiss from speech.");
                                ui.add_space(4.0);
                                let mut pct = (effect.a * 100.0).round();
                                if ui
                                    .add(egui::Slider::new(&mut pct, 0.0..=100.0).suffix("%").text("Strength"))
                                    .changed()
                                {
                                    effect.a = pct / 100.0;
                                }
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
                                ui.label("Repairs a short damaged selection (click/dropout, max 0.5 s) by interpolating from the samples just outside it.");
                                ui.label("For background noise or hiss across a track, use Quick Fix > Clean Voice (AI - RNNoise).");
                            }
                            "Studio Fade Out" => {
                                ui.label("Exponential studio-style fade to silence over the selection.");
                            }
                            _ => {}
                        }
                        let mut preview = false;
                        ui.horizontal(|ui| {
                            if ui.button("Preview (5 s)").clicked() {
                                preview = true;
                            }
                            if ui.button("Apply").clicked() {
                                apply = true;
                            }
                            if ui.button("Cancel").clicked() {
                                cancel = true;
                            }
                        });
                        if preview {
                            self.preview_effect_dialog(&effect);
                        }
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
                    let raw_path = file.dir.join(file.filename.trim());
                    let path = if matches!(file.mode, FileMode::SaveProject)
                        && raw_path.extension().is_none()
                    {
                        raw_path.with_extension("ruaudacity")
                    } else {
                        raw_path
                    };
                    let is_write = matches!(
                        file.mode,
                        FileMode::SaveProject
                            | FileMode::ExportMix
                            | FileMode::ExportTrack
                            | FileMode::ExportSelection
                            | FileMode::SampleData
                            | FileMode::SaveMidi
                            | FileMode::MacroSave
                    );
                    if is_write && path.exists() {
                        reopen = Some(Dialog::ConfirmOverwrite(path, file.mode));
                    } else {
                        self.execute_file_action(file.mode, &path);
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
