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
| au3/libraries/au3-effects, au3-realtime-effects | core effects, GUI sidebar | Partial | Destructive effects plus per-track realtime stack and master stack in a left sidebar (power toggles, Add effect menu by format, add, remove, reorder, bypass, parameters), applied in playback and export, persisted in the project file. Realtime parameter ranges are generic sliders |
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
| au3/modules/track-ui | GUI track panels | Implemented | Close, truncated name, collapse chevron, `...` menu with waveform/spectrogram/multi-view switching, Mute/Solo, full-width Effects button opening the realtime sidebar, round-thumb gain and pan sliders |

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

## Visual parity check (2026-12-23)

Method: the official Audacity 4.0.2 Linux x86_64 AppImage
(73,726,456 bytes, size verified) was extracted and run under Xvfb at
1280x800; first-launch dialog, empty editor, editor with our demo WAV
loaded, and the Home tab were screenshotted and viewed directly.
ruAudacity was screenshotted empty and with `--demo` at the same size.
Aunu's own screenshot of his older Windows Audacity (classic 3.x layout)
was used as the primary editor reference alongside Audacity 4.

Differences found before fixes: no Home/Project tabs or start screen;
no tools/zoom/edit toolbar grids, no Audio Setup / Share Audio / Get
Effects buttons; meter scale -60..0 instead of -54..0 with extra
Output/Input blocks; ruler in `00:00:00.500` format instead of plain
seconds, no green playhead triangle; track panel with name left and X
right, no collapse chevron or `...` menu, no full-width Effects button,
square slider thumbs; light-blue waveform on white instead of solid
purple-blue on pale lavender, no clip title or `...` inside the clip,
no black selected border; light empty area instead of dark slate;
bottom bar was plain text with no Tempo, Time Signature, Snap, big dark
clock, play-at-speed, or Actual Rate.

Fixes applied: Home/Project tab row with Workspace preset, Share audio
(opens Export, no cloud) and Audio setup (opens Devices preferences);
Home screen with sidebar, Projects heading, search, New & recent /
Cloud tabs, New project and Demo cards, Recent list, New / Open other;
large square transport (Pause, Play, Stop, Skip Back, Skip Forward,
Record, Loop); tools grid (Selection, Envelope, Draw, Multi), zoom
grid, edit toolbar (Cut, Copy, Paste, Trim, Undo, Redo); Audio Setup,
Share Audio, Get Effects buttons; horizontal recording/playback meters
with -54..0 scale; plain-seconds ruler with green playhead triangle;
track panel with close X, name, collapse chevron, `...` menu, Mute and
Solo side by side, full-width Effects button, round-thumb gain and pan
sliders on light blue-gray; solid purple-blue waveform on pale lavender
clip with clip title top-left, `...` top-right, amplitude scale per
channel, black border on the selected track; dark slate empty area;
bottom bar with Tempo, Time Signature, Snap checkbox and division,
large dark `00 h 00 m 08 s` clock, Selection start/end fields,
play-at-speed slider with play button, status bottom-left and
`Actual Rate` bottom-right. Tempo and snap division drive the beat
grid, play-at-speed controls playback rate, the big clock shows the
playhead.

Quantified match after fixes: 11 of 11 classic menu titles in the same
order (File, Edit, Select, View, Transport, Tracks, Generate, Effect,
Analyze, Tools, Help; Audacity 4 renamed Transport to Record, we keep
the classic name from Aunu's reference); 7 of 7 transport buttons in
the same order and shape; all 6 layout regions present in the same
positions (menu row, tab row, toolbar row, ruler, track panels plus
timeline, bottom bar); Home screen regions (sidebar, heading, search,
tabs, cards, bottom-right actions) match Audacity 4.

Remaining visual differences, honestly: icons are our own egui
primitives, not Audacity artwork, so glyphs differ in detail; fonts are
egui defaults, not Audacity's; Audacity 4's editor is a dark navy theme
with pink clips and a Realtime effects sidebar, while our editor follows
Aunu's classic light reference, so it matches classic Audacity more than
Audacity 4's editor; the Workspace Classic preset is listed but does not
switch layouts yet; Draw and Multi tools set the mode but do not yet
change editing behavior; meter shows recording and playback rows, not
separate L/R playback channels; no horizontal scrollbar thumb above the
bottom bar yet (scrolling works by wheel and drag). This is a close
layout match, not pixel identity.

Follow-up rebuild against a measured teardown catalogue of the
classic editor at 1280x718 (2026-12-24): the Home/Project tab row and
the right-side text buttons now appear on the Home screen only, so
the editor is menu row, toolbar, ruler, tracks, bottom bar, status
row; Home stays reachable via File > Home Screen. Toolbar tools,
zoom, and edit grids use drawn pictogram icons (selection I-beam,
envelope, pencil, multi-tool, magnifiers, scissors, copy, paste,
trim, silence, undo/redo) with hover and pressed states; transport
glyphs are black pause/stop, green play, gray skips, muted red
record. Meters are L/R playback bars with mic/speaker pictograms and
the -54..0 scale. The track panel is name row, Mute/Solo, Effects,
gain and pan only, with view switching in the `...` menu including
multi-view. The waveform is solid #6362d2 on a #ebf2fe clip with a
1/0/-1 amplitude scale, clip title inside, black selected border,
and #313343 empty slate, all sampled from the reference. Realtime
Effects is a left sidebar with power toggle, track name, Add effect
menu (Built-in, VST, VST3, CLAP, LV2, LADSPA, Get more effects
opening the Plugin Manager), bypassable effect list, and a Master
Effects section applied to the mixdown. The bottom bar uses dark
inset clock and selection fields with white digits, and menu rows
are white with a blue highlight at 11-12 px UI type. Remaining
differences: pictograms and fonts are our own egui drawings, not
Audacity artwork or Segoe; the label track row appears when markers
exist; Draw and Multi tools still set mode without changing editing
behavior; realtime parameter sliders use generic ranges.

## Changelog timeline: full Audacity history vs ruAudacity

Audited 2026-12-23 against official release notes (audacityteam.org
changelog archive for 3.0-4.0.2), historical README/changelog text
shipped with old releases back to 1.1.0, the 1.2 manual what's-new, and
the Wikipedia version table as a version/date index only. Descriptions
are summarized in our own words; no changelog text, code, or artwork
was copied. Early-era attribution is written as "introduced/present by
this era" where the exact point release is uncertain.

174 user-facing items from 0.8 (2000) through 4.0.2: 28 implemented,
127 partial, 15 missing, 4 skipped (proprietary/external). Partial is
the honest bucket for most items: the workflow works at basic level, or
the core exists with GUI wiring still pending.

Per era (implemented / partial / missing / skipped):
0.x-1.0: 6/6/0/0 (12); 1.1-1.2: 6/10/0/0 (16); 1.3 beta: 6/12/1/0 (19);
2.0-2.4: 4/23/3/0 (30); 3.0-3.3: 2/13/2/1 (18); 3.4: 2/9/3/0 (14);
3.5: 1/10/1/1 (13); 3.6: 0/10/3/1 (14); 3.7: 1/6/1/1 (9);
4.0: 0/21/1/0 (22); 4.0.2: 0/7/0/0 (7).
0.x–1.0 — 6/6/0/0 (12); 1.1–1.2 — 6/10/0/0 (16);
1.3 beta — 6/12/1/0 (19); 2.0–2.4 — 4/23/3/0 (30);
3.0–3.3 — 2/13/2/1 (18); 3.4 — 2/9/3/0 (14);
3.5 — 1/10/1/1 (13); 3.6 — 0/10/3/1 (14);
3.7 — 1/6/1/1 (9); 4.0 — 0/21/1/0 (22); 4.0.2 — 0/7/0/0 (7).

## Full-history timeline (0.x–3.3, before the detailed 3.4+ tables)

The tables below cover the eras before 3.4, grouped by major era.
Wording is deliberately "introduced / present by this era" where the
exact point release is not certain from the sources checked; the
Wikipedia version-history table was used only as an index of versions
and dates, with feature detail cross-checked against Audacity's own
changelog archive (3.0 onward), the historical README/changelog text
shipped with old releases, and the 1.2 manual's what's-new section.
Detailed per-version tables for 3.4–4.0.2 follow after this timeline.

### Era 0.x–1.0 (2000–2002): first public releases

| Feature (my summary) | Status | Evidence / reason |
| --- | --- | --- |
| Multitrack recording and mixing with per-track gain/pan/mute/solo | partial | Core model + mixdown (`model::Track`, `mix::mixdown`), GUI transport/track panels, cpal engine. Real-hardware recording not verified by the author (PARITY.md). |
| Waveform editing: cut, copy, paste, delete, silence, duplicate, split, undo | implemented | `edit.rs` operations plus GUI history with named steps and click-to-jump. |
| Built-in effects (amplify, fade, normalize, reverse, invert, echo and friends) | implemented | `dsp.rs`, `effects.rs`, `effects2.rs`, `dsp_extra.rs` inventory in PARITY.md, basic-to-good quality. |
| Import/export of WAV, AIFF, MP3, Ogg Vorbis | partial | All four work, plus FLAC/M4A import. No Opus/MP2/WMA/FFmpeg zoo. |
| Project files that reopen a session | partial | Own `.ruaudacity` format plus .aup3/.aup4 import; no Audacity-format export, no legacy .aup import. |
| Label tracks for annotation | implemented | Markers, label editor, finder labels; subtitle export/import core added in this audit. |
| Volume envelopes (automation) | implemented | Gain and pan envelopes in core (`advanced::Envelope`) and GUI, applied in mixdown. |
| Spectrogram view and frequency analysis (plot spectrum) | implemented | `spectral.rs` FFT/STFT/spectrogram/plot spectrum, GUI spectrogram with frequency selection. |
| Nyquist plug-in effects | partial | Subset Lisp interpreter (`nyquist.rs`); many real plug-ins will fail with an honest error. |
| LADSPA and VST plug-in effects | partial | Discovery + LV2 metadata (`compat::scan_plugins`); native processing is the plug-in host agent's work. |
| MIDI file opening (very limited in this era) | implemented | ruAudacity goes further: MIDI import, piano roll, synth playback, MIDI export (`midi.rs`). |
| 16/24/32-bit sample formats | partial | WAV 16/24/float export, float internal processing, sample-format preference; not every format at every depth. |

### Era 1.1–1.2 (2002–2004): the classic form

| Feature (my summary) | Status | Evidence / reason |
| --- | --- | --- |
| Generate / Effect / Analyze menu organisation | implemented | GUI menu order matches Audacity's, full generate/effect/analyze inventories in PARITY.md. |
| Mixer toolbar, per-track gain and pan controls, level meters | implemented | GUI transport meters and track panels; core gain/pan in mixdown. |
| Time tracks (playback speed varying over time) | partial | Tempo map drives ruler beat lines; it does not time-stretch audio (PARITY.md). |
| Multi-tool and draw/envelope/select tool modes | partial | Envelope editing exists; draw-tool sample editing core added in this audit (`historical_features::draw_sample/draw_sample_line`), GUI tool modes missing. |
| Vertical zoom and track height resizing | partial | Core track view state added (`TrackViewState` height/collapse); GUI vertical zoom not evidenced. |
| Editable keyboard shortcuts | partial | Main actions rebindable in Preferences; Audacity has hundreds, full coverage missing. |
| Find zero crossings / snap to zero crossings | implemented | GUI snap includes zero crossings; core `find_zero_crossing` added in this audit. |
| Effect preview before applying | partial | Realtime stack acts as preview for stackable effects; destructive-effect preview dialog behaviour not verified. |
| Compressor, change pitch, change tempo/speed | implemented | Basic quality: `dsp::compressor`, WSOLA pitch/tempo, resample speed. |
| Repeat last effect | partial | Core `LastEffect` added in this audit; GUI command wiring pending. |
| Export multiple (by track/label) | implemented | GUI export multiple plus core segment planning added in this audit. |
| Metadata editing for exports | partial | Title/artist/album/track/year/genre/comments; ID3 and Vorbis comments embedded, WAV/AIFF metadata not embedded. |
| Align tracks and groups of tracks | partial | Core alignment/sorting added in this audit (`align_track_starts/ends/end_to_end`, `sort_tracks_by_name/by_start`); GUI commands pending. |
| Per-track playback rate, live-resampled to project rate | partial | Core resampling added (`resample_channels`, `resample_track`); GUI per-track rate control missing. |
| Stereo-to-mono and mono-to-stereo conversion | implemented | `Effect::StereoToMono/MonoToStereo`, tested. |
| Selection bar showing/controlling the selection | partial | GUI selection toolbar exists; precise typed start/end/length editing not verified. |

### Era 1.3 beta (2005–2011): clips, chains, recovery

| Feature (my summary) | Status | Evidence / reason |
| --- | --- | --- |
| Multiple clips per track, clips movable between tracks | partial | Core `advanced::ClipTrack` renders overlapping clips; GUI keeps one rendered buffer per track (PARITY.md), the main remaining clip-model gap. |
| Collapse/expand tracks | partial | Core `TrackViewState::toggle_collapsed` added; GUI wiring pending. |
| Improved label tracks (overlapping and region labels, draggable edges) | partial | Point markers + region conversion core (`markers_to_regions`); overlapping/region label editing in GUI limited. |
| Batch processing / Chains (later Macros), CleanSpeech mode | partial | Macro manager + bundled macros + script runner; core batch application added (`batch_apply_macro`). No CleanSpeech simplified mode. |
| Cut lines (restore audio cut from a clip) | partial | Core `CutLine::cut/restore` added and tested; GUI cut-line display pending. |
| Autosave and automatic crash recovery | partial | Timed autosave plus Recover Autosave; no per-project recovery database. |
| Timer recording (scheduled start/duration) | partial | Core plan validation added (`TimerRecordPlan`); engine scheduling/GUI missing (PARITY.md). |
| Repair and equalisation improvements | implemented | Repair interpolation, Filter Curve EQ, Graphic EQ, shelves (PARITY.md). |
| FLAC support; optional FFmpeg formats (WMA/AAC/AC3 and friends) | partial | FLAC import/export works. FFmpeg integration missing; M4A/AAC/ALAC import via symphonia only, no AAC export. |
| Sound Finder / Silence Finder labelling | implemented | `dsp_extra::find_sounds/find_silences`, GUI analyze entries. |
| Truncate Silence | implemented | `dsp_extra::truncate_silence` with multi-track handling in GUI effects. |
| DTMF, chirp, pluck, rhythm, noise, tone, silence generators | implemented | Full generate inventory in PARITY.md (`generate.rs`, `dsp_extra::dtmf/rhythm_track`, `effects2::pluck`). |
| Project dependencies dialog (aliased external files) | missing | ruAudacity embeds audio in its project format, so there are no aliased-file dependencies to manage; the dialog itself does not exist. |
| Undo history window | implemented | Named history steps, click to jump (GUI + `advanced::History`). |
| Restructured preferences with categories | partial | Devices/Playback/Recording/Quality/Interface/Tracks/Import-Export/Shortcuts categories, persisted; subset of Audacity's pages. |
| Export-multiple numerical prefix and name handling | partial | Core segment planning sanitises and dedupes names; numerical-prefix option not in GUI. |
| List-of-files (.lof) import | partial | Core parser added (`parse_list_of_files` with offsets); GUI import wiring pending. |
| Contrast analyser | partial | Core measurement added (`contrast_db`); GUI contrast workflow exists at basic level. |
| Sample data export | implemented | `compat::export_sample_data`, GUI analyze entry. |

### Era 2.0–2.4 (2012–2020): maturity

| Feature (my summary) | Status | Evidence / reason |
| --- | --- | --- |
| 2.0: improved EQ/noise removal/normalize, vocal remover, GVerb-style reverb | partial | Noise reduction with profile workflow, EQ family, Schroeder reverb, centre/side vocal reduction core. Quality is basic, not a port. |
| 2.0: Sync-Lock tracks (labels/clips move with edits) | partial | Core marker shifting added (`shift_markers_after`); full sync-lock editing semantics in GUI missing. Removed again in Audacity 4.0 in favour of ripple variants, which core also supports. |
| 2.0: device toolbar, mixer board with per-track meters | partial | Device preferences and transport meters exist; no mixer board window. |
| 2.0: on-demand (aliased) import of WAV/AIFF | missing | Imports always decode into memory; no aliased/on-demand mode. |
| 2.0: VAMP analysis plug-ins | missing | Not implemented (PARITY.md). |
| 2.1: real-time preview of some effects | partial | Realtime effect stack previews stackable effects live; destructive dialogs do not all preview in real time. |
| 2.1: saving/loading effect presets across sessions | partial | Core preset text format added (`EffectPreset::to_text/from_text`) plus compressor presets; unified preset UI missing. |
| 2.1: scrubbing | partial | Core scrub grain rendering added (`render_scrub_grain`); GUI scrub tool/engine wiring missing (PARITY.md). |
| 2.2: themes and waveform colourways | partial | Light/dark/high-contrast themes; core colourways added (`waveform_colorways`); no custom-theme loading. |
| 2.2: MIDI playback | implemented | Note tracks with synth playback, piano roll, mute/solo/gain. |
| 2.2: frequency selection and spectral edit effects | implemented | Spectrogram frequency selection, Spectral Delete/Filter; parametric/shelf spectral editors only partial (PARITY.md). |
| 2.2: play-at-speed with loop and cut preview | partial | Core play-at-speed rendering and `cut_preview` added in this audit; GUI transcription toolbar missing. |
| 2.3: punch-and-roll recording | partial | Core punch-in replacement with crossfades added (`punch_in_replace`); recording-engine punch flow missing. |
| 2.3: macros substantially extended, macro palette, key-bound macros | partial | Macro manager, save/load, script CLI; command set is a subset, no palette/key binding verified. |
| 2.3: scripting pipe for external control (2.3.2+) | partial | Headless script runner and macro script box exist; no named-pipe API. |
| 2.3: pinned playhead / continuous scrolling | partial | Core scroll arithmetic added (`pinned_playhead_scroll_sec`); GUI behaviour not verified. |
| 2.4: loudness normalisation and RMS measurement | partial | LUFS measurement/normalisation with simplified gating; core RMS normalisation + measurement added (`rms_normalize_channels`, `measure_rms_db`). Not certified true-peak. |
| 2.4: noise gate and spectral delete effects | implemented | `dsp::noise_gate`, `spectral::spectral_delete`. |
| 2.4: multi-view (waveform and spectrogram together) | partial | Per-track spectrogram toggle exists; true side-by-side multi-view not evidenced. |
| 2.4: Opus export on some platforms | missing | Opus missing entirely; codec decision for coordinator. |
| 2.4: microfades at clip boundaries | partial | Core `apply_microfades` added; automatic application in GUI editing pending. |
| 2.4: Filter Curve EQ and Graphic EQ as separate effects | implemented | Both in `effects2.rs` with GUI editors. |
| Loop recording and overdubbing (matured across 2.x) | partial | Core loop-take splitting and overdub mixing added (`split_loop_takes`, `overdub_mix`); engine/GUI recording modes missing. |
| Software playthrough and latency correction | partial | Playthrough preference exists; core latency shifting added (`apply_latency_correction`); hardware latency measurement missing. |
| Join/disjoin clips, detach at silences | partial | Core `join_clips` and `detach_clip_at_silences` added; GUI commands pending. |
| Mix and render to a new track | partial | Core `mix_and_render` added; GUI command wiring pending. |
| Labels during playback, seek shortcuts, zoom toggle/fit, timeline quick play | partial | Core queries/arithmetic added (`label_at_time`, `next_label`, `seek_target`, `ZoomToggle`, `zoom_fit_px_per_sec`, `quick_play_range`); GUI shortcut coverage is partial. |
| Waveform dB scale / linear-dB ruler | partial | Core scale conversion added (`amplitude_to_db_scale`); GUI ruler options limited. |
| Dither on export | partial | Core TPDF dither added (`apply_tpdf_dither`); encoders do not apply it yet. |
| Accessibility of tracks/selections by keyboard | partial | Keyboard shortcuts for main actions; no accessibility audit. |

### Era 3.0–3.3 (2021–2023): single-file projects, realtime effects

| Feature (my summary) | Status | Evidence / reason |
| --- | --- | --- |
| 3.0: .aup3 single-file SQLite project format | partial | .aup3 import works best-effort (`compat::import_aup3`); ruAudacity saves its own format, no .aup3 export. |
| 3.0: crash reporting and optional update checking | partial | Update check via GitHub releases implemented (`compat::check_for_updates`); no crash-report upload. |
| 3.0: Label Sounds replaces Sound/Silence Finder | implemented | Equivalent finders and label generation exist. |
| 3.1: clip handles replacing the time-shift tool, smart (non-destructive trim) clips | partial | Core clip split/trim/move plus non-destructive transform metadata; GUI clip handles/smart-clip trimming limited by one-buffer-per-track model. |
| 3.1: improved playback looping | partial | Loop playback exists in GUI/engine; loop-region editing quality not audited. |
| 3.1: context menus in more places | partial | Menus exist; coverage not audited against 3.1. |
| 3.1: spectrogram defaults (mel scale, wider range, larger window) | partial | Spectrogram exists with log frequency; exact default parity not claimed. |
| 3.2: realtime effect stack per track | implemented | `advanced::EffectStack` with add/remove/reorder/bypass/parameters, applied in playback and export; generic parameter sliders. |
| 3.2: VST3 support | partial | Discovery works; native hosting is the plug-in host agent's work. |
| 3.2: share audio to audio.com | skipped | Proprietary service; local export instead. |
| 3.2: streamlined interface, zoom tool removed | partial | Own egui interface; zoom via GUI controls. Interface parity is approximate by design. |
| 3.2: M4A/AAC export bitrate honoured | missing | No AAC encoder; M4A export not offered. |
| 3.3: more built-in effects realtime-capable | partial | Stack reuses the destructive effect set non-destructively; not every effect is suitable/verified in realtime. |
| 3.3: Shelf Filter effect | partial | Covered by Bass and Treble shelves; no separate shelf editor (PARITY.md). |
| 3.3: beats-and-measures preview with time-signature toolbar | partial | Beat ruler + tempo map exist; ruler-mode switch and toolbar missing (see 3.4 row). |
| 3.3: linear (dB) vertical ruler | partial | Core dB scale conversion added; GUI ruler choice missing. |
| 3.3: FFmpeg 6 support | missing | No FFmpeg integration at any version. |
| 3.3: avoiding unnecessary dither | partial | Core TPDF dither exists but is not wired into encoders, so dither policy is currently "none". |

## Audacity 3.4

| Feature (my summary) | Status | Evidence in ruAudacity |
| --- | --- | --- |
| Musical ruler: switch between clock time and beats/measures, beat grid, snap clips to beats | partial | Beat lines exist: core `advanced::TempoMap::ruler_beat_positions`, GUI ruler draws them from `project.tempo_points`. No ruler-mode switch and GUI snapping (`snap_frame` in main.rs) targets markers/clip edges/zero crossings, not beats. Core `changelog_features::SnapSettings` (beat/frame/sample snapping) added in this audit, GUI wiring pending. |
| Non-destructive clip time-stretching from the clip edge, pitch preserved, music-tuned algorithm | partial | Destructive WSOLA existed (`dsp::time_stretch_wsola`, Change Tempo effect). This audit added non-destructive metadata + rendering: `changelog_features::ClipTransform` (`stretch_ratio`, `render_clip` leaves source untouched). Quality is basic WSOLA, not a music-tuned algorithm, and there is no edge-drag UI yet. |
| Unified exporter window: format, sample rate, custom channel mapping (5.1/7.1), native file browser | partial | Export exists by extension with options (`encode::ExportOptions`, GUI File menu export entries, native dialogs). No single exporter window and no export sample-rate choice. Custom mapping core added: `changelog_features::map_channels`, `stereo_to_5_1_mapping`, `stereo_to_7_1_mapping`, `downmix_to_stereo`. |
| MP3 export always joint stereo | implemented | Was implicit before; this audit made it explicit in `encode::encode_mp3_bytes` (`Mode::JointStereo` for stereo, `Mode::Mono` for mono). |
| Simplified pasting behaviour | partial | `edit::paste_at` adapts channel counts; GUI paste creates a track when nothing is selected. Pasting files from the OS clipboard is missing (see 3.6). |
| Simplified stereo tracks: channels share clip boundaries and sample rate | partial | `model::Track::new` normalises channel lengths; one sample rate per track. But GUI clips are metadata over one buffer per track (PARITY.md), so true per-clip stereo behaviour is limited. |
| Dedicated trim/stretch mouse cursors | missing | No cursor-shape handling for clip edges in the GUI at baseline. UI-only item for the GUI agent. |
| Importing audio no longer changes the project sample rate | partial | GUI import resamples later imports to the project rate, but the first imported track still sets `project.sample_rate`. Needs a one-line GUI change to fully match. |
| Perceptually uniform spectrogram colours (named colormap) | partial | Spectrogram exists (`spectral::spectrogram`, GUI spectrogram view, spectral editing). The colour mapping is the GUI's own and is not verified perceptually uniform. |
| New defaults: time-signature toolbar shown, multi-track solo, wider time-track range | partial | Multi-track solo works (`mix::mixdown` honours any solo set). Tempo points are editable (Tracks > Tempo Map) but there is no always-visible time-signature toolbar; time track does not stretch audio (PARITY.md). |
| Clicking a clip border no longer merges clips | implemented | No merge-on-click exists; clips split/trim/move as separate objects (`advanced::ClipTrack`). |
| Built-in Opus support | missing | PARITY.md states Opus import/export missing; symphonia features enabled in core `Cargo.toml` do not include Opus. Needs a codec dependency decision by the coordinator. |
| Gapless ("nogap") metadata honoured | missing | No gapless metadata handling in `metadata.rs` / `encode.rs`; MP3 export writes ID3v2.3 only. |
| Accessibility fixes (VST2 GUI toggle, window control IDs for screen readers) | partial | egui-based GUI; no screen-reader audit has been done. Native plug-in GUIs are the plug-in host agent's area. |

## Audacity 3.5

| Feature (my summary) | Status | Evidence in ruAudacity |
| --- | --- | --- |
| Cloud project saving to audio.com (share, collaborate, version restore) | skipped | Proprietary service. PARITY.md already records cloud/audio.com as not implemented; "Share audio" in the GUI honestly maps to local export. |
| Automatic tempo detection for imported loops (audio analysis + tempo tags / "123 bpm" in file name), auto-align to project tempo, preference to disable | partial | Missing before this audit. Core added: `changelog_features::parse_bpm_from_text`, `detect_tempo_bpm` (onset-envelope autocorrelation, 40–240 BPM, with confidence), `loop_tempo_bpm`, `ClipTransform::for_tempo`; preference added: `advanced::ImportExportPrefs::auto_tempo_detection` (persisted). Still missing: reading acidizer-style tempo tags from file metadata (no tempo field in `model::MetadataData`), and GUI auto-align on import. Estimator can pick double/half tempo on dense mixes. |
| Non-destructive clip pitch shifting (keyboard and a pitch-and-speed dialog), on-clip indicator | partial | Destructive Change Pitch existed (`dsp::pitch_shift`). Core added: `ClipTransform::pitch_semitones` + `render_clip` + `indicator_label`. No Alt+arrow handling or dialog in the GUI yet. |
| Preference to skip plug-in scanning | partial | Preference added in this audit: `advanced::Preferences::skip_plugin_scan` (persisted in key=value format, round-trip tested). GUI/startup must honour it; plug-in scanning itself is `compat::scan_plugins` (host agent's area). |
| Clip overflow menu plus speed/pitch indicators on clips | partial | Indicator text core added (`ClipTransform::indicator_label`). No clip overflow menu in the GUI at baseline. |
| Labels as subtitles: export WebVTT and SubRip, import SubRip | partial | Missing before (PARITY.md listed label export missing). Core added: `changelog_features::LabelRegion`, `markers_to_regions`, `export_labels_webvtt`, `export_labels_subrip`, `import_labels_subrip`, plus `import_labels_webvtt` as a bonus; round-trip tested. GUI menu wiring pending. Note markers are points, so region ends come from the next marker / project end. |
| Reworked plug-in manager (simpler, filterable, search) | partial | A plug-in manager exists (Effect menu, `compat::scan_plugins`, LV2 parameter metadata). Search/filter UI not evidenced at baseline; native hosting is another agent's work. |
| Accessibility improvements | partial | As 3.4: no accessibility audit yet. |
| Vertical zoom keeps the zero line centred | missing | No vertical-zoom implementation evidenced in the GUI at baseline. UI-only. |
| Timeline options menu: ruler mode, loop and playhead behaviour settings | partial | Snap toggle and loop playback exist in GUI/preferences; no ruler-mode switch or playhead-behaviour settings. |
| Removal of niche features (printing, screenshot tool, karaoke view, several preference pages) | implemented | By absence: ruAudacity never had printing/screenshot/karaoke. Nothing to add; recorded so the removal is not mistaken for a gap. |
| Vocal reduction/isolation effect removed in favour of OpenVINO ML plug-ins | partial | Simple centre/side separation core added: `changelog_features::separate_center_side`, `center_isolate`, `side_isolate`, `mid_side_encode/decode`. This is the classic stereo trick, honestly documented as not ML stem separation. OpenVINO-style ML separation/transcription is missing (external models/plug-ins; a stub would be dishonest). |
| Export-multiple honours mono/stereo choice; metadata editor "set as default" fix | partial | Export multiple by track and by label exists in the GUI, and this audit added core planning (`export_segments_by_track`, `export_segments_by_label`, name sanitising/dedup). No mono/stereo export choice or metadata-defaults feature. |

## Audacity 3.6

| Feature (my summary) | Status | Evidence in ruAudacity |
| --- | --- | --- |
| Master effects: an effect stack for the whole project | implemented | Master stack in the Realtime Effects sidebar ("Applies to all tracks", power toggle, Add effect by format, bypass/reorder/remove/parameters), applied to the stereo mixdown in playback and every mix export, persisted in the project file (format v3; v2 files still load). Core `changelog_features::MasterEffects` also remains. |
| New compressor and limiter, gain-reduction history in realtime use, factory presets | partial | Compressor, legacy compressor, multiband compressor, limiter, lookahead limiter already existed (`dsp::compressor`, `effects2::legacy_compressor/multiband_compressor/lookahead_limiter`). Core added: `compressor_gain_reduction_db`, `limiter_gain_reduction_db`, `compressor_presets`. Algorithm is ruAudacity's own, not a port; GR display UI pending. |
| New light/dark themes, previous theme kept as Classic, custom themes | partial | Light, dark, high-contrast themes exist (`advanced::Theme`, GUI). No Classic theme and no user custom-theme loading. |
| Performance improvements on large projects/screens | partial | Peak cache exists (`peaks.rs`, GUI cache). No comparative benchmark; PARITY.md does not claim parity here. |
| FFmpeg 7 support (wide format import/export) | missing | No FFmpeg integration; formats are WAV/MP3/FLAC/OGG/AIFF/M4A import and WAV/MP3/FLAC/OGG/AIFF/MIDI export (PARITY.md). Bundling/linking FFmpeg is a coordinator decision (licensing, size). |
| Paste audio files from the OS clipboard | missing | Internal clipboard only (`edit::copy_range/cut_range/paste_at`, GUI clipboard field). Needs GUI clipboard-file handling. |
| Alternative waveform colours themeable via custom themes | partial | Core colour model added: `changelog_features::RgbColor` (hex parse/format, clip palette). No custom-theme system to consume it yet. |
| Scripting: get-info for the current selection | partial | Script runner and macros exist (`advanced::run_script`, `apply_macro`) but had no selection query. Core added: `changelog_features::selection_info`. Wiring it into the script language is a small follow-up. |
| Export selected audio command | partial | Export selected track exists in the GUI; core slicing added: `changelog_features::slice_channels`. A selection-range export command in the GUI is still missing. |
| Raw import offsets above 2 GB | partial | Raw import was missing entirely. Core added: `changelog_features::import_raw_bytes` with `RawImportOptions` (u8/i16/i24/i32/f32/f64, endianness, `u64` offset checked not truncated), tested including a >2 GB offset error. File-streaming import and GUI dialog pending. |
| Redesigned what's-new dialog | missing | No what's-new dialog. UI-only. |
| View option to show/hide RMS in waveforms | partial | RMS band is drawn in the GUI waveform (`peaks::PeakBucket` carries RMS). Preference added in this audit: `advanced::TrackPrefs::show_rms_in_waveform` (persisted). GUI toggle must honour it. |
| OpenVINO AI effects downloadable from inside the app | skipped | External ML plug-ins/models. Not faked; see vocal separation row in 3.5. |
| Macro manager no longer treats parameterless actions as editable | partial | Macro manager exists (bundled macros, save/load, script box). This specific editing behaviour is not verified in the GUI. |

## Audacity 3.7

3.7.0 was described by its own notes as a maintenance release while
4.0 was in development; the rows below are its user-visible changes,
not new headline features.

| Feature (my summary) | Status | Evidence in ruAudacity |
| --- | --- | --- |
| Improved Linux compatibility and startup speed with many audio devices | partial | Linux-first Rust/egui/cpal stack; device handling in `audio_engine.rs` (another agent's file). No comparative startup measurement. |
| Improved light-theme contrast | partial | Light theme exists; contrast not audited against a standard. |
| MP3 quality preset renamed ("Insane" to "Excessive") | implemented | Not applicable as a gap: ruAudacity exposes MP3 bitrate directly (`ExportOptions::mp3_bitrate_kbps`), no such preset name exists. |
| Better non-standard character handling in cloud saving | skipped | Cloud saving is skipped (see 3.5). |
| "Split cut/delete" renamed to cut/delete-and-leave-gap wording | partial | Both behaviours exist in core (`edit::cut_range/delete_range` ripple the timeline; `edit::silence_range` leaves a gap). Menu wording is the GUI agent's call. |
| Pasting no longer moves clips on other tracks | partial | Paste operates on one track (`edit::paste_at`); there is no cross-track clip-moving mode to disable. GUI clip model is one buffer per track (PARITY.md). |
| Adding/removing/reordering realtime effects is undoable | partial | Realtime stack editing exists (GUI panel, `advanced::EffectStack` add/remove/move/bypass) and the GUI snapshots history around panel actions at baseline, but undo coverage of every stack operation is not verified. |
| Opus import no longer shifts audio | missing | Opus itself is missing (see 3.4). |
| Crash/stability fixes (database compacting, realtime stack toggling, stereo cancel, multi-view hitbox, macOS VST preset path) | partial | Different codebase, so these specific bugs do not apply directly. ruAudacity has autosave/recovery and its own test suite; no equivalent crash audit has been run. |

## Audacity 4.0

| Feature (my summary) | Status | Evidence in ruAudacity |
| --- | --- | --- |
| Direct clip selection, multi-clip editing (move/trim/stretch together) | partial | Core clip model exists (`advanced::ClipTrack` split/trim/move/render). This audit added `move_clips` and `trim_clips` for multi-clip operations. GUI still keeps one rendered buffer per track with clip metadata (PARITY.md), so direct multi-clip manipulation in the GUI is the big remaining piece. |
| Clip grouping (groups move/copy/paste/duplicate together) | partial | Core added: `changelog_features::ClipGroup` + `move_clip_group`. Copy/paste/duplicate of groups and GUI selection of groups are not wired. |
| Freer clip placement: move between mono/stereo tracks, overlap replaces instead of blocking | partial | Core added: `adapt_clip_channels` (mono/stereo adaptation) and `move_clip_replacing_overlap` (trims/splits clips underneath), both tested. GUI dragging between tracks pending. |
| Dedicated split tool and split commands (split-cut, split-delete, split at silences, split to new track) | partial | Split clip at playhead and split track exist in the GUI; `advanced::ClipTrack::split_clip`, `edit::split_at`. Core added `split_at_silences_regions`. No dedicated split tool, split-cut/delete variants, or split-to-new-track command. |
| Smarter paste: create track when needed, adapt channel layouts, paste OS clipboard files | partial | Create-track-on-paste and channel adaptation exist; OS clipboard files missing (see 3.6). |
| Alignment guides, sample-boundary snapping, per-project snap settings | partial | Snap guides to markers/clip edges/zero crossings exist in the GUI. Core added per-project `SnapSettings` with sample/beat/frame-rate snapping. Alignment-guide rendering and persistence in the project file pending. |
| Rebuilt interface on Qt with native high-DPI | partial | ruAudacity is egui, not Qt; that is a deliberate stack difference, not a feature to copy. High-DPI behaviour depends on egui/winit. |
| Movable/dockable/floatable toolbars and panels | missing | Fixed egui panel layout at baseline. UI architecture item. |
| Workspaces: saved layouts, Modern/Classic/Music presets | partial | Core model added: `changelog_features::Workspace` with Modern/Classic/Music presets and `RulerMode`. No GUI layout switching or persistence yet. |
| Light/dark/high-contrast themes with accent colours, track colours, clip styles | partial | Themes exist; accent/clip colour model added (`RgbColor`, clip palette). Track/clip colour assignment in model + GUI pending. |
| Home screen with recent projects and preview thumbnails | partial | Recent files exist (`advanced::RecentFiles`, GUI Recent Files menu). Core thumbnail generation added: `waveform_thumbnail`. No home screen. |
| Tool modes removed; context-sensitive envelope/sample-drawing/split | partial | Envelope editing exists (gain/pan envelopes in core and GUI). Sample drawing (draw tool) is listed missing in PARITY.md; split tool missing (above). |
| Sync-Lock removed; explicit leave-gap vs ripple delete/cut/paste variants | partial | Core has both semantics (`edit::delete_range/cut_range` ripple, `edit::silence_range` leaves a gap). Explicit GUI command variants not evidenced. |
| Draggable always-visible playhead, seek during playback without stopping | partial | Playhead/seek exist in the GUI transport; drag-to-seek during playback not verified at baseline (audio engine is another agent's file). |
| Recording starts anywhere, creating a clip at that position; punch-and-roll, lead-in, latency compensation, playthrough, per-track input monitoring | partial | Recording exists via cpal (`audio_engine.rs`); software playthrough preference exists (`advanced::PlaybackPrefs::software_playthrough`). PARITY.md lists punch-and-roll and timer recording missing; record-at-position clip creation not evidenced. |
| Audio setup: system-default devices, refreshable lists, custom channel mapping, follow OS device changes; ASIO on Windows | partial | Device preferences exist (`advanced::DevicePrefs`). Channel mapping core exists for export (`map_channels`); input channel mapping, device-change following, and ASIO are missing. ASIO is Windows/proprietary-SDK territory. |
| Live meters in track headers | partial | Transport meters exist in the GUI; per-track header meters not evidenced at baseline. |
| Consistent preset handling across built-in/destructive/realtime effects | partial | Compressor presets core added; no unified preset system across effects. |
| Plug-in formats VST3, Nyquist, LV2 (Linux), Audio Units (macOS), generated controls when a plug-in has no UI | partial | Nyquist subset interpreter works (`nyquist.rs`); CLAP/VST3/LV2/LADSPA/VST2 discovery and LV2 metadata work, native hosting does not (PARITY.md; host agent's area). Audio Unit is macOS proprietary, skipped. |
| Redesigned spectrogram with guides/rulers, faster rendering | partial | Spectrogram + frequency selection + spectral editing exist. Guide/ruler quality and render speed not audited against 4.0. |
| New .aup4 project format; .aup3 opens/converts, no save-back; older .aup import; thumbnails and extra clip/appearance data stored | partial | Own `.ruaudacity` format plus .aup3/.aup4 import (`compat::import_aup3/import_aup4`), no .aup3/.aup4 export (PARITY.md). Legacy .aup import missing. Project thumbnails: core `waveform_thumbnail` added, not stored in the project file yet. |
| Features absent in 4.0 but present in 3.x (time tracks, MIDI/note tracks, mixer, macros/scripting, VAMP/LADSPA hosting, play-at-speed) | partial | ruAudacity actually has several of these: MIDI note tracks (`midi.rs`, piano roll), time-track tempo map, macros + script runner, LADSPA discovery. Play-at-speed was missing; core rendering added in this audit (`render_play_at_speed`, pitch-preserved or varispeed), GUI control pending. Mixer window and VAMP hosting missing. |

## Audacity 4.0.2

4.0.2 is a patch release: crash and project-corruption fixes plus a
few restorations. Rows group the fixes; ruAudacity is a different
codebase, so the question per row is whether the same user-visible
behaviour is safe/present here.

| Feature (my summary) | Status | Evidence in ruAudacity |
| --- | --- | --- |
| Project-corruption fixes (empty clips, copy between projects, Save-As extension duplication, cross-sample-rate clip moves) | partial | Own project format (`project.rs`) with round-trip tests; cross-rate clip handling core improved via `adapt_clip_channels`, but sample-rate conversion on clip move is not implemented. No corruption-fuzzing has been done. |
| Crash fixes (sample-snapping projects, repeat-last-effect after close, unbound split shortcut, collapsed-clip menu, label stretching) | partial | Specific bugs do not transfer to this codebase. Equivalent surfaces (snap settings, labels, clips) exist; no crash audit run. |
| Automatic saving during recording restored | partial | Timed autosave + recovery exist (GUI, `Preferences::autosave_minutes`). Autosave specifically during recording not verified. |
| Trim/clear-selection/zoom shortcuts restored; PgUp/PgDown timeline scrolling added | partial | Main shortcuts exist and are rebindable for main actions (PARITY.md). PgUp/PgDown scrolling not evidenced at baseline; GUI item. |
| NTSC frame snapping fixed | partial | Core frame-rate snapping added (`SnapSettings::frame_rate`, e.g. 29.97), tested. GUI wiring pending. |
| Metadata fixes (missing fields in some formats, wrong title/artist) | partial | Metadata editor + ID3/Vorbis embedding exist (`metadata.rs`, `encode.rs`). WAV/AIFF export does not embed metadata (documented in `encode.rs`). |
| Playback latency and narrow-window status bar improvements; Linux import fix; CJK text trimming fix | partial | Different UI stack; import works on Linux. Latency and narrow-window behaviour not measured. |

## Appendix: known areas (not attributed to the versions above)

These were checked because they are the areas a user would ask about,
regardless of which Audacity version introduced them. They are not
counted in the version tables.

- Realtime effects / effect stack: implemented per track
  (`advanced::EffectStack`, GUI panel, applied in playback/export);
  master stack core added in this audit.
- Clip speed/pitch/stretch: partial, see 3.4/3.5 rows.
- Label tracks: implemented (markers, label editor, finder labels);
  subtitle export/import core added in this audit.
- Export multiple: implemented by track and by label in the GUI;
  core planning/sanitising added in this audit.
- Spectral editing: implemented (spectrogram, frequency selection,
  Spectral Delete/Filter in `spectral.rs`).
- Themes: partial (light/dark/high-contrast; no classic/custom/accent
  wiring yet).
- Cloud / share audio: skipped (proprietary); local export instead.
- Plug-in manager: partial (discovery + LV2 metadata; hosting is
  another agent's work).
- Macros: partial (manager, bundled macros, script runner CLI;
  command set is a subset).
- Loudness: partial (K-weighted LUFS with simplified gating in
  `spectral::measure_lufs_integrated`, not certified true-peak).
- Tempo/time-signature toolbar: partial (tempo map + beat ruler; no
  always-visible toolbar, time track does not stretch audio).
- Play-at-speed: partial (core rendering added in this audit; no GUI
  control yet).
- Beat finder: implemented (`effects2::beat_finder`, onset labels).
- Transcription / OpenVINO plug-ins: missing, honestly. No ML models
  are bundled and no stub is presented as transcription.
- Stem separation: partial only as centre/side trick added in this
  audit; ML separation missing.
- Sample formats: partial (WAV 16/24/float, MP3, FLAC, OGG, AIFF,
  M4A/AAC/ALAC import; no Opus/MP2/WMA/AAC export).
- Project formats: partial (own format, .aup3/.aup4 import, no
  Audacity-format export, no legacy .aup import).
- Workspaces / home screen / accent colours / clip colours: partial
  (core models added in this audit; GUI pending).
- Non-destructive editing: partial (realtime stacks, envelopes, clip
  transform metadata core; GUI clip model is one buffer per track).
- Automation: implemented for gain/pan envelopes (core + GUI,
  applied in mixdown).
- MIDI: implemented at basic level (import, piano roll, synth
  playback, export) even though Audacity 4.0 dropped it.
- MP3 export improvements: partial (bitrate choice, ID3, joint
  stereo now explicit; no VBR/preset system).
- FFmpeg: missing (see 3.6 row).

## What this audit implemented (core only)

New files `crates/ruaudacity-core/src/changelog_features.rs` and
`crates/ruaudacity-core/src/historical_features.rs`
(registered in `lib.rs`), plus small edits to `encode.rs` (explicit
MP3 joint stereo) and `advanced.rs` (three persisted preferences).
No GUI, plug-in-hosting, `docs/PARITY.md`, commit, or packaging
changes.

1. `ClipTransform` — non-destructive pitch/stretch/speed metadata,
   rendering, tempo alignment, indicator label.
2. Tempo detection — `parse_bpm_from_text`, `detect_tempo_bpm`,
   `loop_tempo_bpm`.
3. `MasterEffects` — whole-mix effect stack with bypass/gain and
   `mixdown_with_master`.
4. Label subtitles — WebVTT/SubRip export, SubRip/WebVTT import,
   marker/region conversion.
5. Centre/side separation — `separate_center_side`, `center_isolate`,
   `side_isolate`, mid/side encode/decode (documented as not ML).
6. Channel mapping — `map_channels`, 5.1/7.1 mappings,
   `downmix_to_stereo`; export-multiple planning
   (`export_segments_by_track/by_label`, `sanitize_export_name`) and
   `slice_channels` for export-selected.
7. Raw PCM import — `import_raw_bytes` with formats, endianness, and
   checked `u64` offsets.
8. Play-at-speed rendering — `render_play_at_speed`.
9. Compressor/limiter gain-reduction history and presets.
10. Multi-clip move/trim, `ClipGroup`, `move_clip_replacing_overlap`,
    `adapt_clip_channels`, `split_at_silences_regions`.
11. Workspace presets, `RgbColor` accent/clip palette,
    `SnapSettings` (sample/beat/frame-rate), `waveform_thumbnail`,
    `selection_info` for scripting.
12. Preferences: `skip_plugin_scan`,
    `ImportExportPrefs::auto_tempo_detection`,
    `TrackPrefs::show_rms_in_waveform` (all persisted, round-trip
    tested).
13. MP3 export explicitly joint stereo.

14. Historical-era core (`historical_features.rs`): RMS
    normalisation/measurement, track alignment/sorting/ordering/
    duplication, clip join and detach-at-silences, cut lines, scrub
    grain rendering, punch-in replacement, latency correction,
    loop-take splitting, overdub mixing, timer-record planning,
    labels-at-playback queries, seek/zoom-toggle/fit/pinned-playhead/
    quick-play arithmetic, waveform dB scale and colourways, track
    view state (height/collapse), mix-and-render, track resampling,
    split-delete, regular interval labels, contrast measurement,
    TPDF dither, microfades, effect presets, draw-tool sample
    editing, zero-crossing search, repeat-last-effect, cut preview,
    sync-lock marker shifting, saved regions, list-of-files parsing,
    and batch macro application.

Tests: 15 new unit tests in `changelog_features::tests`, 9 in
`historical_features::tests`, plus extended preference round-trip
assertions. Full core suite result is reported to the coordinator
with this audit.

## Remaining missing, with reasons

- Cloud saving / share audio / audio.com: proprietary service, skipped.
- OpenVINO transcription and ML stem separation: external models and
  plug-ins; only the honest centre/side trick is implemented.
- Opus and FFmpeg format support: needs a codec/dependency decision
  (licensing and binary size), not a core-only change.
- Native plug-in hosting (VST3/LV2/CLAP processing, Audio Units,
  VAMP): another agent owns hosting; Audio Unit is macOS proprietary.
- GUI wiring for everything added here: clip transform drag/dialog
  and indicators, master-effects panel, subtitle menu entries, tempo
  auto-align on import, raw-import dialog, play-at-speed control,
  workspaces/home screen/accent and clip colours, snap settings UI,
  RMS toggle honouring, skip-scan honouring. The GUI agent owns
  `main.rs`; core APIs above are ready to call.
- True multi-clip GUI model (independent overlapping clips per track
  in the GUI), dockable panels, split tool, sample drawing,
  punch-and-roll/timer recording, mixer window: larger GUI/engine
  work, recorded as partial/missing in the tables.
- Legacy .aup import and Audacity-format project export: format work
  beyond this audit's core scope; import of .aup3/.aup4 already works
  best-effort.
- Accessibility, performance, latency, and crash/corruption audits:
  not run; statuses above do not claim them.

## Native plug-in hosting proof (2026-12-23)

Implemented in `crates/ruaudacity-plugin-host`, wired into the Effect
menu (Native Plug-ins submenu), a generic parameter dialog (sliders
from plug-in metadata with name, range, default, units), destructive
apply to the selection, realtime effect stack slots with bypass,
latency compensation, tail capture, mono/stereo adaptation, honest
per-plug-in errors, and CLI `ruaudacity plugins list` /
`ruaudacity plugins process <plugin> <in.wav> <out.wav> [param=value]`.
Standard folders are scanned per OS (Linux, Windows, and macOS paths
are in code; Windows/macOS are untested on this VM).

Proven with real plug-ins: LSP Plugins 1.2.38 official Linux x86_64
release, a 48 kHz stereo sine (RMS 0.3535, peak 0.5000) processed
through a gain-style LSP plug-in in each format. Measured output
(72,000 frames out, tail included): VST3 RMS 0.0545 peak 0.1250;
CLAP RMS 0.0547 peak 0.1256; LV2 RMS 0.0545 peak 0.1250;
LADSPA RMS 0.0697 peak 0.1250; VST2 RMS 0.0137 peak 0.0314. All five
formats change the audio in the expected direction; none is a passthrough.

Not implemented: Audio Unit hosting (macOS-only, scan paths known,
processing returns an honest error) and Vamp analysis hosting
(documented only). Hosting is in-process, so a crashing plug-in can
crash ruAudacity; an out-of-process sandbox is future work.
