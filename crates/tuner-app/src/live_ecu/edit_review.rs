use eframe::egui;
use tuner_core::BinDocument;
use tuner_xdf::XdfDocument;

use super::edit_intent::EditScope;
use super::transport::{EditCapability, LiveView, Snapshot};
use super::{
    EditIntent, Panel, Quality, TelemetrySample, LIVE_AGENT_SAMPLE_LIMIT, LIVE_AGENT_WINDOW_MS,
};

const REVIEW_MS: u64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EditCommand {
    Prepare,
    Apply,
    Undo,
    RevertToFlash,
    Reconcile,
}

impl EditCommand {
    pub(super) fn mutates(self) -> bool {
        matches!(self, Self::Apply | Self::Undo | Self::RevertToFlash)
    }
}

#[allow(dead_code)] // Constructed by verified write adapters once bench identity is enabled.
#[derive(Debug, PartialEq)]
pub(super) enum EditOutcome {
    Preview {
        current: f64,
        before: Vec<u8>,
        after: Vec<u8>,
    },
    Applied,
    Restored,
    Reverted,
    Unchanged,
    Unknown(String),
}

#[derive(Default)]
pub(super) struct EditReview {
    selected_cell: Option<(String, usize, usize)>,
    value: String,
    pub(super) staged: Option<StagedEdit>,
    applied_intent: Option<EditIntent>,
    pending_rx: Option<(
        EditCommand,
        std::sync::mpsc::Receiver<Result<EditOutcome, String>>,
    )>,
    notice: Option<String>,
}

pub(super) struct StagedEdit {
    intent: EditIntent,
    title: String,
    reference: f64,
    reference_bytes: Vec<u8>,
    encoded: Vec<u8>,
    evidence: Vec<TelemetrySample>,
    task_id: Option<String>,
    expires_ms: u64,
}

impl Panel {
    pub(crate) fn select_live_cell(&mut self, id: &str, row: usize, column: usize) {
        self.open = true;
        self.edit_review.selected_cell = Some((id.into(), row, column));
        self.edit_review.value.clear();
        self.edit_review.notice = None;
    }

    pub(crate) fn stage_agent(
        &mut self,
        task_id: &str,
        intent: EditIntent,
        bin: Option<&BinDocument>,
        xdf: Option<&XdfDocument>,
    ) -> Result<(), String> {
        self.stage_edit(intent, Some(task_id.into()), bin, xdf)?;
        self.open = true;
        Ok(())
    }

    fn stage_edit(
        &mut self,
        intent: EditIntent,
        task_id: Option<String>,
        bin: Option<&BinDocument>,
        xdf: Option<&XdfDocument>,
    ) -> Result<(), String> {
        let view = self.edit_scope()?;
        let (profile, binding) = self
            .profile
            .as_ref()
            .ok_or("Load a matching local ECU profile before staging live edits.")?;
        let (profile_hash, slot) = current_binding(&view.snapshot)
            .ok_or("The live profile or fresh map slot is unavailable. Reconnect after loading the profile.")?;
        if binding.profile_sha256 != profile_hash {
            return Err("The local ECU profile changed. Reconnect before staging.".into());
        }
        if self
            .edit_review
            .staged
            .as_ref()
            .is_some_and(|edit| edit.matches(&view))
        {
            return Err("Review or discard the staged live edit first.".into());
        }
        let recent_sequences: Vec<_> = view.recent.iter().map(|sample| sample.sequence).collect();
        intent
            .validate(&EditScope {
                session_id: &view.snapshot.session_id,
                profile_sha256: profile_hash,
                map_slot: Some(slot),
                recent_sequences: &recent_sequences,
            })
            .map_err(|error| error.to_string())?;
        let xdf = xdf
            .filter(|xdf| xdf.exact_sha256 == binding.xdf_sha256)
            .ok_or("The active XDF does not match the profile.")?;
        let bin = bin.ok_or("A reference BIN is required for the review.")?;
        let entry = profile
            .entries
            .iter()
            .find(|entry| entry.id == intent.parameter_id)
            .ok_or("The active profile does not list this XDF parameter.")?;
        if let Some(min) = entry.min_eng {
            if intent.engineering_value < min {
                return Err(format!(
                    "Proposed value {} is below profile safety minimum {min}.",
                    intent.engineering_value
                ));
            }
        }
        if let Some(max) = entry.max_eng {
            if intent.engineering_value > max {
                return Err(format!(
                    "Proposed value {} exceeds profile safety maximum {max}.",
                    intent.engineering_value
                ));
            }
        }
        let parameter = xdf
            .parameter(&intent.parameter_id)
            .ok_or("The XDF does not define the proposed parameter.")?;
        parameter
            .cell_offset_in_table(intent.row, intent.column)
            .map_err(|error| error.to_string())?;
        let range = parameter
            .cell_range(intent.row, intent.column)
            .map_err(|error| error.to_string())?;
        let reference = parameter
            .read_engineering_cell(bin, intent.row, intent.column)
            .map_err(|error| error.to_string())?;
        let encoded = parameter
            .encode_engineering_cell_bytes(intent.engineering_value)
            .map_err(|error| error.to_string())?;
        let evidence = view
            .recent
            .into_iter()
            .filter(|sample| intent.evidence_sequences.contains(&sample.sequence))
            .collect();
        self.edit_review.staged = Some(StagedEdit {
            intent,
            title: parameter.title.clone(),
            reference,
            reference_bytes: bin.bytes()[range.start..range.end].to_vec(),
            encoded,
            evidence,
            task_id,
            expires_ms: view.snapshot.as_of_ms.saturating_add(REVIEW_MS),
        });
        self.edit_review.notice = None;
        Ok(())
    }

    fn edit_scope(&self) -> Result<LiveView, String> {
        self.live_view(LIVE_AGENT_WINDOW_MS, LIVE_AGENT_SAMPLE_LIMIT)
            .ok_or_else(|| "Connect to a live ECU session before staging edits.".into())
    }

    fn stage_selected_cell(
        &mut self,
        bin: Option<&BinDocument>,
        xdf: Option<&XdfDocument>,
    ) -> Result<(), String> {
        let Some((parameter_id, row, column)) = self.edit_review.selected_cell.clone() else {
            return Err("Select one cell from a table's Cells menu.".into());
        };
        let engineering_value = self
            .edit_review
            .value
            .trim()
            .parse()
            .map_err(|_| "Enter a finite engineering value.".to_owned())?;
        let view = self.edit_scope()?;
        let (profile_sha256, slot) = current_binding(&view.snapshot)
            .ok_or("Load a matching local profile and connect with a known map slot.")?;
        let sample = view.recent.last().ok_or("Wait for a fresh live sample.")?;
        self.stage_edit(
            EditIntent {
                session_id: view.snapshot.session_id.clone(),
                profile_sha256: profile_sha256.into(),
                map_slot: Some(slot),
                parameter_id,
                row,
                column,
                engineering_value,
                evidence_sequences: vec![sample.sequence],
            },
            None,
            bin,
            xdf,
        )
    }

    pub(super) fn show_edit_review(
        &mut self,
        ui: &mut egui::Ui,
        bin: Option<&BinDocument>,
        xdf: Option<&XdfDocument>,
    ) {
        ui.heading("Live edit review");
        let view = self.edit_scope().ok();
        let capability = view
            .as_ref()
            .map(|view| view.snapshot.capabilities.live_edit)
            .unwrap_or_default();
        if capability == EditCapability::Unavailable {
            ui.label(
                "Apply unavailable · this adapter has no verified firmware and write binding.",
            );
        }
        if let Some((id, row, column)) = &self.edit_review.selected_cell {
            let title = xdf
                .and_then(|xdf| xdf.parameter(id))
                .map_or(id.as_str(), |parameter| &parameter.title);
            ui.label(format!("{title} · row {} · column {}", row + 1, column + 1));
            let stage = ui
                .horizontal_wrapped(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.edit_review.value)
                            .desired_width(120.0)
                            .hint_text("Engineering value"),
                    );
                    ui.button("Stage live edit").clicked()
                })
                .inner;
            if stage {
                self.edit_review.notice = self.stage_selected_cell(bin, xdf).err();
            }
        } else if self.edit_review.staged.is_none() {
            ui.label("Select one cell in a table and choose Cells → Review live edit.");
        }
        if let Some((cmd, rx)) = &self.edit_review.pending_rx {
            match rx.try_recv() {
                Ok(Ok(outcome)) => {
                    let cmd = *cmd;
                    self.edit_review.pending_rx = None;
                    self.edit_review.notice = Some(match outcome {
                        EditOutcome::Preview {
                            current,
                            before,
                            after,
                        } => format!(
                            "ECU preview: {current} ({} → {})",
                            formatted_bytes(&before),
                            formatted_bytes(&after)
                        ),
                        EditOutcome::Applied => {
                            if let Some(staged) = self.edit_review.staged.take() {
                                self.edit_review.applied_intent = Some(staged.intent);
                            }
                            "Applied and readback-verified in Shadow RAM.".into()
                        }
                        EditOutcome::Restored => {
                            self.edit_review.applied_intent = None;
                            "Undone and restored previous Shadow RAM bytes.".into()
                        }
                        EditOutcome::Reverted => {
                            self.edit_review.applied_intent = None;
                            self.edit_review.staged = None;
                            "Reverted Shadow RAM overlay to Flash.".into()
                        }
                        EditOutcome::Unchanged => {
                            format!("{cmd:?}: ECU Shadow RAM is unchanged.")
                        }
                        EditOutcome::Unknown(detail) => {
                            format!("Unknown transaction state: {detail}")
                        }
                    });
                }
                Ok(Err(error)) => {
                    self.edit_review.pending_rx = None;
                    self.edit_review.notice = Some(error);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.edit_review.pending_rx = None;
                    self.edit_review.notice =
                        Some("Live adapter worker disconnected during edit.".into());
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let busy = self.edit_review.pending_rx.is_some();
        let verified = capability == EditCapability::Verified;
        if let Some(edit) = &self.edit_review.staged {
            let current = view.as_ref().is_some_and(|view| edit.matches(view));
            let intent_clone = edit.intent.clone();
            ui.strong(if !current {
                "Expired · stage again with current evidence"
            } else if !verified {
                "Unavailable · reference preview"
            } else {
                "Pending desktop approval"
            });
            ui.label(format!(
                "{} · row {} · column {}",
                edit.title,
                edit.intent.row + 1,
                edit.intent.column + 1
            ));
            ui.label(format!(
                "BIN reference {} → proposed {}",
                edit.reference, edit.intent.engineering_value
            ));
            ui.monospace(format!(
                "{} → {}",
                formatted_bytes(&edit.reference_bytes),
                formatted_bytes(&edit.encoded)
            ));
            ui.label(format!(
                "Map slot {} · {}",
                edit.intent.map_slot.unwrap_or_default(),
                if edit.task_id.is_some() {
                    "NookLink proposal"
                } else {
                    "Operator proposal"
                }
            ));
            ui.horizontal_wrapped(|ui| {
                ui.label("Live samples");
                for sample in &edit.evidence {
                    ui.label(format!(
                        "#{} at {:.2} s",
                        sample.sequence,
                        sample.received_ms as f64 / 1000.0
                    ));
                }
            });
            let can_run = verified && current && !busy;
            let mut dispatch = None;
            let mut discard = false;
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(can_run, egui::Button::new("Preview ECU"))
                    .clicked()
                {
                    dispatch = Some(EditCommand::Prepare);
                }
                if ui
                    .add_enabled(can_run, egui::Button::new("Apply to Shadow RAM"))
                    .clicked()
                {
                    dispatch = Some(EditCommand::Apply);
                }
                if ui
                    .add_enabled(verified && !busy, egui::Button::new("Reconcile"))
                    .clicked()
                {
                    dispatch = Some(EditCommand::Reconcile);
                }
                if ui.button("Discard").clicked() {
                    discard = true;
                }
            });
            if let Some(cmd) = dispatch {
                match self.live.edit(&intent_clone, cmd) {
                    Ok(rx) => self.edit_review.pending_rx = Some((cmd, rx)),
                    Err(error) => self.edit_review.notice = Some(error),
                }
            } else if discard {
                self.edit_review.staged = None;
            }
        }
        if let Some(applied) = self.edit_review.applied_intent.clone() {
            let mut dispatch = None;
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(verified && !busy, egui::Button::new("Undo Shadow RAM"))
                    .clicked()
                {
                    dispatch = Some(EditCommand::Undo);
                }
                if ui
                    .add_enabled(verified && !busy, egui::Button::new("Revert to Flash"))
                    .clicked()
                {
                    dispatch = Some(EditCommand::RevertToFlash);
                }
            });
            if let Some(cmd) = dispatch {
                match self.live.edit(&applied, cmd) {
                    Ok(rx) => self.edit_review.pending_rx = Some((cmd, rx)),
                    Err(error) => self.edit_review.notice = Some(error),
                }
            }
        }
        if let Some(notice) = &self.edit_review.notice {
            ui.colored_label(ui.visuals().warn_fg_color, notice);
        }
    }
}

impl StagedEdit {
    fn matches(&self, view: &LiveView) -> bool {
        self.expires_ms >= view.snapshot.as_of_ms
            && self.intent.session_id == view.snapshot.session_id
            && current_binding(&view.snapshot).is_some_and(|(profile, slot)| {
                self.intent.profile_sha256 == profile && self.intent.map_slot == Some(slot)
            })
    }
}

pub(super) fn current_binding(snapshot: &Snapshot) -> Option<(&str, u8)> {
    let profile = snapshot.workspace.profile.as_ref()?;
    let slot = snapshot
        .slot
        .as_ref()
        .filter(|observation| observation.quality == Quality::Fresh)?
        .value?;
    if !(0.0..=255.0).contains(&slot) || slot.fract() != 0.0 {
        return None;
    }
    Some((&profile.profile_sha256, slot as u8))
}

fn formatted_bytes(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}
