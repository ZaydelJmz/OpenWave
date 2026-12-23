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
- Import WAV, MP3, FLAC, dan OGG Vorbis. Export mixdown atau track
  terpilih ke WAV 16-bit, 24-bit, atau 32-bit float.
- Timeline multitrack dengan waveform, zoom, scroll, seleksi klik dan
  drag, playhead, loop, marker dan label.
- Playback dan recording lewat device audio default.
- Editing: cut, copy, paste, delete, trim, silence, split, duplicate,
  mix and render, undo dan redo.
- Generate: Chirp, DTMF Tones, Noise, Rhythm Track, Silence, Tone.
- Efek: Amplify, Auto Duck, Bass and Treble, Change Pitch, Change Speed,
  Change Tempo, Click Removal, Clip Fix, Compressor, Distortion, Echo,
  Fade In, Fade Out, Filter Curve EQ, High-Pass Filter, Invert, Limiter,
  Loudness Normalization, Low-Pass Filter, Noise Gate, Normalize, Notch
  Filter, Paulstretch, Phaser, Remove DC Offset, Repeat, Reverb, Reverse,
  Sliding Stretch, Tremolo, Truncate Silence, Vocoder, Wahwah.
- Analyze: Contrast, Find Clipping, Plot Spectrum, Regular Interval
  Labels, Silence Finder, Sound Finder.
- File proyek .ruaudacity dan demo project bawaan.
- CLI dalam binary yang sama: info, convert, demo, version.

## Build dan jalan

    cargo build --release
    ./target/release/ruaudacity --demo

## Lisensi

GPL-3.0-or-later. Lihat LICENSE.
