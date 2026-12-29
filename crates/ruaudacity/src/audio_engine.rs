use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ruaudacity_core::dsp::db_to_gain;
use ruaudacity_core::mix::envelope_value;
use ruaudacity_core::Track;

#[cfg(target_os = "macos")]
mod macos_audio {
    use std::ffi::{c_char, c_void, CStr};
    use std::mem;
    use std::ptr::null;

    type AudioObjectID = u32;
    type AudioObjectPropertySelector = u32;
    type AudioObjectPropertyScope = u32;
    type AudioObjectPropertyElement = u32;
    type OSStatus = i32;
    type CFStringRef = *const c_void;
    type CFTypeRef = *const c_void;

    const K_AUDIO_OBJECT_SYSTEM_OBJECT: AudioObjectID = 1;
    const K_AUDIO_HARDWARE_PROPERTY_DEVICES: AudioObjectPropertySelector =
        u32::from_be_bytes(*b"dev#");
    const K_AUDIO_DEVICE_PROPERTY_STREAM_CONFIGURATION: AudioObjectPropertySelector =
        u32::from_be_bytes(*b"slay");
    const K_AUDIO_OBJECT_PROPERTY_NAME: AudioObjectPropertySelector = u32::from_be_bytes(*b"lnam");
    const K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL: AudioObjectPropertyScope =
        u32::from_be_bytes(*b"glob");
    pub const K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT: AudioObjectPropertyScope =
        u32::from_be_bytes(*b"inpt");
    pub const K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT: AudioObjectPropertyScope =
        u32::from_be_bytes(*b"outp");
    const K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN: AudioObjectPropertyElement = 0;
    const K_AUDIO_HARDWARE_NO_ERROR: OSStatus = 0;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    #[repr(C)]
    struct AudioObjectPropertyAddress {
        m_selector: AudioObjectPropertySelector,
        m_scope: AudioObjectPropertyScope,
        m_element: AudioObjectPropertyElement,
    }

    #[repr(C)]
    struct AudioBuffer {
        m_number_channels: u32,
        m_data_byte_size: u32,
        m_data: *mut c_void,
    }

    #[repr(C)]
    struct AudioBufferList {
        m_number_buffers: u32,
        m_buffers: [AudioBuffer; 1],
    }

    extern "C" {
        fn AudioObjectGetPropertyDataSize(
            in_object_id: AudioObjectID,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            out_data_size: *mut u32,
        ) -> OSStatus;

        fn AudioObjectGetPropertyData(
            in_object_id: AudioObjectID,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            io_data_size: *mut u32,
            out_data: *mut c_void,
        ) -> OSStatus;

        fn CFStringGetCString(
            the_string: CFStringRef,
            buffer: *mut c_char,
            buffer_size: isize,
            encoding: u32,
        ) -> u8;

        fn CFRelease(cf: CFTypeRef);
    }

    /// List CoreAudio device names that have at least one channel in `scope`
    /// without instantiating any AudioUnit (fast and avoids waking virtual/
    /// Continuity devices).
    pub fn list_devices(scope: AudioObjectPropertyScope) -> Vec<String> {
        let mut names = Vec::new();
        let addr = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_HARDWARE_PROPERTY_DEVICES,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut data_size: u32 = 0;
        let status = unsafe {
            AudioObjectGetPropertyDataSize(
                K_AUDIO_OBJECT_SYSTEM_OBJECT,
                &addr,
                0,
                null(),
                &mut data_size,
            )
        };
        if status != K_AUDIO_HARDWARE_NO_ERROR || data_size == 0 {
            return names;
        }
        let count = data_size as usize / mem::size_of::<AudioObjectID>();
        let mut ids = vec![0 as AudioObjectID; count];
        let status = unsafe {
            AudioObjectGetPropertyData(
                K_AUDIO_OBJECT_SYSTEM_OBJECT,
                &addr,
                0,
                null(),
                &mut data_size,
                ids.as_mut_ptr() as *mut c_void,
            )
        };
        if status != K_AUDIO_HARDWARE_NO_ERROR {
            return names;
        }
        for id in ids {
            if !has_channels(id, scope) {
                continue;
            }
            if let Some(name) = device_name(id) {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        names
    }

    fn has_channels(id: AudioObjectID, scope: AudioObjectPropertyScope) -> bool {
        let addr = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_DEVICE_PROPERTY_STREAM_CONFIGURATION,
            m_scope: scope,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut data_size: u32 = 0;
        let status =
            unsafe { AudioObjectGetPropertyDataSize(id, &addr, 0, null(), &mut data_size) };
        if status != K_AUDIO_HARDWARE_NO_ERROR || data_size < mem::size_of::<u32>() as u32 {
            return false;
        }
        let mut buf = vec![0u64; (data_size as usize).div_ceil(8)];
        let status = unsafe {
            AudioObjectGetPropertyData(
                id,
                &addr,
                0,
                null(),
                &mut data_size,
                buf.as_mut_ptr() as *mut c_void,
            )
        };
        if status != K_AUDIO_HARDWARE_NO_ERROR {
            return false;
        }
        let list = buf.as_ptr() as *const AudioBufferList;
        let n_buffers = unsafe { (*list).m_number_buffers } as usize;
        if n_buffers == 0 {
            return false;
        }
        let first = unsafe { (*list).m_buffers.as_ptr() };
        let buffers = unsafe { std::slice::from_raw_parts(first, n_buffers) };
        buffers.iter().any(|b| b.m_number_channels > 0)
    }

    fn device_name(id: AudioObjectID) -> Option<String> {
        let addr = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_OBJECT_PROPERTY_NAME,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut cf_name: CFStringRef = null();
        let mut data_size = mem::size_of::<CFStringRef>() as u32;
        let status = unsafe {
            AudioObjectGetPropertyData(
                id,
                &addr,
                0,
                null(),
                &mut data_size,
                &mut cf_name as *mut CFStringRef as *mut c_void,
            )
        };
        if status != K_AUDIO_HARDWARE_NO_ERROR || cf_name.is_null() {
            return None;
        }
        let mut buf = [0 as c_char; 512];
        let ok = unsafe {
            CFStringGetCString(
                cf_name,
                buf.as_mut_ptr(),
                buf.len() as isize,
                K_CF_STRING_ENCODING_UTF8,
            )
        };
        unsafe { CFRelease(cf_name) };
        if ok == 0 {
            return None;
        }
        Some(
            unsafe { CStr::from_ptr(buf.as_ptr()) }
                .to_string_lossy()
                .into_owned(),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordMode {
    Stereo,
    MonoLeft,
    MonoRight,
    MonoMix,
}

impl RecordMode {
    pub const ALL: [RecordMode; 4] = [
        RecordMode::Stereo,
        RecordMode::MonoLeft,
        RecordMode::MonoRight,
        RecordMode::MonoMix,
    ];

    pub fn label(self) -> &'static str {
        match self {
            RecordMode::Stereo => "Stereo",
            RecordMode::MonoLeft => "Mono (L / Ch 1)",
            RecordMode::MonoRight => "Mono (R / Ch 2)",
            RecordMode::MonoMix => "Mono (L+R Mix)",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            RecordMode::Stereo => "Stereo",
            RecordMode::MonoLeft => "Mono (L)",
            RecordMode::MonoRight => "Mono (R)",
            RecordMode::MonoMix => "Mono (Mix)",
        }
    }

    pub fn as_key(self) -> &'static str {
        match self {
            RecordMode::Stereo => "stereo",
            RecordMode::MonoLeft => "mono_left",
            RecordMode::MonoRight => "mono_right",
            RecordMode::MonoMix => "mono_mix",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key.trim() {
            "mono_left" => RecordMode::MonoLeft,
            "mono_right" => RecordMode::MonoRight,
            "mono_mix" => RecordMode::MonoMix,
            _ => RecordMode::Stereo,
        }
    }

    pub fn is_mono(self) -> bool {
        self != RecordMode::Stereo
    }
}

/// Per-track audio & live mix parameters for real-time playback.
/// Moving Gain, Pan, Mute, or Solo updates playback immediately without
/// rebuilding the mix buffer.
#[derive(Clone)]
pub struct PlayTrack {
    pub id: u64,
    pub channels: Vec<Vec<f32>>,
    pub offset_frames: usize,
    pub gain_db: f32,
    pub pan: f32,
    pub mute: bool,
    pub solo: bool,
    pub gain_envelope: Vec<(usize, f32)>,
    pub pan_envelope: Vec<(usize, f32)>,
}

impl PlayTrack {
    fn end_frame(&self) -> usize {
        self.offset_frames + self.channels.first().map(|c| c.len()).unwrap_or(0)
    }
}

fn sample_tracks(tracks: &[PlayTrack], frame: usize, any_solo: bool) -> (f32, f32) {
    let mut out_l = 0.0f32;
    let mut out_r = 0.0f32;
    for track in tracks {
        if track.mute || (any_solo && !track.solo) {
            continue;
        }
        let track_end = track.end_frame();
        if frame < track.offset_frames || frame >= track_end {
            continue;
        }
        let src = frame - track.offset_frames;
        let env_gain = envelope_value(&track.gain_envelope, src).unwrap_or(1.0);
        let pan = envelope_value(&track.pan_envelope, src)
            .unwrap_or(track.pan)
            .clamp(-1.0, 1.0);
        let pan_angle = (pan + 1.0) * std::f32::consts::FRAC_PI_4;
        let (pan_r, pan_l) = pan_angle.sin_cos();
        let gain = db_to_gain(track.gain_db) * env_gain;
        if track.channels.len() == 1 {
            let s = track.channels[0][src] * gain;
            out_l += s * pan_l * std::f32::consts::SQRT_2;
            out_r += s * pan_r * std::f32::consts::SQRT_2;
        } else if track.channels.len() >= 2 {
            out_l += track.channels[0][src] * gain * pan_l * std::f32::consts::SQRT_2;
            out_r += track.channels[1][src] * gain * pan_r * std::f32::consts::SQRT_2;
        }
    }
    (out_l, out_r)
}

#[derive(Default)]
struct PlayState {
    /// Interleaved stereo at `sample_rate` (used when `tracks` is empty,
    /// e.g. when master realtime effects are active).
    buffer: Vec<f32>,
    /// Live per-track buffers for instant Gain/Pan/Mute/Solo updates.
    tracks: Vec<PlayTrack>,
    total_frames: usize,
    sample_rate: u32,
    pos_frames: f64,
    playing: bool,
    paused: bool,
    loop_range: Option<(usize, usize)>,
    finished: bool,
    level_l: f32,
    level_r: f32,
    speed: f64,
    last_cb_pos: f64,
    last_cb_time: Option<std::time::Instant>,
}

impl PlayState {
    fn effective_total_frames(&self) -> usize {
        if !self.tracks.is_empty() {
            self.total_frames
        } else {
            self.buffer.len() / 2
        }
    }
}

pub struct AudioEngine {
    play: Arc<Mutex<PlayState>>,
    stream: Option<cpal::Stream>,
    record_stream: Option<cpal::Stream>,
    record_buffer: Arc<Mutex<Vec<f32>>>,
    record_error: Arc<Mutex<Option<String>>>,
    monitor_stream: Option<cpal::Stream>,
    monitor_level_l: Arc<AtomicU32>,
    monitor_level_r: Arc<AtomicU32>,
    record_channels: usize,
    record_sample_rate: u32,
    record_start_frame: usize,
    record_peaks: Vec<(f32, f32)>,
    record_peaks_frames: usize,
    record_mode: RecordMode,
    pub output_name: String,
    pub input_name: String,
    pub default_output_name: String,
    pub default_input_name: String,
    pub output_devices: Vec<String>,
    pub input_devices: Vec<String>,
    preferred_output: String,
    preferred_input: String,
}

impl Default for AudioEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioEngine {
    pub fn new() -> Self {
        let mut engine = Self {
            play: Arc::new(Mutex::new(PlayState::default())),
            stream: None,
            record_stream: None,
            record_buffer: Arc::new(Mutex::new(Vec::new())),
            record_error: Arc::new(Mutex::new(None)),
            monitor_stream: None,
            monitor_level_l: Arc::new(AtomicU32::new(0)),
            monitor_level_r: Arc::new(AtomicU32::new(0)),
            record_channels: 1,
            record_sample_rate: 44_100,
            record_start_frame: 0,
            record_peaks: Vec::new(),
            record_peaks_frames: 0,
            record_mode: RecordMode::Stereo,
            output_name: "No output device".to_string(),
            input_name: "No input device".to_string(),
            default_output_name: "No output device".to_string(),
            default_input_name: "No input device".to_string(),
            output_devices: Vec::new(),
            input_devices: Vec::new(),
            preferred_output: String::new(),
            preferred_input: String::new(),
        };
        engine.refresh_devices();
        engine
    }

    pub fn refresh_devices(&mut self) {
        let host = cpal::default_host();
        self.default_output_name = host
            .default_output_device()
            .and_then(|d| d.name().ok())
            .unwrap_or_else(|| "No output device".to_string());
        self.default_input_name = host
            .default_input_device()
            .and_then(|d| d.name().ok())
            .unwrap_or_else(|| "No input device".to_string());
        #[cfg(target_os = "macos")]
        {
            self.output_devices =
                macos_audio::list_devices(macos_audio::K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT);
            self.input_devices =
                macos_audio::list_devices(macos_audio::K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT);
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.output_devices = host
                .output_devices()
                .map(|devs| {
                    let mut list = Vec::new();
                    for d in devs {
                        if let Ok(name) = d.name() {
                            if !list.contains(&name) {
                                list.push(name);
                            }
                        }
                    }
                    list
                })
                .unwrap_or_default();
            self.input_devices = host
                .input_devices()
                .map(|devs| {
                    let mut list = Vec::new();
                    for d in devs {
                        if let Ok(name) = d.name() {
                            if !list.contains(&name) {
                                list.push(name);
                            }
                        }
                    }
                    list
                })
                .unwrap_or_default();
        }
        self.update_active_names();
    }

    pub fn set_preferred_devices(&mut self, input: &str, output: &str) {
        self.preferred_input = input.trim().to_string();
        self.preferred_output = output.trim().to_string();
        self.update_active_names();
    }

    pub fn record_mode(&self) -> RecordMode {
        self.record_mode
    }

    pub fn set_record_mode(&mut self, mode: RecordMode) {
        if self.record_mode != mode {
            self.record_mode = mode;
            self.record_peaks.clear();
            self.record_peaks_frames = 0;
        }
    }

    fn update_active_names(&mut self) {
        self.output_name = if self.preferred_output.is_empty() {
            self.default_output_name.clone()
        } else {
            self.preferred_output.clone()
        };
        self.input_name = if self.preferred_input.is_empty() {
            self.default_input_name.clone()
        } else {
            self.preferred_input.clone()
        };
    }

    fn resolve_output_device(&self, host: &cpal::Host) -> Result<cpal::Device, String> {
        if self.preferred_output.is_empty() {
            return host
                .default_output_device()
                .ok_or_else(|| "No audio output device found".to_string());
        }
        if let Ok(devices) = host.output_devices() {
            for d in devices {
                if d.name().ok().as_deref() == Some(self.preferred_output.as_str())
                    && d.default_output_config().is_ok()
                {
                    return Ok(d);
                }
            }
        }
        Err(format!(
            "Output device '{}' not found or unavailable",
            self.preferred_output
        ))
    }

    fn resolve_input_device(&self, host: &cpal::Host) -> Result<cpal::Device, String> {
        if self.preferred_input.is_empty() {
            return host
                .default_input_device()
                .ok_or_else(|| "No audio input device found".to_string());
        }
        if let Ok(devices) = host.input_devices() {
            for d in devices {
                if d.name().ok().as_deref() == Some(self.preferred_input.as_str())
                    && d.default_input_config().is_ok()
                {
                    return Ok(d);
                }
            }
        }
        Err(format!(
            "Input device '{}' not found or unavailable",
            self.preferred_input
        ))
    }

    pub fn device_info(&self) -> String {
        let host = cpal::default_host();
        let mut lines = vec![format!("Audio host: {}", host.id().name())];
        lines.push(format!(
            "Selected output: {}{}",
            self.output_name,
            if self.preferred_output.is_empty() {
                " (system default)"
            } else {
                ""
            }
        ));
        lines.push(format!(
            "Selected input: {}{}",
            self.input_name,
            if self.preferred_input.is_empty() {
                " (system default)"
            } else {
                ""
            }
        ));
        lines.push("Output devices:".to_string());
        for name in &self.output_devices {
            lines.push(format!("  {name}"));
        }
        lines.push("Input devices:".to_string());
        for name in &self.input_devices {
            lines.push(format!("  {name}"));
        }
        lines.join("\n")
    }

    /// Play-at-speed from a pre-rendered stereo buffer (used when master
    /// realtime effects are active).
    pub fn play_with_speed(
        &mut self,
        buffer: Vec<f32>,
        sample_rate: u32,
        start_frame: usize,
        loop_range: Option<(usize, usize)>,
        speed: f64,
    ) -> Result<(), String> {
        let total = buffer.len() / 2;
        self.start_output_stream(
            buffer,
            Vec::new(),
            total,
            sample_rate,
            start_frame,
            loop_range,
            speed,
        )
    }

    /// Play-at-speed directly from per-track buffers so Gain, Pan, Mute,
    /// and Solo update in real time without restarting playback.
    pub fn play_tracks(
        &mut self,
        tracks: Vec<PlayTrack>,
        sample_rate: u32,
        start_frame: usize,
        loop_range: Option<(usize, usize)>,
        speed: f64,
    ) -> Result<(), String> {
        let total = tracks.iter().map(|t| t.end_frame()).max().unwrap_or(0);
        self.start_output_stream(
            Vec::new(),
            tracks,
            total,
            sample_rate,
            start_frame,
            loop_range,
            speed,
        )
    }

    /// Update a track's live mix parameters during playback.
    pub fn update_track_mix(&self, id: u64, gain_db: f32, pan: f32, mute: bool, solo: bool) {
        let mut state = self.play.lock().unwrap();
        if let Some(track) = state.tracks.iter_mut().find(|t| t.id == id) {
            track.gain_db = gain_db;
            track.pan = pan;
            track.mute = mute;
            track.solo = solo;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn start_output_stream(
        &mut self,
        buffer: Vec<f32>,
        tracks: Vec<PlayTrack>,
        total_frames: usize,
        sample_rate: u32,
        start_frame: usize,
        loop_range: Option<(usize, usize)>,
        speed: f64,
    ) -> Result<(), String> {
        self.stop_stream();
        let host = cpal::default_host();
        let device = self.resolve_output_device(&host)?;
        let config = device
            .default_output_config()
            .map_err(|e| format!("Cannot query output device: {e}"))?;
        if config.sample_format() != cpal::SampleFormat::F32 {
            return Err(format!(
                "Output device uses {:?} samples, ruAudacity 1.0.0 needs f32",
                config.sample_format()
            ));
        }
        let device_sr = config.sample_rate().0 as f64;
        let device_channels = config.channels() as usize;
        {
            let mut state = self.play.lock().unwrap();
            state.buffer = buffer;
            state.tracks = tracks;
            state.total_frames = total_frames;
            state.sample_rate = sample_rate;
            state.pos_frames = start_frame as f64;
            state.playing = true;
            state.paused = false;
            state.loop_range = loop_range;
            state.finished = false;
            state.speed = speed.clamp(0.1, 4.0);
            state.last_cb_pos = start_frame as f64;
            state.last_cb_time = Some(std::time::Instant::now());
        }
        let play = Arc::clone(&self.play);
        let stream = device
            .build_output_stream(
                &config.into(),
                move |data: &mut [f32], _| {
                    let mut state = play.lock().unwrap();
                    let total_frames = state.effective_total_frames();
                    let live_tracks = !state.tracks.is_empty();
                    let any_solo = live_tracks && state.tracks.iter().any(|t| t.solo);
                    let step = state.sample_rate as f64 / device_sr * state.speed.max(0.01);
                    let mut peak_l = 0.0f32;
                    let mut peak_r = 0.0f32;
                    for frame in data.chunks_mut(device_channels) {
                        if !state.playing || state.paused {
                            for s in frame.iter_mut() {
                                *s = 0.0;
                            }
                            continue;
                        }
                        if state.pos_frames >= total_frames as f64 {
                            if let Some((loop_start, _)) = state.loop_range {
                                state.pos_frames = loop_start as f64;
                            } else {
                                state.playing = false;
                                state.finished = true;
                                for s in frame.iter_mut() {
                                    *s = 0.0;
                                }
                                continue;
                            }
                        }
                        if let Some((loop_start, loop_end)) = state.loop_range {
                            if state.pos_frames >= loop_end as f64 {
                                state.pos_frames = loop_start as f64;
                            }
                        }
                        let idx = state.pos_frames.floor() as usize;
                        let frac = (state.pos_frames - idx as f64) as f32;
                        let (l, r) = if live_tracks {
                            let (la, ra) = sample_tracks(&state.tracks, idx, any_solo);
                            if frac.abs() > 1e-4 {
                                let (lb, rb) = sample_tracks(&state.tracks, idx + 1, any_solo);
                                (la + (lb - la) * frac, ra + (rb - ra) * frac)
                            } else {
                                (la, ra)
                            }
                        } else {
                            let sample = |ch: usize| -> f32 {
                                let a = state.buffer.get(idx * 2 + ch).copied().unwrap_or(0.0);
                                let b =
                                    state.buffer.get((idx + 1) * 2 + ch).copied().unwrap_or(0.0);
                                a + (b - a) * frac
                            };
                            (sample(0), sample(1))
                        };
                        peak_l = peak_l.max(l.abs());
                        peak_r = peak_r.max(r.abs());
                        if device_channels == 1 {
                            frame[0] = (l + r) * 0.5;
                        } else {
                            frame[0] = l;
                            frame[1] = r;
                            for s in frame.iter_mut().skip(2) {
                                *s = 0.0;
                            }
                        }
                        state.pos_frames += step;
                    }
                    state.level_l = peak_l;
                    state.level_r = peak_r;
                    state.last_cb_pos = state.pos_frames;
                    state.last_cb_time = Some(std::time::Instant::now());
                },
                |err| eprintln!("ruAudacity playback error: {err}"),
                None,
            )
            .map_err(|e| format!("Cannot open output stream: {e}"))?;
        stream
            .play()
            .map_err(|e| format!("Cannot start playback: {e}"))?;
        self.stream = Some(stream);
        Ok(())
    }

    fn stop_stream(&mut self) {
        if let Some(stream) = self.stream.take() {
            let _ = stream.pause();
        }
    }

    pub fn pause(&mut self) {
        let mut state = self.play.lock().unwrap();
        if state.playing {
            state.paused = !state.paused;
        }
    }

    pub fn stop(&mut self) {
        {
            let mut state = self.play.lock().unwrap();
            state.playing = false;
            state.paused = false;
            state.level_l = 0.0;
            state.level_r = 0.0;
            state.last_cb_time = None;
        }
        self.stop_stream();
    }

    pub fn is_playing(&self) -> bool {
        let state = self.play.lock().unwrap();
        state.playing && !state.paused
    }

    pub fn is_paused(&self) -> bool {
        self.play.lock().unwrap().paused
    }

    pub fn position_frames(&self) -> f64 {
        let state = self.play.lock().unwrap();
        if state.playing && !state.paused {
            if let Some(t) = state.last_cb_time {
                let dt = t.elapsed().as_secs_f64().min(0.05);
                let est = state.last_cb_pos + dt * state.sample_rate as f64 * state.speed;
                let max_pos = state.effective_total_frames() as f64;
                if let Some((ls, le)) = state.loop_range {
                    if est >= le as f64 && le > ls {
                        return ls as f64;
                    }
                }
                return est.min(max_pos);
            }
        }
        state.pos_frames
    }

    pub fn take_finished(&self) -> bool {
        let mut state = self.play.lock().unwrap();
        let finished = state.finished;
        state.finished = false;
        finished
    }

    pub fn levels(&self) -> (f32, f32) {
        let state = self.play.lock().unwrap();
        (state.level_l, state.level_r)
    }

    pub fn start_monitoring(&mut self) -> Result<(), String> {
        if self.monitor_stream.is_some() {
            return Ok(());
        }
        if self.record_stream.is_some() {
            return Err("Already recording".to_string());
        }
        let host = cpal::default_host();
        let device = self.resolve_input_device(&host)?;
        let config = device
            .default_input_config()
            .map_err(|e| format!("Cannot query input device: {e}"))?;
        if config.sample_format() != cpal::SampleFormat::F32 {
            return Err(format!(
                "Input device uses {:?} samples, ruAudacity 1.0.0 needs f32",
                config.sample_format()
            ));
        }
        let ch = (config.channels() as usize).max(1);
        let mode = self.record_mode;
        let lvl_l = Arc::clone(&self.monitor_level_l);
        let lvl_r = Arc::clone(&self.monitor_level_r);
        let err_slot = Arc::clone(&self.record_error);
        let stream = device
            .build_input_stream(
                &config.into(),
                move |data: &[f32], _| {
                    let mut l = 0.0f32;
                    let mut r = 0.0f32;
                    let mut m = 0.0f32;
                    for frame in data.chunks_exact(ch) {
                        let lv = frame[0];
                        let rv = if ch > 1 { frame[1] } else { frame[0] };
                        l = l.max(lv.abs());
                        r = r.max(rv.abs());
                        m = m.max(((lv + rv) * 0.5).abs());
                    }
                    let (ol, or) = match mode {
                        RecordMode::Stereo => (l, r),
                        RecordMode::MonoLeft => (l, l),
                        RecordMode::MonoRight => (r, r),
                        RecordMode::MonoMix => (m, m),
                    };
                    lvl_l.store(ol.to_bits(), Ordering::Relaxed);
                    lvl_r.store(or.to_bits(), Ordering::Relaxed);
                },
                move |err| {
                    let msg = format!("Monitor stream error: {err}");
                    eprintln!("ruAudacity {msg}");
                    *err_slot.lock().unwrap() = Some(msg);
                },
                None,
            )
            .map_err(|e| format!("Cannot open monitor stream: {e}"))?;
        stream
            .play()
            .map_err(|e| format!("Cannot start monitoring: {e}"))?;
        self.monitor_stream = Some(stream);
        Ok(())
    }

    pub fn stop_monitoring(&mut self) {
        if let Some(stream) = self.monitor_stream.take() {
            let _ = stream.pause();
            drop(stream);
        }
        self.monitor_level_l.store(0, Ordering::Relaxed);
        self.monitor_level_r.store(0, Ordering::Relaxed);
    }

    pub fn is_monitoring(&self) -> bool {
        self.monitor_stream.is_some()
    }

    pub fn monitor_levels(&self) -> (f32, f32) {
        (
            f32::from_bits(self.monitor_level_l.load(Ordering::Relaxed)),
            f32::from_bits(self.monitor_level_r.load(Ordering::Relaxed)),
        )
    }

    pub fn start_recording(&mut self, start_frame: usize) -> Result<(), String> {
        if self.record_stream.is_some() {
            return Err("Already recording".to_string());
        }
        self.stop_monitoring();
        let host = cpal::default_host();
        let device = self.resolve_input_device(&host)?;
        let config = device
            .default_input_config()
            .map_err(|e| format!("Cannot query input device: {e}"))?;
        if config.sample_format() != cpal::SampleFormat::F32 {
            return Err(format!(
                "Input device uses {:?} samples, ruAudacity 1.0.0 needs f32",
                config.sample_format()
            ));
        }
        self.record_channels = config.channels() as usize;
        self.record_sample_rate = config.sample_rate().0;
        self.record_start_frame = start_frame;
        self.record_peaks.clear();
        self.record_peaks_frames = 0;
        self.record_buffer.lock().unwrap().clear();
        *self.record_error.lock().unwrap() = None;
        let buffer = Arc::clone(&self.record_buffer);
        let rec_err = Arc::clone(&self.record_error);
        let stream = device
            .build_input_stream(
                &config.into(),
                move |data: &[f32], _| {
                    buffer.lock().unwrap().extend_from_slice(data);
                },
                move |err| {
                    let msg = format!("Recording stream error: {err}");
                    eprintln!("ruAudacity {msg}");
                    *rec_err.lock().unwrap() = Some(msg);
                },
                None,
            )
            .map_err(|e| format!("Cannot open input stream: {e}"))?;
        stream
            .play()
            .map_err(|e| format!("Cannot start recording: {e}"))?;
        self.record_stream = Some(stream);
        Ok(())
    }

    pub fn is_recording(&self) -> bool {
        self.record_stream.is_some()
    }

    pub fn take_recording_error(&self) -> Option<String> {
        self.record_error.lock().unwrap().take()
    }

    pub fn recording_start_frame(&self) -> usize {
        self.record_start_frame
    }

    pub fn recording_sample_rate(&self) -> u32 {
        self.record_sample_rate
    }

    pub fn recording_channels(&self) -> usize {
        if self.record_mode.is_mono() {
            1
        } else {
            self.record_channels.max(1)
        }
    }

    pub fn recording_elapsed_sec(&self) -> f64 {
        let ch = self.record_channels.max(1);
        let sr = self.record_sample_rate.max(1) as f64;
        let samples = self.record_buffer.lock().unwrap().len();
        (samples / ch) as f64 / sr
    }

    pub fn recording_levels(&self) -> (f32, f32) {
        let ch = self.record_channels.max(1);
        let buffer = self.record_buffer.lock().unwrap();
        let tail_samples = (4096 * ch).min(buffer.len());
        let tail = &buffer[buffer.len() - tail_samples..];
        let mut l = 0.0f32;
        let mut r = 0.0f32;
        let mut m = 0.0f32;
        for frame in tail.chunks_exact(ch) {
            let lv = frame[0];
            let rv = if ch > 1 { frame[1] } else { frame[0] };
            l = l.max(lv.abs());
            r = r.max(rv.abs());
            m = m.max(((lv + rv) * 0.5).abs());
        }
        match self.record_mode {
            RecordMode::Stereo => (l, r),
            RecordMode::MonoLeft => (l, l),
            RecordMode::MonoRight => (r, r),
            RecordMode::MonoMix => (m, m),
        }
    }

    /// Incrementally compute min/max waveform peaks (512 frames per bucket)
    /// for the live recording strip without blocking the audio callback.
    pub fn recording_peaks(&mut self) -> (&[(f32, f32)], usize) {
        const BUCKET: usize = 512;
        let ch = self.record_channels.max(1);
        let mode = self.record_mode;
        let buffer = self.record_buffer.lock().unwrap();
        let total_frames = buffer.len() / ch;
        let start_bucket = self.record_peaks_frames / BUCKET;
        let complete_buckets = total_frames / BUCKET;
        if self.record_peaks.len() > start_bucket {
            self.record_peaks.truncate(start_bucket);
        }
        for b in start_bucket..complete_buckets {
            let f0 = b * BUCKET;
            let f1 = (f0 + BUCKET).min(total_frames);
            let mut min_v = 0.0f32;
            let mut max_v = 0.0f32;
            for f in f0..f1 {
                let base = f * ch;
                let s = match mode {
                    RecordMode::MonoRight if ch > 1 => buffer[base + 1],
                    RecordMode::MonoMix if ch > 1 => (buffer[base] + buffer[base + 1]) * 0.5,
                    _ => buffer[base],
                };
                if s < min_v {
                    min_v = s;
                }
                if s > max_v {
                    max_v = s;
                }
            }
            self.record_peaks.push((min_v, max_v));
        }
        self.record_peaks_frames = complete_buckets * BUCKET;
        (&self.record_peaks, BUCKET)
    }

    /// Stop recording and return the captured audio as a track.
    pub fn stop_recording(&mut self, name: String) -> Result<Track, String> {
        if let Some(stream) = self.record_stream.take() {
            let _ = stream.pause();
            drop(stream);
        } else {
            return Err("Not recording".to_string());
        }
        self.record_peaks.clear();
        self.record_peaks_frames = 0;
        let interleaved = std::mem::take(&mut *self.record_buffer.lock().unwrap());
        let channels = self.record_channels.max(1);
        let frames = interleaved.len() / channels;
        if frames == 0 {
            return Err("Recording captured no samples".to_string());
        }
        let deinterleaved = match self.record_mode {
            RecordMode::Stereo => {
                let mut out = vec![Vec::with_capacity(frames); channels];
                for frame in interleaved.chunks_exact(channels) {
                    for (ch, s) in frame.iter().enumerate() {
                        out[ch].push(*s);
                    }
                }
                out
            }
            RecordMode::MonoLeft => {
                let mut mono = Vec::with_capacity(frames);
                for frame in interleaved.chunks_exact(channels) {
                    mono.push(frame[0]);
                }
                vec![mono]
            }
            RecordMode::MonoRight => {
                let idx = if channels > 1 { 1 } else { 0 };
                let mut mono = Vec::with_capacity(frames);
                for frame in interleaved.chunks_exact(channels) {
                    mono.push(frame[idx]);
                }
                vec![mono]
            }
            RecordMode::MonoMix => {
                let inv = 1.0 / channels as f32;
                let mut mono = Vec::with_capacity(frames);
                for frame in interleaved.chunks_exact(channels) {
                    mono.push(frame.iter().sum::<f32>() * inv);
                }
                vec![mono]
            }
        };
        Ok(Track::new(0, name, deinterleaved, self.record_sample_rate))
    }
}
