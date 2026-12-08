use super::medg981::{decode_tel1, Diagnostic, Medg981, MEDG_TIERED, TEL1_V2};
use super::telemetry::{Channel, Quality};

#[test]
fn corrected_tel1_decodes_big_endian_channels_and_status() {
    let mut frame = fixture(u32::MAX);
    frame[20..24].copy_from_slice(&1.25_f32.to_be_bytes());
    frame[28..32].copy_from_slice(&39.0_f32.to_be_bytes());
    frame[44..48].copy_from_slice(&0.82_f32.to_be_bytes());
    frame[48..52].copy_from_slice(&f32::NAN.to_be_bytes());
    frame[52..56].copy_from_slice(&1_582_f32.to_be_bytes());
    frame[68..72].copy_from_slice(&177_f32.to_be_bytes());
    frame[91..96].copy_from_slice(&[2, 1, 0, 14, 8]);

    let packet = decode_tel1(&frame, 123).unwrap();
    assert_eq!(packet.frame_counter, Some(u32::MAX));
    assert_eq!(packet.layout, TEL1_V2);
    assert_eq!(packet.value(Channel::Rpm), Some(3125.0));
    assert_eq!(packet.value(Channel::Load), Some(1.25));
    assert_eq!(packet.value(Channel::TipActual), Some(39.0));
    assert_eq!(packet.value(Channel::Lambda), Some(0.82));
    assert_eq!(packet.value(Channel::RailActual), Some(1582.0));
    assert_eq!(packet.value(Channel::Coolant), Some(177.0));
    assert_eq!(packet.value(Channel::ActiveSlot), Some(2.0));
    assert_eq!(packet.value(Channel::LaunchActive), Some(1.0));
    assert_eq!(packet.value(Channel::ManifoldPressure), None);
    assert_eq!(packet.value(Channel::Torque), None);
    assert_eq!(packet.channels[&Channel::Lambda].observed_ms, Some(123));
    assert_eq!(
        packet.channels[&Channel::WotLambda].quality,
        Quality::Unavailable
    );
}

#[test]
fn tel1_rejects_wrong_length_or_magic() {
    let mut frame = fixture(7);
    assert_eq!(
        decode_tel1(&frame[..95], 0).unwrap_err(),
        "TEL1 requires exactly 96 bytes"
    );
    let mut oversized = frame.to_vec();
    oversized.push(0);
    assert_eq!(
        decode_tel1(&oversized, 0).unwrap_err(),
        "TEL1 requires exactly 96 bytes"
    );
    frame[3] = b'2';
    assert_eq!(decode_tel1(&frame, 0).unwrap_err(), "Incorrect TEL1 magic");
}

pub(super) fn fixture(sequence: u32) -> [u8; 96] {
    let mut frame = [0; 96];
    frame[..4].copy_from_slice(b"TEL1");
    frame[4..8].copy_from_slice(&sequence.to_be_bytes());
    frame[8..12].copy_from_slice(&3125_f32.to_be_bytes());
    frame
}

use super::telemetry::{Observation, Packet, Source};
use super::transport::{End, LiveSession};

#[test]
fn accepts_rollover_and_keeps_repeated_and_backward_frames_out_of_capture() {
    let mut live = LiveSession::default();
    live.begin("session-a".into(), Default::default(), 0);
    assert!(live.publish(decode_tel1(&fixture(u32::MAX), 10).unwrap(), 10));
    assert!(live.record(12));
    assert!(!live.publish(decode_tel1(&fixture(u32::MAX), 20).unwrap(), 20));
    assert!(live.publish(decode_tel1(&fixture(0), 30).unwrap(), 30));
    assert!(!live.publish(decode_tel1(&fixture(u32::MAX - 1), 40).unwrap(), 40));
    assert!(live.mark(45));
    live.finish(End::Cancelled, 60);

    let capture = live.capture().unwrap();
    assert_eq!(capture.end, Some(End::Cancelled));
    assert_eq!(capture.samples.len(), 1);
    assert_eq!(capture.samples[0].sequence, 2);
    assert_eq!(capture.markers[0].sample_sequence, Some(2));
    assert!(live.view(60, 1000, 10).is_none());
}

#[test]
fn held_manifold_pressure_ages_independently_of_tel1() {
    let mut live = LiveSession::default();
    live.begin("session-a".into(), Default::default(), 0);
    let mut frame = decode_tel1(&fixture(4), 1_200).unwrap();
    let mut map = Observation::new(Channel::ManifoldPressure, 115.0, Source::Obd, 200);
    map.quality = Quality::Held;
    frame.channels.insert(Channel::ManifoldPressure, map);
    assert!(live.publish(frame, 1_200));
    let view = live.view(1_300, 1000, 20).unwrap();
    let map = &view.snapshot.latest.unwrap().packet.channels[&Channel::ManifoldPressure];
    assert_eq!(map.observed_ms, Some(200));
    assert_eq!(map.quality, Quality::Held);

    let view = live.view(1_700, 1000, 20).unwrap();
    let packet = view.snapshot.latest.unwrap().packet;
    assert_eq!(
        packet.channels[&Channel::ManifoldPressure].quality,
        Quality::Stale
    );
    assert_eq!(packet.channels[&Channel::Rpm].quality, Quality::Stale);
    assert_eq!(
        packet.channels[&Channel::Torque].quality,
        Quality::Unavailable
    );
}

#[test]
fn timeout_and_reconnect_preserve_capture_and_start_new_sample_identity() {
    let mut live = LiveSession::default();
    live.begin("session-a".into(), Default::default(), 0);
    assert!(live.publish(decode_tel1(&fixture(4), 100).unwrap(), 100));
    assert!(live.record(110));
    assert!(live.publish(decode_tel1(&fixture(5), 200).unwrap(), 200));
    live.timed_out();
    assert_eq!(live.view(700, 500, 10).unwrap().snapshot.stats.timeouts, 1);
    live.finish(End::Disconnected, 1100);
    assert_eq!(live.capture().unwrap().end, Some(End::Disconnected));

    live.begin("session-b".into(), Default::default(), 1200);
    assert!(live.view(1200, 500, 10).is_none());
    assert!(live.publish(Packet::empty(MEDG_TIERED), 1300));
    let view = live.view(1300, 500, 10).unwrap();
    assert_eq!(view.snapshot.session_id, "session-b");
    assert_eq!(view.recent[0].sequence, 1);
    assert_eq!(live.capture().unwrap().session_id, "session-a");
    assert!(!live.record(1300));
}

#[test]
fn recent_trace_applies_window_and_count_and_has_the_panel_sample_id() {
    let mut live = LiveSession::default();
    live.begin("session-a".into(), Default::default(), 0);
    for index in 1..=5 {
        assert!(live.publish(
            decode_tel1(&fixture(index), u64::from(index) * 100).unwrap(),
            u64::from(index) * 100
        ));
    }
    let view = live.view(510, 250, 2).unwrap();
    assert_eq!(
        view.recent
            .iter()
            .map(|sample| sample.sequence)
            .collect::<Vec<_>>(),
        vec![4, 5]
    );
    assert_eq!(
        view.snapshot.latest.unwrap().sequence,
        view.recent[1].sequence
    );
    let view = live.view(510, 50, 10).unwrap();
    assert_eq!(view.recent.len(), 1);
}

use std::sync::Mutex;

use serde_json::json;
use tuner_j2534_helper::{Driver, Read, Reply, Request};

use super::owner::{publish_event, Adapter};
use crate::{agent_tasks::AgentTaskLevel, ui_ipc::UiIpcRequest, TunerApp};

struct FakeAdapter {
    clock: u32,
    legacy: bool,
}

impl Diagnostic for FakeAdapter {
    fn request(&mut self, request: Request) -> Result<Reply, String> {
        let bytes = match request {
            Request::Open => {
                return Ok(Reply::Opened {
                    driver: Driver {
                        api: "04.04".into(),
                        firmware: "synthetic".into(),
                        dll: "synthetic".into(),
                    },
                })
            }
            Request::KeepAlive | Request::Close => return Ok(Reply::Ok),
            Request::Read { item } => match item {
                Read::Strategy => b"BA8A-14C204-KE".to_vec(),
                Read::Tel1 if self.legacy => return Ok(Reply::Unavailable { code: 0x31 }),
                Read::Tel1 => {
                    self.clock = self.clock.wrapping_add(1);
                    fixture(self.clock).to_vec()
                }
                Read::Map => vec![125],
                Read::Baro => vec![100],
                Read::Throttle => vec![127],
                Read::LegacyRpm => 3212_f32.to_be_bytes().to_vec(),
                Read::LegacyLoad => 0.75_f32.to_be_bytes().to_vec(),
                Read::LegacyRailActual => return Ok(Reply::Timeout),
                _ => return Ok(Reply::Unavailable { code: 0x31 }),
            },
        };
        Ok(Reply::Data { bytes })
    }
}

#[test]
fn fake_adapter_keeps_tel1_map_and_barometer_separate_and_falls_back_on_denied_tel1() {
    for legacy in [false, true] {
        let state = Mutex::new(LiveSession::default());
        state
            .lock()
            .unwrap()
            .begin("test".into(), Default::default(), 0);
        let mut adapter = Medg981::new(FakeAdapter {
            clock: u32::MAX - 1,
            legacy,
        });
        let link = adapter.open(&|| 0).unwrap();
        state.lock().unwrap().strategy = Some(link.strategy);
        for at in (0..=750).step_by(5) {
            if publish_event(&state, adapter.poll(&|| at).unwrap()).is_some() {
                adapter.sample_published();
            }
        }
        let view = state.lock().unwrap().view(750, 750, 30).unwrap();
        let sample = view.snapshot.latest.unwrap();
        assert_eq!(view.snapshot.strategy.as_deref(), Some("BA8A-14C204-KE"));
        assert!(!view.snapshot.firmware_verified);
        assert_eq!(
            sample.packet.layout,
            if legacy { MEDG_TIERED } else { TEL1_V2 }
        );
        assert_eq!(
            sample.packet.value(Channel::Rpm),
            if legacy { Some(3212.0) } else { Some(3125.0) }
        );
        assert_eq!(sample.packet.value(Channel::ManifoldPressure), Some(125.0));
        assert_eq!(
            sample.packet.value(Channel::BarometricPressure),
            Some(100.0)
        );
        let boost = sample.packet.value(Channel::ManifoldBoost).unwrap();
        assert!((boost - 3.62594).abs() < 0.0001);
        assert!(
            sample.packet.channels[&Channel::ManifoldPressure]
                .observed_ms
                .unwrap()
                < sample.packet.channels[&Channel::Rpm].observed_ms.unwrap()
        );
        if legacy {
            assert_eq!(sample.packet.value(Channel::RailActual), None);
            assert!(view.snapshot.stats.timeouts > 0);
        }
    }
}

#[test]
fn live_ecu_ipc_round_trip_requires_desktop_approval_and_matches_panel() {
    let mut app = TunerApp::headless();
    {
        let mut state = app.live_ecu.live.state.lock().unwrap();
        state.begin("session-a".into(), Default::default(), 0);
        assert!(state.publish(decode_tel1(&fixture(1), 0).unwrap(), 0));
    }
    let task = app
        .agent_tasks
        .start(
            crate::AgentCapability::Diagnostics,
            "Inspect live ECU telemetry".into(),
            Default::default(),
        )
        .unwrap();
    app.agent_tasks
        .approve_start(&task, AgentTaskLevel::Quick)
        .unwrap();

    let payload = json!({
        "action": "live_telemetry", "task_id": task,
        "live_trace": {"window_ms": 1000, "sample_limit": 1}
    });
    let request: UiIpcRequest = serde_json::from_value(payload.clone()).unwrap();
    assert_eq!(
        app.handle_ui_ipc_request(&request).message,
        "Live telemetry requires desktop authorization for this task and session."
    );
    app.challenge_nooklink_live_telemetry(&task, "session-a");
    let answer = app
        .nooklink_challenge
        .as_ref()
        .unwrap()
        .expected_answer
        .to_string();
    assert!(app.complete_nooklink_challenge(&answer));

    let response = app.handle_ui_ipc_request(&request);
    assert!(response.ok, "{}", response.message);
    let received = response.data.unwrap();
    let expected = app.live_ecu.live_view(1000, 1).unwrap();
    assert_eq!(
        received["snapshot"]["session_id"],
        expected.snapshot.session_id
    );
    assert_eq!(
        received["snapshot"]["latest"]["sequence"],
        expected.snapshot.latest.unwrap().sequence
    );
    assert_eq!(received["recent"][0]["channels"]["rpm"]["value"], 3125.0);
    let mut bad = payload.clone();
    bad["live_trace"]["raw_address"] = json!(1234);
    assert!(serde_json::from_value::<UiIpcRequest>(bad).is_err());
    let mut other = payload.clone();
    other["path"] = json!("capture.json");
    let forbidden = serde_json::from_value::<UiIpcRequest>(other).unwrap();
    assert!(!app.handle_ui_ipc_request(&forbidden).ok);
    let mut excessive = payload;
    excessive["live_trace"]["sample_limit"] = json!(129);
    let excessive = serde_json::from_value::<UiIpcRequest>(excessive).unwrap();
    assert!(!app.handle_ui_ipc_request(&excessive).ok);

    {
        let mut state = app.live_ecu.live.state.lock().unwrap();
        state.finish(End::Disconnected, 0);
    }
    assert!(!app.handle_ui_ipc_request(&request).ok);
    {
        let mut state = app.live_ecu.live.state.lock().unwrap();
        state.begin("session-b".into(), Default::default(), 0);
        assert!(state.publish(decode_tel1(&fixture(2), 0).unwrap(), 0));
    }
    assert!(!app.handle_ui_ipc_request(&request).ok);
    app.challenge_nooklink_live_telemetry(&task, "session-b");
    let answer = app
        .nooklink_challenge
        .as_ref()
        .unwrap()
        .expected_answer
        .to_string();
    assert!(app.complete_nooklink_challenge(&answer));
    assert!(app.handle_ui_ipc_request(&request).ok);
    app.agent_tasks.cancel(&task).unwrap();
    assert!(!app.handle_ui_ipc_request(&request).ok);
}
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use super::owner::{Controller, Link, PollEvent};
use super::telemetry::Layout;
use super::transport::{AdapterInfo, Capabilities, Status, WorkspaceBinding};

const TEST_LAYOUT: Layout = Layout {
    id: "test_ecu",
    label: "Synthetic adapter",
};

struct CanonicalFake {
    packets: Receiver<Result<f32, String>>,
    closed: Sender<()>,
}

impl Adapter for CanonicalFake {
    fn open(&mut self, _now: &dyn Fn() -> u64) -> Result<Link, String> {
        Ok(Link {
            strategy: "Test strategy".into(),
            capabilities: Capabilities {
                channels: &[Channel::Rpm],
                ..Default::default()
            },
            adapter: AdapterInfo {
                name: "Test adapter",
                api: "fixture".into(),
                library: "fixture".into(),
                firmware: "fixture".into(),
            },
        })
    }

    fn poll(&mut self, now: &dyn Fn() -> u64) -> Result<PollEvent, String> {
        let Ok(next) = self.packets.try_recv() else {
            return Ok(PollEvent::Idle);
        };
        let at = now();
        let mut packet = Packet::empty(TEST_LAYOUT);
        packet.insert(Channel::Rpm, next?, Source::Obd, at);
        Ok(PollEvent::Sample {
            packet,
            received_ms: at,
        })
    }

    fn close(&mut self) {
        let _ = self.closed.send(());
    }
}

fn connect_fake(controller: &mut Controller) -> (Sender<Result<f32, String>>, Receiver<()>) {
    let (send, packets) = mpsc::channel();
    let (closed, done) = mpsc::channel();
    controller
        .connect(WorkspaceBinding::default(), || {
            Ok(CanonicalFake { packets, closed })
        })
        .unwrap();
    (send, done)
}

fn until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "synthetic live worker made no progress"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn canonical_worker_serializes_adapters_and_finalizes_cancelled_and_dropped_captures() {
    let mut panel = super::Panel::default();
    let (send, close) = connect_fake(&mut panel.live);
    send.send(Ok(2511.0)).unwrap();
    until(|| panel.active_session_id().is_some());
    let first = panel.active_session_id().unwrap();
    assert!(panel.live.state.lock().unwrap().record(panel.live.now()));
    send.send(Ok(2622.0)).unwrap();
    until(|| {
        panel
            .live
            .state
            .lock()
            .unwrap()
            .capture()
            .unwrap()
            .samples
            .len()
            == 1
    });
    assert!(panel.live.state.lock().unwrap().mark(panel.live.now()));
    panel.live.disconnect(End::Cancelled);
    assert!(panel.live_view(1000, 20).is_none());
    close.recv_timeout(Duration::from_secs(2)).unwrap();
    until(|| panel.live.ready());

    let file = std::env::temp_dir().join(format!("tunernook-synthetic-{first}.json"));
    std::fs::write(&file, b"keep existing").unwrap();
    panel.save_capture(&file);
    assert_eq!(std::fs::read(&file).unwrap(), b"keep existing");
    assert!(panel.live.state.lock().unwrap().capture().is_some());
    std::fs::remove_file(&file).unwrap();
    panel.save_capture(&file);
    let contents = std::fs::read(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&contents).unwrap();
    assert_eq!(json["session_id"], first);
    assert_eq!(json["end"], "cancelled");
    assert_eq!(json["samples"][0]["channels"]["rpm"]["value"], 2622.0);
    assert_eq!(
        json["markers"][0]["sample_sequence"],
        json["samples"][0]["sequence"]
    );
    assert!(panel.live.state.lock().unwrap().capture().is_none());

    let (send, close) = connect_fake(&mut panel.live);
    send.send(Ok(2999.0)).unwrap();
    until(|| panel.active_session_id().is_some());
    let second = panel.active_session_id().unwrap();
    assert_ne!(first, second);
    let view = panel.live_view(1000, 10).unwrap();
    let snapshot = serde_json::to_value(&view.snapshot).unwrap();
    assert_eq!(snapshot["capabilities"]["channels"], json!(["rpm"]));
    assert_eq!(snapshot["capabilities"]["overlay_status"], false);
    assert_eq!(snapshot["capabilities"]["slot_status"], false);
    assert_eq!(view.recent.len(), 1);
    assert_eq!(view.recent[0].sequence, 1);
    assert_eq!(view.recent[0].packet.value(Channel::Rpm), Some(2999.0));
    assert!(panel.live.state.lock().unwrap().record(panel.live.now()));
    send.send(Ok(3001.0)).unwrap();
    send.send(Err("test transport dropped".into())).unwrap();
    close.recv_timeout(Duration::from_secs(2)).unwrap();
    let state = panel.live.state.lock().unwrap();
    assert_eq!(state.status, Status::Failed);
    assert!(state.id().is_none());
    let capture = state.capture().unwrap();
    assert_eq!(capture.session_id, second);
    assert_eq!(capture.end, Some(End::Disconnected));
    assert_eq!(capture.samples.len(), 1);
}

#[test]
fn slow_auxiliary_replies_do_not_starve_primary_samples() {
    use std::cell::Cell;

    struct SlowAux<'a> {
        clock: &'a Cell<u64>,
        adapter: FakeAdapter,
    }

    impl Diagnostic for SlowAux<'_> {
        fn request(&mut self, request: Request) -> Result<Reply, String> {
            if matches!(request, Request::Read { item }
                if !matches!(item, Read::Strategy | Read::Tel1 | Read::LegacyRpm))
            {
                self.clock.set(self.clock.get() + 200);
            }
            self.adapter.request(request)
        }
    }

    for legacy in [false, true] {
        let clock = Cell::new(0);
        let now = || clock.get();
        let state = Mutex::new(LiveSession::default());
        state
            .lock()
            .unwrap()
            .begin("slow".into(), Default::default(), 0);
        let mut adapter = Medg981::new(SlowAux {
            clock: &clock,
            adapter: FakeAdapter { clock: 0, legacy },
        });
        adapter.open(&now).unwrap();
        let mut samples = 0;
        while clock.get() < 1800 {
            if publish_event(&state, adapter.poll(&now).unwrap()).is_some() {
                samples += 1;
                adapter.sample_published();
            }
            clock.set(clock.get() + 5);
        }
        assert!(
            samples >= 4,
            "legacy={legacy}: only {samples} primary samples"
        );
    }
}

#[test]
fn first_observed_slot_replaces_a_streaming_session_bound_to_unknown_slot() {
    let mut session = LiveSession::default();
    session.begin("binding".into(), Default::default(), 0);
    assert!(session.publish(Packet::empty(TEST_LAYOUT), 5));
    assert!(session.record(6));
    let mut first_known = Packet::empty(TEST_LAYOUT);
    first_known.insert(Channel::ActiveSlot, 2.0, Source::Ram, 10);
    assert!(session.publish(first_known, 10));

    let view = session.view(10, 1000, 10).unwrap();
    assert_ne!(view.snapshot.session_id, "binding");
    assert_eq!(view.snapshot.slot.unwrap().value, Some(2.0));
    assert_eq!(view.recent[0].sequence, 1);
    assert_eq!(session.capture().unwrap().end, Some(End::SlotChanged));
}

#[test]
fn authorized_live_proposal_stages_a_reference_diff_and_has_no_remote_apply_route() {
    let xdf = tuner_xdf::XdfDocument::parse(
        br#"<XDFFORMAT><XDFTABLE uniqueid="map"><title>Example</title><XDFAXIS id="z"><EMBEDDEDDATA mmedaddress="0x0" mmedelementsizebits="8" mmedrowcount="1" mmedcolcount="1"/><MATH equation="X"/></XDFAXIS></XDFTABLE></XDFFORMAT>"#,
    ).unwrap();
    let bin = tuner_core::BinDocument::from_bytes(vec![10]);
    let parameter_id = &xdf.parameters[0].semantic_id;
    let profile_bytes = json!({
        "version": 1, "ecu": "Synthetic ECU",
        "bin_sha256": tuner_core::sha256_hex(bin.bytes()),
        "xdf_sha256": xdf.exact_sha256,
        "entries": [{"id": parameter_id, "rows": 1, "columns": 1,
            "encoding": "u8", "byte_order": "little", "column_major": false,
            "offset": 100, "length": 1}]
    })
    .to_string();
    let profile = super::validate_profile(profile_bytes.as_bytes(), &bin, &xdf).unwrap();
    let profile_sha256 = tuner_core::sha256_hex(profile_bytes.as_bytes());
    let binding = super::ProfileBinding {
        profile_sha256: profile_sha256.clone(),
        reference_bin_sha256: tuner_core::sha256_hex(bin.bytes()),
        xdf_sha256: xdf.exact_sha256.clone(),
    };
    let request: UiIpcRequest = serde_json::from_value(json!({
        "action": "live_edit_proposal",
        "task_id": "replaced below",
        "live_edit": {"session_id": "session-a", "profile_sha256": profile_sha256,
            "map_slot": 0, "parameter_id": parameter_id, "row": 0, "column": 0,
            "engineering_value": 42, "evidence_sequences": [1]}
    }))
    .unwrap();
    let mut app = TunerApp::headless();
    app.live_ecu.profile = Some((profile, binding.clone()));
    app.workspace
        .set_documents(Some(bin), Some(xdf), None, None);
    {
        let mut state = app.live_ecu.live.state.lock().unwrap();
        state.begin(
            "session-a".into(),
            WorkspaceBinding {
                xdf_sha256: Some(binding.xdf_sha256.clone()),
                profile: Some(binding),
            },
            0,
        );
        assert!(state.publish(decode_tel1(&fixture(1), 0).unwrap(), 0));
    }
    let task = app
        .agent_tasks
        .start(
            crate::AgentCapability::TuningHelp,
            "Review one live cell".into(),
            Default::default(),
        )
        .unwrap();
    app.agent_tasks
        .approve_start(&task, AgentTaskLevel::Quick)
        .unwrap();
    let request = UiIpcRequest {
        task_id: Some(task.clone()),
        ..request
    };
    assert!(!app.handle_ui_ipc_request(&request).ok);
    app.agent_tasks
        .request_live_telemetry(&task, "session-a")
        .unwrap();
    app.agent_tasks
        .allow_live_telemetry(&task, "session-a")
        .unwrap();
    let response = app.handle_ui_ipc_request(&request);
    assert!(response.ok, "{}", response.message);
    assert!(app.live_ecu.open);
    assert_eq!(app.workspace.bin.as_ref().unwrap().bytes(), [10]);
    for action in ["apply_shadow_ram", "undo_shadow_ram", "revert_to_flash"] {
        assert!(
            !app.handle_ui_ipc_request(&UiIpcRequest {
                action: action.into(),
                ..request.clone()
            })
            .ok
        );
    }
}

#[test]
fn verified_adapter_serializes_desktop_preview_apply_and_undo() {
    use super::edit_review::{EditCommand, EditOutcome};
    use super::EditIntent;

    let mut controller = Controller::default();
    let (memory, adapter) = super::shadow_fixture::fixture(false);
    controller
        .connect(super::shadow_fixture::binding(), || Ok(adapter))
        .unwrap();
    until(|| controller.state.lock().unwrap().id().is_some());
    let session_id = controller.state.lock().unwrap().id().unwrap().to_owned();
    let intent = EditIntent {
        session_id,
        profile_sha256: "synthetic-profile".into(),
        map_slot: Some(1),
        parameter_id: "fixture-map".into(),
        row: 0,
        column: 1,
        engineering_value: 42.0,
        evidence_sequences: vec![1],
    };
    let command = |command| {
        controller
            .edit(&intent, command)
            .unwrap()
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap()
    };
    assert_eq!(
        command(EditCommand::Prepare),
        EditOutcome::Preview {
            current: 20.0,
            before: vec![20],
            after: vec![42],
        }
    );
    assert_eq!(memory.lock().unwrap().write_count(), 0);
    assert_eq!(command(EditCommand::Apply), EditOutcome::Applied);
    assert!(memory.lock().unwrap().write_count() > 0);
    assert_eq!(memory.lock().unwrap().table(), [10, 42, 30, 40]);
    assert_eq!(command(EditCommand::Undo), EditOutcome::Restored);
    assert_eq!(memory.lock().unwrap().table(), [10, 20, 30, 40]);
}

#[test]
fn unknown_adapter_transaction_blocks_writes_until_same_binding_reconnects() {
    use super::edit_review::{EditCommand, EditOutcome};
    use super::EditIntent;

    let mut controller = Controller::default();
    let (memory, adapter) = super::shadow_fixture::fixture(true);
    let reconnect = adapter.clone();
    controller
        .connect(super::shadow_fixture::binding(), || Ok(adapter))
        .unwrap();
    until(|| controller.state.lock().unwrap().id().is_some());
    let session_id = controller.state.lock().unwrap().id().unwrap().to_owned();
    let mut intent = EditIntent {
        session_id,
        profile_sha256: "synthetic-profile".into(),
        map_slot: Some(1),
        parameter_id: "fixture-map".into(),
        row: 0,
        column: 1,
        engineering_value: 42.0,
        evidence_sequences: vec![1],
    };
    let run = |controller: &Controller, intent: &EditIntent, command| {
        controller
            .edit(intent, command)
            .unwrap()
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
    };
    let mut stale = intent.clone();
    stale.profile_sha256 = "stale-profile".into();
    assert!(run(&controller, &stale, EditCommand::Prepare).is_err());
    stale.profile_sha256 = intent.profile_sha256.clone();
    stale.map_slot = Some(2);
    assert!(run(&controller, &stale, EditCommand::Prepare).is_err());
    assert!(matches!(
        run(&controller, &intent, EditCommand::Prepare),
        Ok(EditOutcome::Preview { .. })
    ));
    assert!(matches!(
        run(&controller, &intent, EditCommand::Apply),
        Ok(EditOutcome::Unknown(_))
    ));
    let writes = memory.lock().unwrap().write_count();
    assert!(run(&controller, &intent, EditCommand::Apply).is_err());
    assert!(run(&controller, &intent, EditCommand::Reconcile).is_err());
    assert_eq!(memory.lock().unwrap().write_count(), writes);
    controller.disconnect(End::Disconnected);
    until(|| controller.ready());
    controller
        .connect(super::shadow_fixture::binding(), || Ok(reconnect))
        .unwrap();
    until(|| controller.state.lock().unwrap().id().is_some());
    intent.session_id = controller.state.lock().unwrap().id().unwrap().to_owned();
    assert!(matches!(
        run(&controller, &intent, EditCommand::Reconcile),
        Ok(EditOutcome::Unknown(_))
    ));
    assert!(run(&controller, &intent, EditCommand::Apply).is_err());
    assert_eq!(memory.lock().unwrap().write_count(), writes);
}
