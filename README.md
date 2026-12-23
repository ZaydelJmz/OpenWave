# ruAudacity

Version 1.0.0, by AunuCore.

ruAudacity is an independent Rust reimplementation of the Audacity workflow:
multitrack recording and editing, waveform timeline, selection editing,
generate tools, process effects, analyze tools, and project files, in one
native desktop binary. Its feature set and interface were audited against
the Audacity open-source project, version 4.1.0 in development, commit
fe3b398a2bce240b02d5a8fc5d0090852f99d1a5, audited on 2026-12-23. See
docs/PARITY.md for the module by module audit matrix.

ruAudacity contains no Audacity code, icons, or artwork. It is not
affiliated with Audacity or Muse Group. Audacity is a trademark of Muse
Group.

## Features

- Audacity style layout: File, Edit, Select, View, Transport, Tracks,
  Generate, Effect, Analyze, Tools, Help menus, transport toolbar with
  Pause, Play, Stop, Skip to Start, Skip to End, Record, and Loop, level
  meters, time ruler, track control panels, selection toolbar, status bar.
- Import WAV, MP3, FLAC, and OGG Vorbis. Export mixdown or selected track
  to WAV in 16-bit, 24-bit, or 32-bit float.
- Multitrack timeline with waveform peak cache, zoom, horizontal scroll,
  click and drag selection, playhead, loop selection, markers and labels.
- Playback and recording through the default audio device, with graceful
  errors when no device exists.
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
- Native .ruaudacity project files with tracks, samples, gain, pan, mute,
  solo, markers, and project rate.
- Demo project with melody, bass, and hats, generated from synthesis.
- CLI in the same binary: info, convert, demo, version.

Some effects are basic quality by design in 1.0.0. Pitch shift and tempo
change use a simple WSOLA implementation. Loudness normalization is an RMS
based approximation, not a certified LUFS measurement. The vocoder and
Paulstretch are simple granular and band envelope implementations.

## Build

Requirements: Rust stable, and on Linux the ALSA development files for
audio device access.

    cargo build --release

The binary is target/release/ruaudacity.

## Run

    ruaudacity
    ruaudacity --demo
    ruaudacity song.mp3
    ruaudacity info song.mp3
    ruaudacity convert song.mp3 song.wav
    ruaudacity demo demo.wav
    ruaudacity --version

## Architecture

- crates/ruaudacity-core: audio model, DSP, effects, editing, generate,
  file IO, mixdown, and the project format. Fully unit tested, no GUI.
- crates/ruaudacity: egui desktop interface, cpal playback and recording,
  and the CLI.

## Roadmap

- MP3 and FLAC export, OGG export.
- VST3, CLAP, and LV2 plugin hosting, realtime effect stacks.
- Spectrogram view and spectral editing.
- Nyquist compatible scripting and macros.
- .aup3 and .aup4 project import.
- Preferences dialog, themes, and customizable shortcuts.
- Noise Reduction with noise profile, Graphic EQ, and the remaining
  Audacity built-in effects listed in docs/PARITY.md.

## License

GPL-3.0-or-later. See LICENSE.
