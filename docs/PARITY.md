# Parity audit: ruAudacity 1.0.0 against Audacity

Audited against the Audacity open-source repository, version 4.1.0 in
development, commit fe3b398a2bce240b02d5a8fc5d0090852f99d1a5 dated
2026-12-23. The audit used the repository tree, 6,211 entries, plus the
built-in effect inventory under src/effects/builtin_collection, the
au3/libraries module list, the Nyquist plug-in list under
share/nyquist-plug-ins, the import and export modules under
au3/modules/import-export, the preferences pages under src/preferences,
and the default shortcuts in src/app/configs/data/shortcuts.json.

ruAudacity is an independent Rust reimplementation. No Audacity code,
icons, or artwork are included. This matrix is honest about status.
Audacity is millions of lines built over 25 years, so total parity in one
release is not achievable. Version 1.0.0 matches the visible surface and
the core editing and effects loop, and lists the rest here.

Status meanings: implemented means the feature works and is tested or
exercised in the GUI. Partial means a basic version works with noted
limits. Missing means not present in 1.0.0 and not shown in the UI.

## Module mapping

| Audacity module | ruAudacity module | Status | Notes |
| --- | --- | --- | --- |
| src/appshell, app menu model | crates/ruaudacity menu bar | Implemented | Menu order File, Edit, Select, View, Transport, Tracks, Generate, Effect, Analyze, Tools, Help |
| src/projectscene, timeline and tracks view | crates/ruaudacity timeline | Implemented | Ruler, track control panels, waveform, selection, playhead, zoom, scroll |
| src/playback, src/record | crates/ruaudacity audio_engine, cpal | Implemented | Default device playback and recording, loop, pause, meters |
| src/trackedit | core edit, GUI edit actions | Implemented | Cut, copy, paste, delete, trim, silence, split, duplicate |
| src/effects/builtin_collection | core dsp, dsp_extra, effects | Partial | Most built-in effects present, see inventory below |
| src/effects, VST, VST3, LV2, Audio Unit, Vamp, Nyquist hosts | none | Missing | Plugin hosting is roadmap |
| src/importexport, au3/modules/import-export | core io, symphonia and hound | Partial | Import WAV, MP3, FLAC, OGG. Export WAV only |
| src/project, au3/libraries/au3-project, au3-project-file-io | core project | Partial | Own .ruaudacity format. No .aup3 or .aup4 import |
| src/projectrecovery | none | Missing | No autosave recovery |
| src/spectrogram, au3-wave-track-fft | none | Missing | No spectrogram view or spectral editing |
| src/macromanager | none | Missing | No macros |
| src/preferences | GUI project rate and device info only | Partial | No preferences dialog, categories listed below |
| src/au3cloud, MuseHub, update checks | none | Missing | No cloud, account, or updater |
| au3/libraries/au3-track, au3-wave-track, au3-channel | core model | Implemented | Tracks, channels, gain, pan, mute, solo, offset |
| au3/libraries/au3-label-track | core model markers | Partial | Markers and finder labels, no label track editing |
| au3/libraries/au3-note-track, au3-time-track | none | Missing | No MIDI note track or time track |
| au3/libraries/au3-track-selection, au3-time-frequency-selection | GUI selection | Partial | Time selection on one track, no frequency selection |
| au3/libraries/au3-wave-track-paint | GUI waveform painter, peak cache | Implemented | Blue waveform on light background, per channel lanes |
| au3/libraries/au3-audio-io, au3-audio-devices, au3-mixer | audio_engine, core mix | Implemented | Mixdown with gain, pan law, mute, solo |
| au3/libraries/au3-effects, au3-realtime-effects | core effects | Partial | Destructive effects only, no realtime stack |
| au3/libraries/au3-builtin-effects | core dsp and dsp_extra | Partial | See effect inventory |
| au3/libraries/au3-dynamic-range-processor | core compressor and limiter | Partial | Basic dynamics, no lookahead or multiband |
| au3/libraries/au3-time-and-pitch, SoundTouch, SBSMS | core WSOLA | Partial | Basic pitch and tempo quality |
| au3/libraries/au3-fft | GUI spectrum FFT | Partial | Plot Spectrum top peaks, no spectrogram |
| au3/libraries/au3-import-export, au3-file-formats | core io | Partial | See formats below |
| au3/libraries/au3-project-history, au3-transactions | GUI undo snapshots | Partial | Undo and redo, no history panel |
| au3/libraries/au3-preferences, au3-preference-pages | none | Missing | See preferences below |
| au3/libraries/au3-theme, au3-theme-resources | GUI light visuals | Partial | One light theme, no theme switching |
| au3/libraries/au3-menus, au3-registries | GUI menus | Implemented | Fixed menu structure |
| au3/libraries/au3-nyquist-effects, au3/modules/nyquist | none | Missing | No Nyquist interpreter |
| au3/libraries/au3-ladspa, au3-lv2, au3-vst, au3-vst3, au3-audio-unit | none | Missing | No plugin hosting |
| au3/libraries/au3-tags | none | Missing | No metadata tag editor |
| au3/libraries/au3-snapping, au3-viewport, au3-screen-geometry | GUI zoom and scroll | Partial | No snap guides |
| au3/modules/scripting | CLI only | Partial | info, convert, demo commands, no scripting API |
| au3/modules/track-ui | GUI track panels | Implemented | Name, close, mute, solo, gain, pan, rate and format text |

## Menus and commands

Implemented in the same menus Audacity uses: File with New, Open Audio,
Open Project, Save, Save As, Export Audio, Export Selected Track, Exit.
Edit with Undo, Redo, Cut, Copy, Paste, Delete, Trim, Silence, Split.
Select with All, None, Start to Playhead, Playhead to End. View with Zoom
In, Zoom Out, Zoom to Fit, Show Markers. Transport with Play, Pause,
Stop, Record, Loop, Skip to Start, Skip to End. Tracks with Add New Mono
and Stereo, Duplicate, Delete, Mix and Render, Stereo to Mono, Mono to
Stereo. Generate, Effect, and Analyze as listed below. Tools with Device
Info, Add Marker, Reset Zoom and Selection. Help with Shortcuts and
About.

Missing Audacity commands include cloud open and save, recent files,
export multiple, label export, clip boundaries, envelope editing, draw
tool, multi-tool, punch and roll recording, timer recording, sound
activated recording, scrubbing, play at speed, and workspace layouts.

## Generate inventory

Audacity built-in generators found in the source: Chirp, DTMF Tones,
Noise, Silence, Tone, plus Nyquist Rhythm Track and Pluck.

| Generator | Status |
| --- | --- |
| Chirp | Implemented |
| DTMF Tones | Implemented |
| Noise | Implemented |
| Rhythm Track | Implemented |
| Silence | Implemented |
| Tone | Implemented |
| Pluck | Missing |

## Effect inventory

Audacity built-in process effects found under
src/effects/builtin_collection and au3/libraries/au3-builtin-effects:
Amplify, Auto Duck, Bass and Treble, Change Pitch, Change Speed, Change
Tempo, Click Removal, Compressor, Distortion, Echo, Fade In, Fade Out,
Filter Curve EQ, Graphic EQ, Invert, Legacy Compressor, Limiter,
Loudness Normalization, Noise Gate, Noise Reduction, Normalize,
Paulstretch, Phaser, Repair, Reverb, Reverse, Sliding Stretch, Truncate
Silence, Wahwah, plus Nyquist effects Adjustable Fade, Crossfade Clips,
Crossfade Tracks, Delay, High-Pass Filter, Low-Pass Filter, Notch Filter,
Spectral Delete, Spectral Edit Multi, Spectral Edit Parametric EQ,
Spectral Edit Shelves, Shelf Filter, Studio Fade Out, Tremolo, Vocoder,
and Clip Fix.

| Effect | Status | Notes |
| --- | --- | --- |
| Amplify | Implemented | |
| Auto Duck | Implemented | Control is the mix of other tracks |
| Bass and Treble | Implemented | Shelf filters |
| Change Pitch | Partial | Basic WSOLA |
| Change Speed | Implemented | Resample, pitch follows speed |
| Change Tempo | Partial | Basic WSOLA |
| Click Removal | Partial | Isolated spike repair |
| Clip Fix | Partial | Plateau rounding |
| Compressor | Implemented | Threshold, ratio, makeup |
| Distortion | Implemented | Tanh drive |
| Echo | Implemented | Delay, feedback, mix |
| Fade In, Fade Out | Implemented | Linear |
| Filter Curve EQ | Partial | 3-band EQ, no drawn curve |
| Graphic EQ | Missing | |
| High-Pass Filter | Partial | Shelf approximation |
| Invert | Implemented | |
| Legacy Compressor | Missing | Modern compressor present |
| Limiter | Implemented | Ceiling held in tests |
| Loudness Normalization | Partial | RMS approximation, not certified LUFS |
| Low-Pass Filter | Partial | Shelf approximation |
| Noise Gate | Implemented | |
| Noise Reduction | Missing | Needs noise profile workflow |
| Normalize | Implemented | Peak normalize |
| Notch Filter | Partial | Peaking cut approximation |
| Paulstretch | Partial | Simple granular |
| Phaser | Implemented | Four allpass stages |
| Remove DC Offset | Implemented | |
| Repeat | Implemented | |
| Repair | Missing | Click Removal and Clip Fix cover part |
| Reverb | Partial | Schroeder, basic |
| Reverse | Implemented | |
| Sliding Stretch | Partial | Tempo plus pitch, basic |
| Spectral effects | Missing | Needs spectrogram selection |
| Studio Fade Out, Adjustable Fade | Missing | Linear fades present |
| Tremolo | Implemented | |
| Truncate Silence | Implemented | |
| Vocoder | Partial | Four band envelope, saw carrier |
| Wahwah | Implemented | Swept peaking filter |
| Crossfade Clips and Tracks, Delay | Missing | Echo covers simple delay |

## Analyze inventory

| Tool | Status | Notes |
| --- | --- | --- |
| Contrast | Partial | RMS and peak report, no foreground and background pair |
| Find Clipping | Implemented | Count and first times |
| Plot Spectrum | Partial | FFT top frequencies dialog, no graph window |
| Regular Interval Labels | Implemented | Every 5 seconds |
| Silence Finder | Implemented | Labels at -40 dB, 0.5 s minimum |
| Sound Finder | Implemented | Labels at -40 dB, 0.5 s minimum |
| Beat Finder, Sample Data Export | Missing | Nyquist tools |

## Formats

Import implemented: WAV, MP3, FLAC, OGG Vorbis. Audacity also imports
AIFF, MP2, M4A and AAC, WMA, Opus, and many FFmpeg formats. Those are
missing. Export implemented: WAV 16-bit, 24-bit, 32-bit float. Audacity
also exports MP3, FLAC, OGG, AIFF, MP2, M4A, Opus, and custom FFmpeg.
Those are missing and first on the roadmap.

## Defaults matched

Default project rate 44100 Hz, selectable in the toolbar. Light theme.
Blue waveform on a near white background with a lighter blue fill,
translucent blue selection, black playhead, green play triangle, red
record circle, yellow stop square, blue pause bars. Gain slider range
-36 dB to +36 dB in the track panel, pan from left to right. Meters are
green, then yellow, then red near full scale. Effect dialog defaults
follow the common Audacity starting points, for example Normalize to
-1 dB, Compressor threshold -18 dB at 4 to 1, Noise Gate -40 dB, Echo
250 ms, Loudness Normalization -16 dB.

## Keyboard shortcuts

Matched from src/app/configs/data/shortcuts.json where implemented:
Space play and pause, Ctrl+N new is not bound, Ctrl+O open, Ctrl+S save,
Ctrl+E export, Ctrl+Z undo, Ctrl+Y redo, Ctrl+X cut, Ctrl+C copy, Ctrl+V
paste, Delete delete selection, Ctrl+A select all, Home skip to start,
End skip to end. Audacity has hundreds of assignable shortcuts and a
shortcuts preferences page. Customization is missing.

## Preferences categories in Audacity

General, Appearance, Audio, Playback, Recording, Edit, Export, Music,
Plugin, Shortcuts, Spectrogram, Tracks, Update, Advanced. ruAudacity
1.0.0 exposes project rate, device names, and Device Info only. A
preferences dialog is missing.

## Honest summary

What matches now: the visible surface, menu structure, transport,
timeline, track panels, selection workflow, core editing, most generate
tools, most process effects at basic to good quality, the main analyze
tools, WAV, MP3, FLAC, and OGG import, WAV export, and project save and
load. What remains: plugin hosting, Nyquist, macros, spectrogram and
spectral editing, Noise Reduction, Graphic EQ, MP3 and FLAC export,
.aup3 and .aup4 import, preferences, themes, cloud features, and the
long tail of Audacity commands built over 25 years.
