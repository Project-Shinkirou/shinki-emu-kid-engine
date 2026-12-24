//! Ordinary PSP slots live in an unwrapped game-data image in Manager storage.
//! The original game and Memory Stick directories are never opened for writing.
use super::{Command, Player, quick::Record};
use crate::{
    bip::save::{Bank, COUNT, SIZE},
    invalid,
};
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
    sync::atomic::AtomicBool,
};

const ROW_TOP: usize = 24;
const ROW_STEP: usize = 19;
const PAGE: usize = VISIBLE;
const VISIBLE: usize = 11;
pub(super) struct SlotArt {
    headings: [super::Image; 3],
    guide: super::Image,
    lock: super::Image,
    blank: super::Image,
}
impl SlotArt {
    pub(super) fn load(bundle: &[u8]) -> Option<Self> {
        let get = |i| super::screens::picture(bundle, i).ok();
        Some(Self {
            headings: [get(9)?, get(7)?, get(8)?],
            guide: get(5)?,
            lock: get(4)?,
            blank: get(1)?,
        })
    }
}

#[derive(Default)]
pub(super) struct Slots {
    bank: Option<Bank>,
    exists: bool,
    cursor: super::screens::ListCursor,
    order: Vec<usize>,
    column: u8,
    sort: u8,
    sorted_column: u8,
    focus: super::focus::Focus,
    labels: std::collections::BTreeMap<usize, super::panel::TextRun>,
    mode: Option<Mode>,
    confirm: Option<(Prompt, bool)>,
    transition: Transition,
    error: bool,
    preview: Option<Preview>,
    panels: Panels,
}
#[derive(Clone, Copy, PartialEq)]
enum Prompt {
    UseSlot,
    ClearUnprotected,
}
#[derive(Default, Clone, Copy)]
enum Transition {
    #[default]
    Ready,
    Saved,
    Enter(u8),
    Cancel(u8),
    Load(u8),
}
#[derive(Default)]
struct Panels {
    list: super::screens::PageSlide,
    detail: super::screens::PageSlide,
    wide: bool,
    expanded: bool,
    detail_front: bool,
}
impl Panels {
    // 4CCBC / 4CBE0 bring a covered panel forward before collapsing it.
    fn toggle(&mut self, detail: bool) {
        if detail {
            self.expanded = !self.expanded || !self.detail_front;
            self.detail_front = self.expanded;
        } else {
            self.wide = !self.wide || self.detail_front;
            self.detail_front = !self.wide;
        }
    }
    fn tick(&mut self) {
        self.list.toward(if self.wide { 220 } else { 0 });
        self.detail.toward(if self.expanded { 260 } else { 0 });
    }
}
struct Preview {
    id: usize,
    image: Option<super::Image>,
    opacity: u8,
    fields: Vec<super::panel::TextRun>,
    excerpt: Vec<super::panel::TextRun>,
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Save,
    Load,
    Quick,
}

pub(super) fn confirm(yes: &mut bool, cmd: Option<Command>) -> Option<bool> {
    match cmd {
        Some(Command::Move(d) | Command::Page(d) | Command::Horizontal(d)) if d != 0 => {
            *yes = !*yes
        }
        Some(Command::Cancel) => return Some(false),
        Some(Command::Advance | Command::Start) => return Some(*yes),
        Some(Command::Click(x @ 144..=335, 144..=173)) => return Some(x < 240),
        _ => {}
    }
    None
}

fn read_bank(path: &Path) -> io::Result<Option<Bank>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut bytes = Vec::with_capacity(SIZE);
    file.take(SIZE as u64 + 1).read_to_end(&mut bytes)?;
    Bank::parse(bytes).map(Some)
}

impl Player {
    // Older core builds stored these offsets only in the POS1 companion.
    // Retain the mirror for old readers and import it on a zeroed bank.
    fn read_positions(path: &Path) -> [i32; 2] {
        let mut bytes = [0; 6];
        let Ok(mut file) = fs::File::open(path.with_file_name("kid-placement-v1.bin")) else {
            return [0; 2];
        };
        if file.metadata().map(|m| m.len()).ok() != Some(6)
            || file.read_exact(&mut bytes).is_err()
            || &bytes[..4] != b"POS1"
            || bytes[4] > 88
            || bytes[5] > 200
        {
            return [0; 2];
        }
        [i32::from(bytes[4]) - 16, i32::from(bytes[5])]
    }
    fn store_positions(&self, path: &Path) -> io::Result<()> {
        if Self::read_positions(path) == self.positions {
            return Ok(());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(path.parent().ok_or_else(invalid)?)?;
        tmp.write_all(b"POS1")?;
        tmp.write_all(&[(self.positions[0] + 16) as u8, self.positions[1] as u8])?;
        tmp.as_file().sync_all()?;
        tmp.persist(path.with_file_name("kid-placement-v1.bin"))
            .map_err(|e| e.error)?;
        Ok(())
    }
    pub(super) fn attach_slots(&mut self) -> io::Result<()> {
        let path = self
            .progress_path
            .as_ref()
            .ok_or_else(invalid)?
            .with_file_name("game.bin");
        let bank = read_bank(&path)?;
        if let Some(bank) = bank {
            self.apply_system_bank(bank, false)?;
        } else {
            self.slots.bank = Some(Bank::default());
        }
        Ok(())
    }
    // 41430 with FFFF skips copying a scenario slot into the active machine.
    // The resume record remains separate from the current instruction cursor.
    fn apply_system_bank(&mut self, bank: Bank, explicit: bool) -> io::Result<()> {
        if let Err(e) = self.import_resume(bank.resume().copied().map(Record)) {
            if explicit {
                return Err(e);
            }
            eprintln!("KID resume record unavailable: {}", e.kind());
        }
        let mut registers = self.vm.registers.clone();
        self.merge_system(&bank, &mut registers)?;
        self.vm.registers = registers;
        self.slots.exists = true;
        self.slots.bank = Some(bank);
        if explicit {
            self.refresh_mix();
        }
        Ok(())
    }
    // 41430 calls 40ADC for both FFFF and ordinary loads. The supplied
    // registers may already contain the destination scene's local variables.
    pub(super) fn merge_system(
        &mut self,
        bank: &Bank,
        registers: &mut crate::scene::Registers,
    ) -> io::Result<()> {
        self.read_quick_bank(bank);
        self.encountered_voices |= bank.encountered_voices();
        self.native_options = bank.native_options();
        self.settings = bank.settings();
        self.positions = bank.positions();
        if self.positions == [0; 2]
            && let Some(path) = &self.progress_path
        {
            self.positions = Self::read_positions(path);
        }
        self.audio.set_mono(self.settings.mono);
        self.play_time.restore_total(bank.total_frames());
        self.checks.copy_from_slice(bank.choice_checks());
        bank.import_marks(&self.directory.read_map, &mut self.read, &mut self.progress);
        self.quick.system_words = bank.words();
        for (i, v) in self.quick.system_words.iter().enumerate() {
            registers.write(0x4000 + i as u16, *v)?;
        }
        for (i, v) in bank.flags().into_iter().enumerate() {
            self.quick.system_flags[i] |= v;
            for j in 0..64 {
                if self.quick.system_flags[i] & (1 << j) != 0 {
                    registers.write(0x8000 + (64 * i + j) as u16, 1)?
                }
            }
        }
        Ok(())
    }
    pub(super) fn reload_system(&mut self) -> io::Result<()> {
        let path = self
            .progress_path
            .as_ref()
            .ok_or_else(invalid)?
            .with_file_name("game.bin");
        let bank = read_bank(&path)?.ok_or(io::ErrorKind::NotFound)?;
        self.apply_system_bank(bank, true)?;
        Ok(())
    }
    pub(super) fn write_system(&mut self, slot: Option<usize>) -> io::Result<()> {
        self.snapshot_globals();
        // Finish both serializations before publishing either file. The
        // validated native bank owns the words if the second rename fails.
        let auxiliary = self.prepare_progress()?;
        self.persist_slots(slot)?;
        let path = self.progress_path.as_ref().ok_or_else(invalid)?;
        if let Err(e) = auxiliary.persist(path) {
            self.missing.record("BIP auxiliary progress", 0x49, None);
            eprintln!(
                "KID game.bin committed, auxiliary progress unavailable: {}",
                e.error.kind()
            );
        }
        Ok(())
    }
    pub(super) fn persist_slots(&mut self, slot: Option<usize>) -> io::Result<()> {
        let path = self
            .progress_path
            .as_ref()
            .ok_or_else(invalid)?
            .with_file_name("game.bin");
        let old = self.slots.bank.as_ref().ok_or_else(invalid)?;
        let mut bank = old.clone();
        self.write_quick_bank(&mut bank)?;
        // merge_system already imports the bank. A confirmed option reset
        // may have cleared the encounter mask since then.
        bank.set_encountered_voices(self.encountered_voices);
        bank.set_native_options(self.native_options);
        bank.set_settings(self.settings);
        bank.set_positions(self.positions);
        bank.set_total_frames(self.play_time.total());
        if let Some(id) = slot {
            bank.write(id, &self.normal_record()?.0)?;
        }
        bank.set_choice_checks(&self.checks);
        bank.merge_marks(&self.directory.read_map, &self.read, &self.progress);
        bank.merge(
            &self.quick.system_words,
            &self.quick.system_flags,
            self.resume_record(),
        );
        let dir = path.parent().ok_or_else(invalid)?;
        fs::create_dir_all(dir)?;
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(bank.bytes())?;
        temp.as_file().sync_all()?;
        if self.slots.exists {
            let current = read_bank(&path)?.ok_or_else(invalid)?;
            if current.bytes() != old.bytes() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            temp.persist(&path).map_err(|e| e.error)?;
        } else {
            temp.persist_noclobber(&path).map_err(|e| e.error)?;
        }
        self.remember_scenes(slot, &bank);
        self.slots.exists = true;
        self.slots.bank = Some(bank);
        self.store_positions(&path)
    }
    #[cfg(debug_assertions)]
    pub(super) fn slot_trace(&self) -> String {
        let mode = match self.slots.mode {
            None => return "off".into(),
            Some(Mode::Save) => "save",
            Some(Mode::Load) => "load",
            Some(Mode::Quick) => "quick",
        };
        let state = match self.slots.transition {
            Transition::Saved => "saved",
            _ if self.slots.error => "error",
            _ if self.slots.confirm.is_some() => "confirm",
            Transition::Ready => "ready",
            _ => "moving",
        };
        if mode == "quick" && self.quick_locked(self.slot_id()) {
            return format!("quick-{}-{state}-locked", self.slot_id());
        }
        format!("{mode}-{}-{state}", self.slot_id())
    }

    fn slot_id(&self) -> usize {
        self.slots.order[self.slots.cursor.index]
    }
    // 4AFE0 sorts display entries only. A record's physical number
    // stays attached to its preview, lock, and final read/write.
    fn reorder_slots(&mut self) {
        let mut used = Vec::new();
        let mut empty = Vec::new();
        self.slots.sorted_column = self.slots.column;
        for id in 0..COUNT {
            if self.slots.sort == 0 {
                used.push((id, 0));
            } else if let Ok(Some(record)) = self.slot_record(id) {
                let key = match self.slots.column {
                    2 => {
                        // 4B154 uses a fixed 31-day month and a wrapping word.
                        let d = &record.0;
                        let year = u32::from(u16::from_le_bytes([d[0xee], d[0xef]]));
                        year.wrapping_mul(32140800)
                            .wrapping_add(u32::from(d[0xed]) * 2678400)
                            .wrapping_add(u32::from(d[0xec]) * 86400)
                            .wrapping_add(
                                u32::from(d[0xeb]) * 3600
                                    + u32::from(d[0xea]) * 60
                                    + u32::from(d[0xe9]),
                            )
                    }
                    3 => crate::word(&record.0[0xf0..]) as u32,
                    _ => record.chapter() as u32,
                };
                used.push((id, key));
            } else {
                empty.push(id);
            }
        }
        if self.slots.sort >= 3 {
            used.sort_by_key(|&(_, key)| key);
        }
        if matches!(self.slots.sort, 2 | 4) {
            used.reverse();
        }
        self.slots.order = used.into_iter().map(|(id, _)| id).chain(empty).collect();
    }
    pub(crate) fn slots_animating(&self) -> bool {
        !self.slots.error
    }
    pub(crate) fn slots_open(&self) -> bool {
        self.slots.mode.is_some()
    }
    pub(super) fn open_slots(&mut self, save: bool, quick: bool) {
        self.slots.preview = None;
        self.slots.panels = Default::default();
        self.slots.mode = Some(if quick {
            Mode::Quick
        } else if save {
            Mode::Save
        } else {
            Mode::Load
        });
        self.slots.error = !quick && self.slots.bank.is_none();
        self.slots.transition = if self.slots.error {
            Transition::Ready
        } else {
            Transition::Enter(0)
        };
        let initial = if quick {
            self.quick_count().saturating_sub(1)
        } else {
            self.slots.bank.as_ref().and_then(Bank::latest).unwrap_or(0)
        };
        self.slots.cursor = super::screens::ListCursor {
            index: initial,
            first: initial.min(COUNT - VISIBLE),
        };
        self.slots.labels.clear();
        self.slots.sort = 0;
        self.slots.column = 1;
        self.slots.focus = Default::default();
        self.reorder_slots();
        self.slots.confirm = None;
    }
    fn slot_record(&self, id: usize) -> io::Result<Option<Record>> {
        if self.slots.mode == Some(Mode::Quick) {
            return Ok(self.quick_record(id));
        }
        Ok(self
            .slots
            .bank
            .as_ref()
            .ok_or_else(invalid)?
            .record(id)?
            .copied()
            .map(Record))
    }
    fn commit_slot(&mut self, mode: Mode, cancel: Option<&AtomicBool>) -> io::Result<()> {
        let id = self.slot_id();
        match mode {
            Mode::Save => {
                self.write_system(Some(id))?;
                // 43488..434D4 refresh the preview and current row without sorting.
                self.slots.labels.remove(&id);
                self.slots.preview = None;
                self.slots.transition = Transition::Saved;
                if let Some(cancel) = cancel {
                    self.system_feedback(12, cancel);
                }
                return Ok(());
            }
            Mode::Load => {
                let bank = self.slots.bank.as_ref().ok_or_else(invalid)?.clone();
                self.load_normal(&bank, id, cancel)?;
            }
            Mode::Quick => self.restore_slot(Some(id), cancel)?,
        }
        self.title = None;
        self.panel = Default::default();
        self.slots.mode = None;
        Ok(())
    }
    fn prepare_preview(&mut self, id: usize, quick: bool) -> io::Result<()> {
        if self
            .slots
            .preview
            .as_ref()
            .is_some_and(|preview| preview.id == id)
        {
            return Ok(());
        }
        self.slots.preview = None;
        let mut preview = Preview {
            id,
            image: None,
            opacity: 0,
            fields: Vec::new(),
            excerpt: Vec::new(),
        };
        if let Ok(Some(record)) = self.slot_record(id) {
            preview.image = self.preview_image(&record, false).ok();
            preview.opacity = u8::from(preview.image.is_some());
            let secs = crate::word(&record.0[0xf0..]) / 60;
            let chapter = self
                .directory
                .results
                .chapters
                .get(record.chapter())
                .map_or(String::new(), |c| c.label.clone());
            let fields = [
                format!("No. {:03}", id + 1),
                chapter,
                self.record_title(&record),
                record.date_label(),
                format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60),
            ];
            for text in fields {
                preview
                    .fields
                    .push(super::panel::TextRun::new(&mut self.font, &text, 0xc00)?);
            }
            if let Ok(lines) = self.preview_lines(&record, id, quick) {
                for text in lines.into_iter().take(7) {
                    let mut run = super::panel::TextRun::new(&mut self.font, &text, 0xe00)?;
                    run.fit(280);
                    preview.excerpt.push(run);
                }
            }
        }
        self.slots.preview = Some(preview);
        Ok(())
    }
    fn paint_preview(&mut self, pixels: &mut [u8]) {
        let shift = self.slots.panels.detail.position();
        self.scroll_art.window(
            pixels,
            [280 - shift, 22, 180 + shift, 170],
            32,
            self.settings.window_alpha,
        );
        let Some(preview) = &mut self.slots.preview else {
            return;
        };
        for (i, line) in preview.fields.iter().enumerate() {
            line.draw_clipped(
                pixels,
                (288 - shift, 12 + i as i32 * 18),
                [255, 255, 48, 255],
                448,
            );
        }
        if shift == 260 {
            for (i, line) in preview.excerpt.iter().enumerate() {
                line.draw(pixels, (35, 130 + i as i32 * 16), [255, 255, 48, 255]);
            }
        }
        // Bucket zero backing plate, below the clipped image and blank.
        for row in pixels.chunks_exact_mut(480 * 4).skip(128).take(74) {
            super::fade::Fade::solid(&mut row[311 * 4..437 * 4], [0; 3], 72);
        }
        if let Some(image) = &preview.image {
            image.draw(pixels, 480, 314, 131);
        }
        if let Some(art) = &self.scroll_art.slots {
            let blank = &art.blank;
            blank.region(
                pixels,
                480,
                (314, 131),
                [0, 0, blank.w, blank.h],
                (128 - preview.opacity).saturating_mul(2),
            );
        }
        if preview.opacity != 0 {
            preview.opacity = preview.opacity.saturating_add(10).min(128);
        }
    }
    pub(super) fn slots_frame(
        &mut self,
        cmd: Option<Command>,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<Option<Vec<u8>>> {
        let mode = self.slots.mode.ok_or_else(invalid)?;
        let mut commit = false;
        // Report the resolved action so rejected reads and lock toggles
        // never also play a generic confirmation sound.
        let mut cue = match cmd {
            Some(Command::Move(n) | Command::Page(n) | Command::Horizontal(n)) if n != 0 => Some(4),
            Some(Command::Cancel) => Some(2),
            Some(Command::Hide | Command::ToggleSkip | Command::Advance | Command::Start) => {
                Some(5)
            }
            _ => None,
        };
        // 4226C, 42C14 and 431E8 all use mode 2 before accepting input.
        if matches!(self.slots.transition, Transition::Cancel(128)) {
            self.slots.mode = None;
            return Ok(None);
        } else if matches!(self.slots.transition, Transition::Load(128)) {
            self.slots.transition = Transition::Ready;
            commit = true;
            cue = None;
        } else if matches!(self.slots.transition, Transition::Saved) {
            // State 21h (437B8) consumes the acknowledgement before returning to 19h.
            let pressed = !matches!(
                cmd,
                None | Some(
                    Command::Move(0)
                        | Command::Page(0)
                        | Command::Horizontal(0)
                        | Command::Hold(false)
                )
            );
            cue = pressed.then_some(5);
            if pressed {
                self.slots.transition = Transition::Ready;
            }
        } else if !matches!(self.slots.transition, Transition::Ready) {
            cue = None;
        } else if self.slots.error {
            if matches!(
                cmd,
                Some(Command::Advance | Command::Cancel | Command::Click(..))
            ) {
                self.slots.error = false;
                if self.slots.bank.is_none() && mode != Mode::Quick {
                    self.slots.mode = None;
                    return Ok(None);
                }
            }
        } else if let Some((prompt, yes)) = self.slots.confirm.as_mut() {
            // F4 toggles protection in this list. It must never accept a prompt.
            let input = cmd.filter(|c| !matches!(c, Command::Start));
            if input.is_none() {
                cue = None;
            }
            if let Some(decision) = confirm(yes, input) {
                cue = Some(if decision { 5 } else { 2 });
                if decision && *prompt == Prompt::ClearUnprotected {
                    if self.clear_unprotected().is_ok() {
                        self.slots.cursor = Default::default();
                        self.slots.preview = None;
                        self.slots.labels.clear();
                        self.slots.sort = 0;
                        self.reorder_slots();
                    } else {
                        self.slots.error = true;
                        cue = Some(11);
                    }
                } else if decision && mode != Mode::Save {
                    self.slots.transition = Transition::Load(0);
                } else {
                    commit = decision;
                }
                self.slots.confirm = None;
            }
        } else {
            let mut select = false;
            match cmd {
                Some(Command::Move(d)) => self.slots.cursor.navigate(COUNT, VISIBLE, d, 0),
                Some(Command::Page(d)) => self.slots.cursor.navigate(COUNT, VISIBLE, d, PAGE),
                Some(Command::Icon(side)) if side != 0 => {
                    self.slots.panels.toggle(side > 0);
                }
                Some(Command::ToggleSkip) => {
                    self.slots.column = (self.slots.column + 1) % 4;
                    self.slots.labels.clear();
                }
                Some(Command::Hide) => {
                    self.slots.sort = (self.slots.sort + 1) % 5;
                    self.reorder_slots();
                }
                // SELECT opens state 4, separate from the state 3 load prompt.
                Some(Command::Auto) if mode == Mode::Quick => {
                    self.slots.confirm = Some((Prompt::ClearUnprotected, false));
                    cue = Some(5);
                }
                Some(Command::Cancel) => self.slots.transition = Transition::Cancel(0),
                Some(Command::Start | Command::Click(308..450, 248..272))
                    if mode == Mode::Quick
                        && (matches!(cmd, Some(Command::Start))
                            || self.scroll_art.slots.is_none()) =>
                {
                    cue = Some(match self.toggle_quick_lock(self.slot_id()) {
                        Ok(true) => 1,
                        Ok(false) => 11,
                        Err(_) => {
                            self.slots.error = true;
                            11
                        }
                    });
                }
                Some(Command::Start) => cue = None,
                Some(Command::Advance) => select = true,
                Some(Command::Click(x, y))
                    if (12..232 + self.slots.panels.list.position()).contains(&x)
                        && (!self.slots.panels.detail_front
                            || x < 264 - self.slots.panels.detail.position())
                        && (ROW_TOP as i32..(ROW_TOP + ROW_STEP * VISIBLE) as i32).contains(&y) =>
                {
                    self.slots.cursor.index =
                        self.slots.cursor.first + (y as usize - ROW_TOP) / ROW_STEP;
                    select = true
                }
                _ => {}
            }
            if select {
                match self.slot_record(self.slot_id()) {
                    Ok(None) => {
                        commit = mode == Mode::Save;
                        cue = Some(if commit { 5 } else { 11 });
                    }
                    Ok(Some(_)) => {
                        self.slots.confirm = Some((Prompt::UseSlot, false));
                        cue = Some(5);
                    }
                    Err(_) => {
                        // 42844 rejects both empty and damaged entries without leaving the list.
                        self.slots.error = mode == Mode::Save;
                        cue = Some(11);
                    }
                }
            }
        }
        if let (Some(cancel), Some(cue)) = (cancel, cue) {
            self.system_feedback(cue, cancel);
        }
        if commit {
            match self.commit_slot(mode, cancel) {
                Ok(()) if mode == Mode::Save => {}
                Ok(()) => return Ok(None),
                Err(e) => {
                    eprintln!("KID slot {}: {e}", self.slot_id());
                    self.slots.error = true
                }
            }
        }
        let mut pixels = [10, 21, 41, 255].repeat(480 * 272);
        self.scroll_art.tick(self.display_frame);
        self.scroll_art.backdrop(&mut pixels);
        let label = match mode {
            Mode::Save => "セーブ",
            Mode::Load => "ロード",
            Mode::Quick => "クイックロード",
        };
        let start = self.slots.cursor.first;
        let column_name = |id: u8| ["章", "タイトル", "日時", "プレイ時間"][usize::from(id)];
        let sort = match self.slots.sort {
            1 => "使用順".to_string(),
            2 => "使用逆順".to_string(),
            3 | 4 => format!(
                "{}{}",
                column_name(self.slots.sorted_column),
                if self.slots.sort == 3 { "↑" } else { "↓" }
            ),
            _ => "番号順".to_string(),
        };
        let heading = format!("{}  {}  {}", label, column_name(self.slots.column), sort);
        let mut line = |pixels: &mut [u8], text: &str, x: i32, y: i32| {
            super::super::paint_lines(pixels, 480, &mut self.font, text, [x, y, 22, 32, 14])
        };
        line(&mut pixels, &heading, 18, 19)?;
        if self.slots.error {
            line(&mut pixels, "データにアクセスできません。", 112, 136)?;
        } else {
            let cursor = self.slot_id();
            self.prepare_preview(cursor, mode == Mode::Quick)?;
            self.slots.panels.tick();
            let wide = self.slots.panels.list.position();
            if !self.slots.panels.detail_front {
                self.paint_preview(&mut pixels);
            }
            // 4D898 and 4DB8C share the visible cursor and list origin.
            self.scroll_art.window(
                &mut pixels,
                [22, 20, 222 + wide, 208],
                32,
                self.settings.window_alpha,
            );
            self.scroll_art
                .draw(&mut pixels, [240 + wide, 36, 182], start, COUNT, VISIBLE);
            let art = self.scroll_art.slots.as_ref();
            let guide = if let Some(art) = art {
                let index = match mode {
                    Mode::Save => 0,
                    Mode::Load => 1,
                    Mode::Quick => 2,
                };
                art.headings[index].draw(&mut pixels, 480, 296, 204);
                let actions: &[(usize, usize)] = if mode == Mode::Quick {
                    &[(0, 6), (1, 7), (6, 2), (7, 8), (5, 1), (4, 9)]
                } else {
                    &[(6, 2), (7, 8), (5, 1), (4, 9)]
                };
                self.scroll_art
                    .guide(&mut pixels, &art.guide, actions, self.settings.window_alpha)
            } else {
                false
            };
            if !guide {
                super::super::paint_lines(
                    &mut pixels,
                    480,
                    &mut self.font,
                    "F2 並び替え   F3 表示切替",
                    [16, 264, 22, 32, 14],
                )?;
            }
            if mode == Mode::Quick && art.is_none() {
                super::super::paint_lines(
                    &mut pixels,
                    480,
                    &mut self.font,
                    "F4  保護／解除",
                    [308, 264, 22, 32, 14],
                )?;
            }
            for pos in start..start + VISIBLE {
                let id = self.slots.order[pos];
                let y = ROW_TOP + ROW_STEP * (pos - start);
                if !self.slots.labels.contains_key(&id) {
                    let text = match self.slot_record(id) {
                        Err(_) => "DATA ERROR".into(),
                        Ok(None) => "----".into(),
                        Ok(Some(r)) => match self.slots.column {
                            0 => self
                                .directory
                                .results
                                .chapters
                                .get(r.chapter())
                                .map(|c| c.label.clone())
                                .unwrap_or_default(),
                            1 => self.record_title(&r),
                            2 => r.date_label(),
                            _ => {
                                let secs = crate::word(&r.0[0xf0..]) / 60;
                                format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
                            }
                        },
                    };
                    let mut run = super::panel::TextRun::new(&mut self.font, &text, 0xe00)?;
                    run.fit(396);
                    self.slots.labels.insert(id, run);
                }
                if mode == Mode::Quick && self.quick_locked(id) {
                    if let Some(art) = art {
                        art.lock.draw(&mut pixels, 480, 12, y as i32 + 4);
                    } else {
                        super::super::paint_lines(
                            &mut pixels,
                            480,
                            &mut self.font,
                            "★",
                            [12, y as i32 + 14, 19, 0, 10],
                        )?;
                    }
                }
                super::super::paint_lines(
                    &mut pixels,
                    480,
                    &mut self.font,
                    &format!("{:03}", id + 1),
                    [23, y as i32 + 14, 19, 0, 12],
                )?;
                self.slots.labels[&id].draw_clipped(
                    &mut pixels,
                    (48, y as i32 + 1),
                    [255, 255, 48, 255],
                    224 + wide,
                );
            }
            self.slots.focus.draw(
                &mut pixels,
                [
                    12,
                    (ROW_TOP + (self.slots.cursor.index - start) * ROW_STEP) as i32,
                    220 + wide,
                    18,
                ],
                [0, 255, 255],
                self.display_frame,
            );
            if self.slots.panels.detail_front {
                self.paint_preview(&mut pixels);
            }
        }
        if let Some((prompt, yes)) = self.slots.confirm {
            self.scroll_art
                .window(&mut pixels, [110, 92, 260, 88], 32, 128);
            let message = match (prompt, mode) {
                (Prompt::ClearUnprotected, _) => "未保護の記録を削除しますか？",
                (_, Mode::Save) => "上書きしますか？",
                _ => "ロードしますか？",
            };
            for (label, x, y) in [
                (message, 240 - 7 * message.chars().count() as i32, 121),
                ("はい", 178, 164),
                ("いいえ", 268, 164),
                ("▶", if yes { 154 } else { 244 }, 164),
            ] {
                super::super::paint_lines(
                    &mut pixels,
                    480,
                    &mut self.font,
                    label,
                    [x, y, 22, 32, 14],
                )?;
            }
        }
        use super::fade::Fade;
        self.slots.transition = match self.slots.transition {
            Transition::Ready => Transition::Ready,
            Transition::Saved => {
                self.scroll_art
                    .window(&mut pixels, [110, 108, 260, 56], 32, 128);
                super::super::paint_lines(
                    &mut pixels,
                    480,
                    &mut self.font,
                    "セーブしました。",
                    [184, 142, 22, 32, 14],
                )?;
                Transition::Saved
            }
            Transition::Enter(v) => match Fade::system_step(&mut pixels, v, 2, true) {
                128 => Transition::Ready,
                next => Transition::Enter(next),
            },
            Transition::Load(v) => Transition::Load(Fade::system_step(&mut pixels, v, 3, false)),
            Transition::Cancel(v) => {
                Transition::Cancel(Fade::system_step(&mut pixels, v, 3, false))
            }
        };
        Ok(Some(pixels))
    }
}
