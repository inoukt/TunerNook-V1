# MEDG9.8.1 Live ECU Integration Plan

**Status:** Phase 1 implemented locally in beta.4. Bench milestones are pending.

**Goal:** Let TunerNook read live status and write supported calibration changes for the 2011 Ford Flex MEDG9.8.1 project. The first hardware deliverable is a calibration edit confirmed by ECU readback on the identified bench setup.

**Reference:** The original `TUNERNOOK_LIVE_INTEGRATION_PLAN.md` is preserved in `.superpowers/reference/` in the originating checkout. Treat its compatibility, timing, and recovery claims as hypotheses until independently verified. Use synthetic fixtures in the public repository.

**Architecture:** Keep the live session separate from NookLink and from offline BIN/XDF transactions. Reuse the table UI for staging supported live edits and show their pending, confirmed, or unknown state separately. Use the same status model for replay and bench connections.

## Phase 1 — Offline descriptor and replay

- [x] Add `crates/tuner-app/src/live_ecu.rs` with a versioned, typed profile and synthetic fixtures. Validate the full BIN/XDF identities, dimensions, encoding, and range lengths before binding a profile. Reject unknown schema versions, duplicate IDs, overlapping ranges, overflow, and mismatched document identities. Report the specific field that failed. Require a full ROM hash before claiming compatibility with the proposed base image.
- [x] Add a read-only Live ECU panel in `crates/tuner-app/src/lib.rs`. Replay synthetic battery, selected-map, shadow, and launch-status observations. Show source and freshness, and distinguish disconnected, unavailable, stale, and fault states. Clear displayed values when the profile changes. Replay may update the panel only.
- [x] Test invalid descriptors, stale and out-of-order samples, disconnects, and unchanged BIN/XDF bytes. Run the focused app tests, formatting, and the workspace suite before closing the milestone.

### Profile format and offline walkthrough

Open **Tools → Live ECU…** and choose **Play synthetic demo**. The demo shows battery voltage, map selection, shadow status, and launch status, then marks the last sample stale. Use **Disconnect replay** to clear the reading or **Simulate fault** to exercise the fault state.

To validate your own profile, load the matching BIN and XDF before choosing **Load profile…**. The JSON takes `version: 1`, a display name in `ecu`, full hex digests in `bin_sha256` and `xdf_sha256`, and an `entries` array. Each entry contains the XDF semantic `id`, `rows`, `columns`, `encoding` (such as `u8`, `i16`, or `f32`), `byte_order` (`big` or `little`), `column_major`, and numeric `offset` and `length` for the proposed live range. This version supports packed tables and scalars. The project's original shadow-map descriptor needs a schema mapping before it can be opened here.

## Phase 2 — Bench connection and first live write

- [x] Inspect the first adapter driver on the Windows host. The 32-bit J2534 registry view registers Tactrix OpenPort 2.0 under `PassThruSupport.04.04`. Its `FunctionLibrary` points to `op20pt32.dll`, verified as x86 by its PE header. The installed file reports `1.02.0.4868`. The supplied spec reports a different DLL build (`1.02.4820`) and adapter firmware `1.17.4877`.
- [ ] Start with OpenPort 2.0. Use an x86 Windows helper for the registered DLL and keep driver calls off the app's UI thread. Verify the helper's ABI against the official J2534 header, report the runtime API/DLL/firmware versions, and prove handle cleanup after timeout, cancellation, or helper exit. Test the helper interface with a fake driver before bench use. See [Tactrix J2534 documentation](https://www.tactrix.com/index.php?Itemid=41&catid=41%3Aj2534&format=pdf&id=65%3Awhere-can-i-find-j2534-documentation&option=com_content&view=article) and [Microsoft's Windows bitness rules](https://learn.microsoft.com/en-us/windows/win32/winprog64/running-32-bit-applications).
- [ ] Reproduce the spec's claimed filter-padding behavior with the installed driver before treating it as an OpenPort requirement. Distinguish empty reads and transmit indications from responses. Tie pending responses to the outstanding request and enforce a hard deadline. Record adapter voltage as telemetry and verify its accuracy separately before relying on it for programming decisions.
- [ ] Verify ECU and firmware identity on the isolated bench, then establish a telemetry baseline. Keep I/O off the UI thread and test timeouts, cancellation, adapter removal, and loss of telemetry.
- [ ] Stage and explicitly apply one allowlisted calibration edit through a supported write path. Verify the profile and value limits before sending the edit. Confirm success only after matching readback. A timeout or disconnect during a write produces an unknown result and requires reconciling the ECU state before another write.
- [ ] Verify the intended change and restore the original value on the bench. Test wrong firmware, out-of-range inputs, mismatched readback, and interrupted writes before expanding the allowlist.

## Phase 3 — Expand live tuning for this project

- [ ] Extend the verified write flow to supported tables and scalars. Validate multi-cell edits as a group and test partial failures and restoration before offering them in the editor.
- [ ] Add map selection and launch controls as named milestones. Verify each control's prerequisites, state feedback, interruption behavior, and restoration independently before enabling it.

## Phase 4 — Export and ECU programming

- [ ] Start offline export with a reproducible image check and explicit Save As. Scope ECU programming as a separate workflow with compatibility checks and a bench-verified recovery procedure. Keep programming-voltage controls outside the telemetry and live calibration paths.
