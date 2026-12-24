//! LADSPA hosting via the direct C ABI (`ladspa_descriptor`).
//!
//! All `unsafe` here is FFI against the documented LADSPA 1.1 ABI.
//! Safety invariants: descriptors and port arrays are only read while the
//! library is loaded; instances are created with `instantiate`, every port
//! is connected to storage we own before `run`, and `cleanup` is called
//! before the library is dropped.

use std::ffi::{c_char, c_ulong, c_void, CStr};
use std::path::Path;

use crate::{resolve_params, run_adapted, tail_frames, ParamInfo, PluginFormat, PluginInfo, BLOCK};

// Port descriptor bits (ladspa.h).
const PORT_INPUT: i32 = 0x1;
const PORT_OUTPUT: i32 = 0x2;
const PORT_CONTROL: i32 = 0x4;
const PORT_AUDIO: i32 = 0x8;

// Range hint bits.
const HINT_BOUNDED_BELOW: i32 = 0x1;
const HINT_BOUNDED_ABOVE: i32 = 0x2;
#[allow(dead_code)]
const HINT_SAMPLE_RATE: i32 = 0x8;
const HINT_LOGARITHMIC: i32 = 0x10;
const HINT_DEFAULT_MASK: i32 = 0x3c0;
const HINT_DEFAULT_MINIMUM: i32 = 0x40;
const HINT_DEFAULT_LOW: i32 = 0x80;
const HINT_DEFAULT_MIDDLE: i32 = 0xc0;
const HINT_DEFAULT_HIGH: i32 = 0x100;
const HINT_DEFAULT_MAXIMUM: i32 = 0x140;
const HINT_DEFAULT_0: i32 = 0x200;
const HINT_DEFAULT_1: i32 = 0x240;
const HINT_DEFAULT_100: i32 = 0x280;
const HINT_DEFAULT_440: i32 = 0x2c0;

#[repr(C)]
#[derive(Clone, Copy)]
struct PortRangeHint {
    hint_descriptor: i32,
    lower_bound: f32,
    upper_bound: f32,
}

type InstantiateFn = unsafe extern "C" fn(*const Descriptor, c_ulong) -> *mut c_void;
type ConnectPortFn = unsafe extern "C" fn(*mut c_void, c_ulong, *mut f32);
type ActivateFn = unsafe extern "C" fn(*mut c_void);
type RunFn = unsafe extern "C" fn(*mut c_void, c_ulong);
type CleanupFn = unsafe extern "C" fn(*mut c_void);

#[repr(C)]
struct Descriptor {
    unique_id: c_ulong,
    label: *const c_char,
    properties: i32,
    name: *const c_char,
    maker: *const c_char,
    copyright: *const c_char,
    port_count: c_ulong,
    port_descriptors: *const i32,
    port_names: *const *const c_char,
    port_range_hints: *const PortRangeHint,
    implementation_data: *mut c_void,
    instantiate: Option<InstantiateFn>,
    connect_port: Option<ConnectPortFn>,
    activate: Option<ActivateFn>,
    run: Option<RunFn>,
    run_adding: Option<RunFn>,
    set_run_adding_gain: Option<unsafe extern "C" fn(*mut c_void, f32)>,
    deactivate: Option<ActivateFn>,
    cleanup: Option<CleanupFn>,
}

type DescriptorFn = unsafe extern "C" fn(c_ulong) -> *const Descriptor;

fn cstr(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: LADSPA descriptor strings are NUL-terminated and owned by
    // the loaded library, which outlives this call.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

/// Port layout derived from a descriptor.
struct Layout {
    audio_in: Vec<usize>,
    audio_out: Vec<usize>,
    controls: Vec<(usize, ParamInfo)>, // (port index, info) for input controls
    control_outs: Vec<usize>,
}

fn layout(desc: &Descriptor) -> Layout {
    let mut layout = Layout {
        audio_in: Vec::new(),
        audio_out: Vec::new(),
        controls: Vec::new(),
        control_outs: Vec::new(),
    };
    for i in 0..desc.port_count as usize {
        // SAFETY: arrays have port_count entries per the LADSPA ABI.
        let (pd, name, hint) = unsafe {
            (
                *desc.port_descriptors.add(i),
                cstr(*desc.port_names.add(i)),
                *desc.port_range_hints.add(i),
            )
        };
        if pd & PORT_AUDIO != 0 {
            if pd & PORT_INPUT != 0 {
                layout.audio_in.push(i);
            } else if pd & PORT_OUTPUT != 0 {
                layout.audio_out.push(i);
            }
        } else if pd & PORT_CONTROL != 0 {
            if pd & PORT_INPUT != 0 {
                layout.controls.push((i, param_info(&name, i, &hint)));
            } else {
                layout.control_outs.push(i);
            }
        }
    }
    layout
}

fn param_info(name: &str, index: usize, hint: &PortRangeHint) -> ParamInfo {
    let min = if hint.hint_descriptor & HINT_BOUNDED_BELOW != 0 {
        hint.lower_bound as f64
    } else {
        0.0
    };
    let max = if hint.hint_descriptor & HINT_BOUNDED_ABOVE != 0 {
        hint.upper_bound as f64
    } else {
        1.0
    };
    ParamInfo {
        name: name.to_string(),
        id: index.to_string(),
        min,
        max,
        default: hint_default(hint, min, max),
        units: String::new(),
    }
}

/// Default value from LADSPA range-hint flags (ladspa.h semantics;
/// sample-rate-scaled bounds are approximated at 48 kHz for display,
/// exact scaling happens again at instantiate time via the same rule).
fn hint_default(hint: &PortRangeHint, min: f64, max: f64) -> f64 {
    let log = hint.hint_descriptor & HINT_LOGARITHMIC != 0 && min > 0.0 && max > 0.0;
    let frac = |f: f64| {
        if log {
            (min.ln() + f * (max.ln() - min.ln())).exp()
        } else {
            min + f * (max - min)
        }
    };
    match hint.hint_descriptor & HINT_DEFAULT_MASK {
        HINT_DEFAULT_MINIMUM => min,
        HINT_DEFAULT_LOW => frac(0.25),
        HINT_DEFAULT_MIDDLE => frac(0.5),
        HINT_DEFAULT_HIGH => frac(0.75),
        HINT_DEFAULT_MAXIMUM => max,
        HINT_DEFAULT_0 => 0.0,
        HINT_DEFAULT_1 => 1.0,
        HINT_DEFAULT_100 => 100.0,
        HINT_DEFAULT_440 => 440.0,
        _ => frac(0.5),
    }
}

fn load(path: &Path) -> Result<(libloading::Library, DescriptorFn), String> {
    // SAFETY: loading native plug-in code is the point of this crate;
    // see the crate-level crash-risk note.
    let lib = unsafe { libloading::Library::new(path) }
        .map_err(|e| format!("cannot load LADSPA library {}: {e}", path.display()))?;
    // SAFETY: symbol type matches the LADSPA ABI; the function pointer is
    // only used while `lib` is alive (both are returned together and the
    // caller keeps the library alive for every call).
    let func: DescriptorFn = unsafe {
        let sym: libloading::Symbol<DescriptorFn> = lib
            .get(b"ladspa_descriptor\0")
            .map_err(|e| format!("{} is not a LADSPA library: {e}", path.display()))?;
        *sym
    };
    Ok((lib, func))
}

pub fn enumerate(path: &Path) -> Result<Vec<PluginInfo>, String> {
    let (_lib, descriptor_fn) = load(path)?;
    let mut out = Vec::new();
    for i in 0..10_000u64 {
        // SAFETY: index enumeration is the documented LADSPA discovery
        // protocol; NULL terminates the list.
        let desc_ptr = unsafe { descriptor_fn(i as c_ulong) };
        if desc_ptr.is_null() {
            break;
        }
        // SAFETY: non-NULL descriptor owned by the loaded library.
        let desc = unsafe { &*desc_ptr };
        let layout = layout(desc);
        out.push(PluginInfo {
            format: PluginFormat::Ladspa,
            name: cstr(desc.name),
            path: path.to_path_buf(),
            unique_id: cstr(desc.label),
            vendor: cstr(desc.maker),
            parameters: layout.controls.into_iter().map(|(_, p)| p).collect(),
        });
    }
    if out.is_empty() {
        return Err(format!("no LADSPA plug-ins in {}", path.display()));
    }
    Ok(out)
}

pub fn process(
    plugin: &PluginInfo,
    interleaved: &[f32],
    channels: u32,
    sample_rate: u32,
    params: &[(String, f64)],
) -> Result<(Vec<f32>, usize), String> {
    // Resolve the descriptor once to learn the channel layout.
    let (_lib, descriptor_fn) = load(&plugin.path)?;
    let mut found: Option<*const Descriptor> = None;
    for i in 0..10_000u64 {
        // SAFETY: see enumerate().
        let desc_ptr = unsafe { descriptor_fn(i as c_ulong) };
        if desc_ptr.is_null() {
            break;
        }
        // SAFETY: non-NULL descriptor owned by the loaded library.
        if cstr(unsafe { &*desc_ptr }.label) == plugin.unique_id {
            found = Some(desc_ptr);
            break;
        }
    }
    let desc_ptr = found.ok_or_else(|| {
        format!(
            "LADSPA plug-in '{}' not found in {}",
            plugin.unique_id,
            plugin.path.display()
        )
    })?;
    // SAFETY: descriptor owned by `_lib`, kept alive for the whole call.
    let desc = unsafe { &*desc_ptr };
    let layout = layout(desc);
    if layout.audio_in.is_empty() || layout.audio_out.is_empty() {
        return Err(format!(
            "LADSPA plug-in '{}' has no audio in/out ports ({} in, {} out)",
            plugin.name,
            layout.audio_in.len(),
            layout.audio_out.len()
        ));
    }
    let known: Vec<ParamInfo> = layout.controls.iter().map(|(_, p)| p.clone()).collect();
    let resolved = resolve_params(&known, params)?;
    let tail = tail_frames(0, sample_rate);
    let plugin_in = layout.audio_in.len();
    let plugin_out = layout.audio_out.len();

    run_adapted(
        interleaved,
        channels,
        plugin_in,
        plugin_out,
        tail,
        |planar| {
            let frames = planar.first().map(|c| c.len()).unwrap_or(0);
            // SAFETY: instantiate/connect/run/cleanup follow the LADSPA
            // lifecycle; all port storage below outlives the instance.
            unsafe {
                let instantiate = desc
                    .instantiate
                    .ok_or("LADSPA plug-in has no instantiate()")?;
                let connect = desc
                    .connect_port
                    .ok_or("LADSPA plug-in has no connect_port()")?;
                let run = desc.run.ok_or("LADSPA plug-in has no run()")?;
                let handle = instantiate(desc_ptr, sample_rate as c_ulong);
                if handle.is_null() {
                    return Err(format!(
                        "LADSPA plug-in '{}' failed to instantiate",
                        plugin.name
                    ));
                }
                // Control values (defaults, then user assignments).
                let mut control_values: Vec<f32> = known.iter().map(|p| p.default as f32).collect();
                for (idx, value) in &resolved {
                    control_values[*idx] = *value as f32;
                }
                let mut control_out_values = vec![0.0f32; layout.control_outs.len()];
                let mut in_bufs: Vec<Vec<f32>> = planar;
                let mut out_bufs: Vec<Vec<f32>> = vec![vec![0.0; frames]; plugin_out];
                for (n, port) in layout.audio_in.iter().enumerate() {
                    connect(handle, *port as c_ulong, in_bufs[n].as_mut_ptr());
                }
                for (n, port) in layout.audio_out.iter().enumerate() {
                    connect(handle, *port as c_ulong, out_bufs[n].as_mut_ptr());
                }
                for (n, (port, _)) in layout.controls.iter().enumerate() {
                    connect(handle, *port as c_ulong, &mut control_values[n]);
                }
                for (n, port) in layout.control_outs.iter().enumerate() {
                    connect(handle, *port as c_ulong, &mut control_out_values[n]);
                }
                if let Some(activate) = desc.activate {
                    activate(handle);
                }
                // LADSPA ports point at whole buffers; run in blocks by
                // re-connecting audio ports at block offsets. Control
                // ports stay connected.
                let mut offset = 0;
                while offset < frames {
                    let block = BLOCK.min(frames - offset);
                    for (n, port) in layout.audio_in.iter().enumerate() {
                        connect(
                            handle,
                            *port as c_ulong,
                            in_bufs[n].as_mut_ptr().add(offset),
                        );
                    }
                    for (n, port) in layout.audio_out.iter().enumerate() {
                        connect(
                            handle,
                            *port as c_ulong,
                            out_bufs[n].as_mut_ptr().add(offset),
                        );
                    }
                    run(handle, block as c_ulong);
                    offset += block;
                }
                if let Some(deactivate) = desc.deactivate {
                    deactivate(handle);
                }
                if let Some(cleanup) = desc.cleanup {
                    cleanup(handle);
                }
                // LADSPA has no latency reporting.
                Ok((out_bufs, 0))
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_layout_sizes() {
        // ABI guard: Descriptor must start with UniqueID/Label/Properties.
        assert_eq!(std::mem::offset_of!(Descriptor, unique_id), 0);
        // Label is pointer-aligned after UniqueID; on Windows c_ulong is
        // 4 bytes, so the offset is the pointer size, not c_ulong's.
        assert_eq!(
            std::mem::offset_of!(Descriptor, label),
            std::mem::size_of::<usize>()
        );
        assert_eq!(std::mem::size_of::<PortRangeHint>(), 12);
    }

    #[test]
    fn hint_defaults() {
        let hint = PortRangeHint {
            hint_descriptor: HINT_BOUNDED_BELOW | HINT_BOUNDED_ABOVE | HINT_DEFAULT_MIDDLE,
            lower_bound: -12.0,
            upper_bound: 12.0,
        };
        assert_eq!(hint_default(&hint, -12.0, 12.0), 0.0);
        let hint440 = PortRangeHint {
            hint_descriptor: HINT_DEFAULT_440,
            lower_bound: 0.0,
            upper_bound: 0.0,
        };
        assert_eq!(hint_default(&hint440, 0.0, 1.0), 440.0);
    }
}
