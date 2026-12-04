# Table Window Title and Layout Stability — Implementation Plan

Design: [2026-10-02-table-window-title-stability.md](../specs/2026-10-02-table-window-title-stability.md)

## Task 1: Main title, stable table rows, and table minimize

Files: `crates/tuner-app/src/lib.rs`, `crates/tuner-app/src/tests.rs`,
`crates/tuner-app/Cargo.toml`, and the workspace lockfile.

- [x] Add failing tests for title contents and updates, stable `C0` vertical
  position across Destination/Compare BIN/Δ/%Δ at normal and narrow widths, and
  Min-button dock minimize/restore retaining the table and its geometry.
- [x] Update the main viewport title from the current destination document
  basenames, and send title commands only when that text changes.
- [x] Add a Min button wired to the existing dock minimize operation.
- [x] Keep editor/status and action strips in fixed single-line rows for every
  active table mode; preserve narrow-window horizontal accessibility.
- [x] Increment the app beta version and run formatting, app/workspace tests,
  optimized build, and release smoke with the local fixtures.

No commit, tag, push, or release upload is part of this task.
