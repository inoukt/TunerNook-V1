# Table Compare-BIN View and Copy — Implementation Plan

Design: [2026-10-02-table-compare-copy.md](../specs/2026-10-02-table-compare-copy.md)

## Task 1: Add source copy and safe table view affordances

Files: `crates/tuner-app/src/lib.rs`, `crates/tuner-app/src/tests.rs`,
`crates/tuner-app/Cargo.toml`, and the workspace lockfile.

- [x] Add failing tests proving Compare-BIN copy reads source values, mismatched
  exact XDFs block copy, selection survives view changes, compare views reject
  paste, and the table UI labels/highlights the source view.
- [x] Add a source-only clipboard reader using the matched XDF and compare BIN.
- [x] Keep C/Ca available in Compare BIN mode; disable P/Pa and guard every paste
  entry point unless the active table is in Destination mode.
- [x] Add the explicit title/accent cue and preserve selection across mode changes.
  Keep command-palette, shortcut, and NookLink availability consistent with
  compare-mode restrictions.
- [x] Increment the app beta version and run formatting, app tests, workspace
  tests, release build, and the release smoke test with local fixtures.

No automatic commit, tag, or push is part of this task.
