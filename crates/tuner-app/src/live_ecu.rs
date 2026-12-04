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
        let width = bits as usize;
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
        let end = entry
            .offset
            .checked_add(entry.length)
            .ok_or_else(|| invalid("offset + length"))?;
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

#[derive(Default)]
pub(crate) struct Panel {
    pub(crate) open: bool,
    profile: Option<(Profile, u64)>,
    profile_notice: Option<String>,
    replay: Replay,
    started_at: Option<f64>,
}

impl Panel {
    fn stop(&mut self) {
        self.replay.stop();
        self.started_at = None;
    }

    pub(crate) fn show(
        &mut self,
        ctx: &egui::Context,
        bin: Option<&BinDocument>,
        xdf: Option<&XdfDocument>,
        revision: u64,
    ) {
        if self
            .profile
            .as_ref()
            .is_some_and(|(_, bound)| *bound != revision)
        {
            self.profile = None;
            self.profile_notice =
                Some("The workspace changed. Reload the profile to validate it again.".into());
            self.stop();
        }
        if !self.open {
            return;
        }

        let now = ctx.input(|input| input.time);
        let mut open = self.open;
        egui::Window::new("Live ECU")
            .open(&mut open)
            .show(ctx, |ui| {
                ui.heading("Offline profile and replay");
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
                            self.stop();
                            self.profile = None;
                            self.profile_notice = None;
                            let result = (|| {
                                const LIMIT: u64 = 256 * 1024;
                                let mut bytes = Vec::new();
                                File::open(path)
                                    .and_then(|file| file.take(LIMIT + 1).read_to_end(&mut bytes))
                                    .map_err(|error| error.to_string())?;
                                if bytes.len() as u64 > LIMIT {
                                    return Err("Profile exceeds 256 KiB.".into());
                                }
                                validate_profile(&bytes, bin, xdf)
                            })();
                            match result {
                                Ok(profile) => self.profile = Some((profile, revision)),
                                Err(error) => self.profile_notice = Some(error),
                            }
                        }
                    }
                }
                if bin.is_none() || xdf.is_none() {
                    ui.label("Open a BIN and XDF to load a profile.");
                }
                if let Some((profile, _)) = &self.profile {
                    ui.label(format!(
                        "Validated against open files: {} · {} entries",
                        profile.ecu,
                        profile.entries.len()
                    ));
                }
                if let Some(message) = &self.profile_notice {
                    ui.colored_label(ui.visuals().warn_fg_color, message);
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Play synthetic demo").clicked() {
                        self.replay.start();
                        self.started_at = Some(now);
                    }
                    if ui.button("Disconnect replay").clicked() {
                        self.stop();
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
                    if elapsed < 3_000 {
                        ctx.request_repaint_after(Duration::from_millis(100));
                    }
                }
                ui.label("Telemetry source: synthetic replay");
                match self.replay.reading(elapsed) {
                    Reading::Disconnected => {
                        ui.label("Disconnected");
                    }
                    Reading::Unavailable => {
                        ui.label("Waiting for telemetry");
                    }
                    Reading::Fault => {
                        ui.colored_label(ui.visuals().error_fg_color, "Replay fault");
                    }
                    Reading::Stale => {
                        ui.colored_label(ui.visuals().warn_fg_color, "Telemetry stale");
                    }
                    Reading::Fresh(sample) => {
                        ui.label(format!(
                            "Battery: {:.1} V · Map: {} · Sample age: {} ms",
                            sample.battery_v,
                            sample.map,
                            elapsed.saturating_sub(sample.at_ms)
                        ));
                        ui.label(format!(
                            "Shadow: {} · Launch: {}",
                            if sample.shadow { "active" } else { "inactive" },
                            if sample.launch { "armed" } else { "inactive" }
                        ));
                    }
                }
            });
        self.open = open;
        if !open {
            self.stop();
        }
    }
}
