<p align="center"><img src="assets/logo.png" width="160" alt="ruAudacity logo"></p>

# ruAudacity

Versi 1.0.0, oleh AunuCore.

ruAudacity adalah implementasi ulang independen workflow Audacity dalam
Rust: rekaman dan editing multitrack, timeline waveform, editing seleksi,
generate, efek proses, analyze, dan file proyek, dalam satu binary desktop
native. Fitur dan antarmukanya diaudit terhadap proyek open-source
Audacity versi 4.1.0 dalam pengembangan, commit
fe3b398a2bce240b02d5a8fc5d0090852f99d1a5, pada 2026-12-23. Matriks audit
per modul ada di docs/PARITY.md.

ruAudacity tidak berisi kode, ikon, atau artwork Audacity. Proyek ini
tidak berafiliasi dengan Audacity atau Muse Group. Audacity adalah merek
dagang Muse Group.

## Fitur

- Layout gaya Audacity: menu File, Edit, Select, View, Transport, Tracks,
  Generate, Effect, Analyze, Tools, Help, toolbar transport, meter level,
  ruler waktu, panel kontrol track, selection toolbar, status bar.
- Import WAV, MP3, FLAC, OGG Vorbis, AIFF, M4A, MIDI, dan proyek
  Audacity .aup3/.aup4. Export WAV, MP3, FLAC, OGG, AIFF, dan MIDI
  dengan metadata dan recent files.
- Timeline multitrack dengan waveform, spectrogram dengan seleksi
  frekuensi, piano-roll MIDI, time track, zoom, scroll, seleksi, snap
  guides, playhead, loop, dan label.
- Playback dan recording lewat device audio default.
- Editing: cut, copy, paste, delete, trim, silence, split, duplicate,
  mix and render, multi-clip, envelope gain/pan, realtime effect stack,
  history panel, autosave, undo dan redo.
- Generate: Chirp, DTMF Tones, Noise, Pluck, Rhythm Track, Silence,
  Tone, dan plug-in Nyquist.
- Efek: inventaris lengkap Audacity, termasuk Noise Reduction dengan
  Get Noise Profile, Graphic EQ, Filter Curve EQ yang bisa digambar,
  Repair, Crossfade, Delay, Legacy dan Multiband Compressor, Lookahead
  Limiter, Spectral Delete/Filter, dan Loudness Normalization LUFS.
- Analyze: Beat Finder, Contrast, Find Clipping, Plot Spectrum,
  Regular Interval Labels, Sample Data Export, Silence Finder, Sound
  Finder.
- Macros, script runner, interpreter Nyquist subset, deteksi plug-in
  CLAP/VST3/LV2, preferences dengan tema dan shortcut, update check.
- File proyek .ruaudacity dan demo project bawaan.
- CLI dalam binary yang sama: info, convert, demo, script, nyquist,
  plugins, update-check, version.

Perbandingan ukuran terukur melawan Audacity ada di docs/BENCHMARKS.md
(Bahasa Inggris). Issue dan pull request sangat diterima, lihat
CONTRIBUTING.md.

## Build dan jalan

    cargo build --release
    ./target/release/ruaudacity --demo

## Lisensi

GPL-3.0-or-later. Lihat LICENSE.
