use std::collections::{BTreeMap, VecDeque};

use serde::Serialize;

use super::telemetry::{Channel, Observation, Packet, Quality, DISPLAY_CHANNELS};

pub(crate) const TRACE_WINDOW_MS: u64 = 10_000;
pub(crate) const TRACE_LIMIT: usize = 512;
const MAX_CAPTURE_SAMPLES: usize = 60_000;
const MAX_CAPTURE_MARKERS: usize = 2_000;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct TelemetrySample {
    pub(crate) sequence: u64,
    pub(crate) received_ms: u64,
    #[serde(flatten)]
    pub(crate) packet: Packet,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ProfileBinding {
    pub(crate) profile_sha256: String,
    pub(crate) reference_bin_sha256: String,
    pub(crate) xdf_sha256: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub(crate) struct WorkspaceBinding {
    pub(crate) xdf_sha256: Option<String>,
    pub(crate) profile: Option<ProfileBinding>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Disconnected,
    Connecting,
    Streaming,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum End {
    Stopped,
    Cancelled,
    Disconnected,
    SlotChanged,
    ProfileChanged,
    LimitReached,
}

#[derive(Clone, Debug, Default, Serialize)]
pub(crate) struct PollStats {
    pub(crate) timeouts: u64,
    pub(crate) repeated_frames: u64,
    pub(crate) out_of_order_frames: u64,
    pub(crate) malformed_frames: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EditCapability {
    #[default]
    Unavailable,
    Verified,
}

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub(crate) struct Capabilities {
    pub(crate) channels: &'static [Channel],
    pub(crate) slot_status: bool,
    pub(crate) overlay_status: bool,
    pub(crate) live_edit: EditCapability,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct AdapterInfo {
    pub(crate) name: &'static str,
    pub(crate) api: String,
    pub(crate) library: String,
    pub(crate) firmware: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ShadowObservation {
    pub(crate) readable: bool,
    pub(crate) quality: Quality,
    pub(crate) observed_ms: u64,
    pub(crate) enabled: Option<bool>,
    pub(crate) mask: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Snapshot {
    pub(crate) session_id: String,
    pub(crate) as_of_ms: u64,
    pub(crate) status: Status,
    pub(crate) strategy: Option<String>,
    pub(crate) driver: Option<AdapterInfo>,
    pub(crate) capabilities: Capabilities,
    pub(crate) firmware_verified: bool,
    pub(crate) workspace: WorkspaceBinding,
    pub(crate) slot: Option<Observation>,
    pub(crate) overrides: Option<ShadowObservation>,
    pub(crate) stats: PollStats,
    pub(crate) sample_rate_hz: f64,
    pub(crate) channel_rate_hz: BTreeMap<Channel, f64>,
    pub(crate) latest: Option<TelemetrySample>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct LiveView {
    pub(crate) snapshot: Snapshot,
    pub(crate) recent: Vec<TelemetrySample>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Marker {
    pub(crate) at_ms: u64,
    pub(crate) sample_sequence: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Capture {
    format: &'static str,
    pub(crate) session_id: String,
    context: Snapshot,
    started_ms: u64,
    ended_ms: Option<u64>,
    pub(crate) end: Option<End>,
    pub(crate) samples: Vec<TelemetrySample>,
    pub(crate) markers: Vec<Marker>,
}

pub(crate) struct LiveSession {
    pub(crate) status: Status,
    pub(crate) message: Option<String>,
    pub(crate) strategy: Option<String>,
    pub(crate) driver: Option<AdapterInfo>,
    pub(crate) capabilities: Capabilities,
    pub(crate) overrides: Option<ShadowObservation>,
    pub(crate) stats: PollStats,
    run_id: String,
    session_id: String,
    generation: u64,
    pub(super) workspace: WorkspaceBinding,
    recent: VecDeque<TelemetrySample>,
    slot: Option<u8>,
    capture: Option<Capture>,
}

impl Default for LiveSession {
    fn default() -> Self {
        Self {
            status: Status::Disconnected,
            message: None,
            strategy: None,
            driver: None,
            capabilities: Capabilities::default(),
            overrides: None,
            stats: PollStats::default(),
            run_id: String::new(),
            session_id: String::new(),
            generation: 0,
            workspace: WorkspaceBinding::default(),
            recent: VecDeque::new(),
            slot: None,
            capture: None,
        }
    }
}

impl LiveSession {
    pub(crate) fn begin(&mut self, id: String, workspace: WorkspaceBinding, now: u64) {
        self.finish(End::Disconnected, now);
        self.run_id = id.clone();
        self.session_id = id;
        self.generation = 0;
        self.status = Status::Connecting;
        self.message = None;
        self.strategy = None;
        self.driver = None;
        self.capabilities = Capabilities::default();
        self.overrides = None;
        self.stats = PollStats::default();
        self.workspace = workspace;
        self.slot = None;
    }

    pub(crate) fn finish(&mut self, end: End, now: u64) {
        self.stop_capture(end, now);
        self.status = Status::Disconnected;
        self.recent.clear();
        self.overrides = None;
    }

    pub(crate) fn has_changed_xdf(&self, xdf_sha256: Option<&str>) -> bool {
        matches!(self.status, Status::Connecting | Status::Streaming)
            && self.workspace.xdf_sha256.as_deref() != xdf_sha256
    }

    pub(crate) fn timed_out(&mut self) {
        self.stats.timeouts += 1;
    }

    pub(crate) fn publish(&mut self, packet: Packet, now: u64) -> bool {
        if !matches!(self.status, Status::Connecting | Status::Streaming) {
            return false;
        }

        let previous = self.recent.back();
        if let Some((current, last)) = packet
            .frame_counter
            .zip(previous.and_then(|sample| sample.packet.frame_counter))
        {
            let distance = current.wrapping_sub(last);
            if distance == 0 {
                self.stats.repeated_frames += 1;
                return false;
            }
            if distance >= 0x8000_0000 {
                self.stats.out_of_order_frames += 1;
                return false;
            }
        }

        if let Some(slot) = packet
            .channels
            .get(&Channel::ActiveSlot)
            .and_then(|observation| {
                (observation.quality == Quality::Fresh)
                    .then_some(observation.value)
                    .flatten()
            })
            .map(|slot| slot as u8)
        {
            if self.status == Status::Streaming && self.slot != Some(slot) {
                self.stop_capture(End::SlotChanged, now);
                self.generation += 1;
                self.session_id = format!("{}.{}", self.run_id, self.generation);
                self.recent.clear();
                self.overrides = None;
            }
            self.slot = Some(slot);
        }

        let sequence = self
            .recent
            .back()
            .map_or(1, |previous| previous.sequence + 1);
        let sample = TelemetrySample {
            sequence,
            received_ms: now,
            packet,
        };
        if let Some(capture) = self
            .capture
            .as_mut()
            .filter(|capture| capture.end.is_none())
        {
            capture.samples.push(sample.clone());
            if capture.samples.len() == MAX_CAPTURE_SAMPLES {
                self.stop_capture(End::LimitReached, now);
            }
        }
        self.recent.push_back(sample);
        while self.recent.len() > TRACE_LIMIT
            || self
                .recent
                .front()
                .is_some_and(|sample| now.saturating_sub(sample.received_ms) > TRACE_WINDOW_MS)
        {
            self.recent.pop_front();
        }
        self.status = Status::Streaming;
        true
    }

    pub(crate) fn id(&self) -> Option<&str> {
        (self.status == Status::Streaming).then_some(self.session_id.as_str())
    }

    pub(crate) fn view(&self, now: u64, window_ms: u64, limit: usize) -> Option<LiveView> {
        let snapshot = self.snapshot(now)?;
        let mut recent: Vec<_> = self
            .recent
            .iter()
            .rev()
            .take(limit.min(TRACE_LIMIT))
            .take_while(|sample| {
                now.saturating_sub(sample.received_ms) <= window_ms.min(TRACE_WINDOW_MS)
            })
            .cloned()
            .collect();
        recent.reverse();
        Some(LiveView { snapshot, recent })
    }

    pub(crate) fn snapshot(&self, now: u64) -> Option<Snapshot> {
        let session_id = self.id()?.to_string();
        let mut latest = self.recent.back().cloned()?;
        for observation in latest.packet.channels.values_mut() {
            *observation = observation.at(now);
        }
        let mut rate_samples = self
            .recent
            .iter()
            .rev()
            .take_while(|sample| now.saturating_sub(sample.received_ms) <= 2_000);
        let sample_rate_hz = rate_samples.next().map_or(0.0, |end| {
            let (delta, count) = rate_samples.fold((0, 0), |(_, count), sample| {
                (
                    end.received_ms.saturating_sub(sample.received_ms),
                    count + 1,
                )
            });
            if delta == 0 {
                0.0
            } else {
                1_000.0 * f64::from(count) / delta as f64
            }
        });
        Some(Snapshot {
            session_id,
            as_of_ms: now,
            status: self.status,
            strategy: self.strategy.clone(),
            driver: self.driver.clone(),
            capabilities: self.capabilities,
            firmware_verified: self.capabilities.live_edit == EditCapability::Verified,
            workspace: self.workspace.clone(),
            slot: latest.packet.channels.get(&Channel::ActiveSlot).cloned(),
            overrides: self.overrides.clone().map(|mut observation| {
                if now.saturating_sub(observation.observed_ms) >= 1_500 {
                    observation.quality = Quality::Stale;
                }
                observation
            }),
            stats: self.stats.clone(),
            sample_rate_hz,
            channel_rate_hz: DISPLAY_CHANNELS
                .iter()
                .filter_map(|&(channel, _)| {
                    self.channel_rate(channel, now).map(|rate| (channel, rate))
                })
                .collect(),
            latest: Some(latest),
        })
    }

    fn channel_rate(&self, channel: Channel, now: u64) -> Option<f64> {
        let mut observed = self
            .recent
            .iter()
            .rev()
            .take_while(|sample| now.saturating_sub(sample.received_ms) <= 2_000)
            .filter_map(|sample| sample.packet.channels.get(&channel))
            .filter(|observation| observation.quality == Quality::Fresh)
            .filter_map(|observation| observation.observed_ms)
            .filter(|observed_ms| now.saturating_sub(*observed_ms) <= 2_000);
        let last = observed.next()?;
        let (first, intervals) = observed.fold((last, 0), |(previous, count), at| {
            if at < previous {
                (at, count + 1)
            } else {
                (previous, count)
            }
        });
        (intervals > 0).then(|| 1_000.0 * f64::from(intervals) / (last - first) as f64)
    }

    pub(crate) fn record(&mut self, now: u64) -> bool {
        if self.capture.is_some() {
            return false;
        }
        let Some(context) = self.snapshot(now) else {
            return false;
        };
        self.capture = Some(Capture {
            format: "tunernook-live-capture/v1",
            session_id: context.session_id.clone(),
            context,
            started_ms: now,
            ended_ms: None,
            end: None,
            samples: Vec::new(),
            markers: Vec::new(),
        });
        true
    }

    pub(crate) fn mark(&mut self, now: u64) -> bool {
        let Some(capture) = self
            .capture
            .as_mut()
            .filter(|capture| capture.end.is_none() && capture.markers.len() < MAX_CAPTURE_MARKERS)
        else {
            return false;
        };
        capture.markers.push(Marker {
            at_ms: now,
            sample_sequence: capture.samples.last().map(|sample| sample.sequence),
        });
        true
    }

    pub(crate) fn stop_capture(&mut self, end: End, now: u64) {
        if let Some(capture) = self
            .capture
            .as_mut()
            .filter(|capture| capture.end.is_none())
        {
            capture.end = Some(end);
            capture.ended_ms = Some(now);
        }
    }

    pub(crate) fn capture(&self) -> Option<&Capture> {
        self.capture.as_ref()
    }

    pub(crate) fn capture_saved(&mut self) {
        if self
            .capture
            .as_ref()
            .is_some_and(|capture| capture.end.is_some())
        {
            self.capture = None;
        }
    }
}
