use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::time::Duration;

use eframe::egui;
use serde::Deserialize;
use tuner_core::{sha256_hex, BinDocument, Endianness};
use tuner_xdf::{NumericKind, ParameterKind, XdfDocument};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Profile {
    version: u32,
    ecu: String,
    bin_sha256: String,
    xdf_sha256: String,
    #[serde(default)]
    #[allow(dead_code)]
    shadow_base: Option<u32>,
    entries: Vec<Entry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    rows: usize,
    columns: usize,
    encoding: Encoding,
    byte_order: ByteOrder,
    column_major: bool,
    offset: u32,
    length: u32,
    #[serde(default)]
    bit: Option<u8>,
    #[serde(default)]
    #[allow(dead_code)]
    map1_offset: Option<u32>,
    #[serde(default)]
    min_eng: Option<f64>,
    #[serde(default)]
    max_eng: Option<f64>,
    #[serde(default)]
    interleaved_stride_bits: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Encoding {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    F32,
}

impl Encoding {
    fn storage(&self) -> (u32, bool, NumericKind) {
        use Encoding::*;
        let (bits, signed) = match self {
            U8 => (8, false),
            I8 => (8, true),
            U16 => (16, false),
            I16 => (16, true),
            U32 => (32, false),
            I32 => (32, true),
            U64 => (64, false),
            I64 => (64, true),
            F32 => return (32, false, NumericKind::Ieee754Binary32),
        };
        (bits, signed, NumericKind::Integer)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ByteOrder {
    Little,
    Big,
}

pub(crate) fn validate_profile(
    bytes: &[u8],
    bin: &BinDocument,
    xdf: &XdfDocument,
) -> Result<Profile, String> {
    let profile: Profile = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
    if profile.version != 1 {
        return Err(format!("Unsupported profile version {}.", profile.version));
    }
    if profile.ecu.trim().is_empty() || profile.entries.is_empty() {
        return Err("Profile requires ecu and at least one entry.".into());
    }
    for (field, expected, actual) in [
        (
            "bin_sha256",
            profile.bin_sha256.as_str(),
            sha256_hex(bin.bytes()),
        ),
        (
            "xdf_sha256",
            profile.xdf_sha256.as_str(),
            xdf.exact_sha256.clone(),
        ),
    ] {
        if expected.len() != 64
            || !expected.bytes().all(|b| b.is_ascii_hexdigit())
            || !expected.eq_ignore_ascii_case(&actual)
        {
            return Err(format!(
                "{field} must match the full SHA-256 of the active document."
            ));
        }
    }

    let mut ids = BTreeSet::new();
    let mut ranges = Vec::new();
    for entry in &profile.entries {
        let invalid = |field: &str| format!("{}: invalid or incompatible {field}.", entry.id);
        if !ids.insert(&entry.id) {
            return Err(format!("{}: duplicate entry ID.", entry.id));
        }
        let parameter = xdf.parameter(&entry.id).ok_or_else(|| invalid("id"))?;
        if !matches!(
            parameter.kind,
            ParameterKind::Table | ParameterKind::Constant
        ) {
            return Err(invalid("parameter kind (expected a table or scalar)"));
        }
        let layout = &parameter.layout;
        if entry.rows == 0 || entry.rows != layout.dimensions.rows {
            return Err(invalid("rows"));
        }
        if entry.columns == 0 || entry.columns != layout.dimensions.columns {
            return Err(invalid("columns"));
        }
        let (bits, signed, kind) = entry.encoding.storage();
        let storage = layout.storage;
        if (
            storage.element_size_bits,
            storage.signed,
            storage.numeric_kind,
        ) != (bits, signed, kind)
            || storage.unknown_type_flags != 0
        {
            return Err(invalid("encoding"));
        }
        let order = match entry.byte_order {
            ByteOrder::Little => Endianness::Little,
            ByteOrder::Big => Endianness::Big,
        };
        if order != storage.byte_order {
            return Err(invalid("byte_order"));
        }
        if entry.column_major != storage.column_major {
            return Err(invalid("column_major"));
        }
        if let Some(bit) = entry.bit {
            if bit >= 32 {
                return Err(invalid("bit (must be 0..31)"));
            }
        }
        if entry.min_eng.is_some_and(|v| !v.is_finite())
            || entry.max_eng.is_some_and(|v| !v.is_finite())
            || matches!((entry.min_eng, entry.max_eng), (Some(lo), Some(hi)) if lo > hi)
        {
            return Err(invalid("safety clamp bounds"));
        }
        let width = bits as usize;
        let is_1d = entry.rows == 1 || entry.columns == 1;
        if let Some(stride_bits) = entry.interleaved_stride_bits {
            if !is_1d || stride_bits < (width as i64) * 2 || stride_bits % (width as i64) != 0 {
                return Err(invalid("interleaved_stride_bits"));
            }
            let active_stride = if entry.columns > 1 {
                layout.column_stride_bits
            } else {
                layout.row_stride_bits
            };
            if active_stride != stride_bits {
                return Err(invalid("interleaved 1D stride"));
            }
            if entry.length as usize != layout.range.len() || layout.range.end > bin.len() {
                return Err(invalid("length"));
            }
        } else {
            let length = entry
                .rows
                .checked_mul(entry.columns)
                .and_then(|count| count.checked_mul(width / 8))
                .ok_or_else(|| invalid("length"))?;
            if length != entry.length as usize
                || length != layout.range.len()
                || layout.range.end > bin.len()
            {
                return Err(invalid("length"));
            }
            let (row_words, column_words) = if entry.column_major {
                (1, entry.rows)
            } else {
                (entry.columns, 1)
            };
            let stride_matches = |words: usize, actual: i64| {
                words
                    .checked_mul(width)
                    .and_then(|bits| i64::try_from(bits).ok())
                    == Some(actual)
            };
            if (entry.rows > 1 && !stride_matches(row_words, layout.row_stride_bits))
                || (entry.columns > 1 && !stride_matches(column_words, layout.column_stride_bits))
            {
                return Err(invalid("packed strides"));
            }
        }
        let end = entry
            .offset
            .checked_add(entry.length)
            .ok_or_else(|| invalid("offset + length"))?;
        const TEL1_START: u32 = 0x0080_be00;
        if entry.offset < TEL1_START + TEL1_SIZE as u32 && end > TEL1_START {
            return Err(invalid("offset (overlaps the read-only TEL1 packet)"));
        }
        ranges.push((entry.offset, end, entry.id.as_str()));
    }
    ranges.sort_unstable();
    for pair in ranges.windows(2) {
        if pair[1].0 < pair[0].1 {
            return Err(format!("{}: offset overlaps {}.", pair[1].2, pair[0].2));
        }
    }
    Ok(profile)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Sample {
    pub(crate) at_ms: u64,
    pub(crate) battery_v: f32,
    pub(crate) map: u8,
    pub(crate) shadow: bool,
    pub(crate) launch: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Reading {
    Disconnected,
    Unavailable,
    Fresh(Sample),
    Stale,
    Fault,
}

pub(crate) struct Replay(Reading);

impl Default for Replay {
    fn default() -> Self {
        Self(Reading::Disconnected)
    }
}

impl Replay {
    pub(crate) fn start(&mut self) {
        self.0 = Reading::Unavailable;
    }
    pub(crate) fn stop(&mut self) {
        self.0 = Reading::Disconnected;
    }
    pub(crate) fn fault(&mut self) {
        self.0 = Reading::Fault;
    }

    pub(crate) fn accept(&mut self, sample: Sample) -> bool {
        match self.0 {
            Reading::Unavailable => {}
            Reading::Fresh(previous) if sample.at_ms > previous.at_ms => {}
            _ => return false,
        }
        if !sample.battery_v.is_finite() {
            self.fault();
            return false;
        }
        self.0 = Reading::Fresh(sample);
        true
    }

    pub(crate) fn reading(&self, now_ms: u64) -> Reading {
        match self.0 {
            Reading::Fresh(sample) if now_ms.saturating_sub(sample.at_ms) >= 2_000 => {
                Reading::Stale
            }
            reading => reading,
        }
    }
}

// Synthetic observations are unrelated to any real ROM or capture.
const DEMO: [Sample; 3] = [
    Sample {
        at_ms: 0,
        battery_v: 12.5,
        map: 0,
        shadow: false,
        launch: false,
    },
    Sample {
        at_ms: 500,
        battery_v: 13.7,
        map: 1,
        shadow: true,
        launch: false,
    },
    Sample {
        at_ms: 1_000,
        battery_v: 13.6,
        map: 1,
        shadow: true,
        launch: true,
    },
];

mod edit_intent;
mod edit_review;
mod helper;
pub(crate) use edit_intent::EditIntent;
pub(crate) use telemetry::Channel;
mod medg981;
mod owner;
#[cfg(test)]
mod shadow_fixture;
#[cfg(test)]
mod shadow_write;
mod target_review;
mod targets;
mod telemetry;
#[cfg(test)]
mod tests;
mod transport;

use helper::Helper;
use medg981::{Medg981, TEL1_SIZE};
use owner::Controller;
use telemetry::{Observation, Quality, DISPLAY_CHANNELS};
use transport::{
    End, LiveView, ProfileBinding, Status, TelemetrySample, WorkspaceBinding, TRACE_LIMIT,
    TRACE_WINDOW_MS,
};

pub(crate) const LIVE_AGENT_WINDOW_MS: u64 = 5_000;
pub(crate) const LIVE_AGENT_SAMPLE_LIMIT: usize = 128;

#[derive(Default)]
pub(crate) struct Panel {
    pub(crate) open: bool,
    profile: Option<(Profile, ProfileBinding)>,
    profile_notice: Option<String>,
    capture_notice: Option<String>,
    target_review: target_review::TargetReview,
    edit_review: edit_review::EditReview,
    live: Controller,
    replay: Replay,
    started_at: Option<f64>,
}

impl Panel {
    pub(crate) fn active_session_id(&self) -> Option<String> {
        self.live.state.lock().unwrap().id().map(str::to_owned)
    }

    pub(crate) fn live_view(&self, window_ms: u64, limit: usize) -> Option<LiveView> {
        self.live
            .state
            .lock()
            .unwrap()
            .view(self.live.now(), window_ms, limit)
    }

    pub(crate) fn sync_xdf(&mut self, xdf: Option<&XdfDocument>) {
        let current = xdf.map(|xdf| xdf.exact_sha256.as_str());
        let binding_changed = self.live.state.lock().unwrap().has_changed_xdf(current);
        if binding_changed {
            self.live.disconnect(End::ProfileChanged);
        }
        if self
            .profile
            .as_ref()
            .is_some_and(|(_, binding)| current != Some(binding.xdf_sha256.as_str()))
        {
            self.profile = None;
            self.profile_notice =
                Some("The XDF changed. Reload the profile to validate it again.".into());
        }
    }

    pub(crate) fn show(
        &mut self,
        ctx: &egui::Context,
        bin: Option<&BinDocument>,
        xdf: Option<&XdfDocument>,
    ) {
        self.sync_xdf(xdf);
        if !self.open {
            return;
        }
        let mut open = self.open;
        egui::Window::new("Live ECU")
            .default_width(700.0)
            .default_height(540.0)
            .vscroll(true)
            .open(&mut open)
            .show(ctx, |ui| {
                self.show_connection(ui, bin, xdf);
                self.show_recording(ui);
                if let Some(view) = self.live_view(TRACE_WINDOW_MS, TRACE_LIMIT) {
                    show_dashboard(ui, &view);
                    self.target_review.show(ui, &view);
                }
                ui.separator();
                self.show_edit_review(ui, bin, xdf);
                ui.separator();
                ui.collapsing("Synthetic replay", |ui| self.show_replay(ui));
            });
        self.open = open;
        if !open {
            self.live.disconnect(End::Cancelled);
            self.replay.stop();
            self.started_at = None;
        }
    }

    fn show_connection(
        &mut self,
        ui: &mut egui::Ui,
        bin: Option<&BinDocument>,
        xdf: Option<&XdfDocument>,
    ) {
        let (status, message) = {
            let state = self.live.state.lock().unwrap();
            (state.status, state.message.clone())
        };
        let active = matches!(status, Status::Connecting | Status::Streaming);
        let ready = self.live.ready();
        ui.horizontal_wrapped(|ui| {
            ui.strong("OpenPort 2.0");
            ui.label(match status {
                Status::Disconnected if ready => "Disconnected",
                Status::Disconnected => "Closing adapter…",
                Status::Connecting => "Waiting for ECU telemetry…",
                Status::Streaming => "Connected · read-only observe mode",
                Status::Failed => "Connection interrupted",
            });
            if ui
                .add_enabled(ready, egui::Button::new("Connect"))
                .clicked()
            {
                let workspace = WorkspaceBinding {
                    xdf_sha256: xdf.map(|xdf| xdf.exact_sha256.clone()),
                    profile: self.profile.as_ref().map(|(_, binding)| binding.clone()),
                };
                if let Err(error) = self
                    .live
                    .connect(workspace, || Helper::spawn().map(Medg981::new))
                {
                    self.live.state.lock().unwrap().message = Some(error);
                }
            }
            if ui
                .add_enabled(active, egui::Button::new("Disconnect"))
                .clicked()
            {
                self.live.disconnect(End::Disconnected);
            }
        });
        if let Some(message) = message {
            ui.colored_label(ui.visuals().error_fg_color, message);
        }
        if active || !ready {
            ui.ctx().request_repaint_after(Duration::from_millis(67));
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    bin.is_some() && xdf.is_some(),
                    egui::Button::new("Load profile…"),
                )
                .clicked()
            {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("ECU profile", &["json"])
                    .pick_file()
                {
                    if let (Some(bin), Some(xdf)) = (bin, xdf) {
                        self.load_profile(&path, bin, xdf);
                    }
                }
            }
            match &self.profile {
                Some((profile, binding)) => {
                    ui.label(format!(
                        "{} · {} entries · {}",
                        profile.ecu,
                        profile.entries.len(),
                        &binding.profile_sha256[..12]
                    ));
                }
                None if bin.is_none() || xdf.is_none() => {
                    ui.label("Open a BIN and XDF to validate a local profile.");
                }
                None => {
                    ui.label("No local profile selected");
                }
            }
        });
        if let Some(message) = &self.profile_notice {
            ui.colored_label(ui.visuals().warn_fg_color, message);
        }
    }

    fn load_profile(&mut self, path: &std::path::Path, bin: &BinDocument, xdf: &XdfDocument) {
        const LIMIT: u64 = 256 * 1024;
        let result = (|| {
            let mut bytes = Vec::new();
            File::open(path)
                .and_then(|file| file.take(LIMIT + 1).read_to_end(&mut bytes))
                .map_err(|error| error.to_string())?;
            if bytes.len() as u64 > LIMIT {
                return Err("Profile exceeds 256 KiB.".to_string());
            }
            let profile = validate_profile(&bytes, bin, xdf)?;
            let binding = ProfileBinding {
                profile_sha256: sha256_hex(&bytes),
                reference_bin_sha256: profile.bin_sha256.clone(),
                xdf_sha256: xdf.exact_sha256.clone(),
            };
            Ok((profile, binding))
        })();
        match result {
            Ok((profile, binding)) => {
                self.live.disconnect(End::ProfileChanged);
                self.profile = Some((profile, binding));
                self.profile_notice = None;
            }
            Err(error) => self.profile_notice = Some(error),
        }
    }

    fn show_recording(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        let (streaming, recording, summary) = {
            let live = self.live.state.lock().unwrap();
            let capture = live.capture();
            (
                live.id().is_some(),
                capture.is_some_and(|capture| capture.end.is_none()),
                capture.map(|capture| (capture.samples.len(), capture.markers.len(), capture.end)),
            )
        };
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    streaming && summary.is_none(),
                    egui::Button::new("Start Recording"),
                )
                .clicked()
            {
                self.capture_notice = None;
                self.live.state.lock().unwrap().record(self.live.now());
            }
            if ui
                .add_enabled(recording, egui::Button::new("Mark"))
                .clicked()
            {
                self.live.state.lock().unwrap().mark(self.live.now());
            }
            if ui
                .add_enabled(recording, egui::Button::new("Stop"))
                .clicked()
            {
                self.live
                    .state
                    .lock()
                    .unwrap()
                    .stop_capture(End::Stopped, self.live.now());
            }
            if ui
                .add_enabled(
                    summary.is_some() && !recording,
                    egui::Button::new("Save Log…"),
                )
                .clicked()
            {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("TunerNook live capture", &["json"])
                    .set_file_name("live-capture.json")
                    .save_file()
                {
                    self.save_capture(&path);
                }
            }
            if let Some((samples, markers, end)) = summary {
                ui.label(format!(
                    "{} · {samples} samples · {markers} markers",
                    match end {
                        None => "Recording",
                        Some(End::Stopped) => "Stopped",
                        Some(End::Cancelled) => "Panel closed",
                        Some(End::Disconnected) => "Disconnected",
                        Some(End::SlotChanged) => "Slot changed",
                        Some(End::ProfileChanged) => "Profile changed",
                        Some(End::LimitReached) => "Recording limit reached",
                    }
                ));
            }
        });
        if let Some(message) = &self.capture_notice {
            ui.label(message);
        }
    }

    fn save_capture(&mut self, path: &std::path::Path) {
        let capture = self
            .live
            .state
            .lock()
            .unwrap()
            .capture()
            .filter(|capture| capture.end.is_some())
            .cloned();
        let Some(capture) = capture else { return };
        let result = (|| -> Result<(), String> {
            use std::io::Write;
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .map_err(|error| error.to_string())?;
            let result = (|| -> Result<(), String> {
                let mut writer = std::io::BufWriter::new(file);
                serde_json::to_writer(&mut writer, &capture).map_err(|error| error.to_string())?;
                writer
                    .write_all(b"\n")
                    .and_then(|()| writer.flush())
                    .map_err(|error| error.to_string())
            })();
            if result.is_err() {
                let _ = std::fs::remove_file(path);
            }
            result
        })();
        match result {
            Ok(()) => {
                self.live.state.lock().unwrap().capture_saved();
                self.capture_notice = Some(format!("Saved {}", path.display()));
            }
            Err(error) => {
                self.capture_notice = Some(format!("Could not save the capture: {error}"))
            }
        }
    }

    fn show_replay(&mut self, ui: &mut egui::Ui) {
        let now = ui.input(|input| input.time);
        ui.horizontal_wrapped(|ui| {
            if ui.button("Play synthetic demo").clicked() {
                self.replay.start();
                self.started_at = Some(now);
            }
            if ui.button("Disconnect replay").clicked() {
                self.replay.stop();
                self.started_at = None;
            }
            if ui
                .add_enabled(
                    self.started_at.is_some(),
                    egui::Button::new("Simulate fault"),
                )
                .clicked()
            {
                self.started_at = None;
                self.replay.fault();
            }
        });
        let elapsed = self
            .started_at
            .map_or(0, |start| ((now - start) * 1_000.0) as u64);
        if self.started_at.is_some() {
            if let Some(sample) = DEMO.iter().rev().find(|sample| sample.at_ms <= elapsed) {
                self.replay.accept(*sample);
            }
            if elapsed <= 3_000 {
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
        }
        match self.replay.reading(elapsed) {
            Reading::Disconnected => {
                ui.label("Disconnected");
            }
            Reading::Unavailable => {
                ui.label("Waiting for replay telemetry");
            }
            Reading::Fault => {
                ui.colored_label(ui.visuals().error_fg_color, "Replay fault");
            }
            Reading::Stale => {
                ui.colored_label(ui.visuals().warn_fg_color, "Replay telemetry stale");
            }
            Reading::Fresh(sample) => {
                ui.label(format!(
                    "Battery {:.1} V · Map {} · Shadow {} · Launch {}",
                    sample.battery_v,
                    sample.map,
                    if sample.shadow { "active" } else { "inactive" },
                    if sample.launch { "armed" } else { "inactive" },
                ));
            }
        }
    }
}

fn show_dashboard(ui: &mut egui::Ui, view: &LiveView) {
    let snapshot = &view.snapshot;
    let Some(sample) = &snapshot.latest else {
        return;
    };
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.strong(
            snapshot
                .strategy
                .as_deref()
                .unwrap_or("ECU strategy unavailable"),
        );
        ui.label(sample.packet.layout.label);
        ui.label("Firmware identity unverified");
        ui.label(format!(
            "Sample #{} · {:.1} Hz",
            sample.sequence, snapshot.sample_rate_hz
        ));
    });
    ui.horizontal_wrapped(|ui| {
        if snapshot.capabilities.slot_status {
            match snapshot
                .slot
                .as_ref()
                .filter(|slot| matches!(slot.quality, Quality::Fresh | Quality::Held))
                .and_then(|slot| slot.value)
            {
                Some(0.0) => {
                    ui.label("Slot 0 · stock");
                }
                Some(slot) => {
                    ui.label(format!("Active slot {slot:.0}"));
                }
                None => {
                    ui.label("Active slot unavailable");
                }
            }
        }
        if snapshot.capabilities.overlay_status {
            let overrides = snapshot
                .overrides
                .as_ref()
                .filter(|header| header.quality == Quality::Fresh);
            match overrides.and_then(|header| header.mask) {
                Some(0) => {
                    ui.label("No active RAM overrides");
                }
                Some(mask) => {
                    ui.label(format!("Active RAM overrides · mask 0x{mask:08X}"));
                }
                None if snapshot.overrides.is_some() && overrides.is_none() => {
                    ui.label("RAM override status stale");
                }
                None => {
                    ui.label("RAM override status unavailable");
                }
            }
        }
        if let Some(driver) = &snapshot.driver {
            ui.label(format!(
                "{} · API {} · driver {} · adapter firmware {}",
                driver.name, driver.api, driver.library, driver.firmware
            ));
        }
    });
    ui.small(format!(
        "{} repeats · {} out of order · {} timeouts · {} malformed",
        snapshot.stats.repeated_frames,
        snapshot.stats.out_of_order_frames,
        snapshot.stats.timeouts,
        snapshot.stats.malformed_frames,
    ));
    ui.separator();
    ui.label("Last 10 seconds");
    egui::Grid::new("live_ecu_signals")
        .num_columns(4)
        .striped(true)
        .spacing([12.0, 5.0])
        .show(ui, |ui| {
            ui.strong("Signal");
            ui.strong("Latest observation");
            ui.strong("Measured rate");
            ui.strong("Trace");
            ui.end_row();
            for &(channel, label) in DISPLAY_CHANNELS {
                let supported = snapshot.capabilities.channels.contains(&channel);
                if !supported && channel != Channel::Torque {
                    continue;
                }
                ui.label(label);
                let observation = supported
                    .then(|| sample.packet.channels.get(&channel))
                    .flatten();
                show_observation(ui, observation, snapshot.as_of_ms);
                if let Some(rate) = snapshot.channel_rate_hz.get(&channel) {
                    ui.monospace(format!("{rate:5.1} Hz"));
                } else {
                    ui.label("—");
                }
                show_trace(ui, channel, &view.recent, snapshot.as_of_ms);
                ui.end_row();
            }
        });
}

fn show_observation(ui: &mut egui::Ui, observation: Option<&Observation>, now: u64) {
    let Some(observation) = observation else {
        ui.label("Unavailable");
        return;
    };
    let Some((value, observed)) = observation.value.zip(observation.observed_ms) else {
        ui.label("Unavailable");
        return;
    };
    let quality = match observation.quality {
        Quality::Fresh => "Fresh",
        Quality::Held => "Held",
        Quality::Stale => "Stale",
        Quality::Unavailable => "Unavailable",
    };
    let digits = if observation.unit == "ratio" { 3 } else { 1 };
    let response = if observation.quality == Quality::Stale {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            format!("Stale · {value:.digits$} {}", observation.unit),
        )
    } else {
        ui.label(format!("{value:.digits$} {} · {quality}", observation.unit))
    };
    let source = match observation.source {
        Some(telemetry::Source::EcuFrame) => "ECU frame",
        Some(telemetry::Source::Obd) => "OBD",
        Some(telemetry::Source::Ram) => "ECU RAM",
        Some(telemetry::Source::Derived) => "Derived",
        None => "Unknown source",
    };
    response.on_hover_text(format!(
        "{source} · {} ms ago",
        now.saturating_sub(observed)
    ));
}

fn show_trace(ui: &mut egui::Ui, channel: Channel, samples: &[TelemetrySample], now: u64) {
    let (rect, _response) = ui.allocate_exact_size(egui::vec2(120.0, 18.0), egui::Sense::hover());
    let mut observations = Vec::new();
    for sample in samples {
        let Some(observation) = sample.packet.channels.get(&channel) else {
            continue;
        };
        if let Some((at, value)) = observation.observed_ms.zip(observation.value) {
            if observation.quality == Quality::Fresh
                && now.saturating_sub(at) <= TRACE_WINDOW_MS
                && !observations
                    .last()
                    .is_some_and(|&(last_at, _)| at <= last_at)
            {
                observations.push((at, value));
            }
        }
    }
    if observations.is_empty() {
        return;
    }
    let (mut low, mut high) = (f32::INFINITY, f32::NEG_INFINITY);
    for &(_, value) in &observations {
        low = low.min(value);
        high = high.max(value);
    }
    let stroke = egui::Stroke::new(1.0, ui.visuals().widgets.active.fg_stroke.color);
    let point = |(at, value): (u64, f32)| {
        let age = now.saturating_sub(at) as f32 / TRACE_WINDOW_MS as f32;
        let height = if high == low {
            0.5
        } else {
            ((f64::from(value) - f64::from(low)) / (f64::from(high) - f64::from(low))) as f32
        };
        egui::pos2(
            rect.right() - rect.width() * age,
            rect.bottom() - rect.height() * height,
        )
    };
    let painter = ui.painter_at(rect);
    for pair in observations.windows(2) {
        let [first, second] = pair else { continue };
        if second.0.saturating_sub(first.0) <= 1_000 {
            painter.line_segment([point(*first), point(*second)], stroke);
        }
    }
    if let Some(&last) = observations.last() {
        painter.circle_filled(point(last), 1.6, stroke.color);
    }
}
