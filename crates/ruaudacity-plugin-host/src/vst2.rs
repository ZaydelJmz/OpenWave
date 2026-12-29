//! VST2 hosting via the direct `AEffect` C ABI, including shell plug-ins
//! (one binary exposing many effects, selected via the
//! `audioMasterCurrentId` host callback — e.g. the LSP bundle).
//!
//! All `unsafe` here is FFI against the documented VST2 ABI. Safety
//! invariants: the library outlives every effect created from it,
//! `effClose` is called before unload, and audio buffers passed to
//! `processReplacing` are owned by us for the duration of the call.

use std::cell::Cell;
use std::ffi::{c_char, c_float, c_int, c_void, CStr};
use std::path::Path;

use crate::{resolve_params, run_adapted, tail_frames, ParamInfo, PluginFormat, PluginInfo, BLOCK};

// Dispatcher opcodes (aeffect.h / aeffectx.h).
const EFF_OPEN: c_int = 0;
const EFF_CLOSE: c_int = 1;
const EFF_GET_PARAM_LABEL: c_int = 6;
#[allow(dead_code)]
const EFF_GET_PARAM_DISPLAY: c_int = 7;
const EFF_GET_PARAM_NAME: c_int = 8;
const EFF_SET_SAMPLE_RATE: c_int = 10;
const EFF_SET_BLOCK_SIZE: c_int = 11;
const EFF_MAINS_CHANGED: c_int = 12;
const EFF_GET_EFFECT_NAME: c_int = 45;
const EFF_GET_VENDOR_STRING: c_int = 47;
#[allow(dead_code)]
const EFF_CAN_DO: c_int = 51;
const EFF_GET_TAIL_SIZE: c_int = 52;
const EFF_SHELL_GET_NEXT_PLUGIN: c_int = 70;
const EFF_START_PROCESS: c_int = 71;
const EFF_STOP_PROCESS: c_int = 72;

// Host callback opcodes.
const AUDIO_MASTER_AUTOMATE: c_int = 0;
const AUDIO_MASTER_VERSION: c_int = 1;
const AUDIO_MASTER_CURRENT_ID: c_int = 2;
const AUDIO_MASTER_GET_SAMPLE_RATE: c_int = 16;
const AUDIO_MASTER_GET_BLOCK_SIZE: c_int = 17;
const AUDIO_MASTER_GET_VENDOR_STRING: c_int = 32;
const AUDIO_MASTER_GET_PRODUCT_STRING: c_int = 33;
const AUDIO_MASTER_GET_VENDOR_VERSION: c_int = 34;
const AUDIO_MASTER_CAN_DO: c_int = 37;
const AUDIO_MASTER_GET_LANGUAGE: c_int = 38;

const EFF_FLAGS_IS_SYNTH: c_int = 1 << 8;
const EFF_FLAGS_NO_SOUND_IN_STOP: c_int = 1 << 9;
const EFF_MAGIC: c_int = 0x5673_7450; // 'VstP'

type HostCallback =
    unsafe extern "C" fn(*mut AEffect, c_int, c_int, isize, *mut c_void, c_float) -> isize;
type DispatcherFn =
    unsafe extern "C" fn(*mut AEffect, c_int, c_int, isize, *mut c_void, c_float) -> isize;
type ProcessFn = unsafe extern "C" fn(*mut AEffect, *mut *mut c_float, *mut *mut c_float, c_int);
type SetParamFn = unsafe extern "C" fn(*mut AEffect, c_int, c_float);
type GetParamFn = unsafe extern "C" fn(*mut AEffect, c_int) -> c_float;
type MainFn = unsafe extern "C" fn(HostCallback) -> *mut AEffect;

/// The VST2 `AEffect` struct (aeffect.h). Layout is ABI-frozen.
#[repr(C)]
struct AEffect {
    magic: c_int,
    dispatcher: Option<DispatcherFn>,
    process: Option<ProcessFn>,
    set_parameter: Option<SetParamFn>,
    get_parameter: Option<GetParamFn>,
    num_programs: c_int,
    num_params: c_int,
    num_inputs: c_int,
    num_outputs: c_int,
    flags: c_int,
    resvd1: isize,
    resvd2: isize,
    initial_delay: c_int,
    real_qualities: c_int,
    off_qualities: c_int,
    io_ratio: c_float,
    object: *mut c_void,
    user: *mut c_void,
    unique_id: c_int,
    version: c_int,
    process_replacing: Option<ProcessFn>,
    process_double_replacing: Option<ProcessFn>,
    future: [u8; 56],
}

thread_local! {
    /// Shell plug-in id currently being instantiated on this thread,
    /// reported to the plug-in via `audioMasterCurrentId`.
    static CURRENT_ID: Cell<isize> = const { Cell::new(0) };
    static HOST_SAMPLE_RATE: Cell<isize> = const { Cell::new(48_000) };
}

unsafe extern "C" fn host_callback(
    _effect: *mut AEffect,
    opcode: c_int,
    _index: c_int,
    _value: isize,
    ptr: *mut c_void,
    _opt: c_float,
) -> isize {
    match opcode {
        AUDIO_MASTER_VERSION => 2400, // VST 2.4 host
        AUDIO_MASTER_CURRENT_ID => CURRENT_ID.with(|c| c.get()),
        AUDIO_MASTER_GET_SAMPLE_RATE => HOST_SAMPLE_RATE.with(|c| c.get()),
        AUDIO_MASTER_GET_BLOCK_SIZE => BLOCK as isize,
        AUDIO_MASTER_GET_VENDOR_STRING => {
            write_cstr(ptr, "AunuCore");
            1
        }
        AUDIO_MASTER_GET_PRODUCT_STRING => {
            write_cstr(ptr, "ruAudacity");
            1
        }
        AUDIO_MASTER_GET_VENDOR_VERSION => 1000,
        AUDIO_MASTER_CAN_DO => {
            if ptr.is_null() {
                return 0;
            }
            // SAFETY: canDo strings are NUL-terminated per the ABI.
            let what = unsafe { CStr::from_ptr(ptr as *const c_char) }
                .to_string_lossy()
                .into_owned();
            match what.as_str() {
                "sendVstEvents"
                | "sendVstMidiEvent"
                | "receiveVstEvents"
                | "receiveVstMidiEvent"
                | "sizeWindow" => 1,
                _ => 0,
            }
        }
        AUDIO_MASTER_GET_LANGUAGE => 1, // English
        AUDIO_MASTER_AUTOMATE => 1,
        _ => 0,
    }
}

fn write_cstr(ptr: *mut c_void, text: &str) {
    if ptr.is_null() {
        return;
    }
    let bytes = text.as_bytes();
    // SAFETY: host-string buffers are at least 64 bytes per the ABI;
    // we write at most the short literals above plus NUL.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
        *(ptr as *mut u8).add(bytes.len()) = 0;
    }
}

fn load(path: &Path) -> Result<(libloading::Library, MainFn), String> {
    // A .vst bundle is a directory containing Contents/MacOS/<binary> on
    // macOS, or a .so/.dll/.dylib on Linux/Windows.
    let binary = if path.is_dir() {
        let mut found = None;
        let macos_dir = path.join("Contents").join("MacOS");
        if macos_dir.is_dir() {
            let mut candidates = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&macos_dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_file() {
                        candidates.push(p);
                    }
                }
            }
            candidates.sort();
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            found = candidates
                .iter()
                .find(|p| p.file_stem().and_then(|s| s.to_str()) == Some(stem))
                .cloned()
                .or_else(|| candidates.into_iter().next());
        }
        if found.is_none() {
            if let Ok(entries) = std::fs::read_dir(path) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    let ext = p
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if ["so", "dll", "dylib"].contains(&ext.as_str())
                        && !p
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("")
                            .contains("glx")
                    {
                        found = Some(p);
                        break;
                    }
                }
            }
        }
        found.ok_or_else(|| format!("no VST2 binary inside {}", path.display()))?
    } else {
        path.to_path_buf()
    };
    // SAFETY: loading native plug-in code is the point of this crate.
    let lib = unsafe { libloading::Library::new(&binary) }
        .map_err(|e| format!("cannot load VST2 library {}: {e}", binary.display()))?;
    // SAFETY: entry-point type matches the VST2 ABI; used only while
    // `lib` is alive (returned together, caller keeps it alive).
    let main_fn: MainFn = unsafe {
        let sym = lib
            .get::<MainFn>(b"VSTPluginMain\0")
            .or_else(|_| lib.get::<MainFn>(b"main\0"))
            .map_err(|e| format!("{} is not a VST2 plug-in: {e}", binary.display()))?;
        *sym
    };
    Ok((lib, main_fn))
}

/// Create an effect instance. `shell_id` = 0 for a plain plug-in, or the
/// shell member's uniqueID.
fn create(main_fn: MainFn, shell_id: isize) -> Result<*mut AEffect, String> {
    CURRENT_ID.with(|c| c.set(shell_id));
    // SAFETY: main_fn is the plug-in entry point; host_callback is a
    // valid 'static callback.
    let effect = unsafe { main_fn(host_callback) };
    if effect.is_null() {
        return Err("VST2 plug-in entry point returned NULL".into());
    }
    // SAFETY: non-NULL effect owned by the plug-in until effClose.
    if unsafe { (*effect).magic } != EFF_MAGIC {
        return Err("VST2 plug-in returned an effect with bad magic".into());
    }
    Ok(effect)
}

fn dispatch(
    effect: *mut AEffect,
    opcode: c_int,
    index: c_int,
    value: isize,
    ptr: *mut c_void,
    opt: c_float,
) -> isize {
    // SAFETY: effect is a live plug-in instance (see create()).
    unsafe {
        match (*effect).dispatcher {
            Some(d) => d(effect, opcode, index, value, ptr, opt),
            None => 0,
        }
    }
}

fn dispatch_string(effect: *mut AEffect, opcode: c_int, index: c_int) -> String {
    let mut buf = [0u8; 256];
    dispatch(
        effect,
        opcode,
        index,
        0,
        buf.as_mut_ptr() as *mut c_void,
        0.0,
    );
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

fn close(effect: *mut AEffect) {
    dispatch(effect, EFF_MAINS_CHANGED, 0, 0, std::ptr::null_mut(), 0.0);
    dispatch(effect, EFF_CLOSE, 0, 0, std::ptr::null_mut(), 0.0);
}

pub fn enumerate(path: &Path) -> Result<Vec<PluginInfo>, String> {
    let (_lib, main_fn) = load(path)?;
    let effect = create(main_fn, 0)?;
    // SAFETY: live effect; fields are plain data.
    let (num_params, unique_id) = unsafe { ((*effect).num_params, (*effect).unique_id) };
    let vendor = dispatch_string(effect, EFF_GET_VENDOR_STRING, 0);
    // Shell plug-in? effShellGetNextPlugin enumerates members.
    let mut shell_members = Vec::new();
    loop {
        let mut buf = [0u8; 256];
        let id = dispatch(
            effect,
            EFF_SHELL_GET_NEXT_PLUGIN,
            0,
            0,
            buf.as_mut_ptr() as *mut c_void,
            0.0,
        );
        if id == 0 {
            break;
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let name = String::from_utf8_lossy(&buf[..end]).into_owned();
        shell_members.push((id, name));
        if shell_members.len() > 10_000 {
            break;
        }
    }
    if !shell_members.is_empty() {
        close(effect);
        return Ok(shell_members
            .into_iter()
            .map(|(id, name)| PluginInfo {
                format: PluginFormat::Vst2,
                name,
                path: path.to_path_buf(),
                unique_id: id.to_string(),
                vendor: vendor.clone(),
                parameters: Vec::new(),
            })
            .collect());
    }
    let name = dispatch_string(effect, EFF_GET_EFFECT_NAME, 0);
    let name = if name.is_empty() {
        path.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("VST2 plug-in")
            .to_string()
    } else {
        name
    };
    let _ = num_params;
    close(effect);
    Ok(vec![PluginInfo {
        format: PluginFormat::Vst2,
        name,
        path: path.to_path_buf(),
        unique_id: unique_id.to_string(),
        vendor,
        parameters: Vec::new(),
    }])
}

fn shell_id(plugin: &PluginInfo) -> isize {
    plugin.unique_id.parse().unwrap_or(0)
}

/// Instantiate and read parameter metadata (names/labels; VST2 values are
/// normalized 0..1 with no plain range, so min/max are 0/1).
fn read_params(effect: *mut AEffect) -> Vec<ParamInfo> {
    // SAFETY: live effect.
    let num_params = unsafe { (*effect).num_params }.max(0);
    (0..num_params)
        .map(|i| {
            let name = dispatch_string(effect, EFF_GET_PARAM_NAME, i);
            let label = dispatch_string(effect, EFF_GET_PARAM_LABEL, i);
            // SAFETY: get_parameter is part of the ABI; index in range.
            let default = unsafe {
                (*effect)
                    .get_parameter
                    .map(|g| g(effect, i) as f64)
                    .unwrap_or(0.0)
            };
            ParamInfo {
                name: if name.is_empty() {
                    format!("Parameter {}", i + 1)
                } else {
                    name
                },
                id: i.to_string(),
                min: 0.0,
                max: 1.0,
                default,
                units: label,
            }
        })
        .collect()
}

pub fn describe(plugin: &PluginInfo) -> Result<PluginInfo, String> {
    let (_lib, main_fn) = load(&plugin.path)?;
    let effect = create(main_fn, shell_id(plugin))?;
    dispatch(effect, EFF_OPEN, 0, 0, std::ptr::null_mut(), 0.0);
    let mut described = plugin.clone();
    described.parameters = read_params(effect);
    if described.name.is_empty() {
        described.name = dispatch_string(effect, EFF_GET_EFFECT_NAME, 0);
    }
    close(effect);
    Ok(described)
}

pub fn process(
    plugin: &PluginInfo,
    interleaved: &[f32],
    channels: u32,
    sample_rate: u32,
    params: &[(String, f64)],
) -> Result<(Vec<f32>, usize), String> {
    HOST_SAMPLE_RATE.with(|c| c.set(sample_rate as isize));
    let (_lib, main_fn) = load(&plugin.path)?;
    // Probe instance for layout/params/tail, then fresh instances per run.
    let probe = create(main_fn, shell_id(plugin))?;
    dispatch(probe, EFF_OPEN, 0, 0, std::ptr::null_mut(), 0.0);
    // SAFETY: live effect; plain-data fields.
    let (num_inputs, num_outputs, flags, initial_delay) = unsafe {
        (
            (*probe).num_inputs,
            (*probe).num_outputs,
            (*probe).flags,
            (*probe).initial_delay,
        )
    };
    let known = read_params(probe);
    let tail_reported = dispatch(probe, EFF_GET_TAIL_SIZE, 0, 0, std::ptr::null_mut(), 0.0);
    close(probe);
    if num_inputs <= 0 || num_outputs <= 0 {
        return Err(format!(
            "VST2 plug-in '{}' has {} inputs / {} outputs (synths/instruments are not effects)",
            plugin.name, num_inputs, num_outputs
        ));
    }
    let _ = flags & (EFF_FLAGS_IS_SYNTH | EFF_FLAGS_NO_SOUND_IN_STOP);
    let resolved = resolve_params(&known, params)?;
    let tail = tail_frames(
        if tail_reported > 0 {
            tail_reported as usize
        } else {
            0
        },
        sample_rate,
    );
    let latency = initial_delay.max(0) as usize;

    run_adapted(
        interleaved,
        channels,
        num_inputs as usize,
        num_outputs as usize,
        tail,
        |planar| {
            let frames = planar.first().map(|c| c.len()).unwrap_or(0);
            let effect = create(main_fn, shell_id(plugin))?;
            dispatch(effect, EFF_OPEN, 0, 0, std::ptr::null_mut(), 0.0);
            dispatch(
                effect,
                EFF_SET_SAMPLE_RATE,
                0,
                0,
                std::ptr::null_mut(),
                sample_rate as c_float,
            );
            dispatch(
                effect,
                EFF_SET_BLOCK_SIZE,
                0,
                BLOCK as isize,
                std::ptr::null_mut(),
                0.0,
            );
            // SAFETY: set_parameter is part of the ABI; indices resolved
            // against this plug-in's own parameter list.
            unsafe {
                if let Some(set) = (*effect).set_parameter {
                    for (idx, value) in &resolved {
                        set(effect, *idx as c_int, *value as c_float);
                    }
                }
            }
            dispatch(effect, EFF_MAINS_CHANGED, 0, 1, std::ptr::null_mut(), 0.0);
            dispatch(effect, EFF_START_PROCESS, 0, 0, std::ptr::null_mut(), 0.0);
            let mut in_bufs = planar;
            let mut out_bufs = vec![vec![0.0f32; frames]; num_outputs as usize];
            // SAFETY: processReplacing (or legacy process) with channel
            // pointer arrays into our own buffers, block by block.
            unsafe {
                let process_fn = (*effect)
                    .process_replacing
                    .or((*effect).process)
                    .ok_or("VST2 plug-in has no processReplacing()")?;
                let mut offset = 0;
                while offset < frames {
                    let block = BLOCK.min(frames - offset);
                    let mut in_ptrs: Vec<*mut c_float> = in_bufs
                        .iter_mut()
                        .map(|c| c.as_mut_ptr().add(offset))
                        .collect();
                    let mut out_ptrs: Vec<*mut c_float> = out_bufs
                        .iter_mut()
                        .map(|c| c.as_mut_ptr().add(offset))
                        .collect();
                    process_fn(
                        effect,
                        in_ptrs.as_mut_ptr(),
                        out_ptrs.as_mut_ptr(),
                        block as c_int,
                    );
                    offset += block;
                }
            }
            dispatch(effect, EFF_STOP_PROCESS, 0, 0, std::ptr::null_mut(), 0.0);
            close(effect);
            Ok((out_bufs, latency))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aeffect_layout() {
        // ABI offsets on 64-bit (aeffect.h).
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::offset_of!(AEffect, magic), 0);
            assert_eq!(std::mem::offset_of!(AEffect, dispatcher), 8);
            assert_eq!(std::mem::offset_of!(AEffect, num_programs), 40);
            assert_eq!(std::mem::offset_of!(AEffect, num_inputs), 48);
            assert_eq!(std::mem::offset_of!(AEffect, flags), 56);
            assert_eq!(std::mem::offset_of!(AEffect, initial_delay), 80);
            assert_eq!(std::mem::offset_of!(AEffect, unique_id), 112);
            assert_eq!(std::mem::offset_of!(AEffect, process_replacing), 120);
        }
    }
}
