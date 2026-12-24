//! VST3 hosting via the `vst3` crate's COM bindings:
//! `GetPluginFactory` → `IPluginFactory` → `IComponent` +
//! `IAudioProcessor` for audio, `IEditController` for parameters.
//! Parameter changes are delivered to the processor through a host
//! implementation of `IParameterChanges`/`IParamValueQueue` (required
//! for separate component/controller plug-ins), and an
//! `IHostApplication` is provided as the initialize() context.
//!
//! All COM calls are `unsafe` per the bindings; safety invariants are
//! noted at each site. Reference counting is handled by `ComPtr`.

use std::ffi::{c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComPtr, ComWrapper, Interface};

use crate::{resolve_params, run_adapted, tail_frames, ParamInfo, PluginFormat, PluginInfo, BLOCK};

type GetPluginFactoryFn = unsafe extern "C" fn() -> *mut IPluginFactory;

fn resolve_binary(path: &Path) -> Result<PathBuf, String> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    // Bundle layout: Contents/<arch>-<os>/<name>.so|dll|vst3, or
    // Contents/MacOS/<name> on macOS.
    let contents = path.join("Contents");
    let mut candidates = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&contents) {
        for entry in entries.flatten() {
            let dir = entry.path();
            if dir.is_dir() {
                if let Ok(files) = std::fs::read_dir(&dir) {
                    for file in files.flatten() {
                        let p = file.path();
                        let name = p
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("")
                            .to_string();
                        if name.contains("glx") || name.starts_with("liblsp-r3d") {
                            continue; // helper libraries, not the plug-in
                        }
                        candidates.push(p);
                    }
                }
            }
        }
    }
    candidates.sort();
    // Prefer a file whose stem matches the bundle stem.
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    candidates
        .iter()
        .find(|p| p.file_stem().and_then(|s| s.to_str()) == Some(stem))
        .cloned()
        .or_else(|| candidates.into_iter().next())
        .ok_or_else(|| format!("no VST3 binary inside bundle {}", path.display()))
}

struct LoadedFactory {
    _lib: libloading::Library,
    factory: ComPtr<IPluginFactory>,
}

/// Loaded factories are cached for the process lifetime and the module
/// is never unloaded: several VST3 plug-ins (observed: LSP) crash on
/// dlclose after enumeration, and hosts conventionally keep VST3
/// modules resident. The leak is one library handle per bundle.
static FACTORY_CACHE: Mutex<Vec<(PathBuf, &'static LoadedFactory)>> = Mutex::new(Vec::new());

fn load_factory(path: &Path) -> Result<&'static LoadedFactory, String> {
    if let Some((_, cached)) = FACTORY_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(p, _)| p == path)
    {
        return Ok(cached);
    }
    let binary = resolve_binary(path)?;
    // SAFETY: loading native plug-in code is the point of this crate.
    let lib = unsafe { libloading::Library::new(&binary) }
        .map_err(|e| format!("cannot load VST3 binary {}: {e}", binary.display()))?;
    // ModuleEntry is optional (Linux); call it when present.
    // SAFETY: signature per the VST3 SDK module entry convention.
    unsafe {
        if let Ok(entry) = lib.get::<unsafe extern "C" fn(*mut c_void) -> bool>(b"ModuleEntry\0") {
            let _ = entry(std::ptr::null_mut());
        }
    }
    // SAFETY: entry-point type matches the VST3 ABI; the returned factory
    // is reference-counted and `_lib` outlives it.
    let factory_ptr = unsafe {
        let sym: libloading::Symbol<GetPluginFactoryFn> = lib
            .get(b"GetPluginFactory\0")
            .map_err(|e| format!("{} is not a VST3 plug-in: {e}", binary.display()))?;
        sym()
    };
    // SAFETY: GetPluginFactory returns an owned reference (or NULL).
    let factory = unsafe { ComPtr::from_raw(factory_ptr) }
        .ok_or_else(|| format!("VST3 factory is NULL in {}", binary.display()))?;
    let loaded: &'static LoadedFactory = Box::leak(Box::new(LoadedFactory { _lib: lib, factory }));
    FACTORY_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((path.to_path_buf(), loaded));
    Ok(loaded)
}

fn c_array_string<const N: usize>(buf: &[c_char; N]) -> String {
    let bytes: Vec<u8> = buf
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn string128(buf: &String128) -> String {
    let units: Vec<u16> = buf.iter().take_while(|&&c| c != 0).copied().collect();
    String::from_utf16_lossy(&units)
}

fn cid_hex(cid: &TUID) -> String {
    cid.iter().map(|b| format!("{:02x}", *b as u8)).collect()
}

fn cid_from_hex(hex: &str) -> Option<TUID> {
    if hex.len() != 32 {
        return None;
    }
    let mut cid = [0 as c_char; 16];
    for i in 0..16 {
        cid[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()? as c_char;
    }
    Some(cid)
}

pub fn enumerate(path: &Path) -> Result<Vec<PluginInfo>, String> {
    let loaded = load_factory(path)?;
    let factory = &loaded.factory;
    let factory2 = factory.cast::<IPluginFactory2>();
    // SAFETY: COM calls on a live factory.
    let count = unsafe { factory.countClasses() };
    let mut out = Vec::new();
    for i in 0..count {
        // SAFETY: index in range; info struct is plain data we own.
        unsafe {
            if let Some(factory2) = &factory2 {
                let mut info: PClassInfo2 = std::mem::zeroed();
                if factory2.getClassInfo2(i, &mut info) != kResultOk {
                    continue;
                }
                if c_array_string(&info.category) != "Audio Module Class" {
                    continue;
                }
                out.push(PluginInfo {
                    format: PluginFormat::Vst3,
                    name: c_array_string(&info.name),
                    path: path.to_path_buf(),
                    unique_id: cid_hex(&info.cid),
                    vendor: c_array_string(&info.vendor),
                    parameters: Vec::new(),
                });
            } else {
                let mut info: PClassInfo = std::mem::zeroed();
                if factory.getClassInfo(i, &mut info) != kResultOk {
                    continue;
                }
                if c_array_string(&info.category) != "Audio Module Class" {
                    continue;
                }
                out.push(PluginInfo {
                    format: PluginFormat::Vst3,
                    name: c_array_string(&info.name),
                    path: path.to_path_buf(),
                    unique_id: cid_hex(&info.cid),
                    vendor: String::new(),
                    parameters: Vec::new(),
                });
            }
        }
    }
    if out.is_empty() {
        return Err(format!("no VST3 audio classes in {}", path.display()));
    }
    Ok(out)
}

// ---------- Host-side COM objects ----------

struct HostApplication;
impl Class for HostApplication {
    type Interfaces = (IHostApplication,);
}
impl IHostApplicationTrait for HostApplication {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        if name.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: caller provides a String128 buffer.
        unsafe {
            let buf = &mut *name;
            for (i, ch) in "ruAudacity".chars().enumerate() {
                buf[i] = ch as TChar;
            }
            buf["ruAudacity".len()] = 0;
        }
        kResultOk
    }
    unsafe fn createInstance(
        &self,
        _cid: *mut TUID,
        _iid: *mut TUID,
        _obj: *mut *mut c_void,
    ) -> tresult {
        kNotImplemented
    }
}

struct ParamQueue {
    id: ParamID,
    points: Mutex<Vec<(i32, f64)>>,
}
impl Class for ParamQueue {
    type Interfaces = (IParamValueQueue,);
}
impl IParamValueQueueTrait for ParamQueue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id
    }
    unsafe fn getPointCount(&self) -> int32 {
        self.points.lock().unwrap().len() as int32
    }
    unsafe fn getPoint(
        &self,
        index: int32,
        sample_offset: *mut int32,
        value: *mut ParamValue,
    ) -> tresult {
        let points = self.points.lock().unwrap();
        match points.get(index as usize) {
            Some((offset, v)) => {
                // SAFETY: out-params provided by the plug-in.
                unsafe {
                    if !sample_offset.is_null() {
                        *sample_offset = *offset;
                    }
                    if !value.is_null() {
                        *value = *v;
                    }
                }
                kResultOk
            }
            None => kInvalidArgument,
        }
    }
    unsafe fn addPoint(
        &self,
        sample_offset: int32,
        value: ParamValue,
        index: *mut int32,
    ) -> tresult {
        let mut points = self.points.lock().unwrap();
        points.push((sample_offset, value));
        // SAFETY: out-param provided by the plug-in (may be NULL).
        unsafe {
            if !index.is_null() {
                *index = points.len() as int32 - 1;
            }
        }
        kResultOk
    }
}

struct ParameterChanges {
    queues: Mutex<Vec<ComPtr<IParamValueQueue>>>,
}
impl Class for ParameterChanges {
    type Interfaces = (IParameterChanges,);
}
impl IParameterChangesTrait for ParameterChanges {
    unsafe fn getParameterCount(&self) -> int32 {
        self.queues.lock().unwrap().len() as int32
    }
    unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
        let queues = self.queues.lock().unwrap();
        match queues.get(index as usize) {
            // Borrowed pointer: the queue stays alive in `self.queues`
            // for the whole process call, per the VST3 contract.
            Some(queue) => queue.as_ptr(),
            None => std::ptr::null_mut(),
        }
    }
    unsafe fn addParameterData(
        &self,
        id: *const ParamID,
        index: *mut int32,
    ) -> *mut IParamValueQueue {
        // SAFETY: id points to a ParamID provided by the plug-in.
        let id = unsafe {
            if id.is_null() {
                0
            } else {
                *id
            }
        };
        let mut queues = self.queues.lock().unwrap();
        if let Some((pos, queue)) = queues.iter().enumerate().find(|(_, q)| {
            // SAFETY: queue is a live COM object we created.
            unsafe { q.getParameterId() == id }
        }) {
            // SAFETY: out-param may be NULL.
            unsafe {
                if !index.is_null() {
                    *index = pos as int32;
                }
            }
            return queue.as_ptr();
        }
        let wrapper = ComWrapper::new(ParamQueue {
            id,
            points: Mutex::new(Vec::new()),
        });
        let queue = wrapper.to_com_ptr::<IParamValueQueue>().unwrap();
        queues.push(queue);
        // SAFETY: out-param may be NULL.
        unsafe {
            if !index.is_null() {
                *index = queues.len() as int32 - 1;
            }
        }
        queues.last().unwrap().as_ptr()
    }
}

// ---------- Instance handling ----------

struct Instance {
    component: ComPtr<IComponent>,
    processor: ComPtr<IAudioProcessor>,
    controller: Option<ComPtr<IEditController>>,
    _host: ComWrapper<HostApplication>,
}

impl Instance {
    fn create(loaded: &LoadedFactory, plugin: &PluginInfo) -> Result<Instance, String> {
        let cid = cid_from_hex(&plugin.unique_id)
            .ok_or_else(|| format!("bad VST3 class id '{}'", plugin.unique_id))?;
        let host = ComWrapper::new(HostApplication);
        let host_ptr = host
            .to_com_ptr::<IHostApplication>()
            .ok_or("host application COM object failed")?;
        // SAFETY: COM calls on live factory/component; out-params are
        // ours; returned pointers are owned references wrapped in ComPtr.
        unsafe {
            let mut obj: *mut c_void = std::ptr::null_mut();
            let result = loaded.factory.createInstance(
                cid.as_ptr() as FIDString,
                IComponent::IID.as_ptr() as FIDString,
                &mut obj,
            );
            if result != kResultOk || obj.is_null() {
                return Err(format!(
                    "VST3 plug-in '{}' createInstance failed ({result})",
                    plugin.name
                ));
            }
            let component =
                ComPtr::from_raw(obj as *mut IComponent).ok_or("VST3 component is NULL")?;
            if component.initialize(host_ptr.as_ptr() as *mut FUnknown) != kResultOk {
                return Err(format!(
                    "VST3 plug-in '{}' initialize() failed",
                    plugin.name
                ));
            }
            let processor = component
                .cast::<IAudioProcessor>()
                .ok_or_else(|| format!("VST3 plug-in '{}' has no IAudioProcessor", plugin.name))?;
            // Controller: same object (single-component) or separate class.
            let controller = component.cast::<IEditController>().or_else(|| {
                let mut controller_cid: TUID = [0; 16];
                if component.getControllerClassId(&mut controller_cid) != kResultOk {
                    return None;
                }
                let mut cobj: *mut c_void = std::ptr::null_mut();
                let r = loaded.factory.createInstance(
                    controller_cid.as_ptr() as FIDString,
                    IEditController::IID.as_ptr() as FIDString,
                    &mut cobj,
                );
                if r != kResultOk || cobj.is_null() {
                    return None;
                }
                let controller = ComPtr::from_raw(cobj as *mut IEditController)?;
                if controller.initialize(host_ptr.as_ptr() as *mut FUnknown) != kResultOk {
                    return None;
                }
                Some(controller)
            });
            Ok(Instance {
                component,
                processor,
                controller,
                _host: host,
            })
        }
    }

    /// (main input channels, main output channels, all input bus
    /// channels, all output bus channels)
    fn bus_channels(&self) -> (usize, usize, Vec<usize>, Vec<usize>) {
        // SAFETY: COM calls on a live component; BusInfo is plain data.
        unsafe {
            let read = |dir: BusDirection| {
                let count = self.component.getBusCount(MediaTypes_::kAudio as i32, dir);
                let mut buses = Vec::new();
                for i in 0..count {
                    let mut info: BusInfo = std::mem::zeroed();
                    if self
                        .component
                        .getBusInfo(MediaTypes_::kAudio as i32, dir, i, &mut info)
                        == kResultOk
                    {
                        buses.push(info.channelCount.max(0) as usize);
                    }
                }
                buses
            };
            let ins = read(BusDirections_::kInput as i32);
            let outs = read(BusDirections_::kOutput as i32);
            (
                ins.first().copied().unwrap_or(0),
                outs.first().copied().unwrap_or(0),
                ins,
                outs,
            )
        }
    }

    fn parameters(&self) -> Vec<ParamInfo> {
        let Some(controller) = &self.controller else {
            return Vec::new();
        };
        // SAFETY: COM calls on a live controller; ParameterInfo is
        // plain data. Plain range is derived from normalized 0..1.
        unsafe {
            let count = controller.getParameterCount().max(0);
            let mut out = Vec::new();
            for i in 0..count {
                let mut info: ParameterInfo = std::mem::zeroed();
                if controller.getParameterInfo(i, &mut info) != kResultOk {
                    continue;
                }
                out.push(ParamInfo {
                    name: string128(&info.title),
                    id: info.id.to_string(),
                    min: controller.normalizedParamToPlain(info.id, 0.0),
                    max: controller.normalizedParamToPlain(info.id, 1.0),
                    default: controller
                        .normalizedParamToPlain(info.id, info.defaultNormalizedValue),
                    units: string128(&info.units),
                });
            }
            out
        }
    }

    fn terminate(self) {
        // SAFETY: terminate before ComPtr drops release the objects.
        unsafe {
            if let Some(controller) = &self.controller {
                // Only terminate a separate controller; a single-component
                // controller is the component itself (same pointer would
                // double-terminate). Pointer comparison is the standard
                // check hosts use here.
                if controller.as_ptr() as *mut c_void != self.component.as_ptr() as *mut c_void {
                    controller.terminate();
                }
            }
            self.component.terminate();
        }
    }
}

pub fn describe(plugin: &PluginInfo) -> Result<PluginInfo, String> {
    let loaded = load_factory(&plugin.path)?;
    let instance = Instance::create(loaded, plugin)?;
    let mut described = plugin.clone();
    described.parameters = instance.parameters();
    instance.terminate();
    Ok(described)
}

pub fn process(
    plugin: &PluginInfo,
    interleaved: &[f32],
    channels: u32,
    sample_rate: u32,
    params: &[(String, f64)],
) -> Result<(Vec<f32>, usize), String> {
    let loaded = load_factory(&plugin.path)?;
    // Probe for layout/params/tail, then a fresh instance per run.
    let (main_in, main_out, in_buses, out_buses, known) = {
        let probe = Instance::create(loaded, plugin)?;
        let (main_in, main_out, in_buses, out_buses) = probe.bus_channels();
        let known = probe.parameters();
        probe.terminate();
        (main_in, main_out, in_buses, out_buses, known)
    };
    if main_in == 0 || main_out == 0 {
        return Err(format!(
            "VST3 plug-in '{}' has no main audio in/out bus ({} in, {} out)",
            plugin.name, main_in, main_out
        ));
    }
    let resolved = resolve_params(&known, params)?;
    // Normalized values for the processor's parameter changes.
    let normalized: Vec<(ParamID, f64)> = {
        let probe = Instance::create(loaded, plugin)?;
        let mut values = Vec::new();
        if let Some(controller) = &probe.controller {
            for (idx, value) in &resolved {
                let id: ParamID = known[*idx].id.parse().unwrap_or(0);
                // SAFETY: live controller.
                let norm = unsafe { controller.plainParamToNormalized(id, *value) };
                values.push((id, norm.clamp(0.0, 1.0)));
            }
        }
        probe.terminate();
        values
    };
    let tail = tail_frames(0, sample_rate);

    run_adapted(interleaved, channels, main_in, main_out, tail, |planar| {
        let frames = planar.first().map(|c| c.len()).unwrap_or(0);
        let instance = Instance::create(loaded, plugin)?;
        // SAFETY: full VST3 processing lifecycle on a live component:
        // setBusArrangements -> activateBus -> setupProcessing ->
        // setActive -> setProcessing -> process -> reverse. All buffers
        // are ours and outlive each process() call.
        let result = unsafe {
            let component = &instance.component;
            let processor = &instance.processor;
            // Speaker arrangements matching the bus channel counts.
            let arrangement = |ch: usize| -> SpeakerArrangement {
                match ch {
                    1 => 4, // kMono (kSpeakerC)
                    2 => 3, // kStereo (kSpeakerL | kSpeakerR)
                    _ => (1u64 << ch.min(63)) - 1,
                }
            };
            let mut in_arr: Vec<SpeakerArrangement> =
                in_buses.iter().map(|&ch| arrangement(ch)).collect();
            let mut out_arr: Vec<SpeakerArrangement> =
                out_buses.iter().map(|&ch| arrangement(ch)).collect();
            let _ = processor.setBusArrangements(
                in_arr.as_mut_ptr(),
                in_arr.len() as int32,
                out_arr.as_mut_ptr(),
                out_arr.len() as int32,
            );
            for i in 0..in_buses.len() {
                component.activateBus(
                    MediaTypes_::kAudio as i32,
                    BusDirections_::kInput as i32,
                    i as int32,
                    1,
                );
            }
            for i in 0..out_buses.len() {
                component.activateBus(
                    MediaTypes_::kAudio as i32,
                    BusDirections_::kOutput as i32,
                    i as int32,
                    1,
                );
            }
            let mut setup = ProcessSetup {
                processMode: ProcessModes_::kOffline as i32,
                symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
                maxSamplesPerBlock: BLOCK as int32,
                sampleRate: sample_rate as f64,
            };
            if processor.setupProcessing(&mut setup) != kResultOk {
                instance.terminate();
                return Err(format!(
                    "VST3 plug-in '{}' setupProcessing() failed",
                    plugin.name
                ));
            }
            component.setActive(1);
            let latency = processor.getLatencySamples() as usize;
            processor.setProcessing(1);

            // Buffers for every bus; main input gets the audio, other
            // inputs silence; main output is kept.
            let mut in_bufs: Vec<Vec<Vec<f32>>> = in_buses
                .iter()
                .enumerate()
                .map(|(bus, &ch)| {
                    if bus == 0 {
                        planar.clone()
                    } else {
                        vec![vec![0.0; frames]; ch]
                    }
                })
                .collect();
            let mut out_bufs: Vec<Vec<Vec<f32>>> = out_buses
                .iter()
                .map(|&ch| vec![vec![0.0; frames]; ch])
                .collect();

            // Parameter changes for the first block.
            let changes = ComWrapper::new(ParameterChanges {
                queues: Mutex::new(Vec::new()),
            });
            let changes_ptr = changes.to_com_ptr::<IParameterChanges>().unwrap();
            {
                let mut queues = Vec::new();
                for (id, value) in &normalized {
                    let queue = ComWrapper::new(ParamQueue {
                        id: *id,
                        points: Mutex::new(vec![(0, *value)]),
                    });
                    queues.push(queue.to_com_ptr::<IParamValueQueue>().unwrap());
                }
                *changes.queues.lock().unwrap() = queues;
            }
            // Also set on the controller (single-component plug-ins and
            // GUI state stay in sync).
            if let Some(controller) = &instance.controller {
                for (id, value) in &normalized {
                    controller.setParamNormalized(*id, *value);
                }
            }

            let mut offset = 0;
            let mut first = true;
            let mut process_error = None;
            while offset < frames {
                let block = BLOCK.min(frames - offset);
                let mut in_channel_ptrs: Vec<Vec<*mut f32>> = in_bufs
                    .iter_mut()
                    .map(|bus| bus.iter_mut().map(|c| c.as_mut_ptr().add(offset)).collect())
                    .collect();
                let mut out_channel_ptrs: Vec<Vec<*mut f32>> = out_bufs
                    .iter_mut()
                    .map(|bus| bus.iter_mut().map(|c| c.as_mut_ptr().add(offset)).collect())
                    .collect();
                let mut inputs: Vec<AudioBusBuffers> = in_channel_ptrs
                    .iter_mut()
                    .enumerate()
                    .map(|(bus, ptrs)| AudioBusBuffers {
                        numChannels: in_buses[bus] as int32,
                        silenceFlags: 0,
                        __field0: AudioBusBuffers__type0 {
                            channelBuffers32: ptrs.as_mut_ptr(),
                        },
                    })
                    .collect();
                let mut outputs: Vec<AudioBusBuffers> = out_channel_ptrs
                    .iter_mut()
                    .enumerate()
                    .map(|(bus, ptrs)| AudioBusBuffers {
                        numChannels: out_buses[bus] as int32,
                        silenceFlags: 0,
                        __field0: AudioBusBuffers__type0 {
                            channelBuffers32: ptrs.as_mut_ptr(),
                        },
                    })
                    .collect();
                let mut data = ProcessData {
                    processMode: ProcessModes_::kOffline as i32,
                    symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
                    numSamples: block as int32,
                    numInputs: inputs.len() as int32,
                    numOutputs: outputs.len() as int32,
                    inputs: inputs.as_mut_ptr(),
                    outputs: outputs.as_mut_ptr(),
                    inputParameterChanges: if first {
                        changes_ptr.as_ptr()
                    } else {
                        std::ptr::null_mut()
                    },
                    outputParameterChanges: std::ptr::null_mut(),
                    inputEvents: std::ptr::null_mut(),
                    outputEvents: std::ptr::null_mut(),
                    processContext: std::ptr::null_mut(),
                };
                first = false;
                let r = processor.process(&mut data);
                if r != kResultOk {
                    process_error = Some(r);
                    break;
                }
                offset += block;
            }
            processor.setProcessing(0);
            component.setActive(0);
            match process_error {
                Some(r) => Err(format!(
                    "VST3 plug-in '{}' process() failed ({r})",
                    plugin.name
                )),
                None => Ok((out_bufs.into_iter().next().unwrap_or_default(), latency)),
            }
        };
        instance.terminate();
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cid_hex_roundtrip() {
        let cid: TUID = [
            0x64, 0x73, 0x70, 0x20, 0x61, 0x62, 0x32, 0x6d, 0x20, 0x20, 0x20, 0x20, 0x61, 0x62,
            0x32, 0x6d,
        ];
        let hex = cid_hex(&cid);
        assert_eq!(hex, "647370206162326d202020206162326d");
        assert_eq!(cid_from_hex(&hex), Some(cid));
        assert_eq!(cid_from_hex("nope"), None);
    }
}
