## Summary

What does this change do, in one or two sentences?

## Parity item

Which item in [docs/PARITY.md](../docs/PARITY.md) does this address
(module, command, generator, effect, analyze tool, or format), and
what is its status after this change: implemented, partial (note the
limits), or still missing? If this is not a parity item (bug fix,
refactor, docs), say so.

- [ ] PARITY.md updated in this pull request, or not applicable
- [ ] README feature list updated, or not applicable
- [ ] docs/BENCHMARKS.md numbers still accurate, or updated

## Implementation notes

Key design choices, and anything a reviewer should look at closely.
If you added a dependency, justify it here: what it replaces, its
license, and its effect on binary size. Confirm the code is your own
original work (or GPL-compatible and credited); no Audacity code,
icons, or artwork.

## Testing

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace`
- [ ] `cargo build --release`

New core behavior has unit tests asserting measurable properties.
For GUI changes, describe how you exercised them manually (demo
project, imported file, recording device if relevant), and attach a
screenshot for visible changes.

## Checklist

- [ ] Core logic lives in `crates/ruaudacity-core` where applicable,
      with no GUI or device dependencies
- [ ] No `unwrap()` on file IO, device, or user input paths
- [ ] Error messages tell the user what to do next
- [ ] No telemetry, network calls, or account requirements added
- [ ] I agree my contribution is licensed under GPL-3.0-or-later
