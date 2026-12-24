//! Native audio plug-in hosting for ruAudacity.
//!
//! This crate *actually processes audio* through third-party native
//! plug-ins. Supported formats, in priority order:
//!
//! | Format | Route | Status |
//! |--------|-------|--------|
//! | VST3   | `vst3` crate COM bindings (`IPluginFactory`/`IComponent`/`IAudioProcessor`/`IEditController`) | implemented |
//! | CLAP   | `clack-host` + `clack-extensions` (params/audio-ports/latency/tail) | implemented |
//! | LV2    | direct LV2 descriptor ABI via `libloading` + `.ttl` port metadata | implemented |
//! | LADSPA | direct C ABI via `libloading` | implemented |
//! | VST2   | direct `AEffect` C ABI via `libloading` (incl. shell plug-ins) | implemented |
//! | AU     | macOS only | **not implemented** — scan paths are known, processing returns an honest error |
//! | Vamp   | analysis plug-ins, not effects | **not implemented** — documented only |
//!
//! LV2 note: the `livi` crate was evaluated first; it hard-depends on
//! `lilv` + `jack` system development libraries, which are not present on
//! every target (and were absent on the build VM). The direct descriptor
//! ABI (`lv2_descriptor` / `instantiate` / `connect_port` / `run`) is the
//! same interface lilv ultimately drives, needs no extra system libraries,
//! and is isolated in [`lv2`].
//!
//! # Safety / crash risk
//!
//! Plug-ins are native code loaded **in-process**. A buggy or malicious
//! plug-in can crash or corrupt the host process; there is no sandbox.
//! All `unsafe` FFI is isolated in the per-format modules with safety
//! comments. A future hardening step is an out-of-process scanner/host
//! (as Audacity does); the public API here is shaped so that swap does
//! not change callers.
//!
//! # GUI integration sketch
//!
//! ```ignore
//! let plugins = ruaudacity_plugin_host::list_plugins();
//! // Effect menu: group by plugin.format, label plugin.name.
//! // On selection, fetch parameter UI data (instantiates the plug-in):
//! let described = ruaudacity_plugin_host::describe_plugin(&plugins[0])?;
//! for p in &described.parameters {
//!     // slider p.min..=p.max, initial p.default, label format!("{} {}", p.name, p.units)
//! }
//! // Destructive apply on a selection (interleaved f32):
//! let (out, latency) = ruaudacity_plugin_host::process_file_or_buffer(
//!     &described, &interleaved, channels, sample_rate,
//!     &[("Gain".into(), -6.0)],
//! )?;
//! ```
//!
//! Realtime stacks should not call [`process_file_or_buffer`] on the audio
//! thread: it instantiates the plug-in and allocates. It is an offline
//! (destructive-apply / render) API. A realtime wrapper would keep a live
//! instance per format module; the per-format `run_once` functions are the
//! seam for that.

use std::path::{Path, PathBuf};

pub mod clap;
pub mod ladspa;
pub mod lv2;
pub mod vst2;
pub mod vst3;

/// Block size used for offline processing.
pub(crate) const BLOCK: usize = 512;

/// Plug-in format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PluginFormat {
    Vst3,
    Clap,
    Lv2,
    Ladspa,
    Vst2,
    /// Audio Units (macOS). Documented, not implemented.
    AudioUnit,
    /// Vamp analysis plug-ins. Documented, not implemented.
    Vamp,
}

impl PluginFormat {
    pub fn label(&self) -> &'static str {
        match self {
            PluginFormat::Vst3 => "VST3",
            PluginFormat::Clap => "CLAP",
            PluginFormat::Lv2 => "LV2",
            PluginFormat::Ladspa => "LADSPA",
            PluginFormat::Vst2 => "VST2",
            PluginFormat::AudioUnit => "AU",
            PluginFormat::Vamp => "Vamp",
        }
    }
    /// Whether this build can process audio through the format.
    pub fn is_supported(&self) -> bool {
        matches!(
            self,
            PluginFormat::Vst3
                | PluginFormat::Clap
                | PluginFormat::Lv2
                | PluginFormat::Ladspa
                | PluginFormat::Vst2
        )
    }
}

/// One automatable parameter, in the plug-in's native (plain) units.
#[derive(Clone, Debug, PartialEq)]
pub struct ParamInfo {
    pub name: String,
    /// Stable identifier where the format has one (CLAP id, LV2 symbol,
    /// VST3 ParamID, LADSPA/VST2 index). Used for exact matching.
    pub id: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    pub units: String,
}

/// A discovered plug-in. One file/bundle may yield many of these
/// (e.g. the LSP bundles contain >100 plug-ins each).
#[derive(Clone, Debug, PartialEq)]
pub struct PluginInfo {
    pub format: PluginFormat,
    pub name: String,
    pub path: PathBuf,
    /// Format-stable unique id: CLAP id, VST3 class id (hex), LV2 URI,
    /// LADSPA label, VST2 uniqueID.
    pub unique_id: String,
    pub vendor: String,
    /// Parameters. Filled during [`list_plugins`] when metadata allows it
    /// without instantiating the plug-in (LV2 `.ttl`, LADSPA descriptor);
    /// otherwise filled by [`describe_plugin`], which instantiates it.
    pub parameters: Vec<ParamInfo>,
}

/// Standard search directories for a format on this OS, honouring the
/// usual `*_PATH` environment overrides plus `RUAUDACITY_PLUGIN_PATH`
/// (extra directories searched for every format).
pub fn search_dirs(format: PluginFormat) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let env_var = match format {
        PluginFormat::Vst3 => Some("VST3_PATH"),
        PluginFormat::Clap => Some("CLAP_PATH"),
        PluginFormat::Lv2 => Some("LV2_PATH"),
        PluginFormat::Ladspa => Some("LADSPA_PATH"),
        PluginFormat::Vst2 => Some("VST_PATH"),
        PluginFormat::AudioUnit | PluginFormat::Vamp => None,
    };
    let sep = if cfg!(windows) { ';' } else { ':' };
    for var in env_var.into_iter().chain(["RUAUDACITY_PLUGIN_PATH"]) {
        if let Ok(value) = std::env::var(var) {
            dirs.extend(
                value
                    .split(sep)
                    .filter(|p| !p.is_empty())
                    .map(PathBuf::from),
            );
        }
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    #[cfg(target_os = "linux")]
    {
        let (home_sub, sys): (&[&str], &[&str]) = match format {
            PluginFormat::Vst3 => (&[".vst3"], &["/usr/lib/vst3", "/usr/local/lib/vst3"]),
            PluginFormat::Clap => (&[".clap"], &["/usr/lib/clap", "/usr/local/lib/clap"]),
            PluginFormat::Lv2 => (&[".lv2"], &["/usr/lib/lv2", "/usr/local/lib/lv2"]),
            PluginFormat::Ladspa => (&[".ladspa"], &["/usr/lib/ladspa", "/usr/local/lib/ladspa"]),
            PluginFormat::Vst2 => (&[".vst"], &["/usr/lib/vst", "/usr/local/lib/vst"]),
            PluginFormat::AudioUnit => (&[], &[]),
            PluginFormat::Vamp => (&[".vamp"], &["/usr/lib/vamp", "/usr/local/lib/vamp"]),
        };
        if let Some(home) = &home {
            dirs.extend(home_sub.iter().map(|s| home.join(s)));
        }
        dirs.extend(sys.iter().map(PathBuf::from));
    }
    #[cfg(target_os = "macos")]
    {
        let (home_sub, sys): (&[&str], &[&str]) = match format {
            PluginFormat::Vst3 => (
                &["Library/Audio/Plug-Ins/VST3"],
                &["/Library/Audio/Plug-Ins/VST3"],
            ),
            PluginFormat::Clap => (
                &["Library/Audio/Plug-Ins/CLAP"],
                &["/Library/Audio/Plug-Ins/CLAP"],
            ),
            PluginFormat::Lv2 => (
                &["Library/Audio/Plug-Ins/LV2", ".lv2"],
                &["/Library/Audio/Plug-Ins/LV2", "/usr/local/lib/lv2"],
            ),
            PluginFormat::Ladspa => (&[".ladspa"], &["/usr/local/lib/ladspa"]),
            PluginFormat::Vst2 => (
                &["Library/Audio/Plug-Ins/VST"],
                &["/Library/Audio/Plug-Ins/VST"],
            ),
            PluginFormat::AudioUnit => (
                &["Library/Audio/Plug-Ins/Components"],
                &["/Library/Audio/Plug-Ins/Components"],
            ),
            PluginFormat::Vamp => (
                &["Library/Audio/Plug-Ins/Vamp"],
                &["/Library/Audio/Plug-Ins/Vamp"],
            ),
        };
        if let Some(home) = &home {
            dirs.extend(home_sub.iter().map(|s| home.join(s)));
        }
        dirs.extend(sys.iter().map(PathBuf::from));
    }
    #[cfg(target_os = "windows")]
    {
        let _ = &home;
        let common = std::env::var_os("CommonProgramFiles")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\Common Files"));
        match format {
            PluginFormat::Vst3 => dirs.push(common.join("VST3")),
            PluginFormat::Clap => dirs.push(common.join("CLAP")),
            PluginFormat::Lv2 => dirs.push(common.join("LV2")),
            PluginFormat::Ladspa => {}
            PluginFormat::Vst2 => {
                dirs.push(common.join("VST2"));
                dirs.push(PathBuf::from(r"C:\Program Files\VstPlugins"));
                dirs.push(PathBuf::from(r"C:\Program Files\Steinberg\VstPlugins"));
            }
            PluginFormat::AudioUnit | PluginFormat::Vamp => {}
        }
    }
    dirs
}

/// Candidate plug-in files/bundles inside one directory for a format.
/// Non-recursive except for one level of vendor sub-directories, which is
/// how CLAP/VST3 installers commonly lay out plug-ins.
fn candidates_in(dir: &Path, format: PluginFormat) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let exts: &[&str] = match format {
        PluginFormat::Vst3 => &["vst3"],
        PluginFormat::Clap => &["clap"],
        PluginFormat::Lv2 => &["lv2"],
        PluginFormat::Ladspa => &["so", "dll", "dylib"],
        PluginFormat::Vst2 => &["so", "dll", "dylib", "vst"],
        PluginFormat::AudioUnit => &["component"],
        PluginFormat::Vamp => &["so", "dll", "dylib"],
    };
    fn walk(dir: &Path, exts: &[&str], depth: usize, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if exts.contains(&ext.as_str()) {
                out.push(path);
            } else if depth > 0 && path.is_dir() {
                // Never recurse into another format's bundle: its inner
                // binaries are not standalone plug-ins of this format.
                let bundle_ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !["lv2", "vst3", "vst", "clap", "component"].contains(&bundle_ext.as_str()) {
                    walk(&path, exts, depth - 1, out);
                }
            }
        }
    }
    // A search dir may itself be a bundle (e.g. RUAUDACITY_PLUGIN_PATH
    // pointing straight at one .lv2/.vst3).
    let own_ext = dir
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if exts.contains(&own_ext.as_str()) {
        out.push(dir.to_path_buf());
    }
    walk(dir, exts, 1, &mut out);
    out.sort();
    out.dedup();
    out
}

/// Enumerate the plug-ins inside one file/bundle.
pub fn enumerate_path(path: &Path, format: PluginFormat) -> Result<Vec<PluginInfo>, String> {
    match format {
        PluginFormat::Vst3 => vst3::enumerate(path),
        PluginFormat::Clap => clap::enumerate(path),
        PluginFormat::Lv2 => lv2::enumerate(path),
        PluginFormat::Ladspa => ladspa::enumerate(path),
        PluginFormat::Vst2 => vst2::enumerate(path),
        PluginFormat::AudioUnit => Err(
            "Audio Units hosting is not implemented (macOS-only format; documented, not hosted)"
                .into(),
        ),
        PluginFormat::Vamp => Err(
            "Vamp hosting is not implemented (Vamp plug-ins are analysis plug-ins, not effects)"
                .into(),
        ),
    }
}

/// Scan the standard folders for every supported format. Unloadable
/// candidates are skipped; use [`scan_plugins_detailed`] to see why.
pub fn list_plugins() -> Vec<PluginInfo> {
    scan_plugins_detailed().0
}

/// Like [`list_plugins`], but also returns per-candidate scan errors.
pub fn scan_plugins_detailed() -> (Vec<PluginInfo>, Vec<String>) {
    let mut plugins = Vec::new();
    let mut errors = Vec::new();
    for format in [
        PluginFormat::Vst3,
        PluginFormat::Clap,
        PluginFormat::Lv2,
        PluginFormat::Ladspa,
        PluginFormat::Vst2,
    ] {
        let mut seen = Vec::new();
        for dir in search_dirs(format) {
            for candidate in candidates_in(&dir, format) {
                if seen.contains(&candidate) {
                    continue;
                }
                seen.push(candidate.clone());
                match enumerate_path(&candidate, format) {
                    Ok(mut found) => plugins.append(&mut found),
                    Err(e) => errors.push(format!("{}: {e}", candidate.display())),
                }
            }
        }
    }
    plugins.sort_by_key(|p| (p.format, p.name.to_lowercase()));
    (plugins, errors)
}

/// Scan explicit directories (all formats). Used by tests and by hosts
/// that manage their own plug-in folders.
pub fn list_plugins_in(dirs: &[PathBuf]) -> Vec<PluginInfo> {
    let mut plugins = Vec::new();
    for format in [
        PluginFormat::Vst3,
        PluginFormat::Clap,
        PluginFormat::Lv2,
        PluginFormat::Ladspa,
        PluginFormat::Vst2,
    ] {
        for dir in dirs {
            for candidate in candidates_in(dir, format) {
                if let Ok(mut found) = enumerate_path(&candidate, format) {
                    plugins.append(&mut found);
                }
            }
        }
    }
    plugins
}

/// Fill in `parameters` (and any other metadata) by instantiating the
/// plug-in once. Cheap no-op for formats whose metadata was already
/// complete from scanning (LV2, LADSPA).
pub fn describe_plugin(plugin: &PluginInfo) -> Result<PluginInfo, String> {
    match plugin.format {
        PluginFormat::Vst3 => vst3::describe(plugin),
        PluginFormat::Clap => clap::describe(plugin),
        PluginFormat::Lv2 | PluginFormat::Ladspa => Ok(plugin.clone()),
        PluginFormat::Vst2 => vst2::describe(plugin),
        PluginFormat::AudioUnit | PluginFormat::Vamp => Err(format!(
            "{} hosting is not implemented",
            plugin.format.label()
        )),
    }
}

/// Find a plug-in by exact name, case-insensitive name, unique id, path,
/// or (last resort) case-insensitive name substring.
pub fn find_plugin<'a>(plugins: &'a [PluginInfo], query: &str) -> Option<&'a PluginInfo> {
    let q = query.to_lowercase();
    plugins
        .iter()
        .find(|p| p.name == query || p.unique_id == query || p.path.to_string_lossy() == query)
        .or_else(|| plugins.iter().find(|p| p.name.to_lowercase() == q))
        .or_else(|| plugins.iter().find(|p| p.name.to_lowercase().contains(&q)))
}

/// Parse `name=value` parameter assignments (CLI syntax). Names may
/// contain spaces but not `=`; values are plain f64 in native units.
pub fn parse_params(args: &[String]) -> Result<Vec<(String, f64)>, String> {
    let mut out = Vec::new();
    for arg in args {
        let (name, value) = arg
            .rsplit_once('=')
            .ok_or_else(|| format!("parameter '{arg}' is not in name=value form"))?;
        let value: f64 = value
            .trim()
            .parse()
            .map_err(|_| format!("parameter '{arg}': '{value}' is not a number"))?;
        out.push((name.trim().to_string(), value));
    }
    Ok(out)
}

/// Resolve user parameter assignments against a plug-in's parameter list.
/// Matching is by exact id, then exact name, then case-insensitive name.
/// Unknown names are an error (a typo must not silently render dry audio).
pub(crate) fn resolve_params(
    known: &[ParamInfo],
    assignments: &[(String, f64)],
) -> Result<Vec<(usize, f64)>, String> {
    let mut out = Vec::new();
    for (name, value) in assignments {
        let idx = known
            .iter()
            .position(|p| &p.id == name)
            .or_else(|| known.iter().position(|p| &p.name == name))
            .or_else(|| {
                known
                    .iter()
                    .position(|p| p.name.to_lowercase() == name.to_lowercase())
            })
            .ok_or_else(|| {
                let names: Vec<&str> = known.iter().map(|p| p.name.as_str()).collect();
                format!(
                    "unknown parameter '{name}'. Available: {}",
                    names.join(", ")
                )
            })?;
        let p = &known[idx];
        out.push((idx, value.clamp(p.min.min(p.max), p.min.max(p.max))));
    }
    Ok(out)
}

/// Process interleaved f32 audio through a plug-in, offline.
///
/// - `channels` is 1 (mono) or 2 (stereo); mono is duplicated into a
///   stereo plug-in, stereo through a mono plug-in runs two instances
///   (one per channel, preserving independent state).
/// - `params` are `(name-or-id, value)` in native units; unknown names
///   error out.
/// - Extra silence (the plug-in's reported tail, clamped to
///   0.25–2 s, default 0.5 s) is processed so reverb/delay tails are
///   captured, and reported latency is trimmed from the front.
/// - Returns `(interleaved_output, latency_samples)`. Output frame count
///   is `input_frames + tail_frames - latency_samples`.
pub fn process_file_or_buffer(
    plugin: &PluginInfo,
    interleaved: &[f32],
    channels: u32,
    sample_rate: u32,
    params: &[(String, f64)],
) -> Result<(Vec<f32>, usize), String> {
    if channels == 0 || channels > 2 {
        return Err(format!(
            "only mono/stereo buffers are supported, got {channels} channels"
        ));
    }
    if sample_rate == 0 {
        return Err("sample rate must be non-zero".into());
    }
    if !interleaved.len().is_multiple_of(channels as usize) {
        return Err("interleaved buffer length is not a multiple of channels".into());
    }
    match plugin.format {
        PluginFormat::Vst3 => vst3::process(plugin, interleaved, channels, sample_rate, params),
        PluginFormat::Clap => clap::process(plugin, interleaved, channels, sample_rate, params),
        PluginFormat::Lv2 => lv2::process(plugin, interleaved, channels, sample_rate, params),
        PluginFormat::Ladspa => ladspa::process(plugin, interleaved, channels, sample_rate, params),
        PluginFormat::Vst2 => vst2::process(plugin, interleaved, channels, sample_rate, params),
        PluginFormat::AudioUnit => Err(
            "Audio Units hosting is not implemented (macOS-only format; documented, not hosted)"
                .into(),
        ),
        PluginFormat::Vamp => Err(
            "Vamp hosting is not implemented (Vamp plug-ins are analysis plug-ins, not effects)"
                .into(),
        ),
    }
}

/// Process a WAV file through a plug-in and write a 32-bit float WAV.
/// Returns `(frames_written, latency_samples)`.
pub fn process_wav_file(
    plugin: &PluginInfo,
    input: &Path,
    output: &Path,
    params: &[(String, f64)],
) -> Result<(usize, usize), String> {
    let mut reader = hound::WavReader::open(input)
        .map_err(|e| format!("cannot open {}: {e}", input.display()))?;
    let spec = reader.spec();
    let channels = spec.channels as u32;
    let interleaved: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?,
        hound::SampleFormat::Int => {
            let max = (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 / max))
                .collect::<Result<_, _>>()
                .map_err(|e| e.to_string())?
        }
    };
    let (out, latency) =
        process_file_or_buffer(plugin, &interleaved, channels, spec.sample_rate, params)?;
    let out_spec = hound::WavSpec {
        channels: spec.channels,
        sample_rate: spec.sample_rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(output, out_spec)
        .map_err(|e| format!("cannot create {}: {e}", output.display()))?;
    for s in &out {
        writer.write_sample(*s).map_err(|e| e.to_string())?;
    }
    writer.finalize().map_err(|e| e.to_string())?;
    Ok((out.len() / channels as usize, latency))
}

/// Tail length to render, from a plug-in-reported tail (0 = unknown).
pub(crate) fn tail_frames(reported: usize, sample_rate: u32) -> usize {
    let sr = sample_rate as usize;
    if reported == 0 {
        sr / 2
    } else {
        reported.clamp(sr / 4, 2 * sr)
    }
}

/// Shared channel-adaptation + tail + latency-trim wrapper.
///
/// `run_once` receives planar input (`plugin_in` channels, input frames +
/// `tail` silent frames) and returns planar output (`plugin_out`
/// channels, same frame count) plus latency in samples. It must create a
/// fresh plug-in instance per call (stereo-through-mono calls it twice).
pub(crate) fn run_adapted<F>(
    interleaved: &[f32],
    channels: u32,
    plugin_in: usize,
    plugin_out: usize,
    tail: usize,
    mut run_once: F,
) -> Result<(Vec<f32>, usize), String>
where
    F: FnMut(Vec<Vec<f32>>) -> Result<(Vec<Vec<f32>>, usize), String>,
{
    let ch = channels as usize;
    let frames = interleaved.len() / ch;
    let total = frames + tail;
    if ch == 2 && plugin_in == 1 && plugin_out == 1 {
        // Stereo through a mono plug-in: one fresh instance per channel.
        let mut outs = Vec::new();
        let mut latency = 0;
        for c in 0..2 {
            let mut planar = vec![vec![0.0f32; total]];
            for f in 0..frames {
                planar[0][f] = interleaved[f * 2 + c];
            }
            let (out, lat) = run_once(planar)?;
            latency = lat;
            outs.push(out.into_iter().next().unwrap_or_default());
        }
        return Ok((interleave_trim(&outs, 2, latency), latency));
    }
    let mut planar = vec![vec![0.0f32; total]; plugin_in.max(1)];
    for (c, channel) in planar.iter_mut().enumerate() {
        let src = c.min(ch - 1);
        for f in 0..frames {
            channel[f] = interleaved[f * ch + src];
        }
    }
    let (out_planar, latency) = run_once(planar)?;
    // Map plug-in output channels back to the target channel count.
    let mut mapped: Vec<Vec<f32>> = Vec::new();
    if ch == 1 && out_planar.len() >= 2 {
        let n = out_planar[0].len();
        let mut mix = vec![0.0f32; n];
        for channel in &out_planar {
            for (i, s) in channel.iter().enumerate() {
                mix[i] += s / out_planar.len() as f32;
            }
        }
        mapped.push(mix);
    } else {
        for c in 0..ch {
            let src = c.min(out_planar.len().saturating_sub(1));
            mapped.push(out_planar.get(src).cloned().unwrap_or_default());
        }
    }
    Ok((interleave_trim(&mapped, ch, latency), latency))
}

fn interleave_trim(planar: &[Vec<f32>], channels: usize, latency: usize) -> Vec<f32> {
    let frames = planar.first().map(|c| c.len()).unwrap_or(0);
    let start = latency.min(frames);
    let mut out = Vec::with_capacity((frames - start) * channels);
    for f in start..frames {
        for c in 0..channels {
            out.push(
                planar
                    .get(c)
                    .and_then(|ch| ch.get(f))
                    .copied()
                    .unwrap_or(0.0),
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_empty_dirs_yields_nothing() {
        let dir = std::env::temp_dir().join("ruaudacity-plugin-host-empty-scan");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(list_plugins_in(std::slice::from_ref(&dir)).is_empty());
        assert!(list_plugins_in(&[PathBuf::from("/nonexistent/ruaudacity/plugins")]).is_empty());
    }

    #[test]
    fn search_dirs_cover_standard_linux_paths() {
        #[cfg(target_os = "linux")]
        {
            assert!(search_dirs(PluginFormat::Vst3)
                .iter()
                .any(|d| d.ends_with(".vst3") || d == Path::new("/usr/lib/vst3")));
            assert!(search_dirs(PluginFormat::Clap)
                .iter()
                .any(|d| d == Path::new("/usr/lib/clap")));
            assert!(search_dirs(PluginFormat::Lv2)
                .iter()
                .any(|d| d == Path::new("/usr/lib/lv2")));
            assert!(search_dirs(PluginFormat::Ladspa)
                .iter()
                .any(|d| d == Path::new("/usr/lib/ladspa")));
            assert!(search_dirs(PluginFormat::Vst2)
                .iter()
                .any(|d| d == Path::new("/usr/lib/vst")));
        }
    }

    #[test]
    fn parse_params_ok_and_errors() {
        let parsed = parse_params(&["Gain=-6.5".into(), "Dry/Wet Mix = 0.5".into()]).unwrap();
        assert_eq!(parsed[0], ("Gain".into(), -6.5));
        assert_eq!(parsed[1].0, "Dry/Wet Mix");
        assert!(parse_params(&["Gain".into()]).is_err());
        assert!(parse_params(&["Gain=loud".into()]).is_err());
    }

    #[test]
    fn resolve_params_matches_id_name_case_and_clamps() {
        let known = vec![ParamInfo {
            name: "Gain".into(),
            id: "gain".into(),
            min: -24.0,
            max: 24.0,
            default: 0.0,
            units: "dB".into(),
        }];
        assert_eq!(
            resolve_params(&known, &[("gain".into(), 99.0)]).unwrap(),
            vec![(0, 24.0)]
        );
        assert_eq!(
            resolve_params(&known, &[("GAIN".into(), -3.0)]).unwrap(),
            vec![(0, -3.0)]
        );
        assert!(resolve_params(&known, &[("Nope".into(), 1.0)]).is_err());
    }

    #[test]
    fn run_adapted_mono_to_stereo_tail_and_latency() {
        let input = vec![1.0f32, 0.5];
        let (out, latency) = run_adapted(&input, 1, 2, 2, 2, |planar| {
            assert_eq!(planar.len(), 2);
            assert_eq!(planar[0], vec![1.0, 0.5, 0.0, 0.0]);
            Ok((planar, 1))
        })
        .unwrap();
        assert_eq!(latency, 1);
        assert_eq!(out, vec![0.5, 0.0, 0.0]); // latency trimmed, tail kept
    }

    #[test]
    fn run_adapted_stereo_through_mono_runs_twice() {
        let input = vec![1.0f32, -1.0, 0.5, -0.5];
        let mut calls = 0;
        let (out, _) = run_adapted(&input, 2, 1, 1, 0, |planar| {
            calls += 1;
            Ok((vec![planar[0].iter().map(|s| s * 2.0).collect()], 0))
        })
        .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(out, vec![2.0, -2.0, 1.0, -1.0]);
    }

    #[test]
    fn unsupported_formats_error_honestly() {
        for format in [PluginFormat::AudioUnit, PluginFormat::Vamp] {
            let plugin = PluginInfo {
                format,
                name: "x".into(),
                path: PathBuf::from("/nonexistent"),
                unique_id: "x".into(),
                vendor: String::new(),
                parameters: Vec::new(),
            };
            let err = process_file_or_buffer(&plugin, &[0.0], 1, 48_000, &[]).unwrap_err();
            assert!(err.contains("not implemented"), "{err}");
        }
    }
}
