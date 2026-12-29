# Changelog

## OpenWave 1.0.0 — 2026-12-29

OpenWave is maintained by **ZaydelJmz** (`https://github.com/ZaydelJmz/OpenWave`) as an enhanced, stability-focused fork based on `AunuCore/ruAudacity` v1.0.0 (`GPL-3.0-or-later`).

### Added
- **Branding & Cross-Platform Release Pipeline**: Rebranded UI, macOS bundle (`OpenWave.app`, `org.openwave.editor`), Windows executable metadata (`openwave.exe`), and GitHub Actions workflow publishing **macOS Universal (`arm64` + `x86_64`) DMG/ZIP**, **Windows `x86_64` ZIP**, **Linux `x86_64` tar.gz**, source archive, and `SHA256SUMS.txt`.
- **Live Overdub Recording**: Wired `Transport > Overdub` so recording additional tracks plays existing tracks simultaneously in real time.
- **Overdub Latency Compensation**: Configurable `-500..=500 ms` compensation in `Preferences > Recording` (persisted across sessions).
- **Live Input Monitor (`Mon`)**: Lock-free pre-recording input level meter button next to the toolbar meters.
- **Real-Time Track Mix & Visual Waveform Preview**: Live per-track playback engine updating Gain (`-`/`+`), Pan (`L`/`R`), Mute, and Solo without restarting playback, with real-time waveform scaling and clipping highlight (`> ±1.0`).
- **Offline AI Noise Reduction (RNNoise) & Quick Fix**: Integrated `nnnoiseless` (pure Rust, 100% offline, auto-resampling to/from 48 kHz) and 6 one-click cleanup presets with safe gated-LUFS normalization and maximum boost caps.
- **Effect Preview (`Preview (5 s)`)**: Non-destructive preview inside effect dialogs before clicking `Apply`.
- **Safety Dialogs & Drag-and-Drop**: Unsaved-changes confirmation (`Save` / `Don't Save` / `Cancel`) on window close, `Exit`, `New`, `Open Project`, and `Load Demo`; overwrite confirmation on save/export; drag-and-drop file import.
- **Undo/Redo & Direct Clip Editing**: Undo snapshots for `Mute`, `Solo`, `Gain`, `Pan`, and clip moves; drag clips directly by their top title bar without `Alt`; `Cmd/Ctrl+J` Join Clips shortcut.
- **Dark Mode Default**: Polished dark theme enabled by default.
- **Classic Audacity Transport & Selection**: `Space` plays/stops returning to the click marker, `P` pauses/resumes in place, `Shift+Space` toggles loop play, live drag selection cursor and duration badge, `Backspace`/`Delete` ripple delete, `Cmd/Ctrl+L` silence.

### Fixed
- **macOS Hang & CoreAudio Stability**: Disabled `accesskit` on macOS (`eframe` 0.29 / `accesskit_macos` 0.17 main-thread hang), replaced `truncated_label` infinite loop with binary search, implemented fast CoreAudio device enumeration with proper `CFStringRef` release and real device selection.
- **First Recording Start**: First track in an empty project always starts recording at `00:00.000`.
- **Multi-Track Editing & Trimming**: `Trim` preserves `offset_frames` instead of resetting tracks to `0`; `Delete`/`Trim` keep `clips` synchronized; non-overlapping selections report clear messages instead of failing silently or modifying the whole track.
- **Free Selection & Sample-Level Zoom**: Disabled coarse beat-grid snapping by default and bypassed it automatically at high zoom (`>= 250 px/s`); raised max zoom to `44100 px/s` with direct sample rendering and millisecond ruler ticks.
- **Effects Fixes**: Fixed dead `AI Noise Reduction (RNNoise)` dialog guard; prevented `Quick Fix` from boosting quiet noise floors by `+20..+42 dB`; tightened notch filter `Q` (`8` → `30`) to preserve voice; restricted `Repair` to short selections (`<= 0.5 s`); fixed `Fade In`/`Fade Out` exact endpoints (`0.0 ↔ 1.0`); stopped stale playback before applying destructive effects.
- **Export Parity**: Applied per-track realtime effects, gain, pan, and automation envelopes in `Export Track` and `Export Multiple`.
- **Disabled Update Checks**: Removed network update checks from GUI and CLI for an isolated offline fork.
- **macOS Packaging**: Ad-hoc signing and verification in a clean temp directory to avoid FileProvider extended attribute errors, plus `.vst` bundle binary loading support.

---

## Upstream ruAudacity 1.0.0

Original independent Rust reimplementation by AunuCore (`GPL-3.0-or-later`).
