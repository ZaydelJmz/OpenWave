//! Standard MIDI File support: parse format 0/1 files (PPQ division,
//! note on/off, tempo and track-name meta events) into [`NoteTrack`]s,
//! write them back to `.mid`, and render notes to audio with a simple
//! sine-plus-harmonics synth.
//!
//! Limitations: SMPTE time division is rejected; pitch bend, controllers
//! and program changes are skipped on parse and not written back. Tempo
//! changes are preserved as a tick-based tempo map on each track.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// One MIDI note with absolute timing in seconds.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Note {
    pub start_sec: f64,
    pub dur_sec: f64,
    /// MIDI pitch 0..=127 (69 = A4 = 440 Hz).
    pub pitch: u8,
    /// Velocity 1..=127.
    pub velocity: u8,
    /// Channel 0..=15.
    pub channel: u8,
}

impl Note {
    pub fn end_sec(&self) -> f64 {
        self.start_sec + self.dur_sec
    }

    pub fn frequency_hz(&self) -> f64 {
        note_frequency_hz(self.pitch)
    }
}

/// Equal-temperament frequency for a MIDI pitch.
pub fn note_frequency_hz(pitch: u8) -> f64 {
    440.0 * 2f64.powf((pitch as f64 - 69.0) / 12.0)
}

/// A track of notes plus the timing data needed to write it back.
/// `tempo_map` holds `(tick, microseconds_per_quarter_note)` points.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NoteTrack {
    pub name: String,
    pub notes: Vec<Note>,
    /// Pulses (ticks) per quarter note.
    pub ppq: u16,
    pub tempo_map: Vec<(u64, u32)>,
}

impl Default for NoteTrack {
    fn default() -> Self {
        Self::new("")
    }
}

impl NoteTrack {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            notes: Vec::new(),
            ppq: 480,
            tempo_map: vec![(0, 500_000)], // 120 BPM
        }
    }

    pub fn duration_sec(&self) -> f64 {
        self.notes.iter().map(|n| n.end_sec()).fold(0.0, f64::max)
    }

    pub fn add_note(&mut self, note: Note) {
        self.notes.push(note);
        self.notes.sort_by(|a, b| {
            a.start_sec
                .partial_cmp(&b.start_sec)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }
}

// ---------------------------------------------------------------------------
// Tick <-> second conversion under a tempo map
// ---------------------------------------------------------------------------

fn tick_to_sec(tick: u64, ppq: u16, tempo_map: &[(u64, u32)]) -> f64 {
    let ppq = ppq.max(1) as f64;
    let mut sec = 0.0;
    let mut prev_tick = 0u64;
    let mut prev_us = tempo_map.first().map(|p| p.1).unwrap_or(500_000) as f64;
    for &(t, us) in tempo_map {
        if t == 0 {
            prev_us = us as f64;
            continue;
        }
        if t >= tick {
            break;
        }
        sec += (t - prev_tick) as f64 * prev_us / ppq / 1e6;
        prev_tick = t;
        prev_us = us as f64;
    }
    sec + (tick - prev_tick) as f64 * prev_us / ppq / 1e6
}

fn sec_to_tick(sec: f64, ppq: u16, tempo_map: &[(u64, u32)]) -> u64 {
    if sec <= 0.0 {
        return 0;
    }
    let ppq = ppq.max(1) as f64;
    let mut remaining = sec;
    let mut prev_tick = 0u64;
    let mut prev_us = tempo_map.first().map(|p| p.1).unwrap_or(500_000) as f64;
    for &(t, us) in tempo_map {
        if t == 0 {
            prev_us = us as f64;
            continue;
        }
        let segment_sec = (t - prev_tick) as f64 * prev_us / ppq / 1e6;
        if remaining <= segment_sec {
            return prev_tick + (remaining * ppq * 1e6 / prev_us).round() as u64;
        }
        remaining -= segment_sec;
        prev_tick = t;
        prev_us = us as f64;
    }
    prev_tick + (remaining * ppq * 1e6 / prev_us).round() as u64
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn byte(&mut self) -> Result<u8, String> {
        let b = *self
            .data
            .get(self.pos)
            .ok_or_else(|| "unexpected end of MIDI data".to_string())?;
        self.pos += 1;
        Ok(b)
    }

    fn peek(&self) -> Result<u8, String> {
        self.data
            .get(self.pos)
            .copied()
            .ok_or_else(|| "unexpected end of MIDI data".to_string())
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.remaining() < n {
            return Err("unexpected end of MIDI data".to_string());
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn u16(&mut self) -> Result<u16, String> {
        let b = self.bytes(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Result<u32, String> {
        let b = self.bytes(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn vlq(&mut self) -> Result<u64, String> {
        let mut value: u64 = 0;
        loop {
            let b = self.byte()?;
            value = (value << 7) | (b & 0x7F) as u64;
            if b & 0x80 == 0 {
                return Ok(value);
            }
            if value > (1 << 56) {
                return Err("variable-length quantity too large".to_string());
            }
        }
    }

    fn skip(&mut self, n: usize) -> Result<(), String> {
        self.bytes(n)?;
        Ok(())
    }
}

struct RawTrack {
    name: String,
    /// (start_tick, end_tick, pitch, velocity, channel)
    notes: Vec<(u64, u64, u8, u8, u8)>,
}

fn parse_track(data: &[u8], tempo_events: &mut Vec<(u64, u32)>) -> Result<RawTrack, String> {
    let mut r = Reader { data, pos: 0 };
    let mut tick: u64 = 0;
    let mut running_status: Option<u8> = None;
    let mut name = String::new();
    let mut notes = Vec::new();
    // Open notes keyed by (channel, pitch), FIFO for repeated pitches.
    let mut open: HashMap<(u8, u8), Vec<(u64, u8)>> = HashMap::new();

    while r.remaining() > 0 {
        tick += r.vlq()?;
        let mut status = r.peek()?;
        if status & 0x80 != 0 {
            r.byte()?;
            if status < 0xF0 {
                running_status = Some(status);
            }
        } else {
            status = running_status.ok_or("MIDI running status without prior status byte")?;
        }
        match status {
            0xFF => {
                // Meta event.
                let meta_type = r.byte()?;
                let len = r.vlq()? as usize;
                let payload = r.bytes(len)?;
                match meta_type {
                    0x51 if len == 3 => {
                        let us = ((payload[0] as u32) << 16)
                            | ((payload[1] as u32) << 8)
                            | payload[2] as u32;
                        if us > 0 {
                            tempo_events.push((tick, us));
                        }
                    }
                    0x03 => {
                        name = String::from_utf8_lossy(payload).into_owned();
                    }
                    0x2F => break, // end of track
                    _ => {}
                }
                running_status = None;
            }
            0xF0 | 0xF7 => {
                // SysEx: length-prefixed payload.
                let len = r.vlq()? as usize;
                r.skip(len)?;
                running_status = None;
            }
            0x80..=0xEF => {
                let kind = status & 0xF0;
                let channel = status & 0x0F;
                let data_len = if kind == 0xC0 || kind == 0xD0 { 1 } else { 2 };
                let d = r.bytes(data_len)?;
                if data_len == 2 {
                    let (pitch, velocity) = (d[0] & 0x7F, d[1] & 0x7F);
                    match kind {
                        0x90 if velocity > 0 => {
                            open.entry((channel, pitch))
                                .or_default()
                                .push((tick, velocity));
                        }
                        0x90 | 0x80 => {
                            if let Some(queue) = open.get_mut(&(channel, pitch)) {
                                if !queue.is_empty() {
                                    let (start, vel) = queue.remove(0);
                                    notes.push((start, tick.max(start), pitch, vel, channel));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => return Err(format!("unsupported MIDI status byte 0x{status:02X}")),
        }
    }
    // Close any notes left open at the final tick.
    for ((channel, pitch), queue) in open {
        for (start, vel) in queue {
            notes.push((start, tick.max(start), pitch, vel, channel));
        }
    }
    notes.sort_by_key(|n| (n.0, n.3, n.2));
    Ok(RawTrack { name, notes })
}

/// Parse a Standard MIDI File (format 0 or 1, PPQ division) into one
/// [`NoteTrack`] per track chunk that has notes or a name. Tempo events
/// from all tracks form the shared tempo map used for note timing.
pub fn parse_midi(data: &[u8]) -> Result<Vec<NoteTrack>, String> {
    let mut r = Reader { data, pos: 0 };
    if r.bytes(4)? != b"MThd" {
        return Err("not a MIDI file (missing MThd header)".to_string());
    }
    let header_len = r.u32()? as usize;
    if header_len < 6 {
        return Err("MIDI header too short".to_string());
    }
    let format = r.u16()?;
    let track_count = r.u16()?;
    let division = r.u16()?;
    if header_len > 6 {
        r.skip(header_len - 6)?;
    }
    if format > 1 {
        return Err(format!("unsupported MIDI format {format} (only 0 and 1)"));
    }
    if division & 0x8000 != 0 {
        return Err("SMPTE time division is not supported".to_string());
    }
    let ppq = division.max(1);

    let mut tempo_events: Vec<(u64, u32)> = Vec::new();
    let mut raw_tracks = Vec::new();
    for _ in 0..track_count {
        if r.remaining() < 8 {
            break;
        }
        let chunk_type = r.bytes(4)?.to_vec();
        let chunk_len = r.u32()? as usize;
        let chunk = r.bytes(chunk_len)?;
        if &chunk_type == b"MTrk" {
            raw_tracks.push(parse_track(chunk, &mut tempo_events)?);
        }
        // Unknown chunks are skipped.
    }

    tempo_events.sort_by_key(|e| e.0);
    tempo_events.dedup_by(|a, b| {
        if a.0 == b.0 {
            b.1 = a.1; // later event at same tick wins
            true
        } else {
            false
        }
    });
    if tempo_events.first().map(|e| e.0) != Some(0) {
        tempo_events.insert(0, (0, 500_000));
    }

    let mut tracks = Vec::new();
    for raw in raw_tracks {
        if raw.notes.is_empty() && raw.name.is_empty() {
            continue;
        }
        let notes = raw
            .notes
            .iter()
            .map(|&(start, end, pitch, velocity, channel)| {
                let start_sec = tick_to_sec(start, ppq, &tempo_events);
                let end_sec = tick_to_sec(end, ppq, &tempo_events);
                Note {
                    start_sec,
                    dur_sec: (end_sec - start_sec).max(0.0),
                    pitch,
                    velocity,
                    channel,
                }
            })
            .collect();
        tracks.push(NoteTrack {
            name: raw.name,
            notes,
            ppq,
            tempo_map: tempo_events.clone(),
        });
    }
    Ok(tracks)
}

pub fn parse_midi_file(path: &Path) -> Result<Vec<NoteTrack>, String> {
    let data = std::fs::read(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    parse_midi(&data)
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

fn write_vlq(out: &mut Vec<u8>, mut value: u64) {
    let mut buf = [0u8; 10];
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = (value & 0x7F) as u8;
        value >>= 7;
        if value == 0 {
            break;
        }
    }
    let end = buf.len() - 1;
    for b in &mut buf[i..end] {
        *b |= 0x80;
    }
    out.extend_from_slice(&buf[i..]);
}

fn write_chunk(out: &mut Vec<u8>, kind: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(kind);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
}

/// Serialize tracks to a format-1 Standard MIDI File: a conductor track
/// carrying the tempo map (from the first track), then one track per
/// [`NoteTrack`]. All tracks share the first track's PPQ/tempo map.
pub fn write_midi(tracks: &[NoteTrack]) -> Vec<u8> {
    let ppq = tracks.first().map(|t| t.ppq).unwrap_or(480).max(1);
    let tempo_map: Vec<(u64, u32)> = tracks
        .first()
        .map(|t| t.tempo_map.clone())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| vec![(0, 500_000)]);

    let mut out = Vec::new();
    let mut header = Vec::new();
    header.extend_from_slice(&1u16.to_be_bytes()); // format 1
    header.extend_from_slice(&((tracks.len() + 1) as u16).to_be_bytes());
    header.extend_from_slice(&ppq.to_be_bytes());
    write_chunk(&mut out, b"MThd", &header);

    // Conductor track: tempo meta events + end of track.
    let mut conductor = Vec::new();
    let mut prev_tick = 0u64;
    let mut sorted_tempo = tempo_map.clone();
    sorted_tempo.sort_by_key(|e| e.0);
    for &(tick, us) in &sorted_tempo {
        write_vlq(&mut conductor, tick.saturating_sub(prev_tick));
        prev_tick = tick;
        conductor.extend_from_slice(&[0xFF, 0x51, 0x03]);
        conductor.extend_from_slice(&us.to_be_bytes()[1..]);
    }
    write_vlq(&mut conductor, 0);
    conductor.extend_from_slice(&[0xFF, 0x2F, 0x00]);
    write_chunk(&mut out, b"MTrk", &conductor);

    for track in tracks {
        // (tick, is_note_on, pitch, velocity, channel)
        let mut events: Vec<(u64, bool, u8, u8, u8)> = Vec::new();
        for note in &track.notes {
            let start = sec_to_tick(note.start_sec, ppq, &tempo_map);
            let end = sec_to_tick(note.end_sec(), ppq, &tempo_map).max(start + 1);
            let pitch = note.pitch.min(127);
            let velocity = note.velocity.clamp(1, 127);
            let channel = note.channel.min(15);
            events.push((start, true, pitch, velocity, channel));
            events.push((end, false, pitch, 64, channel));
        }
        // Note-offs before note-ons at the same tick.
        events.sort_by_key(|e| (e.0, e.1, e.4, e.2));

        let mut payload = Vec::new();
        if !track.name.is_empty() {
            write_vlq(&mut payload, 0);
            payload.extend_from_slice(&[0xFF, 0x03]);
            write_vlq(&mut payload, track.name.len() as u64);
            payload.extend_from_slice(track.name.as_bytes());
        }
        let mut prev_tick = 0u64;
        for (tick, is_on, pitch, velocity, channel) in events {
            write_vlq(&mut payload, tick.saturating_sub(prev_tick));
            prev_tick = tick;
            payload.push(if is_on {
                0x90 | channel
            } else {
                0x80 | channel
            });
            payload.push(pitch);
            payload.push(velocity);
        }
        write_vlq(&mut payload, 0);
        payload.extend_from_slice(&[0xFF, 0x2F, 0x00]);
        write_chunk(&mut out, b"MTrk", &payload);
    }
    out
}

pub fn write_midi_file(path: &Path, tracks: &[NoteTrack]) -> Result<(), String> {
    std::fs::write(path, write_midi(tracks))
        .map_err(|e| format!("Cannot write {}: {e}", path.display()))
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// Render notes to stereo deinterleaved channels with a simple synth:
/// sine fundamental + 2nd/3rd harmonics under an attack/decay/sustain/
/// release envelope, scaled by velocity. Buffer length covers the last
/// note end plus a short release tail.
pub fn render_notes(track: &NoteTrack, sample_rate: u32) -> Vec<Vec<f32>> {
    let sr = sample_rate.max(1);
    let tail_sec = 0.05;
    let frames = ((track.duration_sec() + tail_sec) * sr as f64).ceil() as usize;
    let mut mono = vec![0.0f32; frames];
    let attack = (0.005 * sr as f64) as usize;
    let decay = (0.08 * sr as f64) as usize;
    let release = (tail_sec * sr as f64) as usize;

    for note in &track.notes {
        let freq = note_frequency_hz(note.pitch);
        let amp = 0.25 * (note.velocity.clamp(1, 127) as f32 / 127.0);
        let start = (note.start_sec.max(0.0) * sr as f64).round() as usize;
        let note_frames = (note.dur_sec.max(0.0) * sr as f64).round() as usize;
        let total = note_frames + release;
        for i in 0..total {
            let idx = start + i;
            if idx >= frames {
                break;
            }
            let env = if i < attack {
                i as f32 / attack.max(1) as f32
            } else if i < attack + decay {
                let t = (i - attack) as f32 / decay.max(1) as f32;
                1.0 - 0.3 * t
            } else if i < note_frames {
                0.7
            } else {
                let t = (i - note_frames) as f32 / release.max(1) as f32;
                0.7 * (1.0 - t).max(0.0)
            };
            let phase = 2.0 * std::f64::consts::PI * freq * i as f64 / sr as f64;
            let sample = phase.sin() + 0.5 * (2.0 * phase).sin() + 0.25 * (3.0 * phase).sin();
            mono[idx] += amp * env * (sample / 1.75) as f32;
        }
    }
    vec![mono.clone(), mono]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_track() -> NoteTrack {
        let mut t = NoteTrack::new("Lead");
        t.notes = vec![
            Note {
                start_sec: 0.0,
                dur_sec: 0.5,
                pitch: 69,
                velocity: 100,
                channel: 0,
            },
            Note {
                start_sec: 0.5,
                dur_sec: 0.5,
                pitch: 72,
                velocity: 90,
                channel: 0,
            },
            Note {
                start_sec: 0.5,
                dur_sec: 1.0,
                pitch: 64,
                velocity: 80,
                channel: 1,
            },
        ];
        t
    }

    #[test]
    fn write_parse_round_trip() {
        let bytes = write_midi(&[sample_track()]);
        assert_eq!(&bytes[0..4], b"MThd");
        let tracks = parse_midi(&bytes).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].name, "Lead");
        assert_eq!(tracks[0].ppq, 480);
        assert_eq!(tracks[0].notes.len(), 3);
        let n = tracks[0].notes[0];
        assert_eq!(n.pitch, 69);
        assert_eq!(n.velocity, 100);
        assert!(n.start_sec.abs() < 1e-6);
        assert!((n.dur_sec - 0.5).abs() < 0.01);
        assert!((tracks[0].duration_sec() - 1.5).abs() < 0.01);
    }

    #[test]
    fn parse_constructed_format0_with_tempo_change() {
        // Hand-built format-0 file, PPQ 480: tempo 500000us (120bpm),
        // note 60 on at tick 0, off at 480 (=0.5s); tempo halves speed
        // (1000000us) at tick 480; note 62 on at 480, off at 960 (=1.5s).
        let mut track: Vec<u8> = Vec::new();
        track.extend_from_slice(&[0x00, 0xFF, 0x51, 0x03, 0x07, 0xA1, 0x20]); // 500000
        track.extend_from_slice(&[0x00, 0x90, 60, 100]); // note on
        track.extend_from_slice(&[0x83, 0x60, 0x80, 60, 64]); // +480 ticks, note off
        track.extend_from_slice(&[0x00, 0xFF, 0x51, 0x03, 0x0F, 0x42, 0x40]); // 1000000
        track.extend_from_slice(&[0x00, 0x90, 62, 0x00]); // vel-0 placeholder replaced below
        track.truncate(track.len() - 4);
        track.extend_from_slice(&[0x00, 0x90, 62, 90]); // note on (running-status next)
        track.extend_from_slice(&[0x83, 0x60, 62, 0]); // +480, running status vel 0 = off
        track.extend_from_slice(&[0x00, 0xFF, 0x2F, 0x00]);

        let mut data: Vec<u8> = Vec::new();
        data.extend_from_slice(b"MThd");
        data.extend_from_slice(&6u32.to_be_bytes());
        data.extend_from_slice(&0u16.to_be_bytes()); // format 0
        data.extend_from_slice(&1u16.to_be_bytes()); // 1 track
        data.extend_from_slice(&480u16.to_be_bytes());
        data.extend_from_slice(b"MTrk");
        data.extend_from_slice(&(track.len() as u32).to_be_bytes());
        data.extend_from_slice(&track);

        let tracks = parse_midi(&data).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].notes.len(), 2);
        assert!((tracks[0].notes[0].dur_sec - 0.5).abs() < 1e-6);
        assert!((tracks[0].notes[1].start_sec - 0.5).abs() < 1e-6);
        assert!((tracks[0].notes[1].dur_sec - 1.0).abs() < 1e-6);
        assert_eq!(tracks[0].tempo_map.len(), 2);

        // Writing back preserves timing through the tempo map.
        let again = parse_midi(&write_midi(&tracks)).unwrap();
        assert!((again[0].notes[1].dur_sec - 1.0).abs() < 0.01);
        assert!((again[0].duration_sec() - 1.5).abs() < 0.01);
    }

    #[test]
    fn parse_rejects_garbage() {
        assert!(parse_midi(b"not midi at all").is_err());
        assert!(parse_midi(&[]).is_err());
    }

    #[test]
    fn render_notes_produces_audio() {
        let track = sample_track();
        let channels = render_notes(&track, 44_100);
        assert_eq!(channels.len(), 2);
        assert_eq!(channels[0], channels[1]);
        let expected = ((1.5f64 + 0.05) * 44_100.0).ceil() as usize;
        assert_eq!(channels[0].len(), expected);
        let peak = channels[0].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.05 && peak < 1.0, "peak {peak}");
        assert!((note_frequency_hz(69) - 440.0).abs() < 1e-9);
        assert!((note_frequency_hz(81) - 880.0).abs() < 1e-9);
    }
}
