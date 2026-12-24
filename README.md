<p align="center"><img src="assets/logo.png" width="160" alt="ruAudacity logo"></p>

# ruAudacity

Version 1.0.0, by AunuCore.

ruAudacity is an independent Rust reimplementation of the Audacity workflow:
multitrack recording and editing, waveform and spectrogram timeline,
selection editing, generate tools, process effects, analyze tools, macros,
and project files, in one native desktop binary. Its feature set and
interface were audited against the Audacity open-source project, version
4.1.0 in development, commit fe3b398a2bce240b02d5a8fc5d0090852f99d1a5,
audited on 2026-12-23. See docs/PARITY.md for the module by module audit
matrix.

ruAudacity contains no Audacity code, icons, or artwork. It is not
affiliated with Audacity or Muse Group. Audacity is a trademark of Muse
Group.

![ruAudacity editor](docs/screenshot.png)

## How much lighter

The Linux download is 7.73 MB, about 9.5 times smaller than
Audacity 4.0.2's 73.73 MB Linux x86_64 AppImage. The release binary itself
is 16.56 MB.

Runtime was measured for both programs under identical conditions
(same VM, same virtual display, same 3-minute test file, fresh
configuration each run). Median startup to the main window: 0.17 s
against 1.70 s, about 10 times faster. RAM: 125 MiB idle and 192 MiB
with the test file loaded, against 373 MiB and 442 MiB, roughly 2.3
to 3.0 times less. Idle and loaded CPU measure 0.03% and 0.00% of one core
over 30 s after a repaint-loop fix (the first measurement caught
51.1% idle; the cause, fix, and before/after numbers are documented).
Every
number, the full method, and the rows that could not be compared are
in docs/BENCHMARKS.md.

## Features

- Audacity style layout: File, Edit, Select, View, Transport, Tracks,
  Generate, Effect, Analyze, Tools, Help menus, transport toolbar with
  Pause, Play, Stop, Skip to Start, Skip to End, Record, and Loop, level
  meters, time ruler with tempo beat lines, track control panels,
  selection toolbar, status bar. Light, dark, and high-contrast themes.
- Import WAV, MP3, FLAC, OGG Vorbis, AIFF, M4A (AAC and ALAC), MIDI note
  tracks, and Audacity .aup3 and .aup4 projects. Export mixdown, selected
  track, or multiple files by track and label to WAV, MP3, FLAC, OGG
  Vorbis, and AIFF, with bitrate, compression, and quality choices.
- Metadata editor for title, artist, album, track, year, genre, and
  comments, written as ID3 tags in MP3 and Vorbis comments in FLAC and
  OGG. Recent files menu, persisted.
- Multitrack timeline with waveform peak cache, per-track spectrogram
  view with frequency selection, piano-roll note tracks, time track
  tempo map, zoom, scroll, click and drag selection, snap guides to
  labels, clip edges, and zero crossings, playhead, loop selection.
- Editing: cut, copy, paste, delete, trim, silence, split, duplicate,
  mix and render, multi-clip split, trim, rename, and move, gain and
  pan automation envelopes, label editing, history panel with named
  steps and click-to-jump, autosave with recovery.
- Realtime effect stack per track with add, remove, reorder, bypass, and
  parameters, applied non-destructively in playback and export.
- Playback and recording through the default audio device, with graceful
  errors when no device exists.
- Generate: Chirp, DTMF Tones, Noise, Pluck, Rhythm Track, Silence,
  Tone, plus Nyquist generate plug-ins.
- Effects: Adjustable Fade, Amplify, Auto Duck, Bass and Treble, Change
  Pitch, Change Speed, Change Tempo, Click Removal, Clip Fix,
  Compressor, Crossfade Clips, Crossfade Tracks, Delay, Distortion,
  Echo, Fade In, Fade Out, Filter Curve EQ with a drawable curve,
  Graphic EQ with 10 bands, High-Pass Filter, Invert, Legacy
  Compressor, Limiter, Lookahead Limiter, Loudness Normalization with
  K-weighted LUFS, Low-Pass Filter, Multiband Compressor, Noise Gate,
  Noise Reduction with a Get Noise Profile workflow, Normalize, Notch
  Filter, Paulstretch, Phaser, Remove DC Offset, Repair, Repeat,
  Reverb, Reverse, Sliding Stretch, Spectral Delete, Spectral Filter,
  Studio Fade Out, Tremolo, Truncate Silence, Vocoder, Wahwah, plus
  Nyquist process plug-ins.
- Analyze: Beat Finder, Contrast with foreground and background
  selections, Find Clipping, Plot Spectrum graph window, Regular
  Interval Labels, Sample Data Export, Silence Finder, Sound Finder.
- Macros manager with bundled Fade Ends and MP3 Conversion macros,
  macro save and load, and a headless script runner.
- Nyquist subset interpreter: load .ny plug-ins from the plugins folder
  and they appear in the Generate and Effect menus by type.
- Native plug-in hosting that actually processes audio: VST3, CLAP,
  LV2, LADSPA, and VST2, scanned from standard folders, with a generic
  parameter dialog (sliders from plug-in metadata), destructive apply
  to the selection, realtime effect stack slots with bypass, latency
  compensation, tail capture, and mono/stereo adaptation. Proven with
  real LSP plug-ins in all five formats. Audio Unit (macOS) and Vamp
  are documented, not implemented. See docs/PARITY.md.
- Preferences dialog with Devices, Playback, Recording, Quality,
  Interface, Tracks, Import/Export, and Shortcuts categories, persisted
  to a config file, with shortcut customization for main actions.
- Help > Check for Updates against GitHub releases, graceful offline.
- Native .ruaudacity project files and a synthesized demo project.
- CLI in the same binary: info, convert, demo, script, nyquist,
  plugins, update-check, version.

Some effects are basic quality by design in 1.0.0. Pitch shift and tempo
change use a simple WSOLA implementation. Loudness normalization uses
K-weighted LUFS with simplified gating and a sample-peak ceiling, not a
certified true-peak meter. The vocoder and Paulstretch are simple
implementations. docs/PARITY.md lists every partial and missing piece,
including the proprietary parts that cannot be reimplemented: Audacity
cloud and audio.com, and Audio Unit plug-ins.

## Build

Requirements: Rust stable, a C compiler for the bundled MP3 encoder and
SQLite, and on Linux the ALSA development files for audio device access.

    cargo build --release

The binary is target/release/ruaudacity.

## Run

    ruaudacity
    ruaudacity --demo
    ruaudacity song.mp3
    ruaudacity info song.mp3
    ruaudacity convert song.mp3 song.flac
    ruaudacity demo demo.mp3
    ruaudacity script my-macro.txt
    ruaudacity nyquist plugin.ny out.wav
    ruaudacity plugins
    ruaudacity update-check
    ruaudacity --version

## Architecture

- crates/ruaudacity-core: audio model, DSP, spectral processing, effects,
  editing, generate, encoders, metadata, MIDI, .aup3/.aup4 import,
  macros and scripting, the Nyquist subset interpreter, and the
  project format. Unit tested, no GUI.
- crates/ruaudacity-plugin-host: native VST3/CLAP/LV2/LADSPA/VST2
  hosting with isolated unsafe FFI.
- crates/ruaudacity: egui desktop interface, cpal playback and
  recording, and the CLI.

## Contributing

Issues and pull requests are welcome. This first release deliberately
ships the full feature surface with honest partials, so bug reports with
a file that fails, and small focused fixes, are the fastest way to help.
See CONTRIBUTING.md for build and test commands and good first issues,
and docs/PARITY.md for what is partial or missing.

Good first issues:

- Extend the Nyquist subset so more Audacity .ny plug-ins run.
- Opus import and export.
- Independent overlapping clip dragging inside one track in the GUI.
- Draw tool and multi-tool.
- Label export.
- Certified true-peak loudness metering.
- Sandboxed out-of-process plug-in hosting (hosting is in-process today).
- Play at speed and scrubbing.

## Roadmap

- Out-of-process plug-in sandbox, Audio Unit hosting on macOS.
- Full Nyquist compatibility.
- Opus and FFmpeg format coverage.
- Higher quality pitch, tempo, and time stretching.
- Punch and roll recording, timer recording, workspace layouts.

## License

GPL-3.0-or-later. See LICENSE.
