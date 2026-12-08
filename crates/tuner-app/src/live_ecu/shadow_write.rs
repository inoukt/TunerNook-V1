//! Verified table transactions for an already identified ECU with an overlay.
//! The caller owns firmware/profile identity and operator approval.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WordOrder {
    Big,
    Little,
}

impl WordOrder {
    fn read(self, bytes: [u8; 4]) -> u32 {
        match self {
            Self::Big => u32::from_be_bytes(bytes),
            Self::Little => u32::from_le_bytes(bytes),
        }
    }

    fn encode(self, value: u32) -> [u8; 4] {
        match self {
            Self::Big => value.to_be_bytes(),
            Self::Little => value.to_le_bytes(),
        }
    }
}

/// The active backend supplies this trusted layout. Never deserialize it from an agent request.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct ShadowLayout {
    pub(super) header_address: u32,
    pub(super) mask_offset: u8,
    pub(super) slot_offset: u8,
    pub(super) max_slot: u32,
    pub(super) magic: u32,
    pub(super) order: WordOrder,
    pub(super) read_chunk: usize,
    pub(super) write_chunk: usize,
    /// (overlay bit, absolute address, full table byte count).
    pub(super) tables: &'static [(u8, u32, usize)],
}

pub(super) static MEDG981_SHADOW: ShadowLayout = ShadowLayout {
    header_address: 0x0080_B000,
    mask_offset: 8,
    slot_offset: 16,
    max_slot: 3,
    magic: u32::from_be_bytes(*b"TUNE"),
    order: WordOrder::Big,
    read_chunk: 128,
    write_chunk: 40,
    tables: &[
        (1, 0x0080_B100, 400),
        (4, 0x0080_B290, 640),
        (5, 0x0080_B510, 396),
        (6, 0x0080_B7A0, 80),
        (7, 0x0080_B6A0, 256),
    ],
};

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
    fn read(memory: &mut impl ShadowMemory, layout: &ShadowLayout) -> Result<Self, String> {
        let mask = usize::from(layout.mask_offset);
        let slot = usize::from(layout.slot_offset);
        let len = mask.max(slot) + 4;
        let bytes = memory.read(layout.header_address, len)?;
        if bytes.len() != len {
            return Err("incomplete Shadow RAM header".into());
        }
        let field = |offset| {
            layout
                .order
                .read(bytes[offset..offset + 4].try_into().unwrap())
        };
        Ok(Self {
            magic: field(0),
            mask: field(mask),
            slot: field(slot),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TableState {
    header: Header,
    bytes: Vec<u8>,
}

impl TableState {
    fn read(
        memory: &mut impl ShadowMemory,
        layout: &ShadowLayout,
        address: u32,
        len: usize,
    ) -> Result<Self, String> {
        let header = Header::read(memory, layout)?;
        let mut bytes = Vec::with_capacity(len);
        for offset in (0..len).step_by(layout.read_chunk) {
            let len = layout.read_chunk.min(len - offset);
            let read = memory.read(address + offset as u32, len)?;
            if read.len() != len {
                return Err("incomplete Shadow RAM table readback".into());
            }
            bytes.extend(read);
        }
        if Header::read(memory, layout)? != header {
            return Err("Shadow RAM header changed during table read".into());
        }
        Ok(Self { header, bytes })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ShadowEditPlan {
    layout: &'static ShadowLayout,
    bit: u8,
    address: u32,
    expected: TableState,
    desired: TableState,
}

impl ShadowEditPlan {
    /// Capture exact ECU bytes before staging a complete, profile-encoded table.
    pub(super) fn stage_for(
        layout: &'static ShadowLayout,
        memory: &mut impl ShadowMemory,
        slot: u32,
        bit: u8,
        address: u32,
        bytes: Vec<u8>,
    ) -> Result<Self, ShadowWriteError> {
        let len = u32::try_from(bytes.len()).ok();
        if bit >= 32
            || layout.read_chunk == 0
            || layout.write_chunk == 0
            || bytes.is_empty()
            || len.and_then(|size| address.checked_add(size)).is_none()
            || !layout.tables.contains(&(bit, address, bytes.len()))
        {
            return Err(ShadowWriteError::Conflict(
                "unsupported Shadow RAM table range".into(),
            ));
        }
        let expected = TableState::read(memory, layout, address, bytes.len())
            .map_err(ShadowWriteError::Conflict)?;
        let header = expected.header;
        if header.slot != slot || slot > layout.max_slot {
            return Err(ShadowWriteError::Conflict("map slot changed".into()));
        }
        if header.magic != layout.magic && (header.magic != 0 || header.mask != 0) {
            return Err(ShadowWriteError::Conflict(
                "unrecognized overlay state".into(),
            ));
        }
        let desired = TableState {
            header: Header {
                magic: layout.magic,
                mask: header.mask | (1 << bit),
                slot,
            },
            bytes,
        };
        Ok(Self {
            layout,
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
        let layout = self.layout;
        let mask_address = layout.header_address + u32::from(layout.mask_offset);
        let mask = self.expected.header.mask & !(1 << self.bit);
        if self.expected.header.mask != mask {
            memory.write(mask_address, &layout.order.encode(mask))?;
        }
        let disabled = Header {
            mask,
            ..self.expected.header
        };
        if Header::read(memory, layout)? != disabled {
            return Err("could not confirm the affected overlay is disabled".into());
        }
        for (index, chunk) in self.desired.bytes.chunks(layout.write_chunk).enumerate() {
            memory.write(self.address + (index * layout.write_chunk) as u32, chunk)?;
        }
        let staged = TableState::read(memory, layout, self.address, self.desired.bytes.len())?;
        if staged.header != disabled || staged.bytes != self.desired.bytes {
            return Err("staged Shadow RAM bytes or header did not match".into());
        }
        if disabled.magic != self.desired.header.magic {
            memory.write(
                layout.header_address,
                &layout.order.encode(self.desired.header.magic),
            )?;
        }
        let before_enable = Header {
            mask,
            ..self.desired.header
        };
        if Header::read(memory, layout)? != before_enable {
            return Err("Shadow RAM header changed before enabling the table".into());
        }
        if mask != self.desired.header.mask {
            memory.write(mask_address, &layout.order.encode(self.desired.header.mask))?;
        }
        let final_state = TableState::read(memory, layout, self.address, self.desired.bytes.len())?;
        if final_state != self.desired {
            if final_state.header == self.desired.header && mask != self.desired.header.mask {
                memory.write(mask_address, &layout.order.encode(mask))?;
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
        let current =
            TableState::read(memory, plan.layout, plan.address, plan.expected.bytes.len())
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
        let current =
            TableState::read(memory, plan.layout, plan.address, plan.expected.bytes.len())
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
        let plan =
            ShadowEditPlan::stage_for(&MEDG981_SHADOW, &mut memory, 1, 4, 0x0080B290, vec![7; 640])
                .unwrap();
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
    fn another_overlay_layout_uses_its_own_addresses_endianness_and_limits() {
        static OTHER: ShadowLayout = ShadowLayout {
            header_address: 0x600,
            mask_offset: 4,
            slot_offset: 8,
            max_slot: 7,
            magic: u32::from_be_bytes(*b"FAKE"),
            order: WordOrder::Little,
            read_chunk: 12,
            write_chunk: 3,
            tables: &[(2, 0x800, 8)],
        };
        let mut memory = Memory::default();
        memory.seed(0x600, &u32::from_be_bytes(*b"FAKE").to_le_bytes());
        memory.seed(0x608, &1_u32.to_le_bytes());
        let request =
            ShadowEditPlan::stage_for(&OTHER, &mut memory, 1, 2, 0x800, vec![3; 8]).unwrap();
        ShadowWriter::default().apply(&mut memory, request).unwrap();
        assert_eq!(memory.read(0x604, 4).unwrap(), [4, 0, 0, 0]);
        assert_eq!(
            memory.writes,
            [
                (0x800, vec![3; 3]),
                (0x803, vec![3; 3]),
                (0x806, vec![3; 2]),
                (0x604, vec![4, 0, 0, 0])
            ]
        );
    }

    #[test]
    fn telemetry_range_never_stages_as_a_table() {
        let (mut memory, _) = fixture();
        assert!(ShadowEditPlan::stage_for(
            &MEDG981_SHADOW,
            &mut memory,
            1,
            4,
            0x0080BE00,
            vec![7; 4]
        )
        .is_err());
        assert!(memory.writes.is_empty());
    }
}
