# Changelog

## 1.0.0, 2026-12-23

First release of ruAudacity, an independent Rust reimplementation of the
Audacity workflow by AunuCore.

- Audacity style interface: menu order File, Edit, Select, View,
  Transport, Tracks, Generate, Effect, Analyze, Tools, Help, transport
  toolbar, level meters, time ruler, track control panels with mute, solo,
  gain and pan, selection toolbar, and status bar, in a light theme.
- Import WAV, MP3, FLAC, OGG Vorbis, AIFF, M4A, MIDI, and Audacity
  .aup3/.aup4 projects. Export WAV, MP3, FLAC, OGG, AIFF, and MIDI,
  mixdown, selected track, or multiple files, with metadata tags and
  recent files.
- Multitrack timeline with waveform peak cache, spectrogram view with
  frequency selection, piano-roll note tracks, time track tempo map,
  zoom, scroll, selection, snap guides, playhead, loop, labels.
- Playback and recording through the default audio device.
- Editing: cut, copy, paste, delete, trim, silence, split, duplicate,
  mix and render, multi-clip editing, gain and pan envelopes, realtime
  effect stacks, history panel, autosave and recovery, undo and redo.
- Generate: Chirp, DTMF Tones, Noise, Pluck, Rhythm Track, Silence,
  Tone, plus Nyquist generate plug-ins.
- Effects: the full Audacity built-in inventory, including Noise
  Reduction with Get Noise Profile, Graphic EQ, drawable Filter Curve
  EQ, Repair, Studio and Adjustable Fade, Crossfade Clips and Tracks,
  Delay, Legacy and Multiband Compressor, Lookahead Limiter, Spectral
  Delete and Filter, and K-weighted LUFS Loudness Normalization.
- Analyze: Beat Finder, Contrast, Find Clipping, Plot Spectrum graph,
  Regular Interval Labels, Sample Data Export, Silence Finder, Sound
  Finder.
- Macros manager and script runner, Nyquist subset interpreter with
  .ny plug-in loading, CLAP/VST3/LV2/LADSPA/VST2 plug-in discovery,
  preferences with themes and shortcut customization, update check.
- Native .ruaudacity project format, synthesized demo project, and CLI
  commands info, convert, demo, script, nyquist, plugins,
  update-check, and version.
- Parity audit against Audacity 4.1.0 in development, commit
  fe3b398a2bce240b02d5a8fc5d0090852f99d1a5, documented in docs/PARITY.md.
