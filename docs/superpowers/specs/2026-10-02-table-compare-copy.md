# Table Compare-BIN View and Copy

## Goal

Let a user inspect the already-loaded comparison BIN in the same open table,
then copy its values to the clipboard and paste them into the active BIN after
switching back to the destination view.

## Behavior

- The existing table view selector is the quick action: `Destination`,
  `Compare BIN`, `Δ`, and `%Δ`. It continues to target only the selected map.
- In `Compare BIN` mode, the table title gains `(Compare BIN)` and uses a
  distinct amber accent. Table cells remain read-only; the comparison BIN is
  never edited.
- Cell and range selection is unchanged when switching between views.
- `C` and `Ca` copy the selected source cells or the full source map,
  respectively. `P` and `Pa` are unavailable in comparison views. The user
  switches to `Destination` before pasting, so writes continue through the
  existing destination transaction/undo path.
- Source copying is enabled only when the source uses the exact same XDF as
  the destination. If no separate compare XDF is loaded, the destination XDF
  interprets both BINs. If a separate XDF differs, comparison remains
  viewable, but copying reports why it is unavailable.
- Command-palette, shortcut, and NookLink command availability reflects the
  same edit/paste restrictions as the table controls.
- Copying uses the user's current table display and precision, with the
  existing raw-value fallback for cells whose engineering conversion cannot
  be evaluated.

## Safety

The compare BIN and XDF are read-only. Pasting is rejected while a table is in
any comparison mode, including keyboard, command-palette, context-menu, and
quick-action paths. Pasting after returning to `Destination` edits only the
active BIN through existing transaction handling.

## Verification

Cover source-vs-destination clipboard values, exact-XDF compatibility,
selection preservation, paste gating and destination-only writes, plus a
headless UI regression for the title/accent and compare quick actions. Run the
workspace's documented verification battery.
