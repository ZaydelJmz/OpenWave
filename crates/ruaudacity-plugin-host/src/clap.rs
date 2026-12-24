//! CLAP hosting via `clack-host` + `clack-extensions`
//! (params / audio-ports / latency / tail).
//!
//! The only `unsafe` here is `PluginEntry::load` (loading native code);
//! everything else goes through clack's safe wrappers.

use std::ffi::{CStr, CString};
use std::path::Path;

use clack_extensions::audio_ports::{
    AudioPortInfoBuffer, AudioPortRescanFlags, HostAudioPorts, HostAudioPortsImpl, PluginAudioPorts,
};
use clack_extensions::latency::{HostLatency, HostLatencyImpl, PluginLatency};
use clack_extensions::params::{
    HostParams, HostParamsImplMainThread, HostParamsImplShared, ParamClearFlags, ParamInfoBuffer,
    ParamRescanFlags, PluginParams,
};
use clack_extensions::tail::{HostTail, HostTailImpl};
use clack_host::events::event_types::ParamValueEvent;
use clack_host::events::{Match, Pckn};
use clack_host::prelude::*;

use crate::{resolve_params, run_adapted, tail_frames, ParamInfo, PluginFormat, PluginInfo, BLOCK};

struct Shared;
impl SharedHandler<'_> for Shared {
    fn request_restart(&self) {}
    fn request_process(&self) {}
    fn request_callback(&self) {}
}
impl HostParamsImplShared for Shared {
    fn request_flush(&self) {}
}

struct Main;
impl MainThreadHandler<'_> for Main {}
impl HostParamsImplMainThread for Main {
    fn rescan(&self, _flags: ParamRescanFlags) {}
    fn clear(&self, _param_id: ClapId, _flags: ParamClearFlags) {}
}
impl HostAudioPortsImpl for Main {
    fn is_rescan_flag_supported(&self, _flag: AudioPortRescanFlags) -> bool {
        false
    }
    fn rescan(&self, _flags: AudioPortRescanFlags) {}
}
impl HostLatencyImpl for Main {
    fn changed(&self) {}
}

struct Audio;
impl AudioProcessorHandler<'_> for Audio {}
impl HostTailImpl for Audio {
    fn changed(&mut self) {}
}

struct Host;
impl HostHandlers for Host {
    type Shared<'a> = Shared;
    type MainThread<'a> = Main;
    type AudioProcessor<'a> = Audio;

    fn declare_extensions(builder: &mut HostExtensions<Self>, _shared: &Self::Shared<'_>) {
        builder.register::<HostParams>();
        builder.register::<HostAudioPorts>();
        builder.register::<HostLatency>();
        builder.register::<HostTail>();
    }
}

fn host_info() -> Result<HostInfo, String> {
    HostInfo::new(
        "ruAudacity",
        "AunuCore",
        "https://github.com/AunuCore/ruAudacity",
        "1.0.0",
    )
    .map_err(|e| e.to_string())
}

fn load_entry(path: &Path) -> Result<PluginEntry, String> {
    // SAFETY: loading native plug-in code is the point of this crate;
    // see the crate-level crash-risk note.
    unsafe { PluginEntry::load(path) }
        .map_err(|e| format!("cannot load CLAP plug-in {}: {e}", path.display()))
}

pub fn enumerate(path: &Path) -> Result<Vec<PluginInfo>, String> {
    let entry = load_entry(path)?;
    let factory = entry
        .get_plugin_factory()
        .ok_or_else(|| format!("{} exposes no CLAP plug-in factory", path.display()))?;
    let mut out = Vec::new();
    for desc in factory.plugin_descriptors() {
        let Some(id) = desc.id() else { continue };
        out.push(PluginInfo {
            format: PluginFormat::Clap,
            name: desc
                .name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| id.to_string_lossy().into_owned()),
            path: path.to_path_buf(),
            unique_id: id.to_string_lossy().into_owned(),
            vendor: desc
                .vendor()
                .map(|v| v.to_string_lossy().into_owned())
                .unwrap_or_default(),
            parameters: Vec::new(),
        });
    }
    if out.is_empty() {
        return Err(format!("no CLAP plug-ins in {}", path.display()));
    }
    Ok(out)
}

fn instantiate(entry: &PluginEntry, plugin: &PluginInfo) -> Result<PluginInstance<Host>, String> {
    let id = CString::new(plugin.unique_id.as_bytes())
        .map_err(|_| "plug-in id contains NUL".to_string())?;
    PluginInstance::<Host>::new(|_| Shared, |_| Main, entry, &id, &host_info()?)
        .map_err(|e| format!("cannot instantiate CLAP plug-in '{}': {e}", plugin.name))
}

fn read_params(instance: &mut PluginInstance<Host>) -> Vec<ParamInfo> {
    let handle = instance.plugin_handle();
    let Some(params) = handle.get_extension::<PluginParams>() else {
        return Vec::new();
    };
    let count = params.count(&handle);
    let mut out = Vec::new();
    let mut buffer = ParamInfoBuffer::new();
    for i in 0..count {
        if let Some(info) = params.get_info(&handle, i, &mut buffer) {
            out.push(ParamInfo {
                name: String::from_utf8_lossy(info.name).into_owned(),
                id: info.id.get().to_string(),
                min: info.min_value,
                max: info.max_value,
                default: info.default_value,
                units: String::new(),
            });
        }
    }
    out
}

/// (input port channel counts, output port channel counts); main port first.
fn read_ports(instance: &mut PluginInstance<Host>) -> (Vec<u32>, Vec<u32>) {
    let handle = instance.plugin_handle();
    let Some(ports) = handle.get_extension::<PluginAudioPorts>() else {
        return (vec![2], vec![2]);
    };
    let read = |is_input: bool| {
        let count = ports.count(&handle, is_input);
        let mut buffer = AudioPortInfoBuffer::new();
        let mut channels = Vec::new();
        for i in 0..count {
            if let Some(info) = ports.get(&handle, i, is_input, &mut buffer) {
                channels.push(info.channel_count.max(1));
            }
        }
        if channels.is_empty() {
            channels.push(2);
        }
        channels
    };
    (read(true), read(false))
}

pub fn describe(plugin: &PluginInfo) -> Result<PluginInfo, String> {
    let entry = load_entry(&plugin.path)?;
    let mut instance = instantiate(&entry, plugin)?;
    let mut described = plugin.clone();
    described.parameters = read_params(&mut instance);
    Ok(described)
}

pub fn process(
    plugin: &PluginInfo,
    interleaved: &[f32],
    channels: u32,
    sample_rate: u32,
    params: &[(String, f64)],
) -> Result<(Vec<f32>, usize), String> {
    let entry = load_entry(&plugin.path)?;
    // Probe instance for ports/params; fresh instance per run below.
    let (in_ports, out_ports, known) = {
        let mut probe = instantiate(&entry, plugin)?;
        let ports = read_ports(&mut probe);
        let known = read_params(&mut probe);
        (ports.0, ports.1, known)
    };
    if in_ports.is_empty() || out_ports.is_empty() {
        return Err(format!("CLAP plug-in '{}' has no audio ports", plugin.name));
    }
    let resolved = resolve_params(&known, params)?;
    let param_events: Vec<ParamValueEvent> = resolved
        .iter()
        .filter_map(|(idx, value)| {
            let id: u32 = known[*idx].id.parse().ok()?;
            ClapId::from_raw(id).map(|clap_id| {
                ParamValueEvent::new(
                    0,
                    clap_id,
                    Pckn::new(Match::All, Match::All, Match::All, Match::All),
                    *value,
                )
            })
        })
        .collect();
    let tail = tail_frames(0, sample_rate);
    let main_in = in_ports[0] as usize;
    let main_out = out_ports[0] as usize;

    run_adapted(interleaved, channels, main_in, main_out, tail, |planar| {
        let frames = planar.first().map(|c| c.len()).unwrap_or(0);
        let mut instance = instantiate(&entry, plugin)?;
        let config = PluginAudioConfiguration {
            sample_rate: sample_rate as f64,
            min_frames_count: 1,
            max_frames_count: BLOCK as u32,
        };
        let processor = instance
            .activate(|_, _| Audio, config)
            .map_err(|e| format!("CLAP plug-in '{}' failed to activate: {e}", plugin.name))?;
        // Latency is defined once activated.
        let latency = {
            let handle = instance.plugin_handle();
            handle
                .get_extension::<PluginLatency>()
                .map(|ext| ext.get(&handle) as usize)
                .unwrap_or(0)
        };
        let mut processor = processor
            .start_processing()
            .map_err(|_| "CLAP plug-in failed to start processing".to_string())?;

        // Full port buffers: main input gets the audio, sidechain/other
        // inputs get silence; all outputs are provided, main is kept.
        let mut in_bufs: Vec<Vec<Vec<f32>>> = in_ports
            .iter()
            .enumerate()
            .map(|(port, &ch)| {
                if port == 0 {
                    planar.clone()
                } else {
                    vec![vec![0.0; frames]; ch as usize]
                }
            })
            .collect();
        let mut out_bufs: Vec<Vec<Vec<f32>>> = out_ports
            .iter()
            .map(|&ch| vec![vec![0.0; frames]; ch as usize])
            .collect();
        let total_in_channels: usize = in_ports.iter().map(|c| *c as usize).sum();
        let total_out_channels: usize = out_ports.iter().map(|c| *c as usize).sum();
        let mut input_ports = AudioPorts::with_capacity(total_in_channels, in_ports.len());
        let mut output_ports = AudioPorts::with_capacity(total_out_channels, out_ports.len());
        let mut output_events = EventBuffer::new();

        let mut offset = 0;
        let mut first_block = true;
        while offset < frames {
            let block = BLOCK.min(frames - offset);
            let events: &[ParamValueEvent] = if first_block { &param_events } else { &[] };
            first_block = false;
            let input_events = InputEvents::from_buffer(&events);
            let mut output_events_ref = OutputEvents::from_buffer(&mut output_events);
            let input_audio = input_ports.with_input_buffers(in_bufs.iter_mut().map(|port| {
                AudioPortBuffer {
                    latency: 0,
                    channels: AudioPortBufferType::f32_input_only(
                        port.iter_mut()
                            .map(|c| InputChannel::variable(&mut c[offset..offset + block])),
                    ),
                }
            }));
            let mut output_audio =
                output_ports.with_output_buffers(out_bufs.iter_mut().map(|port| AudioPortBuffer {
                    latency: 0,
                    channels: AudioPortBufferType::f32_output_only(
                        port.iter_mut().map(|c| &mut c[offset..offset + block]),
                    ),
                }));
            processor
                .process(
                    &input_audio,
                    &mut output_audio,
                    &input_events,
                    &mut output_events_ref,
                    None,
                    None,
                )
                .map_err(|e| format!("CLAP plug-in '{}' process failed: {e}", plugin.name))?;
            offset += block;
        }
        let processor = processor.stop_processing();
        instance.deactivate(processor);
        let main = out_bufs.into_iter().next().unwrap_or_default();
        Ok((main, latency))
    })
}

/// Keep `CStr` referenced for descriptor lifetimes in docs builds.
#[allow(dead_code)]
fn _cstr_marker(_: &CStr) {}
