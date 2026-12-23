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
release is not achievable. Version 1.0.0 matches the visible surface, the
core editing and effects loop, and as much of the remaining feature
surface as could be implemented and tested before the first release.
Errors found after release are expected to become issues and pull
requests, see CONTRIBUTING.md.

Status meanings: implemented means the feature works and is tested or
exercised in the GUI. Partial means a basic version works with noted
limits. Missing means not present in 1.0.0, with the reason stated.

## Module mapping

| Audacity module | ruAudacity module | Status | Notes |
| --- | --- | --- | --- |
| src/appshell, app menu model | crates/ruaudacity menu bar | Implemented | Menu order File, Edit, Select, View, Transport, Tracks, Generate, Effect, Analyze, Tools, Help |
| src/projectscene, timeline and tracks view | crates/ruaudacity timeline | Implemented | Ruler with beat lines, track panels, waveform, spectrogram, piano roll, selection, frequency selection, playhead, zoom, scroll |
| src/playback, src/record | crates/ruaudacity audio_engine, cpal | Implemented | Default device playback and recording, loop, pause, meters. Not yet verified on real hardware by the author |
| src/trackedit | core edit, advanced clips, GUI | Partial | Cut, copy, paste, delete, trim, silence, split, duplicate, clip split/trim/move/rename. Clip move moves the whole track content; overlapping independent clips render in core ClipTrack but the GUI model keeps one rendered buffer per track |
| src/effects/builtin_collection | core dsp, dsp_extra, effects, effects2, spectral | Implemented | Full inventory below |
| src/effects, VST, VST3, LV2, Audio Unit, Vamp, Nyquist hosts | core compat scan, core nyquist | Partial | Nyquist subset interpreter works. CLAP/VST3/LV2/LADSPA/VST2 discovery and LV2 parameter metadata work; native hosting does not, processing reports that honestly. See Extensibility |
| src/importexport, au3/modules/import-export | core io, encode, metadata | Partial | Import WAV, MP3, FLAC, OGG, AIFF, M4A/AAC/ALAC. Export WAV, MP3, FLAC, OGG, AIFF with metadata. No Opus, MP2, WMA, FFmpeg custom |
| src/project, au3/libraries/au3-project, au3-project-file-io | core project, compat | Partial | Own .ruaudacity format, .aup3 and .aup4 import. No .aup3 export |
| src/projectrecovery | GUI autosave | Partial | Timed autosave plus Tools > Recover Autosave. No per-project recovery database |
| src/spectrogram, au3-wave-track-fft | core spectral, GUI | Implemented | Per-track spectrogram, log frequency, frequency selection drag, Spectral Delete and Spectral Filter |
| src/macromanager | core advanced macros, GUI | Partial | Macro manager, bundled Fade Ends and MP3 Conversion, save/load, script runner CLI. Macro command set is a subset of Audacity scripting commands |
| src/preferences | core advanced Preferences, GUI dialog | Partial | Devices, Playback, Recording, Quality, Interface, Tracks, Import/Export, Shortcuts categories, persisted, themes, shortcut customization for main actions |
| src/au3cloud, MuseHub, update checks | core compat update check | Partial | Help > Check for Updates queries GitHub releases. Cloud save and audio.com are a proprietary service and are not implemented |
| au3/libraries/au3-track, au3-wave-track, au3-channel | core model | Implemented | Tracks, channels, gain, pan, mute, solo, offset, clips, envelopes, realtime stack |
| au3/libraries/au3-label-track | core model markers, GUI label editor | Implemented | Rename, delete, move labels, finder labels |
| au3/libraries/au3-note-track, au3-time-track | core midi, GUI | Partial | MIDI import, piano-roll view, synth playback, MIDI export, mute/solo/gain. Time track tempo map drives ruler beat lines; it does not time-stretch audio |
| au3/libraries/au3-track-selection, au3-time-frequency-selection | GUI selection | Implemented | Time selection plus spectrogram frequency selection |
| au3/libraries/au3-wave-track-paint | GUI waveform painter, peak cache | Implemented | Blue waveform, peak and RMS per pixel column |
| au3/libraries/au3-audio-io, au3-audio-devices, au3-mixer | audio_engine, core mix | Implemented | Mixdown with gain, pan law, mute, solo, envelopes, realtime stack |
| au3/libraries/au3-effects, au3-realtime-effects | core effects, GUI stack | Partial | Destructive effects plus per-track realtime stack with add, remove, reorder, bypass, parameters, applied in playback and export. Realtime parameter ranges are generic sliders |
| au3/libraries/au3-builtin-effects | core dsp, dsp_extra, effects2, spectral | Implemented | See effect inventory |
| au3/libraries/au3-dynamic-range-processor | core compressor, effects2 | Partial | Compressor, Legacy Compressor, multiband compressor, limiter, lookahead limiter. Not a port of Audacity dynamics |
| au3/libraries/au3-time-and-pitch, SoundTouch, SBSMS | core WSOLA | Partial | Basic pitch and tempo quality |
| au3/libraries/au3-fft | core spectral | Implemented | FFT, STFT, spectrogram, Plot Spectrum graph, noise reduction, LUFS |
| au3/libraries/au3-import-export, au3-file-formats | core io, encode | Partial | See formats below |
| au3/libraries/au3-project-history, au3-transactions | GUI history panel | Implemented | Named undo steps, click to jump |
| au3/libraries/au3-preferences, au3-preference-pages | core advanced, GUI | Partial | See preferences below |
| au3/libraries/au3-theme, au3-theme-resources | GUI themes | Implemented | Light, dark, high contrast |
| au3/libraries/au3-menus, au3-registries | GUI menus | Implemented | Fixed menu structure in Audacity order |
| au3/libraries/au3-nyquist-effects, au3/modules/nyquist | core nyquist | Partial | Subset Lisp interpreter, .ny plug-in loading from the plugins folder into Generate and Effect menus. See limits below |
| au3/libraries/au3-ladspa, au3-lv2, au3-vst, au3-vst3, au3-audio-unit | core compat scan | Partial | Discovery only. Audio Unit is macOS proprietary and not implemented. VST2 licensing and native hosting in a sandboxed process are the blockers for processing |
| au3/libraries/au3-tags | core metadata, GUI editor | Implemented | Title, artist, album, track, year, genre, comments; ID3 in MP3, Vorbis comments in FLAC and OGG |
| au3/libraries/au3-snapping, au3-viewport, au3-screen-geometry | GUI snap guides | Implemented | Snap selection and playhead to labels, clip edges, zero crossings, toggle in View and Preferences |
| au3/modules/scripting | core advanced script runner, CLI | Partial | `ruaudacity script <file>` plus Macros panel script box. No named-pipe scripting API |
| au3/modules/track-ui | GUI track panels | Implemented | Name, close, mute, solo, gain, pan, spectrogram toggle, realtime FX button |

## Generate inventory

| Generator | Status |
| --- | --- |
| Chirp | Implemented |
| DTMF Tones | Implemented |
| Noise | Implemented |
| Pluck | Implemented, Karplus-Strong |
| Rhythm Track | Implemented |
| Silence | Implemented |
| Tone | Implemented |
| Nyquist generate plug-ins | Partial, subset interpreter |

## Effect inventory

| Effect | Status | Notes |
| --- | --- | --- |
| Adjustable Fade | Implemented | Curve exponent, in or out |
| Amplify | Implemented | |
| Auto Duck | Implemented | Control is the mix of other tracks |
| Bass and Treble | Implemented | Shelf filters |
| Change Pitch | Partial | Basic WSOLA |
| Change Speed | Implemented | Resample, pitch follows speed |
| Change Tempo | Partial | Basic WSOLA |
| Click Removal | Partial | Isolated spike repair |
| Clip Fix | Partial | Plateau rounding |
| Compressor | Implemented | Threshold, ratio, makeup |
| Crossfade Clips | Implemented | Equal-power join of the selection halves |
| Crossfade Tracks | Implemented | First track out, second track in over the selection |
| Delay | Implemented | Feedback repeats with tail |
| Distortion | Implemented | Tanh drive |
| Echo | Implemented | Delay, feedback, mix |
| Fade In, Fade Out | Implemented | Linear |
| Filter Curve EQ | Implemented | Drawable log-frequency curve points, FFT-domain gain |
| Graphic EQ | Implemented | 10 bands, 31 Hz to 16 kHz |
| High-Pass Filter | Partial | Shelf approximation |
| Invert | Implemented | |
| Legacy Compressor | Implemented | Threshold, ratio, noise floor, attack, release, makeup in core |
| Limiter | Implemented | Ceiling held in tests |
| Lookahead Limiter | Implemented | Lookahead gain anticipation, ceiling held |
| Loudness Normalization | Partial | K-weighted LUFS with simplified gating and a sample-peak ceiling, not certified BS.1770 true peak |
| Low-Pass Filter | Partial | Shelf approximation |
| Multiband Compressor | Implemented | Three Linkwitz-Riley bands |
| Noise Gate | Implemented | |
| Noise Reduction | Implemented | Get Noise Profile workflow, spectral gating, reduction, sensitivity, frequency smoothing |
| Normalize | Implemented | Peak normalize |
| Notch Filter | Partial | Peaking cut approximation |
| Paulstretch | Partial | Simple granular |
| Phaser | Implemented | Four allpass stages |
| Remove DC Offset | Implemented | |
| Repair | Implemented | Interpolation over the damaged region |
| Repeat | Implemented | |
| Reverb | Partial | Schroeder, basic |
| Reverse | Implemented | |
| Sliding Stretch | Partial | Tempo plus pitch, basic |
| Spectral Delete | Implemented | Frequency selection from spectrogram or dialog band |
| Spectral Filter | Implemented | Gain in the selected band |
| Spectral Edit Multi, Parametric EQ, Shelves | Partial | Covered by Spectral Filter gain; no separate parametric or shelf editors |
| Studio Fade Out | Implemented | Exponential fade |
| Tremolo | Implemented | |
| Truncate Silence | Implemented | |
| Vocoder | Partial | Four band envelope, saw carrier |
| Wahwah | Implemented | Swept peaking filter |
| Shelf Filter | Partial | Covered by Bass and Treble shelves |

## Analyze inventory

| Tool | Status | Notes |
| --- | --- | --- |
| Beat Finder | Implemented | Onset labels |
| Contrast | Implemented | Foreground selection stored, background is the current selection, RMS contrast in dB |
| Find Clipping | Implemented | Count and first times |
| Plot Spectrum | Implemented | Graph window, log frequency, dB grid, peak readout |
| Regular Interval Labels | Implemented | Every 5 seconds |
| Sample Data Export | Implemented | Tab-separated time and channel values |
| Silence Finder | Implemented | Labels at -40 dB, 0.5 s minimum |
| Sound Finder | Implemented | Labels at -40 dB, 0.5 s minimum |

## Formats

Import implemented: WAV, MP3, FLAC, OGG Vorbis, AIFF and AIFC including
24-bit and float, M4A with AAC or ALAC through symphonia, MIDI note
tracks, .aup3 and .aup4 projects. Missing: Opus, MP2, WMA, and the
FFmpeg format zoo.

Export implemented: WAV 16-bit, 24-bit, and 32-bit float; MP3 with
bitrate choice and ID3 tags; FLAC with compression level and Vorbis
comments; OGG Vorbis with quality choice and Vorbis comments; AIFF
16-bit; MIDI for note tracks; Export Multiple by track and by label.
Missing: M4A/AAC export (no encoder), Opus, MP2, WMA, custom FFmpeg.

## Project compatibility

.aup3 import reads the SQLite project database: the XML project
document, wave tracks and clips, sample blocks including float, int16,
packed int24, and silent blocks, label tracks, sample rate, gain, and
pan. It is tested against a synthetic .aup3 fixture built from the
schema. Real-world files with features outside that schema subset may
import partially; the import report says what was found.

.aup4 uses the same SQLite container with a newer document schema in
the audited tree, so the same importer handles it best-effort. If a
future Audacity changes the container, .aup4 import will need a new
parser; that is a known risk, not a silent claim.

## Extensibility

Macros: manager dialog, bundled Fade Ends and MP3 Conversion, macro
text in an Audacity-like command format, save and load macro files,
apply to the project. Scripting: `ruaudacity script <file>` runs the
same command language headless, and the Macros panel has a script box.

Nyquist: a subset Lisp interpreter in core. Supported: defun, let,
setq, progn, if, cond, arithmetic and comparison, lists, osc, hzosc,
noise, and a snd- function subset, *track* and *selection* variables,
and control parameters parsed from .ny headers. Plug-ins load from
~/.config/ruaudacity/plugins and ./plugins and appear in the Generate
or Effect menu by type. Limits: no full Nyquist/XLISP compatibility,
no streaming lazy sounds, no GUI control widgets beyond defaults, and
many Audacity Nyquist plug-ins will fail with an honest error. That is
a good first issue area.

Plug-in hosting: CLAP, VST3, LV2, LADSPA, and VST2 plug-ins are
discovered in the standard folders with `ruaudacity plugins` and
Effect > Plugin Manager, and LV2 parameter metadata is parsed from
.ttl files. Processing audio through native plug-ins is not
implemented: it requires loading native code and implementing each
host API, ideally in a sandboxed process, and faking it would produce
wrong audio silently. The Process button reports exactly that.
Audio Unit is macOS-only proprietary. Vamp analysis plug-ins are not
implemented. Cloud save and audio.com are a proprietary service and
are not implemented. Update check uses GitHub releases of
AunuCore/ruAudacity and fails gracefully offline.

## Editing model

Multi-clip boundaries with split, trim, rename, and Alt+drag move.
Gain and pan automation envelopes with click-to-add points, applied in
playback and mixdown. Realtime effect stack per track. Label editing.
Snap guides. History panel with named steps and click-to-jump.
Autosave with recovery. Recent files persisted. Preferences with
Audacity-like categories, light, dark, and high-contrast themes, and
shortcut customization for main actions. Spectrogram view with
frequency selection. MIDI note tracks with piano-roll view and synth
playback. Time track tempo map driving ruler beat lines.

Missing or partial: draw tool and multi-tool, punch and roll and timer
recording, scrubbing, play at speed, workspace layouts, label export,
independent overlapping clip dragging inside one track in the GUI,
time-stretching from the time track, and the long tail of Audacity
commands built over 25 years.

## Defaults matched

Default project rate 44100 Hz. Light theme by default. Blue waveform
on a near white background with peak and RMS spans, translucent blue
selection, black playhead, green play triangle, red record circle,
yellow stop square, blue pause bars. Gain slider range -36 dB to
+36 dB, pan left to right. Meters green, yellow, red near full scale.
Effect defaults follow common Audacity starting points: Normalize to
-1 dB, Compressor threshold -18 dB at 4 to 1, Noise Gate -40 dB, Echo
250 ms, Loudness Normalization -16 LUFS, Noise Reduction 12 dB
reduction and 6 dB sensitivity.

## Keyboard shortcuts

Space play and pause, Ctrl+O open, Ctrl+S save, Ctrl+E export, Ctrl+Z
undo, Ctrl+Y redo, Ctrl+X cut, Ctrl+C copy, Ctrl+V paste, Delete
delete selection, Ctrl+A select all, Home skip to start, End skip to
end, Ctrl+B add label. Main actions can be rebound in Preferences >
Shortcuts. Audacity has hundreds of assignable shortcuts; full
coverage is missing.

## Honest summary

What matches now: the visible surface and menu structure, transport,
timeline, track panels, selection and frequency selection, core
editing with clips and envelopes, the full built-in generate, effect,
and analyze inventories at basic to good quality, spectrogram and
spectral editing, noise reduction, realtime stacks, macros, scripting,
a Nyquist subset, MIDI and time tracks, WAV, MP3, FLAC, OGG, AIFF, and
M4A import, WAV, MP3, FLAC, OGG, AIFF, and MIDI export with metadata,
.aup3 and .aup4 import, preferences, themes, history, autosave, and
update check. What remains: native plug-in hosting, full Nyquist
compatibility, cloud and audio.com, Audio Unit and Vamp, Opus and
FFmpeg formats, certified loudness metering, high-quality pitch and
tempo, and the long tail of 25 years of Audacity commands.
