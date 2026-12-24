# Benchmarks: how much lighter is ruAudacity?

Measured, sourced numbers only. Every figure below states where it came
from and how it was obtained, so anyone can reproduce it. Ratios are
only computed between comparable pairs: a download against a download
for the same platform, an executable against an executable, a source
archive against a source archive, and runtime rows measured for both
programs under identical conditions (see "Runtime: startup, RAM, and
CPU" below). Where ruAudacity loses, that is reported too.

Measured on 2026-12-24 (Asia/Jakarta) on the final packaged
ruAudacity 1.0.0 artifacts, after the classic-editor UI rebuild
(pictogram toolbar, realtime sidebar with master stack), the
changelog-history batch, and native plug-in hosting landed. Package byte counts are from
the final archives; updating this document changes the archives by
a few hundred bytes, so the counts are re-measured after the last
documentation edit and may differ from a rebuilt archive by that
margin.

## Headline result

**The ruAudacity 1.0.0 Linux x86_64 download is about 9.5 times
smaller than the Audacity 4.0.2 Linux x86_64 download**
(7,736,992 bytes against 73,726,456 bytes; 7,736,992 / 73,726,456 =
10.5% of the size).

That is a download-size comparison, not a claim that ruAudacity does
everything Audacity does. Audacity is a much larger application built
over 25 years; [PARITY.md](PARITY.md) lists honestly what ruAudacity
1.0.0 does and does not implement. The point of the number is that the
core record, edit, generate, effects, and analyze workflow fits in a
single small native binary with no installer, no account, and no
bundled runtime.

## ruAudacity 1.0.0, measured locally

Measured on 2026-12-24 with `stat -c '%n %s bytes' <file>`:

| Artifact | Bytes | MB (10^6) | MiB (2^20) |
| --- | ---: | ---: | ---: |
| Release binary `target/release/ruaudacity` (Linux x86_64, stripped, thin LTO) | 16,556,296 | 16.56 | 15.79 |
| Linux x86_64 download `ruAudacity-1.0.0-linux-x86_64.tar.gz` | 7,736,992 | 7.73 | 7.38 |
| Source archive `ruAudacity-1.0.0-source.zip` | 725,367 | 0.72 | 0.69 |

The release profile is defined in the workspace `Cargo.toml`:
`opt-level = 3`, `lto = "thin"`, `codegen-units = 1`, `strip = true`.
The tarball is smaller than the binary because gzip compresses it; the
installed size on disk is the binary size above, plus nothing else: no
installer, no shared data directory, no plugin bundle.

Code size, measured 2026-12-24 with
`find crates -name '*.rs' -exec wc -l {} +` (all lines, including
comments, blank lines, and unit tests):

| Crate | Rust files | Lines |
| --- | ---: | ---: |
| `crates/ruaudacity-core` | 21 | 15,912 |
| `crates/ruaudacity-plugin-host` | 7 | 3,385 |
| `crates/ruaudacity` | 2 | 7,945 |
| Total | 30 | 27,242 |


Dependencies, counted 2026-12-24 with
`grep -c '^\[\[package\]\]' Cargo.lock`: 487 `[[package]]` entries in
`Cargo.lock`, of which 3 are the workspace crates themselves
(`ruaudacity`, `ruaudacity-core`, `ruaudacity-plugin-host`), leaving
484 external package entries (some crates appear at more than one
version). Most of these are transitive dependencies of the
GUI (egui/eframe), audio device (cpal), and codec (symphonia) stacks;
they are compiled into the single binary above, not shipped alongside
it.

## Audacity 4.0.2, from official sources

Current stable Audacity at the time of writing is 4.0.2, published
2026-11-02 (a 4.1.0 beta exists but is a prerelease, so it is not used
for comparison). Asset sizes below are the exact byte counts reported
by the GitHub API for the official release, accessed 2026-12-23:

- Release page: https://github.com/audacity/audacity/releases/tag/Audacity-4.0.2
- Official download page: https://www.audacityteam.org/download/

| Official Audacity 4.0.2 asset | Bytes | MB (10^6) | MiB (2^20) |
| --- | ---: | ---: | ---: |
| `audacity-linux-4.0.2-x86_64.AppImage` | 73,726,456 | 73.73 | 70.31 |
| `audacity-linux-4.0.2-aarch64.AppImage` | 70,670,856 | 70.67 | 67.40 |
| `audacity-win-4.0.2-x86_64.msi` | 49,823,744 | 49.57 | 47.52 |
| `audacity-win-4.0.2-x86_64.7z` (portable) | 44,336,109 | 44.34 | 42.28 |
| `audacity-win-4.0.2-arm64.msi` | 38,240,256 | 38.24 | 36.47 |
| `audacity-win-4.0.2-arm64.7z` (portable) | 32,843,241 | 32.84 | 31.32 |
| `audacity-macOS-4.0.2-arm64.dmg` | 50,030,766 | 50.03 | 47.71 |
| `audacity-macOS-4.0.2-x86_64.dmg` | 54,394,541 | 54.39 | 51.87 |
| `audacity-macOS-4.0.2-universal.dmg` | 91,997,209 | 92.00 | 87.74 |
| `audacity-sources-4.0.2.tar.xz` | 190,743,760 | 190.74 | 181.91 |

Each asset is downloadable from
`https://github.com/audacity/audacity/releases/download/Audacity-4.0.2/<asset name>`.

## Comparable ratios

Only pairs of the same kind are divided. ruAudacity 1.0.0 currently
ships a measured Linux x86_64 build only, so no Windows or macOS ratio
is claimed; the Audacity Windows and macOS sizes above are listed for
context, and ratios for those platforms will be added when ruAudacity
builds for them are packaged and measured.

| Comparison (same kind, same platform where applicable) | ruAudacity 1.0.0 | Audacity 4.0.2 | Arithmetic | Result |
| --- | ---: | ---: | --- | --- |
| Linux x86_64 download: tar.gz vs AppImage | 7,736,992 B | 73,726,456 B | 73,726,456 / 7,736,992 = 9.53 | **9.5x smaller download** |
| Linux x86_64 executable on disk: stripped binary vs AppImage file | 16,556,296 B | 73,726,456 B | 73,726,456 / 16,556,296 = 4.45 | 4.5x smaller executable |
| Source archive: zip vs tar.xz (see caveat) | 725,367 B | 190,743,760 B | 190,743,760 / 725,367 = 262.97 | 263x smaller source archive |

Caveats, stated plainly:

- An AppImage bundles its own runtime libraries, which is part of why
  it is large; ruAudacity's tarball relies on system libraries (for
  example ALSA) already being present. The download comparison is
  still the honest one from a user's point of view: it is what each
  project asks you to download to run the program on Linux x86_64.
- The source archives are not like for like in content or format
  (zip against tar.xz, and the Audacity archive contains far more
  than application source). The ratio is reported because both are
  the official source downloads, but it should not be quoted without
  this caveat.
- Smaller is not the same as more capable. See [PARITY.md](PARITY.md)
  for the feature-by-feature audit, including everything ruAudacity
  1.0.0 does not yet do (plug-in GUI hosting, full Nyquist
  compatibility, cloud services, and more).

## Runtime: startup, RAM, and CPU

Measured 2026-12-24 on one Linux VM (Ubuntu 24.04, 4 visible vCPUs on
an AMD EPYC host, 8 GiB RAM, no audio device), both programs under the
same Xvfb virtual display at 1280x800 with software OpenGL
(`LIBGL_ALWAYS_SOFTWARE=1`). ruAudacity 1.0.0 release binary against
the official Audacity 4.0.2 Linux x86_64 AppImage (73,726,456 bytes,
size verified against the release), extracted and run via its AppRun.
The VM lacks `libxkbcommon-x11` and `libEGL`, so both programs were
given the same small `LD_LIBRARY_PATH` with those libraries; a normal
desktop already has them.

Method, identical for both:

- Every run started with a fresh, empty `HOME` (config, cache, and
  data directories empty). The one exception: Audacity was seeded
  with `hasCompletedFirstLaunchSetup=true`, learned by clicking
  through its real first-launch wizard once, so runs measure the
  editor and not the setup dialog. ruAudacity opens on a Home screen,
  so its Project tab was clicked before idle and loaded sampling,
  matching Audacity's project view.
- Startup: process launch to a mapped main window at least 1000x600,
  detected by polling the X11 window tree every 50 ms. Three runs
  each. The operating system page cache was warm after the first run,
  so "cold" here means empty configuration, not cold disk.
- RAM and CPU: summed over the whole process tree from `/proc`
  (`VmRSS`, and utime+stime deltas), sampled every 0.5 s. CPU is
  percent of one core, so 100% means one fully busy core. Idle is an
  empty project after 5 s settle, sampled 30 s. Loaded is the same
  test file open in both, after 10 s settle for waveform rendering,
  sampled 30 s. One 30 s run each for idle and loaded.
- Test file: 180.000 s stereo WAV, 44100 Hz, 16-bit, 31,752,044
  bytes, synthesized chord progression with bass and noise hats,
  peak exactly 0.5000 (-6.02 dB), RMS -18.72 dB.

Results, medians in bold:

| Row | ruAudacity 1.0.0 | Audacity 4.0.2 | Ratio |
| --- | --- | --- | --- |
| Startup to main window, 3 runs | 0.23, 0.17, 0.17 s, median **0.17 s** | 2.30, 1.70, 1.67 s, median **1.70 s** | **about 10x faster** (1.70 / 0.17) |
| Idle editor RAM, RSS median (peak) | **128,268 KiB, 125 MiB** (same peak) | **382,064 KiB, 373 MiB** (peak 390,416 KiB) | **about 3.0x less RAM** |
| Idle editor CPU, mean of 30 s (median) | **0.03% of one core (0.00%)** after the repaint fix below; 51.1% (49.9%) before it | 7.9% of one core (1.9%) | **ruAudacity near zero, Audacity low** |
| Loaded 3 min file RAM, RSS median (peak) | **196,184 KiB, 192 MiB** (same peak) | **452,188 KiB, 442 MiB** (peak 452,192 KiB) | **about 2.3x less RAM** |
| Loaded CPU, mean of 30 s (median) | **0.00% of one core (0.00%)** after the repaint fix below; 53.6% (55.8%) before it | 1.7% of one core (1.9%) | **ruAudacity near zero, Audacity low** |

The honest summary, re-measured 2026-12-24 on the final 1.0.0 build
after the classic-editor UI rebuild: ruAudacity starts about 10 times
faster, uses roughly 2.3 to 3.0 times less RAM, and idles at near-zero
CPU. Absolute times vary with shared-VM load (Audacity startup was
also observed at 3.34 s median and once over 10 s on this machine);
the ratios are the indicative part. These numbers are from a shared VM with software
rendering, so treat the ratios as indicative, not laboratory-grade;
the RAM gap is far larger than the noise.

CPU optimization pass, re-measured 2026-12-24 with the identical
method (Xvfb 1280x800, process-tree `/proc` sampling every 0.5 s for
30 s, fresh HOME, regenerated 180 s test WAV of the same spec and
byte size). The first measurement above caught ruAudacity burning
51.1% of one core idle and 53.6% loaded. Profiling found the cause
was not DSP: the window title was sent to the window system on every
frame, which generated events that scheduled another frame, a
self-sustaining repaint loop, and transport/meter repaints were
unconditional. The fix sends the title only when it changes, repaints
on demand from input, schedules transport and meter updates at 30 fps
only while playing, recording, or decaying, and wakes once for the
autosave deadline. Waveform peaks are now shared through a reference
count instead of deep-cloned per track per frame. After the fix:
idle editor CPU mean 0.00% (median 0.00%), RSS median 128,460 KiB
(125 MiB); loaded 180 s file CPU mean 0.00% (median 0.00%), RSS
median 190,304 KiB (186 MiB). Audacity's idle and loaded rows were
not re-run; its earlier 4.3% and 4.0% means with 0.0% medians stand.

Rows attempted and not claimed:

- Interaction (scripted Ctrl+1/Ctrl+3 zoom for 20 s): synthetic X11
  key events zoomed Audacity (verified by screenshot, CPU mean 23.6%
  of one core, RSS median 434,988 KiB) but were ignored by
  ruAudacity's windowing library, so the row is not comparable and no
  interaction ratio is claimed.
- Spectrogram view: not automatable identically in both, skipped.
- Processing: no comparable Audacity automation was available (no
  script pipe in this build, GUI macro clicking not reliable), so
  only ruAudacity was measured, non-comparatively. Headless
  `ruaudacity convert` of the 180 s test WAV to MP3 originally took
  62.6, 45.0, and 46.4 s (median 46.4 s, about 3.9x realtime) because
  the LAME encoder was set to quality 0, its slowest setting, and the
  whole file was converted to i16 planes up front. The CPU pass moved
  it to LAME quality 2, the speed/quality point Audacity uses by
  default, and converts per chunk into reused buffers. Re-measured:
  14.4, 19.4, and 23.2 s (median 19.4 s, about 9.3x realtime, about
  2.4x faster), peak child RSS about 72,200 KiB, output the same
  4,320,234 bytes. Re-measured on the final build 2026-12-24:
  4.0, 4.2, and 6.3 s (median 4.2 s, about 43x realtime), peak child
  RSS about 72,400 KiB, output 4,320,234 bytes. Shared-VM load makes
  absolute times swing widely between sessions; there is still no
  Audacity number beside it.

## Reproduce it

```sh
# ruAudacity sizes
stat -c '%n %s bytes' target/release/ruaudacity
stat -c '%n %s bytes' ruAudacity-1.0.0-linux-x86_64.tar.gz
stat -c '%n %s bytes' ruAudacity-1.0.0-source.zip

# ruAudacity lines of Rust (all lines, tests and comments included)
find crates -name '*.rs' -exec wc -l {} +

# ruAudacity dependency entries
grep -c '^\[\[package\]\]' Cargo.lock

# Audacity asset sizes: open the official release page and compare,
# or query the GitHub API for the release's assets.
# https://github.com/audacity/audacity/releases/tag/Audacity-4.0.2
```

ruAudacity is an independent reimplementation and is not affiliated
with Audacity or Muse Group. Audacity is a trademark of Muse Group.
