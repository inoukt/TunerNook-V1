# Adding a Live ECU adapter

TunerNook’s Live ECU window, recorder and NookLink view consume the same normalized session. MEDG9.8.1 is the first backend. A second ECU should enter through the adapter interface and reuse the same panel and task permissions.

## Build on the shared session

1. Implement the adapter interface in `crates/tuner-app/src/live_ecu/owner.rs`. Open the ECU session, provide connection metadata, emit normalized samples and status events, and close the transport. Place diagnostic addressing, request framing, timing, retries and any driver helper in the new backend.
2. Publish each supported signal with its unit, source, observation time and quality. A backend can omit unavailable signals. Give torque estimates, external wheel torque, manifold pressure and throttle-inlet pressure distinct identities.
3. Pass the adapter to the common live-session owner. Use the owner’s serialized polling and shutdown path. The recorder and NookLink view then consume the same session and sample IDs. Keep transport bytes and arbitrary memory addresses out of the agent interface.
4. Test the adapter with synthetic replies or events before connecting hardware. Use a different subset of supported signals to exercise unavailable channels, freshness, recording, disconnect, and authorized access to the same recent trace.

The existing protocol reference is [tuner-ui/v1](tuner-ui-ipc.md).

## Calibration capabilities

The read-only adapter can be useful before calibration writes are available. An ECU needs its own verified firmware and profile binding, supported writable tables, units and layout, and a tested readback and recovery procedure before its write capability can be enabled.

For ECUs with a compatible overlay mechanism, `shadow_write.rs` supplies a table transaction driven by a trusted backend layout. The backend defines the active mask, memory regions, byte order and transfer limits. An ECU with a different calibration mechanism implements its own transaction behind the same operator review, apply, readback and Undo interface.

Agent suggestions are expressed as named XDF cells and engineering values. They go through the same capability, provenance, and approval checks as a local edit. The adapter resolves addresses only after approval, on the serialized session. Unknown or mismatched firmware stays read-only.
