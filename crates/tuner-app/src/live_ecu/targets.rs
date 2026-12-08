//! Per-target comparison over a recorded pull. This module has no write authority.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Signal {
    ManifoldBoost,
    EstimatedTorque,
    DynoWheelTorque,
    Lambda,
    RailPressure,
}

impl Signal {
    /// Pull observations must be normalized to the target's unit before scoring.
    pub(super) fn unit(self) -> &'static str {
        match self {
            Self::ManifoldBoost => "psi gauge",
            Self::EstimatedTorque | Self::DynoWheelTorque => "N·m",
            Self::Lambda => "lambda",
            Self::RailPressure => "psi",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Measured {
    pub(super) value: f64,
    pub(super) unit: &'static str,
    pub(super) at_ms: u64,
    pub(super) fresh: bool,
}

pub(super) struct PullSample {
    pub(super) rpm: f64,
    pub(super) load: Option<f64>,
    pub(super) gear: Option<u8>,
    pub(super) slot: Option<u8>,
    pub(super) shifting: bool,
    pub(super) time_ms: u64,
    pub(super) readings: Vec<(Signal, Measured)>,
}

pub(super) struct TargetProfile {
    pub(super) signal: Signal,
    /// Strictly ascending RPM breakpoints, with target values in the signal's unit.
    pub(super) points: Vec<(f64, f64)>,
    pub(super) tolerance: f64,
    pub(super) load: Option<(f64, f64)>,
    pub(super) gear: Option<u8>,
    pub(super) slot: Option<u8>,
}

#[derive(Debug, PartialEq)]
pub(super) struct PullReport {
    pub(super) unit: &'static str,
    /// Frames in the requested operating range, even if the measured signal was unavailable.
    pub(super) eligible_frames: usize,
    pub(super) compared: usize,
    pub(super) within_tolerance: usize,
    /// Observed minus requested.
    pub(super) mean_signed_error: Option<f64>,
    pub(super) mean_absolute_error: Option<f64>,
}

impl TargetProfile {
    fn validate(&self) -> Result<(), &'static str> {
        if self.points.len() < 2
            || self
                .points
                .iter()
                .any(|(rpm, target)| !rpm.is_finite() || *rpm < 0.0 || !target.is_finite())
            || self.points.windows(2).any(|pair| pair[0].0 >= pair[1].0)
        {
            return Err("target curve requires finite, strictly increasing RPM breakpoints");
        }
        if !self.tolerance.is_finite() || self.tolerance < 0.0 {
            return Err("invalid tolerance");
        }
        if self
            .load
            .is_some_and(|(min, max)| !min.is_finite() || !max.is_finite() || min > max)
        {
            return Err("invalid load range");
        }
        Ok(())
    }

    fn at(&self, sample: &PullSample) -> Option<f64> {
        if sample.shifting
            || sample.slot != self.slot
            || self.gear.is_some_and(|gear| sample.gear != Some(gear))
            || self.load.is_some_and(|(min, max)| {
                !sample.load.is_some_and(|load| (min..=max).contains(&load))
            })
        {
            return None;
        }
        self.points.windows(2).find_map(|pair| {
            let (start_rpm, start_target) = pair[0];
            let (end_rpm, end_target) = pair[1];
            if !(start_rpm..=end_rpm).contains(&sample.rpm) {
                return None;
            }
            let fraction = (sample.rpm - start_rpm) / (end_rpm - start_rpm);
            Some(start_target * (1.0 - fraction) + end_target * fraction)
        })
    }
}

pub(super) fn evaluate_pull(
    samples: &[PullSample],
    profile: &TargetProfile,
) -> Result<PullReport, &'static str> {
    profile.validate()?;
    let mut eligible_frames = 0;
    let mut compared = 0;
    let mut within_tolerance = 0;
    let mut signed = 0.0;
    let mut absolute = 0.0;
    let mut last_observation = None;
    for sample in samples {
        let Some(target) = profile.at(sample) else {
            continue;
        };
        eligible_frames += 1;
        let Some((_, observed)) = sample
            .readings
            .iter()
            .find(|(signal, _)| *signal == profile.signal)
        else {
            continue;
        };
        if !observed.fresh
            || observed.unit != profile.signal.unit()
            || observed.at_ms > sample.time_ms
            || last_observation.is_some_and(|last| observed.at_ms <= last)
            || !observed.value.is_finite()
        {
            continue;
        }
        let error = observed.value - target;
        if !error.is_finite() {
            return Err("observation and target produce a nonfinite error");
        }
        last_observation = Some(observed.at_ms);
        compared += 1;
        within_tolerance += usize::from(error.abs() <= profile.tolerance);
        let weight = 1.0 / compared as f64;
        signed = signed * (1.0 - weight) + error * weight;
        absolute = absolute * (1.0 - weight) + error.abs() * weight;
    }
    Ok(PullReport {
        unit: profile.signal.unit(),
        eligible_frames,
        compared,
        within_tolerance,
        mean_signed_error: (compared != 0).then_some(signed),
        mean_absolute_error: (compared != 0).then_some(absolute),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(signal: Signal) -> TargetProfile {
        TargetProfile {
            signal,
            points: vec![(2000.0, 8.0), (4000.0, 12.0)],
            tolerance: 0.5,
            load: None,
            gear: None,
            slot: Some(1),
        }
    }

    fn sample(time_ms: u64, rpm: f64, measured: f64) -> PullSample {
        PullSample {
            rpm,
            load: Some(0.8),
            gear: None,
            slot: Some(1),
            shifting: false,
            time_ms,
            readings: vec![(
                Signal::ManifoldBoost,
                Measured {
                    value: measured,
                    unit: "psi gauge",
                    at_ms: time_ms,
                    fresh: true,
                },
            )],
        }
    }

    #[test]
    fn tracks_target_error_without_extrapolating_or_accepting_another_slot() {
        let mut wrong_slot = sample(300, 3000.0, 40.0);
        wrong_slot.slot = Some(2);
        let samples = [
            sample(100, 3000.0, 9.0),
            sample(200, 4000.0, 12.25),
            wrong_slot,
            sample(400, 4200.0, 45.0),
        ];
        let result = evaluate_pull(&samples, &profile(Signal::ManifoldBoost)).unwrap();
        assert_eq!(result.compared, 2);
        assert_eq!(result.within_tolerance, 1);
        assert_eq!(result.mean_signed_error, Some(-0.375));
        assert_eq!(result.mean_absolute_error, Some(0.625));
    }

    #[test]
    fn missing_torque_and_unknown_gear_produce_no_comparison() {
        let samples = [sample(100, 3000.0, 9.0)];
        let torque = evaluate_pull(&samples, &profile(Signal::EstimatedTorque)).unwrap();
        assert_eq!(torque.compared, 0);
        assert_eq!(torque.mean_absolute_error, None);

        let mut target = profile(Signal::ManifoldBoost);
        target.gear = Some(3);
        let result = evaluate_pull(&samples, &target).unwrap();
        assert_eq!(result.compared, 0);
    }

    #[test]
    fn rejects_held_repeated_or_shift_samples() {
        let mut held = sample(300, 3000.0, 10.0);
        held.readings[0].1.fresh = false;
        let mut repeated = sample(200, 3000.0, 10.0);
        repeated.readings[0].1.at_ms = 100;
        let mut shifting = sample(400, 3000.0, 10.0);
        shifting.shifting = true;
        let samples = [sample(100, 3000.0, 10.0), repeated, held, shifting];
        let result = evaluate_pull(&samples, &profile(Signal::ManifoldBoost)).unwrap();
        assert_eq!(result.compared, 1);
        assert_eq!(result.within_tolerance, 1);
    }

    #[test]
    fn each_signal_uses_its_own_measurement_and_unit() {
        let mut run = sample(100, 3000.0, 10.0);
        run.readings.extend([
            (
                Signal::Lambda,
                Measured {
                    value: 0.82,
                    at_ms: 100,
                    unit: "lambda",
                    fresh: true,
                },
            ),
            (
                Signal::RailPressure,
                Measured {
                    value: 2.0,
                    at_ms: 100,
                    unit: "MPa",
                    fresh: true,
                },
            ),
            (
                Signal::DynoWheelTorque,
                Measured {
                    value: 390.0,
                    at_ms: 100,
                    unit: "N·m",
                    fresh: true,
                },
            ),
        ]);
        let samples = [run];
        let mut target = profile(Signal::Lambda);
        target.points = vec![(2000.0, 0.80), (4000.0, 0.80)];
        let lambda = evaluate_pull(&samples, &target).unwrap();
        assert_eq!(lambda.unit, "lambda");
        assert_eq!(lambda.compared, 1);
        assert_eq!(
            evaluate_pull(&samples, &profile(Signal::RailPressure))
                .unwrap()
                .compared,
            0
        );
        assert_eq!(
            evaluate_pull(&samples, &profile(Signal::EstimatedTorque))
                .unwrap()
                .compared,
            0
        );
        assert_eq!(
            evaluate_pull(&samples, &profile(Signal::DynoWheelTorque))
                .unwrap()
                .compared,
            1
        );
    }

    #[test]
    fn a_backend_without_map_slots_can_still_score_a_pull() {
        let mut target = profile(Signal::ManifoldBoost);
        target.slot = None;
        let mut reading = sample(100, 3000.0, 10.0);
        reading.slot = None;
        assert_eq!(evaluate_pull(&[reading], &target).unwrap().compared, 1);
    }

    #[test]
    fn invalid_targets_cannot_return_scores() {
        let mut target = profile(Signal::ManifoldBoost);
        target.points[1].0 = 2000.0;
        assert!(evaluate_pull(&[], &target).is_err());
        target.points[1].0 = 4000.0;
        target.tolerance = f64::NAN;
        assert!(evaluate_pull(&[], &target).is_err());
    }
}
