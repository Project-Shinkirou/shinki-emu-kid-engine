use crate::{Result, invalid, sc3::Script, vm::State, word};

/// Slot layout for the paired SC3 event and message cursors. Keep the full
/// record because native files contain unused bytes following string NULs.
#[derive(Clone)]
pub struct Slot {
    bytes: [u8; 188],
}
#[derive(Clone, Copy)]
pub enum Field {
    Script,
    Auxiliary,
    Background,
    Left,
    Right,
}
impl Field {
    fn start(self) -> usize {
        match self {
            Self::Script => 16,
            Self::Auxiliary => 32,
            Self::Background => 48,
            Self::Left => 64,
            Self::Right => 80,
        }
    }
}
const EXTRA: [(usize, i32); 11] = [
    (96, 56),
    (97, 59),
    (98, 65),
    (99, 66),
    (100, 77),
    (101, 78),
    (103, 86),
    (104, 54),
    (105, 105),
    (106, 106),
    (107, 107),
];
impl Slot {
    pub fn blank() -> Self {
        Self { bytes: [0; 188] }
    }
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let bytes = bytes.try_into().map_err(|_| invalid())?;
        Ok(Self { bytes })
    }
    pub fn encoded(&self) -> &[u8; 188] {
        &self.bytes
    }
    pub fn number(&self) -> u8 {
        self.bytes[0]
    }
    pub fn set_number(&mut self, n: u8) {
        self.bytes[0] = n;
    }
    pub fn field(&self, key: Field) -> &[u8] {
        let i = key.start();
        let d = &self.bytes[i..i + 16];
        d.split(|&v| v == 0).next().unwrap_or_default()
    }
    pub fn set_field(&mut self, key: Field, name: &[u8]) -> Result<()> {
        if name.len() > 15 || name.contains(&0) {
            return Err(invalid());
        }
        let i = key.start();
        self.bytes[i..i + name.len()].copy_from_slice(name);
        self.bytes[i + name.len()] = 0;
        Ok(())
    }
    #[cfg(windows)]
    pub(crate) fn choice_pending(&self) -> bool {
        self.bytes[103] != 0
    }
    #[cfg(windows)]
    pub(crate) fn set_choice_pending(&mut self, value: bool) {
        self.bytes[103] = u8::from(value);
    }
    pub fn music(&self) -> u8 {
        self.bytes[102]
    }
    pub fn text_offset(&self) -> usize {
        word(&self.bytes[4..])
    }
    /// The native slot retains one caller below the dialogue frame.
    /// Its offset is relative to the expanded primary script file.
    pub fn caller_offset(&self) -> usize {
        word(&self.bytes[12..])
    }
    pub fn caller_pc(&self, primary: &[u8]) -> Result<Option<usize>> {
        let offset = self.caller_offset();
        if offset == 0 {
            return Ok(None);
        }
        let script = Script::parse(primary)?;
        let pc = offset.checked_sub(script.code_base()).ok_or_else(invalid)?;
        if pc >= script.code().len() {
            return Err(invalid());
        }
        Ok(Some(pc))
    }
    pub fn set_caller(&mut self, caller: Option<(&[u8], usize)>) -> Result<()> {
        let offset = if let Some((primary, pc)) = caller {
            let script = Script::parse(primary)?;
            if pc >= script.code().len() {
                return Err(invalid());
            }
            u32::try_from(script.code_base() + pc).map_err(|_| invalid())?
        } else {
            0
        };
        self.bytes[12..16].copy_from_slice(&offset.to_le_bytes());
        Ok(())
    }
    pub fn event_offset(&self) -> usize {
        word(&self.bytes[8..])
    }
    /// Resolve both cursors against the exact expanded script. Event offsets
    /// point after the conversation opcode, not to its first byte.
    pub fn resume(&self, data: &[u8]) -> Result<(usize, usize, usize)> {
        let script = Script::parse(data)?;
        let pc = self
            .event_offset()
            .checked_sub(script.code_base())
            .ok_or_else(invalid)?;
        let before = script.code().get(..pc).ok_or_else(invalid)?;
        if before.len() < 3 || !matches!(before[before.len() - 3], 0xfd | 0xff) {
            return Err(invalid());
        }
        let id = u16::from_le_bytes(before[before.len() - 2..].try_into().unwrap()) as usize;
        let block = script.conversation(id).ok_or_else(invalid)?;
        let base = script.text_address(id).ok_or_else(invalid)?;
        let pos = self.text_offset().checked_sub(base).ok_or_else(invalid)?;
        if pos > block.len() {
            return Err(invalid());
        }
        Ok((pc, id, pos))
    }
    pub fn set_cursors(&mut self, data: &[u8], pc: usize, id: usize, pos: usize) -> Result<()> {
        let script = Script::parse(data)?;
        let start = script.text_address(id).ok_or_else(invalid)?;
        let to_u32 = |v: usize| u32::try_from(v).map_err(|_| invalid());
        let text = to_u32(start.checked_add(pos).ok_or_else(invalid)?)?;
        let event = to_u32(script.code_base().checked_add(pc).ok_or_else(invalid)?)?;
        let mut next = self.clone();
        next.bytes[4..8].copy_from_slice(&text.to_le_bytes());
        next.bytes[8..12].copy_from_slice(&event.to_le_bytes());
        if next.resume(data)? != (pc, id, pos) {
            return Err(invalid());
        }
        *self = next;
        Ok(())
    }
    pub fn restore_variables(&self, vm: &mut State) -> Result<()> {
        for (i, key) in EXTRA {
            vm.set(key, self.bytes[i] as i32)?
        }
        for (i, &v) in self.bytes[108..].iter().enumerate() {
            vm.set(250 + i as i32, v as i32)?
        }
        Ok(())
    }
    pub fn store_variables(&mut self, vm: &State, music: u8) -> Result<()> {
        for (i, key) in EXTRA {
            self.bytes[i] = vm.get(key)? as u8
        }
        for (i, v) in self.bytes[108..].iter_mut().enumerate() {
            *v = vm.get(250 + i as i32)? as u8
        }
        self.bytes[102] = music;
        self.bytes[1] = self.bytes[108];
        self.bytes[2] = self.bytes[109];
        self.bytes[3] = self.bytes[174];
        Ok(())
    }
}
