# Changelog

## 1.0.0, 2026-12-23

First release of ruAudacity, an independent Rust reimplementation of the
Audacity workflow by AunuCore.

- Audacity style interface: menu order File, Edit, Select, View,
  Transport, Tracks, Generate, Effect, Analyze, Tools, Help, transport
  toolbar, level meters, time ruler, track control panels with mute, solo,
  gain and pan, selection toolbar, and status bar, in a light theme.
- Import WAV, MP3, FLAC, and OGG Vorbis. Export WAV 16-bit, 24-bit, and
  32-bit float, mixdown or selected track.
- Multitrack timeline with waveform peak cache, zoom, scroll, selection,
  playhead, loop, markers and labels.
- Playback and recording through the default audio device.
- Editing: cut, copy, paste, delete, trim, silence, split, duplicate,
  mix and render, undo and redo.
- Generate: Chirp, DTMF Tones, Noise, Rhythm Track, Silence, Tone.
- Effects: Amplify, Auto Duck, Bass and Treble, Change Pitch, Change
  Speed, Change Tempo, Click Removal, Clip Fix, Compressor, Distortion,
  Echo, Fade In, Fade Out, Filter Curve EQ, High-Pass Filter, Invert,
  Limiter, Loudness Normalization, Low-Pass Filter, Noise Gate, Normalize,
  Notch Filter, Paulstretch, Phaser, Remove DC Offset, Repeat, Reverb,
  Reverse, Sliding Stretch, Tremolo, Truncate Silence, Vocoder, Wahwah.
- Analyze: Contrast, Find Clipping, Plot Spectrum, Regular Interval
  Labels, Silence Finder, Sound Finder.
- Native .ruaudacity project format, synthesized demo project, and CLI
  commands info, convert, demo, and version.
- Parity audit against Audacity 4.1.0 in development, commit
  fe3b398a2bce240b02d5a8fc5d0090852f99d1a5, documented in docs/PARITY.md.
