use std::collections::BTreeMap;

use tuner_j2534_helper::{Read, Reply, Request};

use super::owner::{Adapter, Link, PollEvent};
use super::telemetry::{Channel, Layout, Observation, Packet, Quality, Source};
use super::transport::{AdapterInfo, Capabilities, ShadowObservation};

const STRATEGY: &[u8] = b"BA8A-14C204-KE";
const FAST_INTERVAL_MS: u64 = 20;

const CAPABILITIES: Capabilities = Capabilities {
    channels: &[
        Channel::Rpm,
        Channel::VehicleSpeed,
        Channel::PedalRaw,
        Channel::Load,
        Channel::ManifoldPressure,
        Channel::ManifoldBoost,
        Channel::BarometricPressure,
        Channel::TipRequested,
        Channel::TipActual,
        Channel::TipBoost,
        Channel::WastegateDuty,
        Channel::SparkCylinder1,
        Channel::KnockAdjustment,
        Channel::Lambda,
        Channel::WotLambda,
        Channel::RailActual,
        Channel::RailRequested,
        Channel::VctRequested,
        Channel::VctSlew,
        Channel::Coolant,
        Channel::ChargeAir,
        Channel::ThrottleRaw,
        Channel::Throttle,
        Channel::RpmLimit,
        Channel::ParkNeutralRaw,
        Channel::SelectShiftRaw,
        Channel::BrakeRaw,
        Channel::TorqueReductionReason,
        Channel::CylinderCut,
        Channel::PaddleBRaw,
        Channel::PaddleARaw,
        Channel::ActiveSlot,
        Channel::LaunchActive,
        Channel::SportIdleActive,
        Channel::LaunchTicks,
        Channel::TachTimer,
    ],
    slot_status: true,
    overlay_status: true,
    live_edit: super::transport::EditCapability::Unavailable,
};

pub(super) const TEL1_V2: Layout = Layout {
    id: "tel1_v2",
    label: "Corrected v2 TEL1 layout observed",
};

pub(super) const MEDG_TIERED: Layout = Layout {
    id: "medg_tiered",
    label: "MEDG9.8.1 v1 / stock polling",
};

pub(super) trait Diagnostic {
    fn request(&mut self, request: Request) -> Result<Reply, String>;
}

const TEL1_AUX: &[Read] = &[Read::Map, Read::Baro, Read::Throttle, Read::ShadowHeader];
const LEGACY_AUX: &[Read] = &[
    Read::Map,
    Read::Baro,
    Read::Throttle,
    Read::LegacyLoad,
    Read::LegacyKnock,
    Read::LegacyTemperatures,
    Read::LegacyRailActual,
    Read::LegacyRailRequested,
    Read::LegacyLambda,
    Read::LegacyWotLambda,
    Read::LegacyTipActual,
    Read::LegacyTipRequested,
    Read::ShadowHeader,
];

pub(super) struct Medg981<D> {
    diagnostic: D,
    layout: Option<Layout>,
    auxiliary: BTreeMap<Channel, Observation>,
    auxiliary_index: usize,
    next_auxiliary_ms: u64,
    next_sample_ms: u64,
    next_keepalive_ms: u64,
}

impl<D> Medg981<D> {
    pub(super) fn new(diagnostic: D) -> Self {
        Self {
            diagnostic,
            layout: None,
            auxiliary: BTreeMap::new(),
            auxiliary_index: 0,
            next_auxiliary_ms: 0,
            next_sample_ms: 0,
            next_keepalive_ms: 0,
        }
    }
}

impl<D: Diagnostic> Adapter for Medg981<D> {
    fn open(&mut self, now: &dyn Fn() -> u64) -> Result<Link, String> {
        let Reply::Opened { driver } = call(&mut self.diagnostic, Request::Open)? else {
            return Err("The helper did not open the diagnostic session.".into());
        };
        let Reply::Data { bytes } = call(
            &mut self.diagnostic,
            Request::Read {
                item: Read::Strategy,
            },
        )?
        else {
            return Err("The ECU strategy could not be read.".into());
        };
        if bytes != STRATEGY {
            return Err("The ECU does not match the supported BA8A-14C204-KE strategy.".into());
        }
        self.next_keepalive_ms = now().saturating_add(1_000);
        Ok(Link {
            strategy: String::from_utf8_lossy(&bytes).into_owned(),
            capabilities: CAPABILITIES,
            adapter: AdapterInfo {
                name: "OpenPort 2.0",
                api: driver.api,
                library: driver.dll,
                firmware: driver.firmware,
            },
        })
    }

    fn poll(&mut self, now: &dyn Fn() -> u64) -> Result<PollEvent, String> {
        let at = now();
        if at >= self.next_keepalive_ms {
            let reply = call(&mut self.diagnostic, Request::KeepAlive)?;
            self.next_keepalive_ms = now().saturating_add(1_000);
            return match reply {
                Reply::Timeout => Ok(PollEvent::Timeout),
                _ => Ok(PollEvent::Idle),
            };
        }
        if self.layout.is_some() && at >= self.next_auxiliary_ms {
            let (items, interval) = if self.layout == Some(TEL1_V2) {
                (TEL1_AUX, 150)
            } else {
                (LEGACY_AUX, 30)
            };
            let item = items[self.auxiliary_index % items.len()];
            self.auxiliary_index += 1;
            let reply = call(&mut self.diagnostic, Request::Read { item })?;
            let received = now();
            self.next_auxiliary_ms = received.saturating_add(interval);
            return Ok(self.auxiliary_reply(item, reply, received));
        }
        if at < self.next_sample_ms {
            return Ok(PollEvent::Idle);
        }
        self.next_sample_ms = at.saturating_add(FAST_INTERVAL_MS);
        let item = if self.layout == Some(MEDG_TIERED) {
            Read::LegacyRpm
        } else {
            Read::Tel1
        };
        let reply = call(&mut self.diagnostic, Request::Read { item })?;
        let at = now();
        let mut packet = match (item, reply) {
            (_, Reply::Timeout) => return Ok(PollEvent::Timeout),
            (
                Read::Tel1,
                Reply::Unavailable {
                    code: 0x11 | 0x12 | 0x31,
                },
            ) if self.layout.is_none() => {
                self.layout = Some(MEDG_TIERED);
                return Ok(PollEvent::Idle);
            }
            (Read::Tel1, Reply::Data { bytes }) => match decode_tel1(&bytes, at) {
                Ok(packet) => {
                    self.layout = Some(TEL1_V2);
                    packet
                }
                Err("Incorrect TEL1 magic") if self.layout.is_none() => {
                    self.layout = Some(MEDG_TIERED);
                    return Ok(PollEvent::Malformed);
                }
                Err(_) => return Ok(PollEvent::Malformed),
            },
            (Read::LegacyRpm, Reply::Data { bytes }) => {
                let Some(rpm) = read_f32(&bytes, 0).filter(|_| bytes.len() == 4) else {
                    return Ok(PollEvent::Malformed);
                };
                let mut packet = Packet::empty(MEDG_TIERED);
                packet.insert(Channel::Rpm, rpm, Source::Ram, at);
                packet
            }
            _ => {
                return Err(
                    "The ECU did not return the expected read-only telemetry response.".into(),
                )
            }
        };

        for (&channel, observation) in &self.auxiliary {
            packet.channels.insert(channel, observation.at(at));
        }
        add_boost(
            &mut packet,
            Channel::ManifoldPressure,
            Channel::ManifoldBoost,
            1.0,
        );
        add_boost(
            &mut packet,
            Channel::TipActual,
            Channel::TipBoost,
            3.386_389,
        );
        Ok(PollEvent::Sample {
            packet,
            received_ms: at,
        })
    }

    fn sample_published(&mut self) {
        for observation in self.auxiliary.values_mut() {
            observation.quality = Quality::Held;
        }
    }

    fn close(&mut self) {
        let _ = self.diagnostic.request(Request::Close);
    }
}

impl<D: Diagnostic> Medg981<D> {
    fn auxiliary_reply(&mut self, item: Read, reply: Reply, at: u64) -> PollEvent {
        let bytes = match reply {
            Reply::Data { bytes } => bytes,
            Reply::Timeout => return PollEvent::Timeout,
            Reply::Unavailable { .. } if item == Read::ShadowHeader => {
                return PollEvent::Overrides(ShadowObservation {
                    readable: false,
                    observed_ms: at,
                    enabled: None,
                    mask: None,
                    quality: Quality::Fresh,
                });
            }
            _ => return PollEvent::Idle,
        };
        if item == Read::ShadowHeader {
            if let Some(header) = parse_shadow(&bytes, at) {
                if self.layout == Some(MEDG_TIERED) {
                    self.auxiliary.remove(&Channel::ActiveSlot);
                    self.auxiliary.remove(&Channel::LaunchActive);
                    if let Some((slot, launch)) = header.1 {
                        self.observe(Channel::ActiveSlot, f32::from(slot), Source::Ram, at);
                        self.observe(Channel::LaunchActive, f32::from(launch), Source::Ram, at);
                    }
                }
                return PollEvent::Overrides(header.0);
            }
            return PollEvent::Malformed;
        }

        let channel = match item {
            Read::Map => Channel::ManifoldPressure,
            Read::Baro => Channel::BarometricPressure,
            Read::Throttle => Channel::Throttle,
            Read::LegacyLoad => Channel::Load,
            Read::LegacyKnock => Channel::KnockAdjustment,
            Read::LegacyTemperatures => {
                if bytes.len() == 16 {
                    if let Some(coolant) = read_f32(&bytes, 0) {
                        self.observe(Channel::Coolant, coolant, Source::Ram, at);
                    }
                    if let Some(charge) = read_f32(&bytes, 12) {
                        self.observe(Channel::ChargeAir, charge, Source::Ram, at);
                    }
                }
                return PollEvent::Idle;
            }
            Read::LegacyRailActual => Channel::RailActual,
            Read::LegacyRailRequested => Channel::RailRequested,
            Read::LegacyLambda => Channel::Lambda,
            Read::LegacyWotLambda => Channel::WotLambda,
            Read::LegacyTipActual => Channel::TipActual,
            Read::LegacyTipRequested => Channel::TipRequested,
            _ => return PollEvent::Idle,
        };
        let observation = match (item, bytes.as_slice()) {
            (Read::Throttle, [raw]) => Some((f32::from(*raw) * 100.0 / 255.0, Source::Obd)),
            (Read::Baro, [raw @ 50..=115]) => Some((f32::from(*raw), Source::Obd)),
            (Read::Map, [raw]) => Some((f32::from(*raw), Source::Obd)),
            (_, [..])
                if bytes.len() == 4 && !matches!(item, Read::Throttle | Read::Baro | Read::Map) =>
            {
                read_f32(&bytes, 0).map(|value| (value, Source::Ram))
            }
            _ => None,
        };
        if let Some((value, source)) = observation {
            self.observe(channel, value, source, at);
        }
        PollEvent::Idle
    }

    fn observe(&mut self, channel: Channel, value: f32, source: Source, at: u64) {
        self.auxiliary
            .insert(channel, Observation::new(channel, value, source, at));
    }
}

fn call(adapter: &mut impl Diagnostic, request: Request) -> Result<Reply, String> {
    match adapter.request(request)? {
        Reply::Error { message } => Err(message),
        reply => Ok(reply),
    }
}

fn read_f32(bytes: &[u8], offset: usize) -> Option<f32> {
    let value = f32::from_be_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?);
    value.is_finite().then_some(value)
}

fn parse_shadow(bytes: &[u8], at: u64) -> Option<(ShadowObservation, Option<(u8, u8)>)> {
    if bytes.len() != 24 {
        return None;
    }
    let word = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
    let magic = &bytes[..4];
    let header_known = word(4) == 1 && (magic == b"TUNE" || magic == b"\0\0\0\0");
    let enabled = header_known.then_some(magic == b"TUNE");
    let slot = word(16);
    let launch = word(20);
    Some((
        ShadowObservation {
            readable: true,
            quality: Quality::Fresh,
            observed_ms: at,
            enabled,
            mask: enabled.map(|enabled| if enabled { word(8) } else { 0 }),
        },
        (header_known && slot <= 3 && launch <= 1).then_some((slot as u8, launch as u8)),
    ))
}

fn add_boost(packet: &mut Packet, absolute: Channel, gauge: Channel, to_kpa: f32) {
    let Some((pressure, baro)) = packet
        .channels
        .get(&absolute)
        .zip(packet.channels.get(&Channel::BarometricPressure))
    else {
        return;
    };
    let usable = |quality| matches!(quality, Quality::Fresh | Quality::Held);
    if !usable(pressure.quality) || !usable(baro.quality) {
        return;
    }
    if let Some(((pressure_value, baro_value), (pressure_ms, baro_ms))) = pressure
        .value
        .zip(baro.value)
        .zip(pressure.observed_ms.zip(baro.observed_ms))
    {
        let mut observation = Observation::new(
            gauge,
            (pressure_value * to_kpa - baro_value) * 0.145_037_74,
            Source::Derived,
            pressure_ms.min(baro_ms),
        );
        observation.quality = pressure.quality;
        packet.channels.insert(gauge, observation);
    }
}

const TEL_WORDS: [Channel; 19] = [
    Channel::Rpm,
    Channel::VehicleSpeed,
    Channel::PedalRaw,
    Channel::Load,
    Channel::TipRequested,
    Channel::TipActual,
    Channel::WastegateDuty,
    Channel::SparkCylinder1,
    Channel::KnockAdjustment,
    Channel::Lambda,
    Channel::WotLambda,
    Channel::RailActual,
    Channel::RailRequested,
    Channel::VctRequested,
    Channel::VctSlew,
    Channel::Coolant,
    Channel::ChargeAir,
    Channel::ThrottleRaw,
    Channel::RpmLimit,
];

const TEL_BYTES: [Channel; 12] = [
    Channel::ParkNeutralRaw,
    Channel::SelectShiftRaw,
    Channel::BrakeRaw,
    Channel::TorqueReductionReason,
    Channel::CylinderCut,
    Channel::PaddleBRaw,
    Channel::PaddleARaw,
    Channel::ActiveSlot,
    Channel::LaunchActive,
    Channel::SportIdleActive,
    Channel::LaunchTicks,
    Channel::TachTimer,
];

pub(crate) const TEL1_SIZE: usize = 96;

pub(crate) fn decode_tel1(data: &[u8], observed_ms: u64) -> Result<Packet, &'static str> {
    if data.len() != TEL1_SIZE {
        return Err("TEL1 requires exactly 96 bytes");
    }
    if &data[..4] != b"TEL1" {
        return Err("Incorrect TEL1 magic");
    }
    let mut packet = Packet::empty(TEL1_V2);
    packet.frame_counter = Some(u32::from_be_bytes(data[4..8].try_into().unwrap()));
    for (channel, word) in TEL_WORDS.into_iter().zip(data[8..84].chunks_exact(4)) {
        packet.insert(
            channel,
            f32::from_be_bytes(word.try_into().unwrap()),
            Source::EcuFrame,
            observed_ms,
        );
    }
    for (channel, &byte) in TEL_BYTES.into_iter().zip(&data[84..]) {
        match channel {
            Channel::ActiveSlot if byte > 3 => {
                packet
                    .channels
                    .insert(channel, Observation::unavailable(channel));
            }
            Channel::LaunchActive | Channel::SportIdleActive if byte > 1 => {
                packet
                    .channels
                    .insert(channel, Observation::unavailable(channel));
            }
            _ => packet.insert(channel, f32::from(byte), Source::EcuFrame, observed_ms),
        }
    }
    Ok(packet)
}
