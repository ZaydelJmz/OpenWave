# Benchmarks: how much lighter is ruAudacity?

Measured, sourced numbers only. Every figure below states where it came
from and how it was obtained, so anyone can reproduce it. Ratios are
only computed between comparable pairs: a download against a download
for the same platform, an executable against an executable, and a
source archive against a source archive. No startup-time or memory
claim is made in this document, because those have not been measured
yet under controlled conditions (see "Not yet measured" below).

Measured on 2026-12-24 (Asia/Jakarta) on the final packaged
ruAudacity 1.0.0 artifacts, after the UI, changelog-history, and
native plug-in hosting batch landed. Package byte counts are from
the final archives; updating this document changes the archives by
a few hundred bytes, so the counts are re-measured after the last
documentation edit and may differ from a rebuilt archive by that
margin.

## Headline result

**The ruAudacity 1.0.0 Linux x86_64 download is about 9.8 times
smaller than the Audacity 4.0.2 Linux x86_64 download**
(7,509,592 bytes against 73,726,456 bytes; 7,509,592 / 73,726,456 =
10.2% of the size).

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
| Release binary `target/release/ruaudacity` (Linux x86_64, stripped, thin LTO) | 16,450,696 | 16.45 | 15.69 |
| Linux x86_64 download `ruAudacity-1.0.0-linux-x86_64.tar.gz` | 7,509,592 | 7.51 | 7.16 |
| Source archive `ruAudacity-1.0.0-source.zip` | 560,497 | 0.56 | 0.53 |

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
| `crates/ruaudacity-core` | 21 | 15,733 |
| `crates/ruaudacity-plugin-host` | 7 | 3,385 |
| `crates/ruaudacity` | 2 | 6,800 |
| Total | 30 | 25,918 |


Dependencies, counted 2026-12-24 with
`grep -c '^\[\[package\]\]' Cargo.lock`: 483 `[[package]]` entries in
`Cargo.lock`, of which 3 are the workspace crates themselves
(`ruaudacity`, `ruaudacity-core`, `ruaudacity-plugin-host`), leaving
480 external package entries covering 435 distinct crate names (some crates appear at more
than one version). Most of these are transitive dependencies of the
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
| `audacity-win-4.0.2-x86_64.msi` | 49,823,744 | 49.82 | 47.52 |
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
| Linux x86_64 download: tar.gz vs AppImage | 7,509,592 B | 73,726,456 B | 73,726,456 / 7,509,592 = 9.82 | **9.8x smaller download** |
| Linux x86_64 executable on disk: stripped binary vs AppImage file | 16,450,696 B | 73,726,456 B | 73,726,456 / 16,450,696 = 4.48 | 4.5x smaller executable |
| Source archive: zip vs tar.xz (see caveat) | 560,497 B | 190,743,760 B | 190,743,760 / 560,497 = 340.31 | 340x smaller source archive |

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

## Not yet measured

Idle memory was measured for ruAudacity only: 232,416 KiB RSS from
`ps -o rss` after 7 seconds under Xvfb with the demo project and a
spectrogram view open, on 2026-12-23. Audacity was not run under the
same conditions, and cold startup time was not measured for either
program, so no startup or memory ratio is claimed. A fair comparison
would launch both under the same virtual X server, time process start
to a mapped main window, and read RSS after the window settles idle,
repeating each measurement and reporting the median.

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
