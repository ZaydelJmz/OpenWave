---
name: Bug report
about: Report a crash, wrong audio result, or broken workflow in ruAudacity
title: "[Bug] "
labels: bug
assignees: ""
---

## Summary

One or two sentences: what went wrong?

## Version and platform

- ruAudacity version (output of `ruaudacity --version`, or commit):
- How you got it (release download, built from source):
- Operating system and version:
- Audio device, if the bug involves playback or recording:

## Steps to reproduce

1.
2.
3.

If a specific audio file triggers it, describe the file (format,
sample rate, channels, duration) and attach a short sample if you can
share one. If it involves a project, say how the project was created.

## Expected behavior

What should have happened? If this is a parity issue, say what
Audacity does in the same situation, and check
[docs/PARITY.md](../../docs/PARITY.md) first: known missing features
are listed there and are not bugs.

## Actual behavior

What happened instead? Include exact error messages. For wrong audio
results, describe what you hear or measure (for example: output is
silent, clipped, wrong length, wrong pitch).

## Logs

Paste any terminal output here. Running from a terminal
(`ruaudacity` with no arguments, or with the file path) shows errors
that the GUI may only summarize.

```text

```

## Anything else

Screenshots, workarounds you found, or whether it also happens with
the demo project (`ruaudacity --demo`).
