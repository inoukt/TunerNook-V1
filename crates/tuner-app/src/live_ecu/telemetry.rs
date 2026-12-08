use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct Layout {
    pub(crate) id: &'static str,
    pub(crate) label: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Channel {
    Rpm,
    VehicleSpeed,
    PedalRaw,
    Load,
    ManifoldPressure,
    ManifoldBoost,
    BarometricPressure,
    TipRequested,
    TipActual,
    TipBoost,
    WastegateDuty,
    SparkCylinder1,
    KnockAdjustment,
    Lambda,
    WotLambda,
    RailActual,
    RailRequested,
    VctRequested,
    VctSlew,
    Coolant,
    ChargeAir,
    ThrottleRaw,
    Throttle,
    RpmLimit,
    ParkNeutralRaw,
    SelectShiftRaw,
    BrakeRaw,
    TorqueReductionReason,
    CylinderCut,
    PaddleBRaw,
    PaddleARaw,
    ActiveSlot,
    LaunchActive,
    SportIdleActive,
    LaunchTicks,
    TachTimer,
    Torque,
    DynoWheelTorque,
}

pub(crate) const DISPLAY_CHANNELS: &[(Channel, &str)] = &[
    (Channel::Rpm, "Engine speed"),
    (Channel::Load, "Engine load"),
    (Channel::ManifoldBoost, "Manifold boost"),
    (Channel::ManifoldPressure, "Manifold pressure"),
    (Channel::TipActual, "Throttle-inlet pressure"),
    (Channel::BarometricPressure, "Barometric pressure"),
    (Channel::Lambda, "Measured lambda"),
    (Channel::WotLambda, "WOT lambda target"),
    (Channel::RailActual, "Measured rail pressure"),
    (Channel::RailRequested, "Requested rail pressure"),
    (Channel::Throttle, "Throttle position"),
    (Channel::KnockAdjustment, "Knock adjustment"),
    (Channel::Coolant, "Coolant temperature"),
    (Channel::ChargeAir, "Charge-air temperature"),
    (Channel::Torque, "ECU-estimated torque"),
];

impl Channel {
    pub(crate) fn unit(self) -> &'static str {
        match self {
            Self::Rpm | Self::RpmLimit => "rpm",
            Self::VehicleSpeed => "mph",
            Self::Load | Self::WastegateDuty | Self::Lambda | Self::WotLambda => "ratio",
            Self::ManifoldPressure | Self::BarometricPressure => "kPa absolute",
            Self::ManifoldBoost | Self::TipBoost => "psi gauge",
            Self::TipRequested | Self::TipActual => "inHg absolute",
            Self::RailActual | Self::RailRequested => "psi",
            Self::SparkCylinder1 | Self::KnockAdjustment | Self::VctRequested | Self::VctSlew => {
                "deg"
            }
            Self::Coolant | Self::ChargeAir => "°F",
            Self::Throttle => "%",
            Self::LaunchTicks | Self::TachTimer => "ticks",
            Self::Torque | Self::DynoWheelTorque => "N·m",
            _ => "raw",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Quality {
    Fresh,
    Held,
    Stale,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Source {
    EcuFrame,
    Obd,
    Ram,
    Derived,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct Observation {
    pub(crate) value: Option<f32>,
    pub(crate) unit: &'static str,
    pub(crate) observed_ms: Option<u64>,
    pub(crate) source: Option<Source>,
    pub(crate) quality: Quality,
}

impl Observation {
    pub(crate) fn new(channel: Channel, value: f32, source: Source, at: u64) -> Self {
        if !value.is_finite() {
            return Self::unavailable(channel);
        }
        Self {
            value: Some(value),
            unit: channel.unit(),
            observed_ms: Some(at),
            source: Some(source),
            quality: Quality::Fresh,
        }
    }

    pub(crate) fn unavailable(channel: Channel) -> Self {
        Self {
            value: None,
            unit: channel.unit(),
            observed_ms: None,
            source: None,
            quality: Quality::Unavailable,
        }
    }

    pub(crate) fn at(&self, now: u64) -> Self {
        let mut observation = self.clone();
        if let (Some(observed), Some(source)) = (self.observed_ms, self.source) {
            let stale_ms = match source {
                Source::EcuFrame => 500,
                Source::Obd | Source::Ram | Source::Derived => 1_500,
            };
            if now.saturating_sub(observed) >= stale_ms {
                observation.quality = Quality::Stale;
            }
        }
        observation
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct Packet {
    pub(crate) frame_counter: Option<u32>,
    pub(crate) layout: Layout,
    pub(crate) channels: BTreeMap<Channel, Observation>,
}

impl Packet {
    pub(crate) fn empty(layout: Layout) -> Self {
        Self {
            frame_counter: None,
            layout,
            channels: DISPLAY_CHANNELS
                .iter()
                .map(|&(channel, _)| (channel, Observation::unavailable(channel)))
                .collect(),
        }
    }

    pub(crate) fn insert(&mut self, channel: Channel, value: f32, source: Source, at: u64) {
        self.channels
            .insert(channel, Observation::new(channel, value, source, at));
    }

    #[cfg(test)]
    pub(super) fn value(&self, channel: Channel) -> Option<f32> {
        self.channels
            .get(&channel)
            .and_then(|reading| reading.value)
    }
}
