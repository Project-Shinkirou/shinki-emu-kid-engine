use super::{Layer, Player};
use crate::{invalid, scene::Machine};
use std::{
    collections::{BTreeMap, VecDeque},
    io,
    sync::Arc,
};

/// Unwrapped 0x250-byte resume record. This is not a Memory Stick container.
#[derive(Clone)]
pub(super) struct Record(pub(super) [u8; crate::bip::save::RECORD]);
impl Record {
    // 46034 expands a shortcut into four 20-byte save layers.
    pub(super) fn shortcut(row: &[u8; 52], palettes: &[u8]) -> Self {
        let mut record = Self([0; crate::bip::save::RECORD]);
        let bg = u16::from_le_bytes([row[12], row[13]]);
        let tint = u16::from(palettes[usize::from(bg & 4095)]);
        for i in 0..4 {
            let at = 0x19c + i * 20;
            if i == 0 {
                record.short(at, bg);
                record.0[at + 6..at + 14].copy_from_slice(&row[14..22]);
            } else {
                let src = 22 + 6 * (i - 1);
                record.0[at..at + 6].copy_from_slice(&row[src..src + 6]);
                record.short(at + 14, tint);
            }
            record.short(at + 16, i as u16);
        }
        record
    }

    pub(super) fn date_label(&self) -> String {
        format!(
            "{:04}/{:02}/{:02} {:02}:{:02}",
            2000u32 + u32::from(self.read(0xee)),
            self.0[0xed],
            self.0[0xec],
            self.0[0xeb],
            self.0[0xea]
        )
    }
    fn stamp(&mut self, frames: u32) {
        self.0[0xf0..0xf4].copy_from_slice(&frames.to_le_bytes());
        // A37C writes the RTC components in descending order of precision.
        // SAFETY: this wrapper has no arguments and returns an owned SYSTEMTIME.
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        self.0[0xe9..0xee].copy_from_slice(&[
            t.wSecond as u8,
            t.wMinute as u8,
            t.wHour as u8,
            t.wDay as u8,
            t.wMonth as u8,
        ]);
        self.short(0xee, t.wYear.wrapping_sub(2000));
    }
    fn short(&mut self, at: usize, value: u16) {
        self.0[at..at + 2].copy_from_slice(&value.to_le_bytes())
    }
    fn long(&mut self, at: usize, value: usize) -> io::Result<()> {
        let v = u32::try_from(value).map_err(|_| invalid())?;
        self.0[at..at + 4].copy_from_slice(&v.to_le_bytes());
        Ok(())
    }
    fn read(&self, at: usize) -> u16 {
        u16::from_le_bytes([self.0[at], self.0[at + 1]])
    }
    fn word(&self, at: usize) -> usize {
        crate::word(&self.0[at..])
    }
    fn title(&self) -> &[u8] {
        self.0[0xf4..0x13c]
            .split(|b| *b == 0)
            .next()
            .unwrap_or_default()
    }
    pub(super) fn trace_allowed(&self) -> bool {
        self.read(6) == 0
    }
    pub(super) fn trace_cursor(&mut self, pc: usize) -> io::Result<()> {
        self.long(0xd4, pc)?;
        self.long(0xdc, pc)
    }
    pub(super) fn chapter(&self) -> usize {
        usize::from(self.read(0xe0))
    }
    pub(super) fn capture(player: &Player) -> io::Result<Self> {
        let mut out = Self([0; 0x250]);
        let vm = &player.vm;
        for i in 0..64 {
            out.short(i * 2, vm.registers.read(0x6000 + i as u16) as u16)
        }
        for i in 0..640 {
            let bit = vm.registers.read(0xa000 + i as u16) as u8;
            out.0[128 + i / 8] |= (bit & 1) << (i % 8)
        }
        for off in [0xd0, 0xd8] {
            out.long(off, vm.member)?;
            out.long(off + 4, vm.pc)?;
        }
        out.short(0xe0, player.chapter as u16);
        out.long(0xf0, player.play_time.story() as usize)?;
        let title = &player.notices.saved_title;
        out.0[0xf4..0xf4 + title.len()].copy_from_slice(title);
        out.short(0xe2, player.locks.background);
        out.0[0xe4] = player.locks.eyes;
        out.0[0xe5] = player.locks.breath;
        out.0[0xe6] = player.bgm.asset.unwrap_or(255);
        out.0[0xe7] = player.bgm.target as u8;
        out.0[0xe8] = player.message.window;
        if vm.returns.len() > 8 {
            return Err(invalid());
        }
        out.long(0x13c, vm.returns.len())?;
        for (i, &(member, pc)) in vm.returns.iter().enumerate() {
            out.long(0x140 + i * 8, member)?;
            out.long(0x144 + i * 8, pc)?;
        }
        out.0[0x180] = player.message.mode;
        out.0[0x181] = player.message.color;
        out.short(0x182, player.message.kind);
        out.short(0x184, player.message.origin[0] as u16);
        out.short(0x186, player.message.origin[1] as u16);
        for (i, sound) in player.sounds.iter().enumerate() {
            let offset = 0x188 + i * 4;
            out.short(offset, sound.asset.map_or(u16::MAX, |v| 0x5000 | v as u16));
            out.short(offset + 2, sound.target);
        }
        for i in 0..4u8 {
            let offset = 0x19c + usize::from(i) * 20;
            let Some(layer) = player.layers.get(&i) else {
                out.short(offset, u16::MAX);
                continue;
            };
            out.short(offset, layer.asset);
            out.short(offset + 2, layer.x as u16);
            out.short(offset + 4, layer.y as u16);
            for (j, v) in layer
                .transform
                .record(layer.asset >> 12 == 3)
                .into_iter()
                .enumerate()
            {
                out.short(offset + 6 + 2 * j, v as u16)
            }
            out.short(offset + 14, layer.palette.into());
            out.short(offset + 16, layer.priority);
            // 9364 / 9384 copy these bytes independently of the 31 tag.
            out.0[offset + 18..offset + 20].copy_from_slice(&layer.resume_tail);
        }
        out.short(0x24c, player.fade.color);
        out.short(0x24e, player.fade.mode.into());
        player.tracks.snapshot(&mut out.0[0x1ec..0x24c]);
        Ok(out)
    }
    fn machine(&self, current: &Machine) -> io::Result<Machine> {
        let mut vm = Machine {
            registers: current.registers.clone(),
            random_seed: current.random_seed,
            member: self.word(0xd0),
            pc: self.word(0xd4),
            ..Default::default()
        };
        for i in 0..64 {
            vm.registers
                .write(0x6000 + i as u16, self.read(i * 2) as i16)?;
        }
        for i in 0..640 {
            vm.registers.write(
                0xa000 + i as u16,
                ((self.0[128 + i / 8] >> (i % 8)) & 1).into(),
            )?;
        }
        let depth = self.word(0x13c);
        if depth > 8 {
            return Err(invalid());
        }
        for i in 0..depth {
            vm.returns
                .push((self.word(0x140 + i * 8), self.word(0x144 + i * 8)))
        }
        Ok(vm)
    }
}
// Script writes can change choice tables without changing the native record.
#[derive(Clone)]
struct Staged {
    record: Record,
    scene: crate::bip::SceneBuffer,
}
struct QuickEntry {
    record: Record,
    locked: bool,
    // In-session records may contain writes to the scene buffer.
    // Imported snapshots reconstruct their scene only on recall.
    live: Option<crate::bip::SceneBuffer>,
}
#[derive(Default)]
pub(super) struct Quick {
    staged: Option<Staged>,
    manual_line: Option<Staged>,
    resume: Option<Staged>,
    pub(super) system_words: [i16; 32],
    pub(super) system_flags: [u64; 16],
    records: VecDeque<QuickEntry>,
    // The serialized record has no room for script writes. Keep copy-on-write
    // references only for the exact records committed in this session.
    saved_quick: BTreeMap<usize, Staged>,
    saved_slots: BTreeMap<usize, Staged>,
    saved_resume: Option<Staged>,
    pub(super) selected: Option<usize>,
}
impl Player {
    /// Global words replace the old values, while unlock bits accumulate.
    pub(super) fn snapshot_globals(&mut self) {
        for (i, word) in self.quick.system_words.iter_mut().enumerate() {
            *word = self.vm.registers.read(0x4000 + i as u16);
        }
        for i in 0..1024 {
            if self.vm.registers.read(0x8000 + i) != 0 {
                self.quick.system_flags[usize::from(i / 64)] |= 1u64 << (i % 64);
            }
        }
    }
    /// 8EE0 snapshots the script cursor before the caller advances it.
    pub(super) fn stage_record(&mut self, pc: usize) -> io::Result<()> {
        self.snapshot_globals();
        self.quick.manual_line = None;
        self.quick.staged = None;
        if self.vm.returns.len() <= 8 {
            let mut record = Record::capture(self)?;
            for offset in [0xd4, 0xdc] {
                record.long(offset, pc)?;
            }
            self.quick.staged = Some(Staged {
                record,
                scene: self.scene.clone(),
            });
        }
        Ok(())
    }
    pub(super) fn mark_resume(&mut self, pc: usize) -> io::Result<()> {
        self.quick.manual_line = None;
        if let Some(Staged { record, .. }) = &mut self.quick.staged {
            record.long(0xd8, self.vm.member)?;
            record.long(0xdc, pc)?;
        }
        Ok(())
    }
    pub(super) fn checkpoint(&mut self) -> io::Result<()> {
        if self.vm.registers.read(0x6003) != 0 {
            return Ok(());
        }
        let Some(mut stage) = self.quick.staged.clone() else {
            return Ok(());
        };
        // A resume can re-enter the checkpoint instruction itself.
        if self.quick.records.back().is_some_and(|last| {
            last.record.0[..0xe9] == stage.record.0[..0xe9]
                && last.record.0[0xf4..] == stage.record.0[0xf4..]
                && last.live.as_ref() == Some(&stage.scene)
        }) {
            return Ok(());
        }
        if self.quick.records.len() >= crate::bip::save::QUICK_COUNT {
            // A558 chooses the first unprotected row, shifting later
            // records and protection bits together. Keep a fully locked bank.
            let Some(index) = self.quick.records.iter().position(|r| !r.locked) else {
                return Ok(());
            };
            self.quick.records.remove(index);
            self.quick.selected = self.quick.selected.and_then(|n| {
                if n == index {
                    None
                } else {
                    Some(n - usize::from(n > index))
                }
            });
        }
        stage.record.stamp(self.play_time.story());
        self.quick.records.push_back(QuickEntry {
            record: stage.record,
            locked: false,
            live: Some(stage.scene),
        });
        Ok(())
    }
    pub(super) fn remember_scenes(&mut self, slot: Option<usize>, bank: &crate::bip::save::Bank) {
        self.quick.saved_quick = self
            .quick
            .records
            .iter()
            .enumerate()
            .filter_map(|(id, entry)| {
                Some((
                    id,
                    Staged {
                        record: entry.record.clone(),
                        scene: entry.live.clone()?,
                    },
                ))
            })
            .collect();
        self.quick.saved_resume = self.quick.resume.clone();
        if let Some(id) = slot {
            self.quick.saved_slots.remove(&id);
            if let (Some(stage), Ok(Some(raw))) = (self.normal_stage(), bank.record(id)) {
                self.quick.saved_slots.insert(
                    id,
                    Staged {
                        record: Record(*raw),
                        scene: stage.scene.clone(),
                    },
                );
            }
        }
    }
    pub(super) fn read_quick_bank(&mut self, bank: &crate::bip::save::Bank) {
        self.quick.selected = None;
        self.quick.records = bank
            .quick_records()
            .enumerate()
            .map(|(id, (raw, locked))| QuickEntry {
                record: Record(*raw),
                locked,
                live: self
                    .quick
                    .saved_quick
                    .get(&id)
                    .filter(|stage| &stage.record.0 == raw)
                    .map(|stage| stage.scene.clone()),
            })
            .collect();
    }
    pub(super) fn write_quick_bank(&self, bank: &mut crate::bip::save::Bank) -> io::Result<()> {
        bank.set_quick_records(
            self.quick
                .records
                .iter()
                .map(|entry| (&entry.record.0, entry.locked)),
        )
    }
    pub(super) fn quick_locked(&self, index: usize) -> bool {
        self.quick.records.get(index).is_some_and(|e| e.locked)
    }
    pub(super) fn toggle_quick_lock(&mut self, index: usize) -> io::Result<bool> {
        // 4CB70 counts locks and 4CD20 rejects the last one.
        if !self.quick_locked(index)
            && self.quick.records.iter().filter(|e| e.locked).count()
                >= crate::bip::save::QUICK_COUNT - 1
        {
            return Ok(false);
        }
        let Some(entry) = self.quick.records.get_mut(index) else {
            return Ok(false);
        };
        entry.locked = !entry.locked;
        if self.progress_path.is_some()
            && let Err(e) = self.persist_slots(None)
        {
            if let Some(entry) = self.quick.records.get_mut(index) {
                entry.locked = !entry.locked;
            }
            return Err(e);
        }
        Ok(true)
    }
    // Keep original positions for a failed write without copying scene buffers.
    fn compact_quick(&mut self, first: usize) -> Vec<(usize, QuickEntry)> {
        let mut removed = Vec::new();
        for i in (first..self.quick.records.len()).rev() {
            if !self.quick.records[i].locked
                && let Some(entry) = self.quick.records.remove(i)
            {
                removed.push((i, entry));
            }
        }
        removed
    }
    pub(super) fn clear_unprotected(&mut self) -> io::Result<()> {
        let removed = self.compact_quick(0);
        if !removed.is_empty()
            && self.progress_path.is_some()
            && let Err(e) = self.persist_slots(None)
        {
            for (i, entry) in removed.into_iter().rev() {
                self.quick.records.insert(i, entry);
            }
            return Err(e);
        }
        self.quick.selected = None;
        Ok(())
    }
    pub(super) fn quick_count(&self) -> usize {
        self.quick.records.len()
    }
    pub(super) fn quick_record(&self, index: usize) -> Option<Record> {
        self.quick
            .records
            .get(index)
            .map(|entry| entry.record.clone())
    }
    pub(super) fn browse(&mut self, step: i32) {
        let len = self.quick.records.len();
        if len == 0 || self.locks.menu == 2 {
            return;
        }
        let i = self
            .quick
            .selected
            .unwrap_or(len)
            .saturating_add_signed(step as isize);
        self.quick.selected = (i < len).then_some(i);
    }
    pub(super) fn quick_label(&self) -> Option<String> {
        let index = self.quick.selected?;
        let entry = &self.quick.records.get(index)?.record;
        let title = self.record_title(entry);
        Some(format!(
            "{:02} / {:02}　{}",
            index + 1,
            self.quick.records.len(),
            title
        ))
    }
    pub(super) fn record_title(&self, entry: &Record) -> String {
        if entry.title().is_empty() {
            self.directory
                .results
                .chapters
                .get(entry.read(0xe0) as usize)
                .map(|c| c.title.clone())
                .unwrap_or_default()
        } else {
            encoding_rs::SHIFT_JIS
                .decode_without_bom_handling(entry.title())
                .0
                .into_owned()
        }
    }
    pub(super) fn has_save_point(&self) -> bool {
        self.quick.staged.is_some()
    }

    // Manual slots follow new text groups after a chapter or choice, including
    // after reopening a slot saved on a text instruction. Keep the original
    // checkpoint for automatic saves and never split a continued message.
    pub(super) fn stage_manual_line(&mut self, pc: usize, record: &Record) {
        // %K%N waits for input, then appends a newline to the current
        // page. A slot must replay that page's first command, not just
        // the continuation. %K%P clears the text and starts a new page.
        if self.message.visible.ends_with('\n') {
            return;
        }
        let Some(stage) = &self.quick.staged else {
            return;
        };
        let cursor = stage.record.word(0xdc);
        let commands = self.scene.view().commands();
        let follows_text = match commands.get(cursor) {
            Some(0x73 | 0x61) => cursor < pc,
            // A chapter marker can precede several separate text groups.
            // Preserve its entry animation for the very first line.
            Some(0x50) => cursor + 4 < pc && commands.get(cursor + 4) == Some(&0x61),
            _ => false,
        };
        if self.locks.save == 0 && stage.record.word(0xd8) == self.vm.member && follows_text {
            self.quick.manual_line = Some(Staged {
                record: record.clone(),
                scene: self.scene.clone(),
            });
        }
    }

    fn normal_stage(&self) -> Option<&Staged> {
        self.quick
            .manual_line
            .as_ref()
            .or(self.quick.staged.as_ref())
    }

    pub(super) fn normal_record(&self) -> io::Result<Record> {
        if self.vm.registers.read(0x6003) != 0 {
            return Err(invalid());
        }
        let mut record = self.normal_stage().ok_or_else(invalid)?.record.clone();
        record.stamp(self.play_time.story());
        Ok(record)
    }
    pub(super) fn resume_record(&self) -> Option<&[u8; crate::bip::save::RECORD]> {
        self.quick.resume.as_ref().map(|stage| &stage.record.0)
    }
    fn unpack_record(&mut self, record: Record) -> io::Result<Staged> {
        let vm = record.machine(&self.vm)?;
        if vm.member >= self.scripts.entries().len()
            || vm.returns.iter().any(|&(member, pc)| {
                member >= self.scripts.entries().len() || !pc.is_multiple_of(4)
            })
        {
            return Err(invalid());
        }
        let scene =
            crate::bip::SceneBuffer::new(crate::bip::decompress(&self.scripts.read(vm.member)?)?)?;
        if vm.pc >= scene.view().commands().len() || !vm.pc.is_multiple_of(4) {
            return Err(invalid());
        }
        Ok(Staged { scene, record })
    }
    fn stage_from_save(&mut self, record: Record, cached: Option<Staged>) -> io::Result<Staged> {
        if let Some(stage) = cached.filter(|stage| stage.record.0 == record.0) {
            return Ok(stage);
        }
        self.unpack_record(record)
    }
    pub(super) fn import_resume(&mut self, record: Option<Record>) -> io::Result<()> {
        self.quick.resume = match record {
            Some(r) => Some(self.stage_from_save(r, self.quick.saved_resume.clone())?),
            None => None,
        };
        Ok(())
    }
    pub(super) fn restore_history(
        &mut self,
        record: Record,
        trace: super::trace::Trace,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<()> {
        let stage = self.unpack_record(record)?;
        self.restore_stage(stage, trace, None, cancel)
    }
    pub(super) fn load_normal(
        &mut self,
        bank: &crate::bip::save::Bank,
        id: usize,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<()> {
        let record = Record(*bank.record(id)?.ok_or_else(invalid)?);
        let stage = self.stage_from_save(record, self.quick.saved_slots.get(&id).cloned())?;
        self.restore_stage(stage, self.trace.clone(), Some(bank), cancel)?;
        self.story_entry("▼ロード", None);
        Ok(())
    }
    pub(super) fn recall(
        &mut self,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<()> {
        let Some(index) = self.quick.selected else {
            return Ok(());
        };
        self.restore_slot(Some(index), cancel)
    }
    pub(super) fn suspend_to_title(&mut self) {
        if self.vm.registers.read(0x6003) == 0
            && let Some(mut stage) = self.quick.staged.clone()
        {
            stage.record.stamp(self.play_time.story());
            self.quick.resume = Some(stage);
        }
    }
    pub(super) fn can_resume(&self) -> bool {
        self.quick.resume.is_some()
    }
    pub(super) fn restore_slot(
        &mut self,
        index: Option<usize>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<()> {
        let stage = if let Some(index) = index {
            let entry = self.quick.records.get(index).ok_or_else(invalid)?;
            let record = entry.record.clone();
            match entry.live.clone() {
                Some(scene) => Staged { scene, record },
                None => self.unpack_record(record)?,
            }
        } else {
            self.quick.resume.clone().ok_or_else(invalid)?
        };
        self.restore_stage(stage, self.trace.clone(), None, cancel)?;
        self.story_entry(
            if index.is_some() {
                "▼クイックロード"
            } else {
                "▼ラストゲーム"
            },
            index,
        );
        Ok(())
    }
    pub(super) fn begin_story(&mut self, label: &str) {
        self.locks = Default::default();
        self.timing = Default::default();
        self.quick.manual_line = None;
        self.quick.staged = None;
        self.quick.selected = None;
        self.story_entry(label, None);
    }
    pub(super) fn story_entry(&mut self, label: &str, quick_index: Option<usize>) {
        let starting = self.title.is_some();
        if starting {
            self.timing.start_mode(self.settings.game_start);
            if self.settings.log_init == 1 {
                self.trace = Default::default();
            }
        }
        // 1BE8 and 1DC4 compact in original order, retaining protected rows.
        let cutoff = match self.settings.quick_init {
            1 if starting => Some(0),
            2 if quick_index.is_some() => Some(0),
            3 => quick_index,
            _ => None,
        };
        if let Some(first) = cutoff {
            self.compact_quick(first);
        }
        self.trace.marker(label);
    }
    fn record_layers(
        &mut self,
        record: &Record,
        shortcut: bool,
    ) -> io::Result<BTreeMap<u8, Layer>> {
        let mut layers = BTreeMap::new();
        for i in 0..4u8 {
            let at = 0x19c + usize::from(i) * 20;
            let asset = record.read(at);
            if asset == u16::MAX {
                continue;
            }
            let (image, planes) = super::GraphicsState::fetch(&mut self.graphics, asset)?;
            let image = Arc::new(image);
            let saved_transform =
                std::array::from_fn(|n| i32::from(record.read(at + 6 + n * 2) as i16));
            let mut layer = Layer {
                planes,
                animation: Default::default(),
                motion: Default::default(),
                effects: Default::default(),
                effect_alpha: 128,
                tint: [128; 4],
                view: Default::default(),
                x: i32::from(record.read(at + 2) as i16),
                y: i32::from(record.read(at + 4) as i16),
                asset,
                palette: record.read(at + 14) as u8,
                // E17 21F64 / N7 21810 restore through the same
                // unsigned priority setter as opcode 2E.
                priority: record.read(at + 16).min(254),
                layer_tag: 0,
                resume_tail: [record.0[at + 18], record.0[at + 19]],
                transform: {
                    let mut t = super::motion::Transform::new(image.w, image.h);
                    if !shortcut || i == 0 {
                        t.restore(saved_transform, asset >> 12 == 3);
                    }
                    t
                },
                gray: Default::default(),
                original: image.clone(),
                image,
            };
            if shortcut && i != 0 {
                layer.x -= layer.image.w as i32 / 2;
            }
            if let Some(&[r, g, b, a, _]) = self.directory.colors.get(layer.palette as usize) {
                layer.modulate([r, g, b, a])
            }
            layers.insert(i, layer);
        }
        Ok(layers)
    }

    // 4C1FC stages the preview member from D8. 4F35C reads DC
    // without executing the saved scene or touching its return stack.
    pub(super) fn preview_lines(
        &mut self,
        record: &Record,
        id: usize,
        quick: bool,
    ) -> io::Result<Vec<String>> {
        let member = record.word(0xd8);
        let pc = record.word(0xdc);
        if !pc.is_multiple_of(4) || member >= self.scripts.entries().len() {
            return Err(invalid());
        }
        let live = if record.word(0xd0) != member {
            None
        } else if quick {
            self.quick
                .records
                .get(id)
                .filter(|entry| entry.record.0 == record.0)
                .and_then(|entry| entry.live.clone())
        } else {
            self.quick
                .saved_slots
                .get(&id)
                .filter(|entry| entry.record.0 == record.0)
                .map(|entry| entry.scene.clone())
        };
        let data = match live {
            Some(scene) => scene,
            None => {
                crate::bip::SceneBuffer::new(crate::bip::decompress(&self.scripts.read(member)?)?)?
            }
        };
        let scene = data.view();
        let cmd = scene.commands().get(pc..).ok_or_else(invalid)?;
        let text = |offset: usize| {
            let bytes = scene.string(offset)?;
            if bytes.len() > 4096 {
                return Err(invalid());
            }
            Ok(bytes)
        };
        match cmd.first() {
            Some(0x1f | 0x61) => Ok(super::super::message::labels(text(crate::word(
                cmd.get(4..8).ok_or_else(invalid)?,
            ))?)),
            Some(0x25 | 0x62 | 0x73) => {
                let registers = record.machine(&self.vm)?.registers;
                let mut lines = Vec::new();
                for row in crate::scene::choice_rows(scene.commands(), cmd)? {
                    if registers.read(u16::from_le_bytes([row[8], row[9]])) != 0 {
                        let label = super::selection::decode(text(crate::word(row))?);
                        lines.push(format!("［{label}］"));
                    }
                }
                Ok(lines)
            }
            _ => Ok(vec!["Ｎｏ　Ｍｅｓｓａｇｅ".into()]),
        }
    }
    pub(super) fn preview_image(
        &mut self,
        record: &Record,
        shortcut: bool,
    ) -> io::Result<super::Image> {
        if !shortcut && record.read(0x24e) & 0x80 != 0 {
            let [r, g, b] = super::fade::Fade::rgb444(record.read(0x24c));
            return Ok(super::Image {
                w: 120,
                h: 68,
                rgba: [r, g, b, 255].repeat(120 * 68),
            });
        }
        let layers = self.record_layers(record, shortcut)?;
        let mut full = [0, 0, 0, 255].repeat(480 * 272);
        let memory = !shortcut
            && record.0[0x1ec..0x24c]
                .chunks_exact(32)
                .any(|row| row[0] == 11);
        Layer::compose(&layers, &mut full, (0, 0), memory);
        let mut rgba = Vec::with_capacity(120 * 68 * 4);
        for row in full.as_chunks::<1920>().0.iter().skip(2).step_by(4) {
            for pixel in row.as_chunks::<4>().0.iter().skip(2).step_by(4) {
                rgba.extend_from_slice(pixel);
            }
        }
        if !shortcut {
            self.tracks.preview(&record.0[0x1ec..0x24c], &mut rgba);
        }
        Ok(super::Image {
            rgba,
            w: 120,
            h: 68,
        })
    }
    fn restore_stage(
        &mut self,
        stage: Staged,
        trace: super::trace::Trace,
        system: Option<&crate::bip::save::Bank>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<()> {
        let record = &stage.record;
        let mut vm = record.machine(&self.vm)?;
        let data = stage.scene.clone();
        let scene = data.view();
        if vm.pc >= scene.commands().len() || !vm.pc.is_multiple_of(4) {
            return Err(invalid());
        }
        let layers = self.record_layers(record, false)?;
        let music = record.0[0xe6];
        let pcm = self.decode_bgm((music != u8::MAX).then_some(music), cancel)?;
        if let Some(bank) = system {
            self.import_resume(bank.resume().copied().map(Record))?;
            self.snapshot_globals();
            self.merge_system(bank, &mut vm.registers)?;
        }
        self.vm = vm;
        self.scene = data;
        self.layers = layers;
        self.quick.manual_line = None;
        self.quick.staged = Some(stage.clone());
        // 945C..9468 preserve the full bytes. Do not carry transient
        // menu/save/skip locks across a restore.
        self.locks = super::StoryLocks {
            background: record.read(0xe2),
            eyes: record.0[0xe4],
            breath: record.0[0xe5],
            ..Default::default()
        };
        self.chapter = record.read(0xe0) as usize;
        self.chapter_seen = self.progress.contains(&(23, self.chapter as u16));
        self.play_time.restore_story(record.word(0xf0) as u32);
        self.credits = Default::default();
        self.notices = Default::default();
        self.notices.saved_title = record.title().to_vec();
        self.trace = trace;
        self.trace.close();
        self.vibration = Default::default();
        self.message = Default::default();
        self.message.select_window(record.0[0xe8]);
        self.message.set_mode(record.0[0x180]);
        self.message.kind = record.read(0x182);
        self.message.origin = [
            record.read(0x184) as i16 as i32,
            record.read(0x186) as i16 as i32,
        ];
        self.message.color = record.0[0x181];
        self.sounds = Default::default();
        for (i, sound) in self.sounds.iter_mut().enumerate() {
            let offset = 0x188 + i * 4;
            let id = record.read(offset);
            sound.asset = (id != u16::MAX).then_some(usize::from(id & 4095));
            sound.target = record.read(offset + 2) & 0xff;
        }
        self.tracks
            .restore(&record.0[0x1ec..0x24c], &self.vm.registers);
        self.fade.restore(record.read(0x24c), record.read(0x24e));
        self.audio.stop_all();
        self.attenuation = [0; 5];
        self.duck_latched = false;
        self.restore_music(music, record.0[0xe7], pcm);
        // 2278C reloads only nonzero classes from the five saved queues.
        for slot in 0..self.sounds.len() {
            if let Some(id) = self.sounds[slot].asset
                && self.directory.persistent_sound(id)
            {
                self.unlock_sound(id);
                self.start_sound(slot, cancel);
            }
        }
        self.loaded_asset = None;
        self.graphics_state = Default::default();
        self.pending_effects = Default::default();
        self.clear_color = [0; 3];
        self.pending_asset = None;
        self.wait_channel = None;
        self.tasks = Default::default();
        self.timing = Default::default();
        self.disc_step = None;
        self.wait_display = 0;
        self.wait_motion = None;
        self.clock = None;
        self.caption = None;
        self.event_notice = None;
        self.selection = Default::default();
        self.results.clear();
        self.options.clear();
        self.choice = 0;
        self.waiting = 0;
        self.quick.selected = None;
        Ok(())
    }
}
