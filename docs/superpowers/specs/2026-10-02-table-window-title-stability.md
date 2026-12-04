# Table Window Title and Layout Stability

## Goal

Keep table cells anchored at a stable vertical position across Destination and
Compare BIN views, provide a clear table Minimize control, and show the active
BIN/XDF filenames in the main application title.

## Behavior

- The main native title remains prefixed by `APP_TITLE` and appends the active
  destination BIN and XDF basenames, for example `BIN: engine.bin · XDF:
  engine.xdf`. Missing documents display `none`. Comparison-source filenames
  do not replace the active destination names. The title is refreshed only
  when the displayed names change.
- Each table window has a compact **Min** button in its controls. It minimizes
  that table through the existing dock state; the table and its saved layout
  remain available from the bottom dock.
- Active tables reserve the same two single-line control rows in Destination,
  Compare BIN, Δ, and %Δ modes: an editor/status row and an action row. The
  controls do not wrap vertically; narrow windows use the existing horizontal
  scrolling behavior. The first cell-grid header therefore stays at the same
  vertical coordinate when the view mode changes or the window is narrow.
- Existing native main-window controls, table dragging/resizing, focus order,
  data-edit rules, and compare-copy behavior remain intact.

## Scope and safety

No document bytes, comparison data, or persisted table geometry are changed by
title updates or minimizing. Minimize reuses `WindowId::Table` and existing
dock restoration. No dependencies or protocol changes are required.

## Verification

Add headless regressions for dynamic main-title content/update behavior, equal
grid-header positions across table modes and widths, and minimizing/restoring a
table without losing its open state or geometry. Run the project verification
battery, including the local-fixture workspace tests and release GUI smoke.
