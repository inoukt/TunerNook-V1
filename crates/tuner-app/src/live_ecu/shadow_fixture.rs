use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use super::edit_review::{EditCommand, EditOutcome};
use super::owner::{Adapter, Link, PollEvent};
use super::shadow_write::{
    Reconciled, ShadowEditPlan, ShadowLayout, ShadowMemory, ShadowWriteError, ShadowWriter,
    WordOrder,
};
use super::telemetry::{Channel, Layout, Observation, Packet, Quality, Source};
use super::transport::{
    AdapterInfo, Capabilities, EditCapability, ProfileBinding, WorkspaceBinding,
};
use super::EditIntent;

const HEADER_ADDR: u32 = 0x1000_0000;
const TABLE_ADDR: u32 = 0x1000_0100;
const TABLE_LEN: usize = 4;
const TABLE_BIT: u8 = 2;

static FIXTURE_LAYOUT: ShadowLayout = ShadowLayout {
    header_address: HEADER_ADDR,
    mask_offset: 8,
    slot_offset: 16,
    max_slot: 3,
    magic: u32::from_be_bytes(*b"SYNT"),
    order: WordOrder::Big,
    read_chunk: 64,
    write_chunk: 2,
    tables: &[(TABLE_BIT, TABLE_ADDR, TABLE_LEN)],
};

const FIXTURE_CHANNELS: &[Channel] = &[Channel::Rpm, Channel::ActiveSlot];

pub(super) struct FixtureMemory {
    bytes: BTreeMap<u32, u8>,
    writes: usize,
    fail_on_enable: bool,
}

impl FixtureMemory {
    fn new(fail_on_enable: bool) -> Self {
        let mut memory = Self {
            bytes: BTreeMap::new(),
            writes: 0,
            fail_on_enable,
        };
        memory.seed(HEADER_ADDR, &0_u32.to_be_bytes());
        memory.seed(HEADER_ADDR + 8, &0_u32.to_be_bytes());
        memory.seed(HEADER_ADDR + 16, &1_u32.to_be_bytes());
        memory.seed(TABLE_ADDR, &[10, 20, 30, 40]);
        memory
    }

    fn seed(&mut self, address: u32, data: &[u8]) {
        for (offset, byte) in data.iter().copied().enumerate() {
            self.bytes.insert(address + offset as u32, byte);
        }
    }

    pub(super) fn write_count(&self) -> usize {
        self.writes
    }

    pub(super) fn table(&self) -> [u8; 4] {
        std::array::from_fn(|i| *self.bytes.get(&(TABLE_ADDR + i as u32)).unwrap_or(&0))
    }
}

impl ShadowMemory for FixtureMemory {
    fn read(&mut self, address: u32, len: usize) -> Result<Vec<u8>, String> {
        Ok((0..len)
            .map(|offset| *self.bytes.get(&(address + offset as u32)).unwrap_or(&0))
            .collect())
    }

    fn write(&mut self, address: u32, bytes: &[u8]) -> Result<(), String> {
        self.writes += 1;
        if self.fail_on_enable && address == HEADER_ADDR + 8 && bytes != 0_u32.to_be_bytes() {
            // Simulate an interrupted write after table bytes were staged but before enable completed.
            return Err("simulated interrupted write during overlay enable".into());
        }
        self.seed(address, bytes);
        Ok(())
    }
}

#[derive(Default)]
struct SharedState {
    writer: ShadowWriter,
    staged: Option<(EditIntent, ShadowEditPlan)>,
    undo: Option<ShadowEditPlan>,
    needs_reconnect: bool,
}

#[derive(Clone)]
pub(super) struct FixtureAdapter {
    memory: Arc<Mutex<FixtureMemory>>,
    shared: Arc<Mutex<SharedState>>,
    published: bool,
}

pub(super) fn binding() -> WorkspaceBinding {
    WorkspaceBinding {
        xdf_sha256: Some("synthetic-xdf".into()),
        profile: Some(ProfileBinding {
            profile_sha256: "synthetic-profile".into(),
            reference_bin_sha256: "synthetic-bin".into(),
            xdf_sha256: "synthetic-xdf".into(),
        }),
    }
}

pub(super) fn fixture(fail_on_enable: bool) -> (Arc<Mutex<FixtureMemory>>, FixtureAdapter) {
    let memory = Arc::new(Mutex::new(FixtureMemory::new(fail_on_enable)));
    let adapter = FixtureAdapter {
        memory: Arc::clone(&memory),
        shared: Arc::new(Mutex::new(SharedState::default())),
        published: false,
    };
    (memory, adapter)
}

impl Adapter for FixtureAdapter {
    fn open(&mut self, _now: &dyn Fn() -> u64) -> Result<Link, String> {
        self.published = false;
        self.shared.lock().unwrap().needs_reconnect = false;
        Ok(Link {
            strategy: "SYNTHETIC-TEST".into(),
            adapter: AdapterInfo {
                name: "Synthetic Shadow Fixture",
                api: "test".into(),
                library: "in-memory".into(),
                firmware: "fixture-1".into(),
            },
            capabilities: Capabilities {
                channels: FIXTURE_CHANNELS,
                slot_status: true,
                overlay_status: true,
                live_edit: EditCapability::Verified,
            },
        })
    }

    fn poll(&mut self, now: &dyn Fn() -> u64) -> Result<PollEvent, String> {
        if self.published {
            return Ok(PollEvent::Idle);
        }
        self.published = true;
        let at = now();
        let slot = {
            let mut mem = self.memory.lock().unwrap();
            let raw = mem.read(HEADER_ADDR + 16, 4)?;
            u32::from_be_bytes(raw.try_into().unwrap()) as f32
        };
        let mut channels = BTreeMap::new();
        channels.insert(
            Channel::Rpm,
            Observation {
                value: Some(3000.0),
                unit: "rpm",
                source: Some(Source::EcuFrame),
                observed_ms: Some(at),
                quality: Quality::Fresh,
            },
        );
        channels.insert(
            Channel::ActiveSlot,
            Observation {
                value: Some(slot),
                unit: "",
                source: Some(Source::Ram),
                observed_ms: Some(at),
                quality: Quality::Fresh,
            },
        );
        Ok(PollEvent::Sample {
            packet: Packet {
                layout: Layout {
                    id: "synthetic",
                    label: "Synthetic fixture",
                },
                frame_counter: Some(1),
                channels,
            },
            received_ms: at,
        })
    }

    fn close(&mut self) {}

    fn verified_edits(&self, workspace: &WorkspaceBinding) -> bool {
        let expected = binding();
        workspace.xdf_sha256 == expected.xdf_sha256
            && workspace.profile.as_ref().map(|p| &p.profile_sha256)
                == expected.profile.as_ref().map(|p| &p.profile_sha256)
    }

    fn edit(&mut self, intent: EditIntent, command: EditCommand) -> Result<EditOutcome, String> {
        let mut shared = self.shared.lock().unwrap();
        let mut memory = self.memory.lock().unwrap();
        if shared.needs_reconnect {
            return Err("Reconnect the same verified adapter before continuing.".into());
        }
        match command {
            EditCommand::Prepare => {
                if intent.parameter_id != "fixture-map"
                    || intent.row != 0
                    || intent.column >= TABLE_LEN
                {
                    return Err("Unknown fixture parameter or cell.".into());
                }
                if !intent.engineering_value.is_finite()
                    || !(0.0..=255.0).contains(&intent.engineering_value)
                {
                    return Err("Fixture value must be in 0..=255.".into());
                }
                let slot = intent
                    .map_slot
                    .ok_or("Map slot is required for fixture staging.")?;
                let mut table = memory.table().to_vec();
                let before_byte = table[intent.column];
                let after_byte = intent.engineering_value.round() as u8;
                table[intent.column] = after_byte;
                let plan = ShadowEditPlan::stage_for(
                    &FIXTURE_LAYOUT,
                    &mut *memory,
                    u32::from(slot),
                    TABLE_BIT,
                    TABLE_ADDR,
                    table,
                )
                .map_err(|error| format!("{error:?}"))?;
                shared.staged = Some((intent, plan));
                Ok(EditOutcome::Preview {
                    current: f64::from(before_byte),
                    before: vec![before_byte],
                    after: vec![after_byte],
                })
            }
            EditCommand::Apply => {
                let (staged_intent, plan) = shared
                    .staged
                    .take()
                    .ok_or("Prepare a live edit before applying.")?;
                if staged_intent != intent {
                    return Err("Prepared edit does not match the submitted intent.".into());
                }
                match shared.writer.apply(&mut *memory, plan) {
                    Ok(undo) => {
                        shared.undo = Some(undo);
                        Ok(EditOutcome::Applied)
                    }
                    Err(ShadowWriteError::Unknown(message)) => {
                        shared.needs_reconnect = true;
                        Ok(EditOutcome::Unknown(message))
                    }
                    Err(ShadowWriteError::Conflict(message)) => Err(message),
                }
            }
            EditCommand::Undo => {
                let undo = shared
                    .undo
                    .take()
                    .ok_or("No applied live edit is available to undo.")?;
                match shared.writer.apply(&mut *memory, undo) {
                    Ok(_) => Ok(EditOutcome::Restored),
                    Err(ShadowWriteError::Unknown(message)) => {
                        shared.needs_reconnect = true;
                        Ok(EditOutcome::Unknown(message))
                    }
                    Err(ShadowWriteError::Conflict(message)) => Err(message),
                }
            }
            EditCommand::RevertToFlash => {
                memory.write(HEADER_ADDR, &0_u32.to_be_bytes())?;
                memory.write(HEADER_ADDR + 8, &0_u32.to_be_bytes())?;
                shared.undo = None;
                shared.staged = None;
                Ok(EditOutcome::Reverted)
            }
            EditCommand::Reconcile => match shared.writer.reconcile(&mut *memory) {
                Ok(Reconciled::NoPendingWrite) | Ok(Reconciled::Unchanged) => {
                    Ok(EditOutcome::Unchanged)
                }
                Ok(Reconciled::Applied(undo)) => {
                    shared.undo = Some(undo);
                    Ok(EditOutcome::Applied)
                }
                Ok(Reconciled::Incomplete) => Ok(EditOutcome::Unknown(
                    "ECU Shadow RAM is partially written; revert to Flash before editing.".into(),
                )),
                Err(ShadowWriteError::Unknown(message)) => Ok(EditOutcome::Unknown(message)),
                Err(ShadowWriteError::Conflict(message)) => Err(message),
            },
        }
    }
}
