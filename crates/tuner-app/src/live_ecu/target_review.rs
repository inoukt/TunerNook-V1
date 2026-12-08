use eframe::egui;

use super::targets::{evaluate_pull, Measured, PullSample, Signal, TargetProfile};
use super::telemetry::{Channel, Quality};
use super::transport::LiveView;

const TARGETS: &[(Signal, Channel, &str)] = &[
    (
        Signal::ManifoldBoost,
        Channel::ManifoldBoost,
        "Manifold boost",
    ),
    (
        Signal::EstimatedTorque,
        Channel::Torque,
        "ECU-estimated torque",
    ),
    (
        Signal::DynoWheelTorque,
        Channel::DynoWheelTorque,
        "Dyno wheel torque",
    ),
    (Signal::Lambda, Channel::Lambda, "Lambda"),
    (Signal::RailPressure, Channel::RailActual, "Rail pressure"),
];

#[derive(Default)]
struct Curve {
    start: String,
    end: String,
    tolerance: String,
}

#[derive(PartialEq)]
struct BaselineKey {
    session: String,
    rpm: [f64; 2],
    values: [f64; 3],
}

struct Baseline {
    key: BaselineKey,
    absolute_error: f64,
    through_ms: u64,
}

pub(super) struct TargetReview {
    rpm: [f64; 2],
    curves: [Curve; 5],
    baselines: [Option<Baseline>; 5],
}

impl Default for TargetReview {
    fn default() -> Self {
        Self {
            rpm: [2000.0, 4000.0],
            curves: std::array::from_fn(|_| Curve::default()),
            baselines: std::array::from_fn(|_| None),
        }
    }
}

impl TargetReview {
    pub(super) fn show(&mut self, ui: &mut egui::Ui, view: &LiveView) {
        ui.collapsing("Target comparison", |ui| {
            ui.label("Compare fresh readings in the recent live trace. Pin a baseline before the next pull.");
            ui.horizontal(|ui| {
                ui.label("RPM window");
                ui.add(egui::DragValue::new(&mut self.rpm[0]).speed(50));
                ui.label("to");
                ui.add(egui::DragValue::new(&mut self.rpm[1]).speed(50));
            });
            let slot = view.snapshot.slot.as_ref().and_then(|value| value.value).map(|slot| slot as u8);
            if view.snapshot.capabilities.slot_status && slot.is_none() {
                ui.label("Waiting for the active map slot.");
                return;
            }
            let samples = normalize(view, slot);
            for (index, &(signal, channel, label)) in TARGETS.iter().enumerate() {
                if signal == Signal::DynoWheelTorque && !view.snapshot.capabilities.channels.contains(&channel) {
                    continue;
                }
                ui.separator();
                ui.strong(format!("{label} ({})", signal.unit()));
                if !view.snapshot.capabilities.channels.contains(&channel) {
                    ui.label("Unavailable from this adapter");
                    continue;
                }
                let curve = &mut self.curves[index];
                ui.horizontal_wrapped(|ui| {
                    for (name, text) in [("At start", &mut curve.start), ("At end", &mut curve.end), ("Tolerance", &mut curve.tolerance)] {
                        ui.label(name);
                        ui.add(egui::TextEdit::singleline(text).desired_width(66.0));
                    }
                });
                let Some(values) = curve.values() else {
                    ui.label("Enter start and end targets and a tolerance.");
                    continue;
                };
                let profile = TargetProfile {
                    signal,
                    points: vec![(self.rpm[0], values[0]), (self.rpm[1], values[1])],
                    tolerance: values[2],
                    load: None,
                    gear: None,
                    slot,
                };
                let result = match evaluate_pull(&samples, &profile) {
                    Ok(result) => result,
                    Err(error) => {
                        ui.label(error);
                        continue;
                    }
                };
                let (Some(signed), Some(absolute)) = (result.mean_signed_error, result.mean_absolute_error) else {
                    ui.label("No fresh measurements in this RPM window.");
                    continue;
                };
                ui.label(format!("Mean error {signed:+.2} {} · mean absolute error {absolute:.2} · {}/{} within tolerance · {} eligible frames",
                    result.unit, result.within_tolerance, result.compared, result.eligible_frames));
                let key = BaselineKey {
                    session: view.snapshot.session_id.clone(),
                    rpm: self.rpm,
                    values,
                };
                if let Some(baseline) = &self.baselines[index] {
                    if baseline.key == key {
                        let candidate = evaluate_pull(after_baseline(&samples, baseline.through_ms), &profile)
                            .ok()
                            .and_then(|report| report.mean_absolute_error);
                        if let Some(candidate) = candidate {
                            ui.label(format!(
                                "Since baseline: {:+.2} {} mean absolute error",
                                candidate - baseline.absolute_error, result.unit
                            ));
                        } else {
                            ui.label("Waiting for a fresh trace after the baseline.");
                        }
                    } else {
                        ui.label("Baseline belongs to a different target or session.");
                    }
                }
                if ui.button("Pin current trace as baseline").clicked() {
                    self.baselines[index] = Some(Baseline {
                        key,
                        absolute_error: absolute,
                        through_ms: samples.last().map_or(0, |sample| sample.time_ms),
                    });
                }
            }
        });
    }
}

impl Curve {
    fn values(&self) -> Option<[f64; 3]> {
        Some([
            self.start.trim().parse().ok()?,
            self.end.trim().parse().ok()?,
            self.tolerance.trim().parse().ok()?,
        ])
    }
}

fn normalize(view: &LiveView, slot: Option<u8>) -> Vec<PullSample> {
    view.recent
        .iter()
        .filter_map(|sample| {
            let rpm = sample.packet.channels.get(&Channel::Rpm)?;
            if rpm.quality != Quality::Fresh {
                return None;
            }
            let readings = TARGETS
                .iter()
                .filter_map(|&(signal, channel, _)| {
                    let observation = sample.packet.channels.get(&channel)?;
                    let unit = if signal == Signal::Lambda && observation.unit == "ratio" {
                        "lambda"
                    } else {
                        observation.unit
                    };
                    Some((
                        signal,
                        Measured {
                            value: f64::from(observation.value?),
                            unit,
                            at_ms: observation.observed_ms?,
                            fresh: observation.quality == Quality::Fresh,
                        },
                    ))
                })
                .collect();
            Some(PullSample {
                rpm: f64::from(rpm.value?),
                load: None,
                gear: None,
                slot,
                shifting: sample
                    .packet
                    .channels
                    .get(&Channel::CylinderCut)
                    .and_then(|reading| reading.value)
                    .is_some_and(|cut| cut > 0.0),
                time_ms: sample.received_ms,
                readings,
            })
        })
        .collect()
}

fn after_baseline(samples: &[PullSample], through_ms: u64) -> &[PullSample] {
    &samples[samples.partition_point(|sample| sample.time_ms <= through_ms)..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_uses_only_samples_after_the_pinned_baseline() {
        let samples = [1, 2, 3, 4].map(|time_ms| PullSample {
            rpm: 3000.0,
            load: None,
            gear: None,
            slot: None,
            shifting: false,
            time_ms,
            readings: vec![],
        });
        let next = after_baseline(&samples, 3);
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].time_ms, 4);
        assert!(after_baseline(&samples, 4).is_empty());
    }
}
