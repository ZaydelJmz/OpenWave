//! LV2 hosting via the direct descriptor ABI (`lv2_descriptor`) plus a
//! small `.ttl` metadata parser for port layout.
//!
//! The `livi` crate was evaluated first; it hard-depends on the `lilv`
//! and `jack` system development libraries, which are not available on
//! every target. This module drives the same ABI lilv ultimately uses,
//! with no extra system dependencies. It provides the `urid:map` /
//! `urid:unmap` host features (required by most plug-ins, e.g. LSP);
//! optional features it does not provide (worker, state, options) are
//! simply not advertised, which LV2 plug-ins must tolerate.
//!
//! All `unsafe` here is FFI against the documented LV2 ABI. Safety
//! invariants: the library outlives instances, every port is connected
//! to storage we own (or NULL for `connectionOptional` ports) before
//! `run`, and `cleanup` runs before unload.

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::{resolve_params, run_adapted, tail_frames, ParamInfo, PluginFormat, PluginInfo, BLOCK};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PortKind {
    AudioIn,
    AudioOut,
    ControlIn,
    ControlOut,
    AtomIn,
    AtomOut,
    Other,
}

#[derive(Clone, Debug)]
struct Port {
    index: u32,
    symbol: String,
    name: String,
    kind: PortKind,
    min: f64,
    max: f64,
    default: f64,
    units: String,
    reports_latency: bool,
    connection_optional: bool,
}

#[derive(Clone, Debug)]
struct Lv2Plugin {
    uri: String,
    name: String,
    binary: PathBuf,
    ports: Vec<Port>,
}

// ---------- TTL parsing (deliberately small, not a full RDF parser) ----------

fn prefixes(ttl: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in ttl.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("@prefix") {
            let rest = rest.trim();
            if let Some((name, uri)) = rest.split_once(':') {
                if let Some(uri) = uri
                    .trim()
                    .strip_prefix('<')
                    .and_then(|u| u.split('>').next())
                {
                    map.insert(name.trim().to_string(), uri.to_string());
                }
            }
        }
    }
    map
}

fn expand(term: &str, prefixes: &HashMap<String, String>) -> String {
    let term = term.trim().trim_end_matches([';', ',', '.']);
    if let Some(uri) = term.strip_prefix('<').and_then(|t| t.strip_suffix('>')) {
        return uri.to_string();
    }
    if let Some((prefix, local)) = term.split_once(':') {
        if let Some(base) = prefixes.get(prefix) {
            return format!("{base}{local}");
        }
    }
    term.to_string()
}

fn quoted_after(block: &str, key: &str) -> Option<String> {
    let at = block.find(key)? + key.len();
    let rest = &block[at..];
    let start = rest.find('"')? + 1;
    let end = rest[start..].find('"')? + start;
    Some(rest[start..end].to_string())
}

fn number_after(block: &str, key: &str) -> Option<f64> {
    let at = block.find(key)? + key.len();
    let rest = block[at..].trim_start();
    let token: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'))
        .collect();
    token.parse().ok()
}

/// Split the `lv2:port [ ... ] , [ ... ] .` list into top-level blocks.
fn port_blocks(ttl: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let Some(start) = ttl.find("lv2:port") else {
        return blocks;
    };
    let bytes = ttl.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        // Find next '[' that opens a port block, or the terminating '.'
        // at statement level (a '.' not inside brackets/strings).
        match bytes[i] {
            b'[' => {
                let block_start = i;
                let mut depth = 0usize;
                let mut in_string = false;
                while i < bytes.len() {
                    match bytes[i] {
                        b'"' => in_string = !in_string,
                        b'[' if !in_string => depth += 1,
                        b']' if !in_string => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                blocks.push(ttl[block_start..=i.min(bytes.len() - 1)].to_string());
            }
            b'.' => {
                // End of the plug-in statement if the next non-space
                // isn't a continuation; port lists end with "] .".
                let rest = ttl[i + 1..].trim_start();
                if !rest.starts_with(',') {
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    blocks
}

fn parse_port(block: &str) -> Option<Port> {
    let index = number_after(block, "lv2:index")? as u32;
    let symbol = quoted_after(block, "lv2:symbol").unwrap_or_default();
    let name = quoted_after(block, "lv2:name").unwrap_or_else(|| symbol.clone());
    let is_input = block.contains("lv2:InputPort");
    let kind = if block.contains("lv2:AudioPort") {
        if is_input {
            PortKind::AudioIn
        } else {
            PortKind::AudioOut
        }
    } else if block.contains("lv2:ControlPort") {
        if is_input {
            PortKind::ControlIn
        } else {
            PortKind::ControlOut
        }
    } else if block.contains("atom:AtomPort") {
        if is_input {
            PortKind::AtomIn
        } else {
            PortKind::AtomOut
        }
    } else {
        PortKind::Other
    };
    let units = quoted_after(block, "units:symbol").unwrap_or_else(|| {
        // `units:unit units:db` form.
        if let Some(at) = block.find("units:unit") {
            let rest = block[at + "units:unit".len()..].trim_start();
            if let Some(term) = rest.split_whitespace().next() {
                return match term.trim_end_matches(';') {
                    "units:db" => "dB".to_string(),
                    "units:hz" => "Hz".to_string(),
                    "units:khz" => "kHz".to_string(),
                    "units:s" => "s".to_string(),
                    "units:ms" => "ms".to_string(),
                    "units:pc" => "%".to_string(),
                    "units:coef" => String::new(),
                    other => other.to_string(),
                };
            }
        }
        String::new()
    });
    Some(Port {
        index,
        symbol,
        name,
        kind,
        min: number_after(block, "lv2:minimum").unwrap_or(0.0),
        max: number_after(block, "lv2:maximum").unwrap_or(1.0),
        default: number_after(block, "lv2:default").unwrap_or(0.0),
        units,
        reports_latency: block.contains("lv2:reportsLatency")
            || block.contains("lv2:designation lv2:latency"),
        connection_optional: block.contains("lv2:connectionOptional"),
    })
}

fn parse_bundle(bundle: &Path) -> Result<Vec<Lv2Plugin>, String> {
    let manifest_path = bundle.join("manifest.ttl");
    let manifest = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("cannot read {}: {e}", manifest_path.display()))?;
    let manifest_prefixes = prefixes(&manifest);
    let mut plugins = Vec::new();
    // Each manifest statement: subject ... lv2:binary <x.so> ;
    // rdfs:seeAlso <y.ttl> .
    for statement in manifest.split("\n\n") {
        if !statement.contains("lv2:Plugin") && !statement.contains("rdfs:seeAlso") {
            continue;
        }
        // UI entries in the manifest point at the same .ttl; they are
        // not separate plug-ins.
        if statement.contains("a ui:") {
            continue;
        }
        let Some(see_also) = statement
            .split("rdfs:seeAlso")
            .nth(1)
            .and_then(|r| r.split('<').nth(1))
            .and_then(|r| r.split('>').next())
        else {
            continue;
        };
        if !see_also.ends_with(".ttl") {
            continue;
        }
        let subject = statement
            .lines()
            .map(|l| l.trim())
            .find(|l| !l.is_empty() && !l.starts_with('@'))
            .unwrap_or("")
            .to_string();
        let uri = expand(&subject, &manifest_prefixes);
        let ttl_path = bundle.join(see_also);
        let Ok(ttl) = std::fs::read_to_string(&ttl_path) else {
            continue;
        };
        let name = quoted_after(&ttl, "doap:name")
            .or_else(|| quoted_after(&ttl, "rdfs:label"))
            .unwrap_or_else(|| uri.clone());
        let binary_name = ttl
            .split("lv2:binary")
            .nth(1)
            .and_then(|r| r.split('<').nth(1))
            .and_then(|r| r.split('>').next())
            .or_else(|| {
                statement
                    .split("lv2:binary")
                    .nth(1)
                    .and_then(|r| r.split('<').nth(1))
                    .and_then(|r| r.split('>').next())
            })
            .unwrap_or("")
            .to_string();
        if binary_name.is_empty() {
            continue;
        }
        let mut ports: Vec<Port> = port_blocks(&ttl)
            .iter()
            .filter_map(|b| parse_port(b))
            .collect();
        ports.sort_by_key(|p| p.index);
        if plugins.iter().any(|p: &Lv2Plugin| p.uri == uri) {
            continue; // manifest lists UI entries pointing at the same .ttl
        }
        plugins.push(Lv2Plugin {
            uri,
            name,
            binary: bundle.join(binary_name),
            ports,
        });
    }
    if plugins.is_empty() {
        return Err(format!("no LV2 plug-ins found in {}", bundle.display()));
    }
    Ok(plugins)
}

fn to_info(bundle: &Path, plugin: &Lv2Plugin) -> PluginInfo {
    PluginInfo {
        format: PluginFormat::Lv2,
        name: plugin.name.clone(),
        path: bundle.to_path_buf(),
        unique_id: plugin.uri.clone(),
        vendor: String::new(),
        parameters: plugin
            .ports
            .iter()
            .filter(|p| p.kind == PortKind::ControlIn)
            .map(|p| ParamInfo {
                name: p.name.clone(),
                id: p.symbol.clone(),
                min: p.min,
                max: p.max,
                default: p.default,
                units: p.units.clone(),
            })
            .collect(),
    }
}

pub fn enumerate(path: &Path) -> Result<Vec<PluginInfo>, String> {
    if !path.is_dir() {
        return Err(format!("{} is not an LV2 bundle directory", path.display()));
    }
    Ok(parse_bundle(path)?
        .iter()
        .map(|p| to_info(path, p))
        .collect())
}

// ---------- LV2 ABI ----------

type Handle = *mut c_void;
type InstantiateFn =
    unsafe extern "C" fn(*const Descriptor, f64, *const c_char, *const *const Feature) -> Handle;
type ConnectPortFn = unsafe extern "C" fn(Handle, u32, *mut c_void);
type ActivateFn = unsafe extern "C" fn(Handle);
type RunFn = unsafe extern "C" fn(Handle, u32);
type CleanupFn = unsafe extern "C" fn(Handle);
type ExtensionDataFn = unsafe extern "C" fn(*const c_char) -> *const c_void;

#[repr(C)]
struct Descriptor {
    uri: *const c_char,
    instantiate: InstantiateFn,
    connect_port: ConnectPortFn,
    activate: Option<ActivateFn>,
    run: RunFn,
    deactivate: Option<ActivateFn>,
    cleanup: CleanupFn,
    extension_data: ExtensionDataFn,
}

#[repr(C)]
struct Feature {
    uri: *const c_char,
    data: *mut c_void,
}

#[repr(C)]
struct UridMap {
    handle: *mut c_void,
    map: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
}

#[repr(C)]
struct UridUnmap {
    handle: *mut c_void,
    unmap: unsafe extern "C" fn(*mut c_void, u32) -> *const c_char,
}

type UridTable = (HashMap<String, u32>, Vec<CString>);
static URIDS: Mutex<Option<UridTable>> = Mutex::new(None);

unsafe extern "C" fn urid_map(_handle: *mut c_void, uri: *const c_char) -> u32 {
    if uri.is_null() {
        return 0;
    }
    // SAFETY: URI strings passed by plug-ins are NUL-terminated.
    let uri = unsafe { CStr::from_ptr(uri) }
        .to_string_lossy()
        .into_owned();
    let mut guard = URIDS.lock().unwrap_or_else(|e| e.into_inner());
    let (map, _strings) = guard.get_or_insert_with(|| (HashMap::new(), Vec::new()));
    if let Some(id) = map.get(&uri) {
        return *id;
    }
    let id = map.len() as u32 + 1;
    map.insert(uri, id);
    id
}

unsafe extern "C" fn urid_unmap(_handle: *mut c_void, id: u32) -> *const c_char {
    let mut guard = URIDS.lock().unwrap_or_else(|e| e.into_inner());
    let (map, strings) = guard.get_or_insert_with(|| (HashMap::new(), Vec::new()));
    let found = map.iter().find(|(_, v)| **v == id).map(|(k, _)| k.clone());
    match found {
        Some(uri) => {
            // Keep the CString alive in the static table.
            if let Ok(c) = CString::new(uri) {
                strings.push(c);
                strings.last().unwrap().as_ptr()
            } else {
                std::ptr::null()
            }
        }
        None => std::ptr::null(),
    }
}

type DescriptorFn = unsafe extern "C" fn(u32) -> *const Descriptor;

pub fn process(
    plugin: &PluginInfo,
    interleaved: &[f32],
    channels: u32,
    sample_rate: u32,
    params: &[(String, f64)],
) -> Result<(Vec<f32>, usize), String> {
    let bundle_plugins = parse_bundle(&plugin.path)?;
    let lv2 = bundle_plugins
        .iter()
        .find(|p| p.uri == plugin.unique_id)
        .ok_or_else(|| {
            format!(
                "LV2 plug-in '{}' not found in {}",
                plugin.unique_id,
                plugin.path.display()
            )
        })?
        .clone();
    let audio_in: Vec<&Port> = lv2
        .ports
        .iter()
        .filter(|p| p.kind == PortKind::AudioIn)
        .collect();
    let audio_out: Vec<&Port> = lv2
        .ports
        .iter()
        .filter(|p| p.kind == PortKind::AudioOut)
        .collect();
    if audio_in.is_empty() || audio_out.is_empty() {
        return Err(format!(
            "LV2 plug-in '{}' has {} audio in / {} audio out ports",
            plugin.name,
            audio_in.len(),
            audio_out.len()
        ));
    }
    let known: Vec<ParamInfo> = to_info(&plugin.path, &lv2).parameters;
    let resolved = resolve_params(&known, params)?;
    let tail = tail_frames(0, sample_rate);

    // SAFETY: loading native plug-in code is the point of this crate;
    // the library is kept alive until every instance is cleaned up.
    let lib = unsafe { libloading::Library::new(&lv2.binary) }
        .map_err(|e| format!("cannot load LV2 binary {}: {e}", lv2.binary.display()))?;
    // SAFETY: symbol type matches the LV2 ABI; used only while `lib` lives.
    let descriptor_fn: DescriptorFn = unsafe {
        let sym: libloading::Symbol<DescriptorFn> = lib
            .get(b"lv2_descriptor\0")
            .map_err(|e| format!("{} is not an LV2 binary: {e}", lv2.binary.display()))?;
        *sym
    };
    let mut descriptor: *const Descriptor = std::ptr::null();
    for i in 0..10_000u32 {
        // SAFETY: index enumeration is the LV2 discovery protocol.
        let desc = unsafe { descriptor_fn(i) };
        if desc.is_null() {
            break;
        }
        // SAFETY: non-NULL descriptor owned by the library.
        let uri = unsafe { CStr::from_ptr((*desc).uri) }.to_string_lossy();
        if uri == lv2.uri {
            descriptor = desc;
            break;
        }
    }
    if descriptor.is_null() {
        return Err(format!(
            "LV2 descriptor for '{}' not found in {}",
            lv2.uri,
            lv2.binary.display()
        ));
    }
    let bundle_c = CString::new(plugin.path.to_string_lossy().as_bytes())
        .unwrap_or_else(|_| CString::new("").unwrap());
    let plugin_in = audio_in.len();
    let plugin_out = audio_out.len();
    let ports = lv2.ports.clone();
    let control_defaults: Vec<f32> = known.iter().map(|p| p.default as f32).collect();

    run_adapted(
        interleaved,
        channels,
        plugin_in,
        plugin_out,
        tail,
        |planar| {
            let frames = planar.first().map(|c| c.len()).unwrap_or(0);
            // Host features: urid map/unmap.
            let mut map = UridMap {
                handle: std::ptr::null_mut(),
                map: urid_map,
            };
            let mut unmap = UridUnmap {
                handle: std::ptr::null_mut(),
                unmap: urid_unmap,
            };
            let map_uri = CString::new("http://lv2plug.in/ns/ext/urid#map").unwrap();
            let unmap_uri = CString::new("http://lv2plug.in/ns/ext/urid#unmap").unwrap();
            let feat_map = Feature {
                uri: map_uri.as_ptr(),
                data: &mut map as *mut UridMap as *mut c_void,
            };
            let feat_unmap = Feature {
                uri: unmap_uri.as_ptr(),
                data: &mut unmap as *mut UridUnmap as *mut c_void,
            };
            let features: [*const Feature; 3] = [&feat_map, &feat_unmap, std::ptr::null()];
            // SAFETY: descriptor/instantiate/connect/run/cleanup follow
            // the LV2 lifecycle; all port storage below outlives the
            // instance, and features outlive instantiate.
            unsafe {
                let desc = &*descriptor;
                let handle = (desc.instantiate)(
                    descriptor,
                    sample_rate as f64,
                    bundle_c.as_ptr(),
                    features.as_ptr(),
                );
                if handle.is_null() {
                    return Err(format!(
                        "LV2 plug-in '{}' failed to instantiate",
                        plugin.name
                    ));
                }
                let mut control_values = control_defaults.clone();
                for (idx, value) in &resolved {
                    control_values[*idx] = *value as f32;
                }
                let mut control_out_values: HashMap<u32, f32> = HashMap::new();
                // Atom buffers: zeroed sequence buffers (size=0). Sized
                // generously; plug-ins that need more declare
                // rsz:minimumSize, which we honour with 256 KiB.
                let mut atom_bufs: HashMap<u32, Vec<u8>> = HashMap::new();
                let mut in_bufs = planar;
                let mut out_bufs = vec![vec![0.0f32; frames]; plugin_out];
                let mut in_n = 0usize;
                let mut out_n = 0usize;
                let mut control_n = 0usize;
                for port in &ports {
                    match port.kind {
                        PortKind::AudioIn => {
                            (desc.connect_port)(
                                handle,
                                port.index,
                                in_bufs[in_n].as_mut_ptr() as *mut c_void,
                            );
                            in_n += 1;
                        }
                        PortKind::AudioOut => {
                            (desc.connect_port)(
                                handle,
                                port.index,
                                out_bufs[out_n].as_mut_ptr() as *mut c_void,
                            );
                            out_n += 1;
                        }
                        PortKind::ControlIn => {
                            (desc.connect_port)(
                                handle,
                                port.index,
                                &mut control_values[control_n] as *mut f32 as *mut c_void,
                            );
                            control_n += 1;
                        }
                        PortKind::ControlOut => {
                            let value = control_out_values.entry(port.index).or_insert(0.0);
                            (desc.connect_port)(
                                handle,
                                port.index,
                                value as *mut f32 as *mut c_void,
                            );
                        }
                        PortKind::AtomIn | PortKind::AtomOut => {
                            if port.connection_optional {
                                (desc.connect_port)(handle, port.index, std::ptr::null_mut());
                            } else {
                                let buf = atom_bufs
                                    .entry(port.index)
                                    .or_insert_with(|| vec![0u8; 256 * 1024]);
                                (desc.connect_port)(
                                    handle,
                                    port.index,
                                    buf.as_mut_ptr() as *mut c_void,
                                );
                            }
                        }
                        PortKind::Other => {
                            (desc.connect_port)(handle, port.index, std::ptr::null_mut());
                        }
                    }
                }
                if let Some(activate) = desc.activate {
                    activate(handle);
                }
                // Run in blocks, re-connecting audio ports at offsets.
                let audio_in_ports: Vec<u32> = ports
                    .iter()
                    .filter(|p| p.kind == PortKind::AudioIn)
                    .map(|p| p.index)
                    .collect();
                let audio_out_ports: Vec<u32> = ports
                    .iter()
                    .filter(|p| p.kind == PortKind::AudioOut)
                    .map(|p| p.index)
                    .collect();
                let mut offset = 0;
                while offset < frames {
                    let block = BLOCK.min(frames - offset);
                    for (n, port) in audio_in_ports.iter().enumerate() {
                        (desc.connect_port)(
                            handle,
                            *port,
                            in_bufs[n].as_mut_ptr().add(offset) as *mut c_void,
                        );
                    }
                    for (n, port) in audio_out_ports.iter().enumerate() {
                        (desc.connect_port)(
                            handle,
                            *port,
                            out_bufs[n].as_mut_ptr().add(offset) as *mut c_void,
                        );
                    }
                    (desc.run)(handle, block as u32);
                    offset += block;
                }
                let latency = ports
                    .iter()
                    .find(|p| p.reports_latency)
                    .and_then(|p| control_out_values.get(&p.index))
                    .map(|v| v.max(0.0) as usize)
                    .unwrap_or(0);
                if let Some(deactivate) = desc.deactivate {
                    deactivate(handle);
                }
                (desc.cleanup)(handle);
                Ok((out_bufs, latency))
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const TTL: &str = r#"
@prefix lv2: <http://lv2plug.in/ns/lv2core#> .
@prefix doap: <http://usefulinc.com/ns/doap#> .
@prefix units: <http://lv2plug.in/ns/extensions/units#> .
<http://example.org/gain>
    a lv2:Plugin ;
    doap:name "Example Gain" ;
    lv2:binary <gain.so> ;
    lv2:port [
        a lv2:InputPort, lv2:AudioPort ;
        lv2:index 0 ;
        lv2:symbol "in" ;
        lv2:name "Input" ;
    ] , [
        a lv2:OutputPort, lv2:AudioPort ;
        lv2:index 1 ;
        lv2:symbol "out" ;
        lv2:name "Output" ;
    ] , [
        a lv2:InputPort, lv2:ControlPort ;
        lv2:index 2 ;
        lv2:symbol "gain" ;
        lv2:name "Gain" ;
        units:unit units:db ;
        lv2:minimum -24.0 ;
        lv2:maximum 24.0 ;
        lv2:default -6.0 ;
    ]
    .
"#;

    #[test]
    fn ttl_port_parsing() {
        let blocks = port_blocks(TTL);
        assert_eq!(blocks.len(), 3);
        let ports: Vec<Port> = blocks.iter().filter_map(|b| parse_port(b)).collect();
        assert_eq!(ports[0].kind, PortKind::AudioIn);
        assert_eq!(ports[1].kind, PortKind::AudioOut);
        assert_eq!(ports[2].kind, PortKind::ControlIn);
        assert_eq!(ports[2].symbol, "gain");
        assert_eq!(ports[2].min, -24.0);
        assert_eq!(ports[2].default, -6.0);
        assert_eq!(ports[2].units, "dB");
    }

    #[test]
    fn descriptor_layout() {
        assert_eq!(std::mem::offset_of!(Descriptor, uri), 0);
        assert_eq!(
            std::mem::offset_of!(Descriptor, instantiate),
            std::mem::size_of::<usize>()
        );
    }
}
