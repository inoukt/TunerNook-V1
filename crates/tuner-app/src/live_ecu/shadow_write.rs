//! Verified table transactions for an already identified MEDG9.8.1 session.
//! The caller owns firmware/profile identity and operator approval.

const MAGIC_ADDR: u32 = 0x0080_B000;
const MASK_ADDR: u32 = 0x0080_B008;
const SLOT_ADDR: u32 = 0x0080_B010;
const TUNE: u32 = u32::from_be_bytes(*b"TUNE");
const WRITE_CHUNK: usize = 40;
const READ_CHUNK: usize = 128;

pub(super) trait ShadowMemory {
    fn read(&mut self, address: u32, len: usize) -> Result<Vec<u8>, String>;
    fn write(&mut self, address: u32, bytes: &[u8]) -> Result<(), String>;
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ShadowWriteError {
    Conflict(String),
    Unknown(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Header {
    magic: u32,
    mask: u32,
    slot: u32,
}

impl Header {
    fn read(memory: &mut impl ShadowMemory) -> Result<Self, String> {
        let bytes = memory.read(MAGIC_ADDR, 20)?;
        if bytes.len() != 20 {
            return Err("incomplete Shadow RAM header".into());
        }
        let field = |offset| u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
        Ok(Self {
            magic: field(0),
            mask: field(8),
            slot: field((SLOT_ADDR - MAGIC_ADDR) as usize),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TableState {
    header: Header,
    bytes: Vec<u8>,
}

impl TableState {
    fn read(memory: &mut impl ShadowMemory, address: u32, len: usize) -> Result<Self, String> {
        let header = Header::read(memory)?;
        let mut bytes = Vec::with_capacity(len);
        for offset in (0..len).step_by(READ_CHUNK) {
            let len = READ_CHUNK.min(len - offset);
            let read = memory.read(address + offset as u32, len)?;
            if read.len() != len {
                return Err("incomplete Shadow RAM table readback".into());
            }
            bytes.extend(read);
        }
        if Header::read(memory)? != header {
            return Err("Shadow RAM header changed during table read".into());
        }
        Ok(Self { header, bytes })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ShadowEditPlan {
    bit: u8,
    address: u32,
    expected: TableState,
    desired: TableState,
}

impl ShadowEditPlan {
    /// Capture exact ECU bytes before staging a complete, profile-encoded table.
    pub(super) fn stage(
        memory: &mut impl ShadowMemory,
        slot: u32,
        bit: u8,
        address: u32,
        bytes: Vec<u8>,
    ) -> Result<Self, ShadowWriteError> {
        if !matches!(
            (bit, address, bytes.len()),
            (1, 0x0080_B100, 400)
                | (4, 0x0080_B290, 640)
                | (5, 0x0080_B510, 396)
                | (6, 0x0080_B7A0, 80)
                | (7, 0x0080_B6A0, 256)
        ) {
            return Err(ShadowWriteError::Conflict(
                "unsupported Shadow RAM table range".into(),
            ));
        }
        let expected =
            TableState::read(memory, address, bytes.len()).map_err(ShadowWriteError::Conflict)?;
        let header = expected.header;
        if header.slot != slot || slot > 3 {
            return Err(ShadowWriteError::Conflict("map slot changed".into()));
        }
        if header.magic != TUNE && (header.magic != 0 || header.mask != 0) {
            return Err(ShadowWriteError::Conflict(
                "unrecognized overlay state".into(),
            ));
        }
        let desired = TableState {
            header: Header {
                magic: TUNE,
                mask: header.mask | (1 << bit),
                slot,
            },
            bytes,
        };
        Ok(Self {
            bit,
            address,
            expected,
            desired,
        })
    }

    fn undo(self) -> Self {
        Self {
            expected: self.desired,
            desired: self.expected,
            ..self
        }
    }

    fn apply_verified(&self, memory: &mut impl ShadowMemory) -> Result<(), String> {
        let mask = self.expected.header.mask & !(1 << self.bit);
        if self.expected.header.mask != mask {
            memory.write(MASK_ADDR, &mask.to_be_bytes())?;
        }
        let disabled = Header {
            mask,
            ..self.expected.header
        };
        if Header::read(memory)? != disabled {
            return Err("could not confirm the affected overlay is disabled".into());
        }
        for (index, chunk) in self.desired.bytes.chunks(WRITE_CHUNK).enumerate() {
            memory.write(self.address + (index * WRITE_CHUNK) as u32, chunk)?;
        }
        let staged = TableState::read(memory, self.address, self.desired.bytes.len())?;
        if staged.header != disabled || staged.bytes != self.desired.bytes {
            return Err("staged Shadow RAM bytes or header did not match".into());
        }
        if disabled.magic != self.desired.header.magic {
            memory.write(MAGIC_ADDR, &self.desired.header.magic.to_be_bytes())?;
        }
        let before_enable = Header {
            mask,
            ..self.desired.header
        };
        if Header::read(memory)? != before_enable {
            return Err("Shadow RAM header changed before enabling the table".into());
        }
        if mask != self.desired.header.mask {
            memory.write(MASK_ADDR, &self.desired.header.mask.to_be_bytes())?;
        }
        let final_state = TableState::read(memory, self.address, self.desired.bytes.len())?;
        if final_state != self.desired {
            if final_state.header == self.desired.header && mask != self.desired.header.mask {
                memory.write(MASK_ADDR, &mask.to_be_bytes())?;
            }
            return Err("final Shadow RAM bytes or header did not match".into());
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Reconciled {
    NoPendingWrite,
    Unchanged,
    Applied(ShadowEditPlan),
    Incomplete,
}

#[derive(Default)]
pub(super) struct ShadowWriter {
    unresolved: Option<ShadowEditPlan>,
}

impl ShadowWriter {
    /// Apply an approved plan, then return the inverse only after verification.
    pub(super) fn apply(
        &mut self,
        memory: &mut impl ShadowMemory,
        plan: ShadowEditPlan,
    ) -> Result<ShadowEditPlan, ShadowWriteError> {
        if self.unresolved.is_some() {
            return Err(ShadowWriteError::Unknown(
                "reconcile the previous write first".into(),
            ));
        }
        let current = TableState::read(memory, plan.address, plan.expected.bytes.len())
            .map_err(ShadowWriteError::Conflict)?;
        if current != plan.expected {
            return Err(ShadowWriteError::Conflict(
                "live table or header changed after staging".into(),
            ));
        }
        if let Err(error) = plan.apply_verified(memory) {
            self.unresolved = Some(plan);
            return Err(ShadowWriteError::Unknown(error));
        }
        Ok(plan.undo())
    }

    /// Confirm the actual outcome and retain Undo if an unacknowledged write applied.
    pub(super) fn reconcile(
        &mut self,
        memory: &mut impl ShadowMemory,
    ) -> Result<Reconciled, ShadowWriteError> {
        let Some(plan) = &self.unresolved else {
            return Ok(Reconciled::NoPendingWrite);
        };
        let current = TableState::read(memory, plan.address, plan.expected.bytes.len())
            .map_err(ShadowWriteError::Unknown)?;
        if current == plan.expected {
            self.unresolved = None;
            return Ok(Reconciled::Unchanged);
        }
        if current == plan.desired {
            return Ok(Reconciled::Applied(self.unresolved.take().unwrap().undo()));
        }
        Ok(Reconciled::Incomplete)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Memory {
        bytes: std::collections::BTreeMap<u32, u8>,
        writes: Vec<(u32, Vec<u8>)>,
        fail_address: Option<u32>,
        corrupt_after_enable: bool,
    }

    impl Memory {
        fn seed(&mut self, address: u32, bytes: &[u8]) {
            for (offset, byte) in bytes.iter().copied().enumerate() {
                self.bytes.insert(address + offset as u32, byte);
            }
        }

        fn read_word(&mut self, address: u32) -> u32 {
            u32::from_be_bytes(self.read(address, 4).unwrap().try_into().unwrap())
        }
    }

    impl ShadowMemory for Memory {
        fn read(&mut self, address: u32, len: usize) -> Result<Vec<u8>, String> {
            Ok((0..len)
                .map(|offset| *self.bytes.get(&(address + offset as u32)).unwrap_or(&0))
                .collect())
        }

        fn write(&mut self, address: u32, value: &[u8]) -> Result<(), String> {
            self.writes.push((address, value.to_vec()));
            self.seed(address, value);
            if self.corrupt_after_enable && address == 0x0080B008 && value == 0x34_u32.to_be_bytes()
            {
                self.seed(0x0080B290, &[0]);
            }
            if self.fail_address == Some(address) {
                return Err("lost acknowledgement".into());
            }
            Ok(())
        }
    }

    fn fixture() -> (Memory, ShadowEditPlan) {
        let mut memory = Memory::default();
        memory.seed(0x0080B000, b"TUNE");
        memory.seed(0x0080B008, &0x24_u32.to_be_bytes());
        memory.seed(0x0080B010, &1_u32.to_be_bytes());
        memory.seed(0x0080B290, &[5_u8; 640]);
        let plan = ShadowEditPlan::stage(&mut memory, 1, 4, 0x0080B290, vec![7; 640]).unwrap();
        (memory, plan)
    }

    #[test]
    fn verified_apply_and_undo_preserve_unrelated_overlay_and_chunk_sizes() {
        let (mut memory, plan) = fixture();
        let mut writer = ShadowWriter::default();
        let undo = writer.apply(&mut memory, plan).unwrap();
        assert_eq!(memory.read(0x0080B290, 640).unwrap(), vec![7; 640]);
        assert_eq!(memory.read_word(0x0080B008), 0x34);
        let sizes: Vec<_> = memory.writes.iter().map(|(_, bytes)| bytes.len()).collect();
        assert_eq!(&sizes[..16], &[40; 16]);
        assert_eq!(&sizes[16..], &[4]);
        writer.apply(&mut memory, undo).unwrap();
        assert_eq!(memory.read(0x0080B290, 640).unwrap(), vec![5; 640]);
        assert_eq!(memory.read_word(0x0080B008), 0x24);
    }

    #[test]
    fn slot_or_expected_bytes_changed_after_staging_prevents_any_writes() {
        let (mut memory, plan) = fixture();
        memory.seed(0x0080B010, &2_u32.to_be_bytes());
        assert!(matches!(
            ShadowWriter::default().apply(&mut memory, plan),
            Err(ShadowWriteError::Conflict(_))
        ));
        assert!(memory.writes.is_empty());

        let (mut memory, plan) = fixture();
        memory.seed(0x0080B290, &[1]);
        assert!(matches!(
            ShadowWriter::default().apply(&mut memory, plan),
            Err(ShadowWriteError::Conflict(_))
        ));
        assert!(memory.writes.is_empty());
    }

    #[test]
    fn uncertain_write_blocks_further_operations_and_partial_content_stays_disabled() {
        let (mut memory, plan) = fixture();
        memory.fail_address = Some(0x0080B290);
        let mut writer = ShadowWriter::default();
        assert!(matches!(
            writer.apply(&mut memory, plan.clone()),
            Err(ShadowWriteError::Unknown(_))
        ));
        assert_eq!(memory.read_word(0x0080B008), 0x24);
        assert_eq!(
            writer.reconcile(&mut memory).unwrap(),
            Reconciled::Incomplete
        );
        let writes = memory.writes.len();
        assert!(matches!(
            writer.apply(&mut memory, plan),
            Err(ShadowWriteError::Unknown(_))
        ));
        assert_eq!(memory.writes.len(), writes);
    }

    #[test]
    fn reconciliation_of_applied_write_recovers_exact_undo() {
        let (mut memory, plan) = fixture();
        memory.fail_address = Some(0x0080B008);
        let mut writer = ShadowWriter::default();
        assert!(matches!(
            writer.apply(&mut memory, plan),
            Err(ShadowWriteError::Unknown(_))
        ));
        assert_eq!(memory.read_word(0x0080B008), 0x34);

        memory.fail_address = None;
        let Reconciled::Applied(undo) = writer.reconcile(&mut memory).unwrap() else {
            panic!("the write took effect despite the lost acknowledgement");
        };
        writer.apply(&mut memory, undo).unwrap();
        assert_eq!(memory.read(0x0080B290, 640).unwrap(), vec![5; 640]);
        assert_eq!(memory.read_word(0x0080B008), 0x24);
    }

    #[test]
    fn changed_bytes_during_enable_leave_the_overlay_disabled() {
        let (mut memory, plan) = fixture();
        memory.corrupt_after_enable = true;
        let mut writer = ShadowWriter::default();
        assert!(matches!(
            writer.apply(&mut memory, plan),
            Err(ShadowWriteError::Unknown(_))
        ));
        assert_eq!(memory.read_word(0x0080B008), 0x24);
    }

    #[test]
    fn telemetry_range_never_stages_as_a_table() {
        let (mut memory, _) = fixture();
        assert!(ShadowEditPlan::stage(&mut memory, 1, 4, 0x0080BE00, vec![7; 4]).is_err());
        assert!(memory.writes.is_empty());
    }
}
