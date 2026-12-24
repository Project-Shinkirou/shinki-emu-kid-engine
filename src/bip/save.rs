//! Unwrapped PSP game data, independent of Memory Stick file handling.
use crate::{Result, invalid};

// Both PSP builds, 1680..1760. Preserve unexposed option bytes on
// edits, but restore them on confirmed reset. Only the indicated bits
// belong to this snapshot where the editor owns the lower bits.
const NATIVE_OPTIONS: [(usize, u8, u8); 17] = [
    (0x44da, 255, 0),
    (0x44dc, 255, 0),
    (0x44de, 255, 0),
    (0x44e0, 255, 2),
    (0x44eb, 255, 0),
    (0x44ed, 255, 0),
    (0x44ee, 255, 1),
    (0x44ef, 255, 3),
    (0x44f0, 255, 1),
    (0x44f1, 255, 128),
    (0x44f3, 255, 7),
    (0x44f5, 255, 1),
    (0x44f6, 255, 0),
    (0x44fd, 255, 0),
    (0x44e6, !3, 0),
    (0x44e7, !7, 0),
    (0x44fe, !7, 0),
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeOptions([u8; NATIVE_OPTIONS.len()]);
impl NativeOptions {
    // System +44E0, E17 descriptor 10 (55ECC).
    pub(crate) fn font_mode(self) -> u8 {
        self.0[3].min(2)
    }
    pub(crate) fn step_font(&mut self, delta: i32) {
        self.0[3] = (i32::from(self.font_mode()) + delta.signum()).rem_euclid(3) as u8;
    }
}
impl Default for NativeOptions {
    fn default() -> Self {
        Self(NATIVE_OPTIONS.map(|(_, _, value)| value))
    }
}

/// Offsets relative to the PSP system block, after its four-byte header.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// Music, effects, voice, system feedback, movie (3790).
    pub volume: [u8; 5],
    pub window_alpha: u8,
    pub speed: u8,
    pub message_sync: bool,
    pub voice_mode: u8,
    pub voice_down: u8,
    pub auto_delay: u8,
    pub skip_unread: bool,
    pub skip_stop: u8,
    pub skip_info: u8,
    pub event_skip: u8,
    pub select_auto: u8,
    pub voice_mask: u32,
    pub mono: bool,
    pub game_start: u8,
    pub log_init: u8,
    pub quick_init: u8,
    pub info_mask: u8,
    pub title_overlay: bool,
    pub quick_mask: u8,
    pub mark_choices: bool,
    pub start_skips: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            volume: [64, 64, 128, 64, 64],
            window_alpha: 96,
            speed: 30,
            message_sync: true,
            voice_mode: 0,
            voice_down: 45,
            auto_delay: 28,
            skip_unread: false,
            skip_stop: 2,
            skip_info: 3,
            event_skip: 0,
            select_auto: 0,
            voice_mask: u32::MAX,
            mono: false,
            game_start: 0,
            log_init: 0,
            quick_init: 0,
            info_mask: 7,
            title_overlay: true,
            quick_mask: 7,
            mark_choices: true,
            start_skips: true,
        }
    }
}
pub const COUNT: usize = 100;
pub const RECORD: usize = 0x250;
pub const QUICK_COUNT: usize = 100;
const QUICK_LENGTH: usize = 4 + 0x44ff;
const QUICK_FLAGS: usize = 4 + 0x4500;
const QUICK_BASE: usize = 4 + 0x4518;
const RESUME: usize = 4 + 0x12c58;
const _: () = assert!(QUICK_BASE + RECORD * QUICK_COUNT == RESUME);
// 40694 and 41220 both use the start of game.bin, before the version word.
const LATEST: usize = 0x44f6;
const HEADER: usize = 0x12f70;
const STRIDE: usize = 0x47c;
pub const SIZE: usize = HEADER + COUNT * STRIDE;
const VERSION: u16 = 0x48;

fn sum(bytes: &[u8]) -> u32 {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .fold(0u32, |acc, v| acc.wrapping_add(u32::from_le_bytes(*v)))
}
fn seal(block: &mut [u8]) {
    block[..2].copy_from_slice(&VERSION.to_le_bytes());
    let (data, tail) = block.split_at_mut(block.len() - 4);
    tail.copy_from_slice(&sum(data).to_le_bytes());
}
fn check(block: &[u8]) -> Result<()> {
    let (data, tail) = block.split_at(block.len() - 4);
    if data[..2] != VERSION.to_le_bytes() || sum(data).to_le_bytes() != tail {
        return Err(invalid());
    }
    Ok(())
}

#[derive(Clone)]
pub struct Bank(Vec<u8>);
impl Default for Bank {
    fn default() -> Self {
        let mut bank = Self(vec![0; SIZE]);
        bank.set_native_options(Default::default());
        bank.set_settings(Settings::default());
        bank
    }
}
impl Bank {
    pub fn parse(bytes: Vec<u8>) -> Result<Self> {
        if bytes.len() != SIZE || usize::from(bytes[QUICK_LENGTH]) > QUICK_COUNT {
            return Err(invalid());
        }
        check(&bytes[..HEADER])?;
        Ok(Self(bytes))
    }
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
    fn block(&self, id: usize) -> Result<&[u8]> {
        if id >= COUNT {
            return Err(invalid());
        }
        let at = HEADER + id * STRIDE;
        Ok(&self.0[at..at + STRIDE])
    }
    /// Validate slots independently. A damaged slot does not hide the others.
    pub fn record(&self, id: usize) -> Result<Option<&[u8; RECORD]>> {
        let block = self.block(id)?;
        // 40758 checks the OR of the payload separately from its trailing sum.
        if block[..STRIDE - 4].iter().all(|&v| v == 0) {
            return Ok(None);
        }
        check(block)?;
        Ok(Some(
            block[4..4 + RECORD].try_into().map_err(|_| invalid())?,
        ))
    }
    pub fn encountered_voices(&self) -> u32 {
        crate::word(&self.0[4 + 0x4514..]) as u32
    }
    pub fn merge_voices(&mut self, mask: u32) {
        self.set_encountered_voices(self.encountered_voices() | mask);
    }
    pub(crate) fn set_encountered_voices(&mut self, seen: u32) {
        self.0[4 + 0x4514..4 + 0x4518].copy_from_slice(&seen.to_le_bytes());
        seal(&mut self.0[..HEADER]);
    }
    pub fn total_frames(&self) -> u32 {
        crate::word(&self.0[4 + 0x12ea8..]) as u32
    }
    pub fn set_total_frames(&mut self, frames: u32) {
        let frames = self.total_frames().max(frames);
        self.0[4 + 0x12ea8..4 + 0x12eac].copy_from_slice(&frames.to_le_bytes());
        seal(&mut self.0[..HEADER]);
    }
    // Relative to the system payload, after the four-byte bank prefix.
    pub(crate) fn positions(&self) -> [i32; 2] {
        let read = |at: usize| i32::from(i16::from_le_bytes([self.0[4 + at], self.0[5 + at]]));
        [read(0x44d6).clamp(-16, 72), read(0x44d8).clamp(0, 200)]
    }
    pub(crate) fn set_positions(&mut self, [screen, window]: [i32; 2]) {
        let values = [screen.clamp(-16, 72), window.clamp(0, 200)];
        for (i, value) in values.into_iter().enumerate() {
            let start = 4 + 0x44d6 + 2 * i;
            self.0[start..start + 2].copy_from_slice(&(value as i16).to_le_bytes());
        }
        seal(&mut self.0[..HEADER]);
    }
    pub fn settings(&self) -> Settings {
        let sys = &self.0[4..];
        // Early core builds left the entire settings region uninitialized.
        if sys[0x44d0..0x44f6].iter().all(|&b| b == 0) {
            return Settings::default();
        }
        Settings {
            volume: std::array::from_fn(|i| sys[0x44d1 + i].min(128)),
            window_alpha: sys[0x44df].min(128),
            speed: sys[0x44e1].min(128),
            message_sync: sys[0x44e3] != 1,
            voice_mode: sys[0x44f7],
            voice_down: sys[0x44f8].min(128),
            auto_delay: sys[0x44e2].min(128),
            skip_unread: sys[0x44e4] == 1,
            skip_stop: sys[0x44e5].min(2),
            skip_info: sys[0x44e6] & 3,
            event_skip: sys[0x44fc],
            select_auto: sys[0x44e9].min(3),
            voice_mask: crate::word(&sys[0x4510..]) as u32,
            mono: sys[0x44d0] != 0,
            game_start: sys[0x44ea].min(2),
            log_init: sys[0x44f9].min(3),
            quick_init: sys[0x44fa].min(3),
            info_mask: sys[0x44fe] & 7,
            title_overlay: sys[0x44ec] == 0,
            quick_mask: sys[0x44e7] & 7,
            mark_choices: sys[0x44e8] == 1,
            start_skips: sys[0x44f4] != 0,
        }
    }
    pub(crate) fn native_options(&self) -> NativeOptions {
        let sys = &self.0[4..];
        if sys[0x44d0..0x44f6].iter().all(|&b| b == 0) {
            return NativeOptions::default();
        }
        NativeOptions(NATIVE_OPTIONS.map(|(at, mask, _)| sys[at] & mask))
    }
    pub(crate) fn set_native_options(&mut self, options: NativeOptions) {
        let sys = &mut self.0[4..];
        for ((at, mask, _), value) in NATIVE_OPTIONS.into_iter().zip(options.0) {
            sys[at] = (sys[at] & !mask) | (value & mask);
        }
    }
    pub fn set_settings(&mut self, settings: Settings) {
        let sys = &mut self.0[4..];
        sys[0x44d1..0x44d6].copy_from_slice(&settings.volume.map(|v| v.min(128)));
        sys[0x44df] = settings.window_alpha.min(128);
        sys[0x44e1] = settings.speed.min(128);
        sys[0x44e3] = u8::from(!settings.message_sync);
        sys[0x44f7] = settings.voice_mode;
        sys[0x44f8] = settings.voice_down.min(128);
        sys[0x44e2] = settings.auto_delay.min(128);
        sys[0x44e4] = u8::from(settings.skip_unread);
        sys[0x44ec] = u8::from(!settings.title_overlay);
        sys[0x44fc] = settings.event_skip;
        sys[0x44e9] = settings.select_auto.min(3);
        sys[0x4510..0x4514].copy_from_slice(&settings.voice_mask.to_le_bytes());
        sys[0x44d0] = u8::from(settings.mono);
        sys[0x44ea] = settings.game_start.min(2);
        sys[0x44f9] = settings.log_init.min(3);
        sys[0x44fa] = settings.quick_init.min(3);
        sys[0x44fe] = (sys[0x44fe] & !7) | (settings.info_mask & 7);
        sys[0x44e5] = settings.skip_stop.min(2);
        sys[0x44e6] = (sys[0x44e6] & !3) | (settings.skip_info & 3);
        sys[0x44e7] = (sys[0x44e7] & !7) | (settings.quick_mask & 7);
        sys[0x44e8] = u8::from(settings.mark_choices);
        sys[0x44f4] = u8::from(settings.start_skips);
        seal(&mut self.0[..HEADER]);
    }
    pub fn latest(&self) -> Option<usize> {
        let id = usize::from(self.0[LATEST]);
        // 42334 and 44218 pass the stored index even if that slot is now empty.
        (id < COUNT).then_some(id)
    }
    pub fn write(&mut self, id: usize, record: &[u8; RECORD]) -> Result<()> {
        self.record(id)?;
        let at = HEADER + id * STRIDE;
        let block = &mut self.0[at..at + STRIDE];
        block[4..4 + RECORD].copy_from_slice(record);
        seal(block);
        self.0[LATEST] = id as u8;
        seal(&mut self.0[..HEADER]);
        Ok(())
    }
    pub fn words(&self) -> [i16; 32] {
        std::array::from_fn(|i| i16::from_le_bytes([self.0[4 + i * 2], self.0[5 + i * 2]]))
    }
    pub fn flags(&self) -> [u64; 16] {
        let chunks = self.0[0x44..0xc4].as_chunks::<8>().0;
        std::array::from_fn(|i| u64::from_le_bytes(chunks[i]))
    }
    /// System data stores 100 raw quick snapshots, sharing the header
    /// checksum. The bitset at 4500 is distinct from the ordinary slots.
    pub fn quick_records(&self) -> impl Iterator<Item = (&[u8; RECORD], bool)> {
        self.0[QUICK_BASE..RESUME]
            .as_chunks::<RECORD>()
            .0
            .iter()
            .take(usize::from(self.0[QUICK_LENGTH]))
            .enumerate()
            .map(|(i, record)| (record, self.0[QUICK_FLAGS + i / 8] & (1 << (i % 8)) != 0))
    }
    pub fn set_quick_records<'a>(
        &mut self,
        records: impl ExactSizeIterator<Item = (&'a [u8; RECORD], bool)>,
    ) -> Result<()> {
        if records.len() > QUICK_COUNT {
            return Err(invalid());
        }
        let old = usize::from(self.0[QUICK_LENGTH]).min(QUICK_COUNT);
        for i in records.len()..old {
            let base = QUICK_BASE + i * RECORD;
            self.0[base..base + RECORD].fill(0);
            self.0[QUICK_FLAGS + i / 8] &= !(1 << (i % 8));
        }
        self.0[QUICK_LENGTH] = records.len() as u8;
        for (i, (record, locked)) in records.take(QUICK_COUNT).enumerate() {
            let base = QUICK_BASE + i * RECORD;
            self.0[base..base + RECORD].copy_from_slice(record);
            let bit = 1 << (i % 8);
            let byte = &mut self.0[QUICK_FLAGS + i / 8];
            *byte = (*byte & !bit) | if locked { bit } else { 0 };
        }
        seal(&mut self.0[..HEADER]);
        Ok(())
    }
    pub fn choice_checks(&self) -> &[u8] {
        &self.0[4 + 0x2228..4 + 0x2328]
    }
    pub fn set_choice_checks(&mut self, checks: &[u8; 256]) {
        self.0[4 + 0x2228..4 + 0x2328].copy_from_slice(checks);
        seal(&mut self.0[..HEADER]);
    }
    pub fn resume(&self) -> Option<&[u8; RECORD]> {
        if self.0[4 + 0x44fb] == 0 {
            return None;
        }
        self.0[RESUME..RESUME + RECORD].try_into().ok()
    }
    // 40ADC replaces system words and merges persistent unlocks.
    pub fn merge(&mut self, words: &[i16; 32], flags: &[u64; 16], resume: Option<&[u8; RECORD]>) {
        for (pair, value) in self.0[4..0x44].as_chunks_mut::<2>().0.iter_mut().zip(words) {
            *pair = value.to_le_bytes();
        }
        for (chunk, value) in self.0[0x44..0xc4]
            .as_chunks_mut::<8>()
            .0
            .iter_mut()
            .zip(flags)
        {
            *chunk = (u64::from_le_bytes(*chunk) | value).to_le_bytes();
        }
        if let Some(record) = resume {
            self.0[4 + 0x44fb] = 1;
            self.0[RESUME..RESUME + RECORD].copy_from_slice(record);
        }
        seal(&mut self.0[..HEADER]);
    }
}

// 998C / 9A60 index a continuous bit stream per class. The host stores
// choice markers with bit 13 set and extension markers with bit 12 set.
const READ: [(usize, usize); 4] = [
    (0xc0, 0x1ee8),
    (0x20a8, 0x100),
    (0x1fa8, 0x100),
    (0x21a8, 0x80),
];
#[derive(Default)]
pub struct ReadMap {
    rows: Vec<[(usize, usize); 4]>,
    checks: Vec<std::ops::Range<usize>>,
    chapters: Vec<u16>,
}
impl ReadMap {
    pub fn from_init(data: &[u8]) -> Result<Self> {
        let table = |pos: usize| {
            data.get(crate::word(data.get(pos..pos + 4).ok_or_else(invalid)?)..)
                .ok_or_else(invalid)
        };
        let counts = table(4)?;
        let ids = table(0x54)?;
        let members = table(0x20)?
            .as_chunks::<4>()
            .0
            .iter()
            .position(|b| *b == [0; 4])
            .ok_or_else(invalid)?;
        if members > 4096 {
            return Err(invalid());
        }
        let mut map = Self::default();
        let mut offsets = [0; 4];
        for member in 0..members {
            let mut row = [(0, 0); 4];
            let id = ids.get(2 * member..2 * member + 2).ok_or_else(invalid)?;
            map.chapters.push(u16::from_le_bytes([id[0], id[1]]));
            for (class, column) in [0, 2, 1, 3].into_iter().enumerate() {
                let pos = member * 24 + column * 4;
                let count = crate::word(counts.get(pos..pos + 4).ok_or_else(invalid)?);
                if count > 4096 || offsets[class] + count > 8 * READ[class].1 {
                    return Err(invalid());
                }
                row[class] = (offsets[class], count);
                offsets[class] += count;
            }
            // 3714/3750 use column 4 in bytes, unlike the four bitmaps.
            let pos = member * 24 + 16;
            let count = crate::word(counts.get(pos..pos + 4).ok_or_else(invalid)?);
            let first = map.checks.last().map_or(0, |r| r.end);
            let end = first.saturating_add(count).min(256);
            map.checks.push(first..end);
            map.rows.push(row);
        }
        Ok(map)
    }
    pub fn check_slot(&self, member: usize, id: u16) -> Option<usize> {
        let range = self.checks.get(member)?;
        let slot = range.start + usize::from(id);
        range.contains(&slot).then_some(slot)
    }
    /// Results use columns 0 and 1 of the original table. In the host
    /// marker format these are classes 0 (message) and 2 (choice).
    pub fn totals(
        &self,
        seen: &std::collections::BTreeSet<(usize, u16)>,
        chapter: Option<u16>,
        choices: bool,
    ) -> (usize, usize) {
        let class = if choices { 2 } else { 0 };
        let base = (class as u16) << 12;
        let mut totals = (0, 0);
        for (member, &id) in self.chapters.iter().enumerate() {
            if id == u16::MAX || chapter.is_some_and(|c| id != c) {
                continue;
            }
            let count = self.rows[member][class].1;
            totals.0 += seen
                .range((member, base)..(member, base + count as u16))
                .count();
            totals.1 += count;
        }
        totals
    }
    #[cfg(test)]
    pub(crate) fn audit_missing(&self, seen: &std::collections::BTreeSet<(usize, u16)>) {
        for (member, &chapter) in self.chapters.iter().enumerate() {
            if chapter == u16::MAX {
                continue;
            }
            for class in [0, 2] {
                let base = (class as u16) << 12;
                let absent = (0..self.rows[member][class].1 as u16)
                    .filter(|i| !seen.contains(&(member, base + i)))
                    .collect::<Vec<_>>();
                if !absent.is_empty() {
                    eprintln!(
                        "missing chapter={chapter} member={member} class={class} ids={absent:?}"
                    );
                }
            }
        }
    }
    pub fn all_read(&self, seen: &std::collections::BTreeSet<(usize, u16)>) -> bool {
        let (read, total) = self.totals(seen, None, false);
        !self.rows.is_empty() && read == total
    }
    fn address(&self, member: usize, key: u16) -> Option<(usize, u8)> {
        let class = usize::from(key >> 12);
        let &(base, count) = self.rows.get(member)?.get(class)?;
        let bit = usize::from(key & 4095);
        (bit < count).then(|| {
            (
                4 + READ[class].0 + (base + bit) / 8,
                1 << ((base + bit) % 8),
            )
        })
    }
}

// Distinct from the command that unlocks a term. 34B8 reads a second
// bitset and 3684 marks it when the reader opens a page.
pub const TIP_READ: u8 = 0x80;
pub const GALLERY_SEEN: u8 = 0x81;
pub const MUSIC_SEEN: u8 = 0x82;
pub const ENDING: u8 = 0x83;
pub const ENDING_SEEN: u8 = 0x84;
pub const CHAPTER_SEEN: u8 = 0x85;
const UNLOCKS: [(u8, usize, usize); 10] = [
    (22, 0x4210, 0x80),
    (GALLERY_SEEN, 0x4310, 0x80),
    (23, 0x4390, 0x40),
    (CHAPTER_SEEN, 0x43d0, 0x40),
    (ENDING, 0x4430, 0x10),
    (ENDING_SEEN, 0x4440, 0x10),
    (24, 0x4410, 0x10),
    (MUSIC_SEEN, 0x4420, 0x10),
    (25, 0x4450, 0x40),
    (TIP_READ, 0x4490, 0x40),
];
impl Bank {
    pub fn import_marks(
        &self,
        map: &ReadMap,
        read: &mut std::collections::BTreeSet<(usize, u16)>,
        progress: &mut std::collections::BTreeSet<(u8, u16)>,
    ) {
        for (member, row) in map.rows.iter().enumerate() {
            for (class, &(_, count)) in row.iter().enumerate() {
                for bit in 0..count {
                    let key = ((class << 12) | bit) as u16;
                    if let Some((at, mask)) = map.address(member, key)
                        && self.0[at] & mask != 0
                    {
                        read.insert((member, key));
                    }
                }
            }
        }
        for (op, start, size) in UNLOCKS {
            for i in 0..size * 8 {
                if self.0[4 + start + i / 8] & (1 << (i % 8)) != 0 {
                    progress.insert((
                        op,
                        match op {
                            22 | GALLERY_SEEN => 0x2000 | i as u16,
                            24 | MUSIC_SEEN => 0x4000 | (i as u16 * 2),
                            _ => i as u16,
                        },
                    ));
                }
            }
        }
    }
    pub fn merge_marks(
        &mut self,
        map: &ReadMap,
        read: &std::collections::BTreeSet<(usize, u16)>,
        progress: &std::collections::BTreeSet<(u8, u16)>,
    ) {
        for &(member, key) in read {
            if let Some((at, mask)) = map.address(member, key) {
                self.0[at] |= mask
            }
        }
        for &(op, index) in progress {
            let Some(&(_, start, size)) = UNLOCKS.iter().find(|&&(kind, _, _)| kind == op) else {
                continue;
            };
            let bit = match op {
                22 | GALLERY_SEEN if index >> 12 == 2 => index & 4095,
                22 | GALLERY_SEEN => continue,
                24 | MUSIC_SEEN => (index & 4095) >> 1,
                _ => index,
            } as usize;
            if bit < size * 8 {
                self.0[4 + start + bit / 8] |= 1 << (bit % 8)
            }
        }
        seal(&mut self.0[..HEADER]);
    }
}
