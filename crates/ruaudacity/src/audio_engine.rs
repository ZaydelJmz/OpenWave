use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ruaudacity_core::Track;

#[derive(Default)]
struct PlayState {
    /// Interleaved stereo at `sample_rate`.
    buffer: Vec<f32>,
    sample_rate: u32,
    pos_frames: f64,
    playing: bool,
    paused: bool,
    loop_range: Option<(usize, usize)>,
    finished: bool,
    level_l: f32,
    level_r: f32,
    speed: f64,
}

pub struct AudioEngine {
    play: Arc<Mutex<PlayState>>,
    stream: Option<cpal::Stream>,
    record_stream: Option<cpal::Stream>,
    record_buffer: Arc<Mutex<Vec<f32>>>,
    record_channels: usize,
    record_sample_rate: u32,
    pub output_name: String,
    pub input_name: String,
}

impl Default for AudioEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioEngine {
    pub fn new() -> Self {
        let host = cpal::default_host();
        let output_name = host
            .default_output_device()
            .and_then(|d| d.name().ok())
            .unwrap_or_else(|| "No output device".to_string());
        let input_name = host
            .default_input_device()
            .and_then(|d| d.name().ok())
            .unwrap_or_else(|| "No input device".to_string());
        Self {
            play: Arc::new(Mutex::new(PlayState::default())),
            stream: None,
            record_stream: None,
            record_buffer: Arc::new(Mutex::new(Vec::new())),
            record_channels: 1,
            record_sample_rate: 44_100,
            output_name,
            input_name,
        }
    }

    pub fn device_info(&self) -> String {
        let host = cpal::default_host();
        let mut lines = vec![format!("Audio host: {}", host.id().name())];
        lines.push(format!("Default output: {}", self.output_name));
        lines.push(format!("Default input: {}", self.input_name));
        lines.push("Output devices:".to_string());
        if let Ok(devices) = host.output_devices() {
            for d in devices {
                lines.push(format!("  {}", d.name().unwrap_or_default()));
            }
        }
        lines.push("Input devices:".to_string());
        if let Ok(devices) = host.input_devices() {
            for d in devices {
                lines.push(format!("  {}", d.name().unwrap_or_default()));
            }
        }
        lines.join("\n")
    }

    /// Play-at-speed: `speed` multiplies the frame step, so pitch and
    /// tempo change together like Audacity's play-at-speed slider.
    pub fn play_with_speed(
        &mut self,
        buffer: Vec<f32>,
        sample_rate: u32,
        start_frame: usize,
        loop_range: Option<(usize, usize)>,
        speed: f64,
    ) -> Result<(), String> {
        self.stop_stream();
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "No audio output device found".to_string())?;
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
            state.sample_rate = sample_rate;
            state.pos_frames = start_frame as f64;
            state.playing = true;
            state.paused = false;
            state.loop_range = loop_range;
            state.finished = false;
            state.speed = speed.clamp(0.1, 4.0);
        }
        let play = Arc::clone(&self.play);
        let stream = device
            .build_output_stream(
                &config.into(),
                move |data: &mut [f32], _| {
                    let mut state = play.lock().unwrap();
                    let total_frames = state.buffer.len() / 2;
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
                        let sample = |ch: usize| -> f32 {
                            let a = state.buffer.get(idx * 2 + ch).copied().unwrap_or(0.0);
                            let b = state.buffer.get((idx + 1) * 2 + ch).copied().unwrap_or(0.0);
                            a + (b - a) * frac
                        };
                        let l = sample(0);
                        let r = sample(1);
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
        self.play.lock().unwrap().pos_frames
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

    pub fn start_recording(&mut self) -> Result<(), String> {
        if self.record_stream.is_some() {
            return Err("Already recording".to_string());
        }
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| "No audio input device found".to_string())?;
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
        self.record_buffer.lock().unwrap().clear();
        let buffer = Arc::clone(&self.record_buffer);
        let stream = device
            .build_input_stream(
                &config.into(),
                move |data: &[f32], _| {
                    buffer.lock().unwrap().extend_from_slice(data);
                },
                |err| eprintln!("ruAudacity recording error: {err}"),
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

    pub fn recording_level(&self) -> f32 {
        let buffer = self.record_buffer.lock().unwrap();
        let tail = &buffer[buffer.len().saturating_sub(4096)..];
        tail.iter().fold(0.0f32, |m, s| m.max(s.abs()))
    }

    /// Stop recording and return the captured audio as a track.
    pub fn stop_recording(&mut self, name: String) -> Result<Track, String> {
        if let Some(stream) = self.record_stream.take() {
            let _ = stream.pause();
        } else {
            return Err("Not recording".to_string());
        }
        let interleaved = std::mem::take(&mut *self.record_buffer.lock().unwrap());
        let channels = self.record_channels.max(1);
        let frames = interleaved.len() / channels;
        if frames == 0 {
            return Err("Recording captured no samples".to_string());
        }
        let mut deinterleaved = vec![Vec::with_capacity(frames); channels];
        for frame in interleaved.chunks_exact(channels) {
            for (ch, s) in frame.iter().enumerate() {
                deinterleaved[ch].push(*s);
            }
        }
        Ok(Track::new(0, name, deinterleaved, self.record_sample_rate))
    }
}
