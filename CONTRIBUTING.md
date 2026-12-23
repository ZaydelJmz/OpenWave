# Contributing to ruAudacity

Thanks for helping. ruAudacity is an independent Rust reimplementation
of the Audacity workflow by AunuCore. It contains no Audacity code,
icons, or artwork, and it is not affiliated with Audacity or Muse
Group. Contributions must keep it that way: write original code
informed by observed behavior and by the parity audit in
[docs/PARITY.md](docs/PARITY.md), never copy code, assets, text, or
artwork from Audacity or any other project whose license is not
compatible with GPL-3.0-or-later.

## Build

Requirements: Rust stable and a C compiler (bundled MP3 encoder and
SQLite). On Linux you also need the ALSA development files for audio
device access (Debian/Ubuntu: `sudo apt-get install libasound2-dev`).

```sh
cargo build --release
```

The binary is `target/release/ruaudacity`. Run it directly, with
`--demo` for the synthesized demo project, or with an audio file path
to open it. The same binary provides the CLI: `ruaudacity info
<file>`, `ruaudacity convert <in> <out.mp3>`, `ruaudacity demo
<out.wav>`, `ruaudacity script <file>`, `ruaudacity plugins`,
`ruaudacity --version`.

The workspace has two crates:

- `crates/ruaudacity-core`: audio model, DSP, effects, editing,
  generate tools, file IO, mixdown, and the project format. No GUI;
  fully unit tested. Most contributions belong here.
- `crates/ruaudacity`: the egui desktop interface, cpal playback and
  recording, and the CLI.

## Test, lint, format

Before opening a pull request, all of these must pass (CI runs the
same commands on Linux, Windows, and macOS):

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release
```

New DSP, editing, generate, analyze, or IO behavior in
`ruaudacity-core` needs unit tests in the same module. Prefer tests
that assert measurable properties (peak level after Normalize, length
after Change Tempo, ceiling held by the Limiter) over snapshot tests.
GUI-only changes should say in the pull request how they were
exercised manually.

## Parity first

The project goal is behavioral parity with the Audacity workflow, in
the open, one audited item at a time. [docs/PARITY.md](docs/PARITY.md)
is the source of truth: every Audacity module, menu command,
generator, effect, analyze tool, and format is listed as implemented,
partial, or missing.

- Pick a missing or partial item from PARITY.md, or open an issue
  proposing one, before starting large work.
- Match Audacity's visible behavior and defaults where PARITY.md
  records them (menu placement, dialog defaults, shortcut, naming),
  but implement it originally in Rust.
- When your change lands, update PARITY.md in the same pull request:
  move the item's status and note any remaining limits honestly.
  "Partial, basic quality" is a perfectly good status; overstating
  parity is not.
- Keep the binary light. New dependencies need justification in the
  pull request (what they replace, their size and license), because a
  small single binary is a headline feature; see
  [docs/BENCHMARKS.md](docs/BENCHMARKS.md). Prefer implementing small
  DSP pieces in `ruaudacity-core` over adding a crate.
- No telemetry, accounts, or cloud calls. The only network use is the
  user-triggered Help > Check for Updates against GitHub releases.
  Everything else works fully offline.

## Good first issues

Derived from the missing and partial items in
[docs/PARITY.md](docs/PARITY.md). Each is scoped to be finishable in
one pull request; comment on or open an issue before starting so work
is not duplicated.

1. **Extend the Nyquist subset** (partial): pick a common Audacity
   .ny plug-in that fails today, add the missing functions to
   `crates/ruaudacity-core/src/nyquist.rs`, and add a test plug-in.
2. **Opus import and export** (missing format): wire an Opus codec
   into `core io` and `core encode` with a round-trip test.
3. **Label export** (missing command): export markers and labels to a
   text file in the common tab-separated label format.
4. **Regular Interval Labels options** (partial): configurable
   interval and label text instead of a fixed 5 seconds.
5. **Independent clip dragging** (partial): drag one clip inside a
   track without moving the whole track content, using the core
   ClipTrack model.
6. **Draw tool** (missing): edit individual samples at high zoom.
7. **Play at speed and scrubbing** (missing transport): variable-rate
   playback through the existing engine.
8. **Certified true-peak metering** (partial): oversampled true peak
   for Loudness Normalization and the meters.
9. **Spectral Edit Parametric EQ and Shelves** (partial): dedicated
   editors on top of the existing spectral filter.
10. **Realtime effect parameter ranges** (partial): per-effect slider
    ranges and units in the realtime stack instead of generic sliders.
11. **M4A/AAC export** (missing format): an AAC encoder path with an
    honest error until one exists.
12. **Workspace layouts** (missing): save and restore panel and zoom
    state.

Larger roadmap items (native CLAP/LV2/VST3 hosting in a sandbox, full
Nyquist compatibility, FFmpeg format coverage, punch and roll
recording) should start with a design issue first.

## Code style

- `rustfmt` defaults, enforced by CI. Run `cargo fmt --all` before
  committing.
- Clippy clean with `-D warnings`; fix warnings instead of allowing
  them, unless an `#[allow(...)]` carries a comment explaining why.
- Core logic goes in `ruaudacity-core` with no GUI or device
  dependencies, so it stays unit testable. The GUI crate calls into
  core; core never calls into the GUI.
- Functions that process audio take and return plain sample buffers
  and parameters, and document units (Hz, dB, seconds, samples) in
  parameter names or doc comments.
- Error handling: return `Result` with a message a user can act on.
  No `unwrap()` on file IO, device access, or user input paths;
  graceful errors when no audio device exists are a feature.
- Comments explain why, not what. Keep them short and in English.
- Commit messages: imperative summary line, then a short body if the
  change needs context. Reference the PARITY.md item when applicable.

## Pull requests

Use the pull request template. In particular: state which PARITY.md
item the change addresses, how it was tested, and whether PARITY.md,
the README feature list, or the benchmarks need updating. Small,
focused pull requests review fastest.

## License

ruAudacity is licensed under GPL-3.0-or-later. By contributing, you
agree that your contribution is licensed under the same terms. Only
contribute code you wrote yourself or that is already available under
a GPL-compatible license, and say so in the pull request if you adapt
anything.
