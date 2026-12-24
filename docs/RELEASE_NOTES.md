# ruAudacity 1.0.0 release notes

Suggested repository description (one line):
"ruAudacity: a lightweight independent Rust reimplementation of the Audacity workflow, one native binary, about 9.5x smaller download than Audacity on Linux."

## What is ruAudacity?

ruAudacity is an independent Rust reimplementation of the Audacity
workflow by AunuCore: multitrack recording and editing, waveform and
spectrogram timeline, selection editing, generate tools, process
effects, analyze tools, macros, and project files, in one native
desktop binary. Its feature set and interface were audited module by
module against the Audacity open-source project (version 4.1.0 in
development, commit `fe3b398a2bce240b02d5a8fc5d0090852f99d1a5`,
audited 2026-12-23); see [PARITY.md](PARITY.md) for the full audit
matrix.

ruAudacity contains no Audacity code, icons, or artwork. It is not
affiliated with Audacity or Muse Group. Audacity is a trademark of
Muse Group.

The ruAudacity logo, a lavender badge with a purple waveform and an
orange Rust dot, now ships in the README, the application window and
About dialog, and as the Windows executable icon.

## How much lighter?

Measured on 2026-12-24; full methodology, raw byte counts, sources,
and caveats are in [BENCHMARKS.md](BENCHMARKS.md). The short version:

| Linux x86_64 download | Size |
| --- | ---: |
| ruAudacity 1.0.0 (`ruAudacity-1.0.0-linux-x86_64.tar.gz`) | 7,736,992 bytes (7.73 MB) |
| Audacity 4.0.2 (`audacity-linux-4.0.2-x86_64.AppImage`, official release) | 73,726,456 bytes (73.73 MB) |

73,726,456 / 7,736,992 = 9.53, so the ruAudacity Linux
download is **about 9.5 times smaller than the Audacity 4.0.2
Linux download**. The unpacked ruAudacity binary is 16,556,296
bytes (16.56 MB). There is no installer and no bundled runtime;
the one binary is the whole program.

Runtime, measured for both under identical conditions on one Linux VM
(same virtual display, same 3-minute test file, fresh configuration):
median startup 0.17 s against 1.70 s (about 10x faster), RAM 125 MiB
idle and 192 MiB loaded against 373 MiB and 442 MiB (about 2.3 to
3.0x less). Idle and loaded CPU measure 0.03% and 0.00% of one core
over 30 s after a repaint-loop fix; the first measurement caught
51.1% idle CPU, and MP3 export of the 3-minute file takes a 4.2 s
median on the final build. Full method, raw runs,
and before/after numbers are in
[BENCHMARKS.md](BENCHMARKS.md).

Smaller does not mean more capable: Audacity is a far larger program
built over 25 years, and the limitations section below is explicit
about what 1.0.0 does not do yet. This first release deliberately
ships the full feature surface with honest partials, so errors found
in the wild are expected to become issues and pull requests.

## Features in 1.0.0

- Audacity style layout: File, Edit, Select, View, Transport, Tracks,
  Generate, Effect, Analyze, Tools, Help menus; transport toolbar;
  level meters; time ruler with tempo beat lines; track control
  panels; selection toolbar; status bar; light, dark, and
  high-contrast themes.
- Import WAV, MP3, FLAC, OGG Vorbis, AIFF, M4A (AAC and ALAC), MIDI
  note tracks, and Audacity .aup3 and .aup4 projects. Export WAV,
  MP3, FLAC, OGG Vorbis, AIFF, and MIDI, mixdown, selected track, or
  multiple files by track and label, with bitrate, compression, and
  quality choices, metadata tags, and a recent files menu.
- Multitrack timeline with waveform peak cache, per-track spectrogram
  with frequency selection, piano-roll note tracks, time track tempo
  map, zoom, scroll, selection, snap guides, playhead, loop, labels.
- Editing: cut, copy, paste, delete, trim, silence, split, duplicate,
  mix and render, multi-clip split, trim, rename, and move, gain and
  pan automation envelopes, label editing, history panel, autosave
  with recovery, realtime effect stacks per track.
- Playback and recording through the default audio device, with
  graceful errors when no device exists.
- Generate: Chirp, DTMF Tones, Noise, Pluck, Rhythm Track, Silence,
  Tone, plus Nyquist generate plug-ins.
- Effects: the full Audacity built-in inventory, including Noise
  Reduction with Get Noise Profile, Graphic EQ, drawable Filter Curve
  EQ, Repair, Studio and Adjustable Fade, Crossfade Clips and Tracks,
  Delay, Legacy and Multiband Compressor, Lookahead Limiter, Spectral
  Delete and Filter, and K-weighted LUFS Loudness Normalization, plus
  Nyquist process plug-ins.
- Analyze: Beat Finder, Contrast with foreground and background
  selections, Find Clipping, Plot Spectrum graph window, Regular
  Interval Labels, Sample Data Export, Silence Finder, Sound Finder.
- Macros manager with bundled Fade Ends and MP3 Conversion, macro
  save and load, headless script runner, Nyquist subset interpreter
  with .ny plug-in loading, native VST3/CLAP/LV2/LADSPA/VST2 plug-in
  hosting with generic parameter UI, preferences with shortcut customization, update check
  against GitHub releases.
- Native .ruaudacity project files, synthesized demo project, and CLI
  commands info, convert, demo, script, nyquist, plugins,
  update-check, and version. 132 unit tests across the workspace.

## Known limitations

Honest list; [PARITY.md](PARITY.md) has the complete audit.

- Native plug-in hosting runs in-process: a crashing VST3, CLAP, LV2,
  LADSPA, or VST2 plug-in can crash ruAudacity, like Audacity itself
  without its out-of-process scanner. Audio Unit is macOS-only and not
  implemented; Vamp analysis plug-ins are documented, not hosted.
- The Nyquist interpreter is a subset. Many Audacity .ny plug-ins
  will run; others will fail with an honest error.
- No M4A/AAC export, Opus, MP2, WMA, or FFmpeg custom formats.
- Some effects are basic quality: pitch shift and tempo change use
  simple WSOLA, loudness uses K-weighted LUFS with simplified gating
  and a sample-peak ceiling rather than certified true peak, and the
  vocoder and Paulstretch are simple implementations.
- .aup3 import is tested against a synthetic fixture built from the
  schema; real-world files may import partially, with a report.
  .aup4 layout could not be confirmed from the audited source, so
  import sniffs for a SQLite container and otherwise errors honestly.
- Clip move in the GUI moves the whole track content; independent
  overlapping clip dragging is not there yet. The time track drives
  the ruler but does not time-stretch audio.
- Draw and multi-tool set the editing mode but do not yet change
  editing behavior; workspace presets are registered but do not yet
  rearrange the layout.
- Audacity cloud, accounts, and audio.com are a proprietary service
  and are not implemented.
- Playback, recording, and VST plug-in hosting on Windows are
  awaiting community testing: they are implemented and the Windows
  build cross-compiles and packages cleanly, but were not yet
  verified on real Windows hardware at release time. Errors found
  there are exactly what the issue tracker is for.
- Linux x86_64 and Windows x86_64 downloads are packaged for 1.0.0.
  The code is cross-platform Rust and CI builds on Linux, Windows,
  and macOS, but there is no packaged macOS download yet.

## Get involved

Bug reports and feature requests are welcome in the issue tracker;
please use the templates so reports include the version, platform,
and steps to reproduce. A file that fails to import or export is the
most valuable report there is. Pull requests are welcome too: see
[CONTRIBUTING.md](../CONTRIBUTING.md) for build instructions, the
parity-first contribution approach, and good first issues taken from
the partial items in [PARITY.md](PARITY.md).

## License

GPL-3.0-or-later. See [LICENSE](../LICENSE).

ruAudacity is an independent project by AunuCore. It is not affiliated
with, endorsed by, or sponsored by Audacity or Muse Group. Audacity
is a trademark of Muse Group.
