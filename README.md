<p align="center">
  <img src="assets/logo-256.png" width="96" alt="OpenWave logo" />
</p>

<h1 align="center">OpenWave</h1>

<p align="center">
  <strong>Fast, lightweight, 100% offline multitrack audio editor written in Rust.</strong><br/>
  macOS (Apple Silicon &amp; Intel) · Windows (x86_64) · Linux (x86_64)
</p>

<p align="center">
  <img alt="Written in Rust" src="https://img.shields.io/badge/built%20with-Rust-dea584?logo=rust&logoColor=white" />
  <img alt="License GPL-3.0-or-later" src="https://img.shields.io/badge/license-GPL--3.0--or--later-blue.svg" />
  <img alt="Platforms" src="https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey" />
  <img alt="Offline" src="https://img.shields.io/badge/telemetry-none%20%2F%20100%25%20offline-success" />
</p>

> **Español**: **OpenWave** es un editor de audio multipista rápido, ligero y 100 % offline escrito en **Rust** (sin telemetría ni comprobaciones de red). Incluye grabación con overdub en vivo, mezcla y vista previa en tiempo real, reducción de ruido por IA (RNNoise) sin internet, modo oscuro y atajos clásicos estilo Audacity.
>
> **Credits & License**: **OpenWave** is developed and maintained by [**ZaydelJmz**](https://github.com/ZaydelJmz/OpenWave). It is an enhanced, stability-focused fork based on [ruAudacity](https://github.com/AunuCore/ruAudacity) by AunuCore, licensed under **GPL-3.0-or-later**. Full source code is included in every release (`OpenWave-<version>-source.zip`). OpenWave is not affiliated with Audacity or Muse Group.

---

## Downloads & Installation / Descargas

Every GitHub Release (`v*`) automatically publishes:

| Platform | File | Notes |
| --- | --- | --- |
| **macOS (Universal)** | `OpenWave-<ver>-macos-universal.dmg` / `.zip` | Native Apple Silicon (`arm64`) + Intel (`x86_64`) |
| **Windows (x86_64)** | `OpenWave-<ver>-windows-x86_64.zip` | Portable `openwave.exe` + Nyquist plugins + assets |
| **Linux (x86_64)** | `OpenWave-<ver>-linux-x86_64.tar.gz` | Native binary (`openwave`) + plugins + assets |
| **Source Code** | `OpenWave-<ver>-source.zip` | Complete Rust workspace source code (GPL-3.0) |
| **Checksums** | `SHA256SUMS.txt` | SHA-256 verification hashes for all artifacts |

### First launch on macOS
The macOS bundle is ad-hoc signed. If Gatekeeper displays an unverified developer warning:
- Right-click `OpenWave.app` → **Open** → **Open**, **or**
- Run in Terminal:
  ```bash
  xattr -cr /Applications/OpenWave.app
  ```

---

## Features / Funciones principales

### 1. Recording & Live Monitoring / Grabación y monitoreo
- **First recording starts at `00:00.000`** when the project is empty (classic Audacity behavior).
- **Live Overdub** (`Transport > Overdub`): records new tracks while playing existing tracks simultaneously.
- **Overdub latency compensation** (`-500..=500 ms`) in **Preferences > Recording**, saved across sessions.
- **Live Input Monitor (`Mon`)**: check real-time microphone levels next to the toolbar meters before pressing Record.
- **Mono / Stereo recording modes**: `Stereo`, `Mono Left`, `Mono Right`, `Mono Mix`, plus track-menu conversions (`Mix Stereo to Mono`, `Left/Right to Mono`, `Split Stereo to 2 Mono Tracks`, `Mono to Stereo`).
- **Fast native device enumeration** (direct CoreAudio on macOS; WASAPI/ALSA via `cpal` on Windows/Linux).

### 2. Real-Time Mixing & Visual Preview / Mezcla en vivo
- Track **Gain (`-`/`+`)**, **Pan (`L`/`R`)**, **Mute**, and **Solo** update playback audio **immediately** without restarting transport.
- Waveforms scale visually in real time with Gain and highlight samples exceeding `±1.0` in coral red.
- Double-click Gain or Pan sliders to reset to center (`0.0 dB` / `Center`).
- Complete export rendering: track realtime effects, gain, pan, and automation envelopes are applied consistently in mix and stem exports.

### 3. Precision Timeline Editing / Edición precisa
- **Free selection by default** (coarse beat-grid snapping is off by default and automatically bypassed at high zoom).
- **Sample-level zoom up to `44,100 px/s`** with direct sample rendering, smooth polylines, sample dots, and millisecond ruler ticks.
- Drag clips directly by their top title bar (no `Alt` required), or `Alt+drag` anywhere.
- Resize selection edges, `Shift+click` to extend selection, double-click to select an entire track.
- **Full Undo / Redo** including track `Mute`, `Solo`, `Gain`, `Pan`, and clip moves.

### 4. Effects, Quick Fix & Offline AI Denoising / Efectos e IA local
- **AI Noise Reduction (RNNoise)** powered by pure-Rust [`nnnoiseless`](https://crates.io/crates/nnnoiseless) (100% offline, auto-resamples to/from 48 kHz, warm-up primed).
- **One-click Quick Fix presets**:
  - `Clean Voice (AI - RNNoise)`
  - `Clean Voice (Classic DSP)`
  - `Level & Compensate Volume`
  - `Auto Noise Reduction`
  - `Remove Hum (60 Hz / Americas)` & `Remove Hum (50 Hz / Europe)` (narrow `Q = 30` notch filters that preserve voice)
  - Uses gated K-weighted LUFS normalization with safe boost caps so quiet noise floors never saturate.
- **`Preview (5 s)`** inside effect dialogs to audition changes before clicking `Apply`.
- Built-in effects library: Amplify, Normalize, Fade In/Out, Studio Fade Out, Adjustable Fade, Reverse, Invert, Repair (short clicks/dropouts ≤ 0.5 s), Compressor, Legacy/Multiband Compressor, Limiter, Lookahead Limiter, Noise Gate, Noise Reduction (with profile capture), Graphic EQ, Filter Curve EQ, High/Low-Pass, Notch, Echo, Delay, Reverb, Pitch Shift, Change Speed/Tempo, Paulstretch, Phaser, Wahwah, Tremolo, Vocoder, Spectral Delete/Filter, and more.
- **Plugin support**: Nyquist (`.ny`), plus native hosting scaffolding for VST3, CLAP, LV2, LADSPA, and VST2 (including macOS `.vst` bundles).

### 5. Import, Export & Safety / Formatos y seguridad
- **Drag and drop** files directly onto the window to import/open.
- **Import**: WAV, MP3, FLAC, OGG, AIFF, M4A, MIDI (`.mid`/`.midi`), Raw PCM, `.ruaudacity`, `.aup3`, `.aup4`.
- **Export**: WAV (16/24-bit, 32-bit float), MP3, FLAC, OGG, AIFF, MIDI, Sample Data — Mix, Selected Track, Selection, and Multiple.
- **Unsaved changes confirmation** (`Save` / `Don't Save` / `Cancel`) on window close, `Exit`, `New`, `Open Project`, and `Load Demo`.
- **Overwrite confirmation** before saving or exporting over an existing file.
- **Dark Mode** enabled by default (plus Light & High Contrast themes), autosave recovery, and **no automatic update checks or network calls**.

---

## Keyboard Shortcuts / Atajos de teclado

On macOS use **`Cmd`**; on Windows/Linux use **`Ctrl`**.

| Shortcut | Action |
| --- | --- |
| `Space` | Play / Stop (returns cursor to left-click marker) |
| `P` | Pause / Resume in place |
| `Shift + Space` | Toggle Loop Play |
| `R` | Record / Stop Recording |
| `Home` / `End` | Skip to Start / End |
| `Delete` / `Backspace` | Ripple delete selected range |
| `Cmd/Ctrl + L` | Silence selection |
| `Cmd/Ctrl + J` | Join clips on selected track |
| `Cmd/Ctrl + X / C / V` | Cut / Copy / Paste |
| `Cmd/Ctrl + Z / Y` | Undo / Redo |
| `Cmd/Ctrl + A` | Select all |
| `Cmd/Ctrl + B` | Add label at playhead |
| `Cmd/Ctrl + 1 / 3 / F` | Zoom In / Zoom Out / Zoom Fit |
| `Cmd/Ctrl + Scroll` / Pinch | Cursor-anchored zoom |
| `Shift + Scroll` / Horizontal swipe | Horizontal timeline scroll |
| `Cmd/Ctrl + S / O / E` | Save Project / Open Audio / Export Audio |

---

## Tech Stack & Architecture / Arquitectura (Rust)

Built in **100% Rust** (`edition = "2021"`, `resolver = "2"`):
- **UI**: [`egui`](https://crates.io/crates/egui) & [`eframe`](https://crates.io/crates/eframe) `0.29` (GPU `glow` backend, 60 FPS transport interpolation, cached peaks & GPU spectrogram textures)
- **Audio I/O**: [`cpal`](https://crates.io/crates/cpal) `0.15` + direct CoreAudio enumeration on macOS
- **Decoding / Encoding**: `symphonia`, WAV/AIFF/FLAC/OGG/MP3 pipelines
- **AI Denoising**: [`nnnoiseless`](https://crates.io/crates/nnnoiseless) `0.5` (pure-Rust RNNoise)
- **Windows resources**: `winresource` (embeds OpenWave icon and `.exe` version metadata)

```text
OpenWave/
├── Cargo.toml                         # Workspace root (Rust 2021, LTO thin release profile)
├── crates/
│   ├── ruaudacity/                    # Desktop GUI, audio_engine.rs, live monitor, overdub
│   ├── ruaudacity-core/               # DSP, effects, Quick Fix / RNNoise, edit, mix, spectral, I/O
│   └── ruaudacity-plugin-host/        # VST3, CLAP, LV2, LADSPA, VST2 plugin hosting
├── plugins/                           # Bundled Nyquist (.ny) plugins
├── assets/                            # Logo PNGs and Windows icon.ico
├── scripts/package-macos.sh           # macOS .app bundler (--universal for arm64 + x86_64)
├── .github/workflows/ci.yml           # Format, clippy, tests & release build (Linux/Win/macOS)
└── .github/workflows/release.yml      # Automated multi-platform release + SHA256SUMS.txt
```

---

## Build from Source / Compilar desde el código fuente

Requirements: [Rust toolchain](https://rustup.rs/) (stable).

### Run tests
```bash
cargo test --workspace
```

### macOS
```bash
./scripts/package-macos.sh              # native arch (x86_64 or arm64)
./scripts/package-macos.sh --universal  # universal binary (Apple Silicon + Intel)
```

### Windows (PowerShell)
```powershell
cargo build --release
# Output: target\release\ruaudacity.exe (with embedded OpenWave icon & metadata)
```

### Linux
```bash
sudo apt-get install -y libasound2-dev
cargo build --release
# Output: target/release/ruaudacity
```

### Automated Releases (GitHub Actions)
Push a version tag to build and publish all platforms automatically:
```bash
git tag v1.0.0
git push origin v1.0.0
```

---

## License & Credits / Licencia y créditos

- Licensed under the **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)** — see [LICENSE](LICENSE).
- Source code is distributed openly alongside every release under the terms of the GPL-3.0 license.
- Maintained by [**ZaydelJmz**](https://github.com/ZaydelJmz/OpenWave) (`OpenWave`).
- Originally based on [ruAudacity](https://github.com/AunuCore/ruAudacity) by AunuCore.
- See [CHANGELOG.md](CHANGELOG.md) for the full list of fixes and features added in OpenWave.
- *Audacity is a trademark of Muse Group. OpenWave is an independent project and is not affiliated with Audacity or Muse Group.*
