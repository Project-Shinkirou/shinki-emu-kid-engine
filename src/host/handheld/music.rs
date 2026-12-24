//! Music gallery, resource mapping and unlocks shared with normal playback.
use super::{
    Command, Image, Player,
    screens::{self, Screen},
};
use crate::{bip::save::MUSIC_SEEN, invalid, word};
use std::{collections::BTreeSet, io, sync::atomic::AtomicBool};

pub(super) const CHANNEL: usize = usize::MAX - 3;
const ROWS: usize = 6;
const TOP: usize = 134;
const STEP: usize = 18;
const OPTIONS: usize = 9;
const EDIT_TOP: usize = 10;
const EDIT_STEP: usize = 12;
const TRAVEL: i32 = 448;

#[derive(Default)]
pub(super) struct Catalog {
    entries: Vec<Track>,
    by_sound: Vec<u16>,
    title: [u16; 8],
}
struct Track {
    key: u16,
    audio: u16,
    condition: u16,
    frames: u32,
    name: String,
    credit: String,
}
fn half(d: &[u8]) -> u16 {
    u16::from_le_bytes([d[0], d[1]])
}
fn key(id: u16) -> u16 {
    0x4000 | (id & 0xffe)
}

impl Catalog {
    pub(super) fn totals(&self, player: &Player) -> (usize, usize, bool) {
        let mut total = 0;
        let mut unlocked = 0;
        let mut new = false;
        for t in &self.entries {
            if player.vm.registers.read(t.condition) == 0 {
                continue;
            }
            total += 1;
            if player.progress.contains(&(24, t.key)) {
                unlocked += 1;
                new |= !player.progress.contains(&(MUSIC_SEEN, t.key));
            }
        }
        (unlocked, total, new)
    }
    pub(super) fn parse(d: &[u8], header: usize) -> io::Result<Self> {
        let ptr = |pos| d.get(pos..pos + 4).map(word).ok_or_else(invalid);
        let mut result = Self::default();
        let mapping = d.get(ptr(0x74)?..ptr(0x44)?).ok_or_else(invalid)?;
        result.by_sound = mapping.as_chunks::<2>().0.iter().map(|v| half(v)).collect();
        for (i, asset) in result.title.iter_mut().enumerate() {
            let pos = header + 0x14 + i * 4;
            *asset = half(d.get(pos..pos + 2).ok_or_else(invalid)?);
        }
        let names = ptr(0x70)?;
        let text = |at| -> io::Result<String> {
            let start = ptr(at)?;
            if start == 0 {
                return Ok(String::new());
            }
            let bytes = d.get(start..).ok_or_else(invalid)?;
            let size = bytes
                .iter()
                .take(2048)
                .position(|&b| b == 0)
                .ok_or_else(invalid)?;
            Ok(encoding_rs::SHIFT_JIS
                .decode_without_bom_handling(&bytes[..size])
                .0
                .replace('⑳', " "))
        };
        let table = ptr(0x5c)?;
        if table == 0 {
            return Ok(result);
        }
        for i in 0..=128 {
            let at = table + i * 16;
            let id = half(d.get(at..at + 2).ok_or_else(invalid)?);
            if id == 0 {
                return Ok(result);
            }
            let row = d.get(at..at + 16).ok_or_else(invalid)?;
            let base = names + usize::from((id & 4095) >> 1) * 16;
            let name = text(base)?;
            let credits = [text(base + 4)?, text(base + 8)?, text(base + 12)?];
            let credit = credits
                .into_iter()
                .filter(|v| !v.is_empty())
                .collect::<Vec<_>>()
                .join("　");
            result.entries.push(Track {
                key: key(id),
                audio: half(&row[2..]),
                condition: half(&row[4..]),
                frames: word(&row[8..]) as u32,
                name,
                credit,
            });
        }
        Err(invalid())
    }
}

impl Player {
    pub(super) fn unlock_sound(&mut self, index: usize) {
        if self.directory.sound_classes.get(index) == Some(&2)
            && let Some(&id) = self.directory.tracks.by_sound.get(index)
            && id != u16::MAX
        {
            self.unlock_music(id)
        }
    }
    pub(super) fn unlock_music(&mut self, id: u16) {
        if (id & 4095) >= 256 {
            return;
        }
        self.progress.insert((24, key(id)));
        if self.directory.tracks.entries.iter().all(|t| {
            self.vm.registers.read(t.condition) == 0 || self.progress.contains(&(24, t.key))
        }) {
            self.directory.tips.unlock_class(2, &mut self.progress);
        }
    }
    fn play_menu_music(&mut self, id: u16, cancel: &AtomicBool) -> io::Result<()> {
        let index = usize::from(id & 4095);
        let bank = match id >> 12 {
            5 => &mut self.effects,
            4 => self.music.as_mut().ok_or_else(invalid)?,
            _ => return Err(invalid()),
        };
        let pcm = super::super::cri::decode(&bank.read(index)?, cancel)?;
        let db = 20.
            * (f32::from(self.settings.volume[0]) / 128.)
                .max(0.0001)
                .log10();
        self.audio.play(CHANNEL, pcm.volume(kira::Decibels(db)))
    }
    pub(super) fn stop_menu_music(&mut self) {
        self.audio.stop(CHANNEL);
        if let Some(title) = self.title.as_mut() {
            title.music_started = false
        }
    }
    pub(super) fn start_title_music(&mut self, cancel: &AtomicBool) {
        let variant = self.vm.registers.read(0x4001).clamp(0, 7) as usize;
        let asset = self.directory.tracks.title[variant];
        if !matches!(asset >> 12, 4 | 5) {
            return;
        }
        if asset >> 12 == 5 {
            self.unlock_sound(usize::from(asset & 4095))
        } else {
            self.unlock_music(asset)
        }
        if let Err(e) = self.play_menu_music(asset, cancel)
            && !self.audio_error
        {
            self.audio_error = true;
            eprintln!("KID title music: {e}");
        }
    }
    pub(super) fn begin_music(&mut self) -> io::Result<bool> {
        let tracks: Vec<_> = self
            .directory
            .tracks
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, t)| (self.vm.registers.read(t.condition) != 0).then_some(i))
            .collect();
        if tracks.is_empty() {
            return Ok(false);
        }
        let data = screens::bundle(self.movie_root.parent().ok_or_else(invalid)?, b"MUSIC.BIP")?
            .ok_or_else(invalid)?;
        let room = Room {
            order: (0..tracks.len()).collect(),
            playlist: tracks.clone(),
            choices: tracks
                .iter()
                .copied()
                .filter(|&i| Room::available(self, i))
                .collect(),
            editing: false,
            slide: screens::PageSlide::at(TRAVEL),
            choice: Default::default(),
            tracks,
            cursor: Default::default(),
            playing: None,
            shuffle: false,
            repeat: 2,
            background: screens::picture(&data, 0)?,
            guide: screens::picture(&data, 3).ok(),
            heading: screens::picture(&data, 1)?,
            seen: Default::default(),
            error: false,
            initial_volume: self.settings.volume[0],
        };
        self.stop_menu_music();
        self.screen = Some(Screen::Music(Box::new(room)));
        self.pause_timing(true);
        Ok(true)
    }
}

pub(super) struct Room {
    tracks: Vec<usize>,
    playlist: Vec<usize>,
    choices: Vec<usize>,
    editing: bool,
    slide: screens::PageSlide,
    choice: screens::ListCursor,
    // Both order and playing refer to playlist slots, so repeats remain distinct.
    order: Vec<usize>,
    cursor: screens::ListCursor,
    playing: Option<usize>,
    shuffle: bool,
    repeat: u8,
    background: Image,
    heading: Image,
    guide: Option<Image>,
    seen: BTreeSet<u16>,
    error: bool,
    initial_volume: u8,
}
impl Room {
    fn target(&self) -> i32 {
        if self.editing { 0 } else { TRAVEL }
    }
    pub(super) fn animating(&self) -> bool {
        self.playing() || self.slide.position() != self.target()
    }
    #[cfg(debug_assertions)]
    pub(super) fn trace_cursor(&self) -> String {
        format!(
            "music-{}-{}-{}-{}",
            self.cursor.index,
            self.editing,
            self.playlist.len(),
            self.repeat
        )
    }
    #[cfg(debug_assertions)]
    pub(super) fn track_active(&self, player: &Player) -> bool {
        self.playing() && player.audio.playing(CHANNEL)
    }
    fn playing(&self) -> bool {
        self.playing.is_some()
    }
    fn available(player: &Player, index: usize) -> bool {
        player
            .progress
            .contains(&(24, player.directory.tracks.entries[index].key))
    }
    fn play(&mut self, player: &mut Player, slot: usize, cancel: Option<&AtomicBool>) {
        let index = self.playlist[slot];
        if !Self::available(player, index) {
            return;
        }
        let Some(cancel) = cancel else { return };
        let resource = player.directory.tracks.entries[index].audio;
        match player.play_menu_music(resource, cancel) {
            Ok(()) => {
                self.playing = Some(slot);
                self.error = false
            }
            Err(e) => {
                eprintln!("KID music gallery: {e}");
                self.playing = None;
                self.error = true;
                player.audio.stop(CHANNEL)
            }
        }
    }
    fn next(&mut self, player: &mut Player, cancel: Option<&AtomicBool>) {
        let Some(current) = self.playing.take() else {
            return;
        };
        let start = self.order.iter().position(|&n| n == current).unwrap_or(0);
        let next = match self.repeat {
            1 => Some(current),
            2 => {
                let available = |slot: &usize| Self::available(player, self.playlist[*slot]);
                if let Some(slot) = self.order[start + 1..].iter().copied().find(available) {
                    Some(slot)
                } else {
                    // 3D51C regenerates the permutation at a cycle boundary.
                    if self.shuffle {
                        self.reorder(player, true);
                    }
                    self.order
                        .iter()
                        .copied()
                        .find(|&slot| Self::available(player, self.playlist[slot]))
                }
            }
            _ => None,
        };
        if let Some(index) = next {
            self.play(player, index, cancel)
        }
    }
    fn shuffle(&mut self, player: &mut Player) {
        self.reorder(player, !self.shuffle);
    }
    fn reorder(&mut self, player: &mut Player, shuffled: bool) {
        let focus = self.order[self.cursor.index];
        self.reset_order();
        self.shuffle = shuffled;
        if self.shuffle {
            // 3ADCC inserts each track at the next vacant slot after a random index.
            let n = self.order.len();
            self.order.fill(usize::MAX);
            for index in 0..n {
                let mut pos = player.vm.next_random() as usize % n;
                while self.order[pos] != usize::MAX {
                    pos = (pos + 1) % n
                }
                self.order[pos] = index;
            }
        }
        self.cursor.select(
            self.order.iter().position(|&id| id == focus).unwrap_or(0),
            ROWS,
        );
    }
    fn reset_order(&mut self) {
        self.shuffle = false;
        self.order.clear();
        self.order.extend(0..self.playlist.len());
    }
    fn count(&self) -> usize {
        if self.editing {
            self.choices.len()
        } else {
            self.order.len()
        }
    }
    fn track(&self, row: usize) -> usize {
        if self.editing {
            self.choices[row]
        } else {
            self.playlist[self.order[row]]
        }
    }
    fn edit(&mut self, player: &mut Player) {
        if self.choices.is_empty() {
            return;
        }
        player.audio.stop(CHANNEL);
        self.playing = None;
        self.error = false;
        self.editing = !self.editing;
        if self.editing {
            self.cursor = self.choice;
        } else {
            self.choice = self.cursor;
            self.cursor
                .select(self.playlist.len().saturating_sub(1), ROWS);
        }
        self.reset_order();
    }
    fn select(&mut self, player: &mut Player, cancel: Option<&AtomicBool>) {
        if self.editing {
            // 3CA68 checks the current length before appending from 854h.
            if self.playlist.len() < 128 {
                self.playlist.push(self.choices[self.cursor.index]);
                self.reset_order();
            }
        } else if let Some(&slot) = self.order.get(self.cursor.index) {
            self.play(player, slot, cancel);
        }
    }
    fn rows(&self) -> usize {
        if self.editing { OPTIONS } else { ROWS }
    }
    fn hit(&self, y: i32) -> Option<usize> {
        let (top, step) = if self.editing {
            (EDIT_TOP, EDIT_STEP)
        } else {
            (TOP, STEP)
        };
        let row = usize::try_from(y).ok()?.checked_sub(top)? / step;
        let index = self.cursor.first + row;
        (row < self.rows() && index < self.count()).then_some(index)
    }
    pub(super) fn frame(
        &mut self,
        player: &mut Player,
        cmd: Option<Command>,
        pixels: &mut [u8],
        cancel: Option<&AtomicBool>,
    ) -> io::Result<bool> {
        if self.playing()
            && !player.audio.playing(CHANNEL)
            && !matches!(
                cmd,
                Some(Command::Cancel | Command::Advance | Command::Click(..))
            )
        {
            self.next(player, cancel)
        }
        let count = self.count();
        let cmd = match cmd {
            Some(Command::Click(x, y)) if y >= 242 => Some(match x {
                ..120 if self.editing => Command::Advance,
                ..120 => Command::ToggleSkip,
                120..240 => Command::Auto,
                240..360 => Command::Start,
                _ if self.editing || self.playing() => Command::Cancel,
                _ => Command::Wake,
            }),
            other => other,
        };
        // Resolve pointer input before choosing the native menu sound.
        let cmd = match cmd {
            Some(Command::Click(_, y)) => self.hit(y).map(|row| {
                self.cursor.select(row, self.rows());
                Command::Advance
            }),
            other => other,
        };
        let cue = match cmd {
            Some(Command::Start) if self.editing => Some(2),
            Some(Command::Start) if self.choices.is_empty() => Some(11),
            Some(Command::Start) => Some(5),
            Some(Command::Cancel) if self.editing && self.playlist.is_empty() => Some(11),
            Some(Command::Cancel) => Some(2),
            Some(Command::Advance) => {
                let enabled = if self.editing {
                    self.playlist.len() < 128
                } else {
                    count > 0 && Self::available(player, self.track(self.cursor.index))
                };
                Some(if enabled { 5 } else { 11 })
            }
            Some(Command::ToggleSkip) if !self.editing => Some(if count > 0 { 5 } else { 11 }),
            Some(Command::Auto) if !self.editing => Some(5),
            Some(Command::Move(d) | Command::Horizontal(d)) if d != 0 => {
                Some(if count == 0 { 11 } else { 4 })
            }
            Some(Command::Page(d)) if !self.editing && d != 0 => Some(4),
            _ => None,
        };
        if let (Some(id), Some(cancel)) = (cue, cancel) {
            player.system_feedback(id, cancel);
        }
        match cmd {
            Some(Command::Start) => self.edit(player),
            Some(Command::Cancel) if self.editing => {
                self.playlist.pop();
                self.reset_order();
            }
            Some(Command::Auto) if self.editing => {
                self.playlist.clone_from(&self.tracks);
                self.reset_order();
            }
            Some(Command::Cancel) if self.playing() => {
                player.audio.stop(CHANNEL);
                self.playing = None
            }
            Some(Command::Cancel) => {
                let mut dirty = self.initial_volume != player.settings.volume[0];
                for &id in &self.seen {
                    dirty |= player.progress.insert((MUSIC_SEEN, id))
                }
                if dirty
                    && player.progress_path.is_some()
                    && let Err(e) = player.persist_slots(None)
                {
                    eprintln!("KID music progress: {e}")
                }
                return Ok(false);
            }
            Some(Command::Move(n)) => self.cursor.navigate(count, self.rows(), n, 0),
            // 3D798 / 3DAB0 request six steps for both the 9 and 6 row lists.
            Some(Command::Horizontal(n)) => self.cursor.navigate(count, self.rows(), n, ROWS),
            Some(Command::Page(d)) if !self.editing => {
                let volume = &mut player.settings.volume[0];
                *volume = (i32::from(*volume) + d.signum()).clamp(0, 128) as u8;
                player.refresh_mix();
            }
            Some(Command::Auto) => self.repeat = (self.repeat + 1) % 3,
            Some(Command::ToggleSkip) if !self.editing && count > 0 => self.shuffle(player),
            Some(Command::Advance) => self.select(player, cancel),
            _ => {}
        }
        if !player.scroll_art.backdrop(pixels) {
            for y in (0..272).step_by(self.background.h) {
                for x in (0..480).step_by(self.background.w) {
                    self.background.draw(pixels, 480, x, y)
                }
            }
        }
        let shift = self.slide.toward(self.target());
        let info = TRAVEL - shift;
        self.heading
            .draw(&mut pixels[..TOP * 1920], 480, 18, 7 + info);
        let count = self.order.len();
        let first = if self.editing {
            count.saturating_sub(ROWS)
        } else {
            self.cursor.first
        };
        let focus = if self.editing {
            count.saturating_sub(1)
        } else {
            self.cursor.index
        };
        let mut highlight = |top: i32, height: usize| {
            for (y, row) in pixels.as_chunks_mut::<1920>().0.iter_mut().enumerate() {
                if (top..top + height as i32).contains(&(y as i32)) {
                    row[26 * 4..442 * 4]
                        .as_chunks_mut::<4>()
                        .0
                        .fill([29, 73, 118, 255]);
                }
            }
        };
        if count > 0 {
            highlight((TOP + (focus - first) * STEP) as i32, 16);
        }
        let choice = if self.editing {
            self.cursor
        } else {
            self.choice
        };
        let base = choice.first;
        let choice = choice.index;
        if shift < 120 && !self.choices.is_empty() {
            highlight((EDIT_TOP + (choice - base) * EDIT_STEP) as i32 - shift, 10);
            for (i, &index) in self.choices.iter().skip(base).take(OPTIONS).enumerate() {
                let y = (EDIT_TOP + i * EDIT_STEP) as i32 - shift;
                if y + 10 > 0 {
                    super::super::paint_lines(
                        pixels,
                        480,
                        &mut player.font,
                        &player.directory.tracks.entries[index].name,
                        [32, y + 10, 12, 32, 10],
                    )?;
                }
            }
        }
        let mut line = |label: &str, x, y| {
            super::super::paint_lines(
                &mut pixels[..TOP * 1920],
                480,
                &mut player.font,
                label,
                [x, y, 18, 16, 14],
            )
        };
        if let Some(slot) = self.playing
            && info < 150
        {
            let index = self.playlist[slot];
            let duration = player.directory.tracks.entries[index].frames;
            let elapsed = ((player.audio.position(CHANNEL) * 60.) as u32).min(duration);
            let clock = |frames: u32| format!("{:02}:{:02}", frames / 3600, frames / 60 % 60);
            line(
                &format!("{} / {}", clock(elapsed), clock(duration)),
                210,
                24 + info,
            )?;
        }
        if info + 24 < TOP as i32 {
            line(
                &format!("VOL {:03}", player.settings.volume[0]),
                360,
                24 + info,
            )?;
        }
        if !self.editing && info < 150 {
            if self.error {
                line("再生できません", 20, 102 + info)?;
            } else if count > 0 {
                let index = self
                    .playing
                    .map(|slot| self.playlist[slot])
                    .unwrap_or_else(|| self.track(self.cursor.index));
                if player
                    .progress
                    .contains(&(24, player.directory.tracks.entries[index].key))
                {
                    line(
                        &player.directory.tracks.entries[index].credit,
                        20,
                        102 + info,
                    )?;
                }
            }
        }
        for i in first..(first + ROWS).min(count) {
            let index = self.playlist[self.order[i]];
            let track = &player.directory.tracks.entries[index];
            let label = if player.progress.contains(&(24, track.key)) {
                self.seen.insert(track.key);
                let mark = if !self.editing && self.playing == Some(self.order[i]) {
                    "▶"
                } else {
                    ""
                };
                format!("{:02}   {}   {}", i + 1, mark, track.name)
            } else {
                format!("{:02}   ？？？？？？", i + 1)
            };
            let y = TOP + (i - first) * STEP;
            let end = super::super::paint_lines_with_alpha(
                pixels,
                480,
                &mut player.font,
                &label,
                [32, y as i32 + 14, 18, 16, 14],
                |_| 128,
            )?;
            // 3BCCC places the badge after the text, using the same glyph advances.
            if player.progress.contains(&(24, track.key))
                && !player.progress.contains(&(MUSIC_SEEN, track.key))
            {
                player.scroll_art.fresh(pixels, end.min(434), y as i32);
            }
        }
        // 3B33C uses the edit flag to choose the caption table.
        let entries: &[(usize, usize)] = if self.editing {
            &[(0, 0), (1, 9), (3, 5)]
        } else {
            &[(9, 3), (0, 10), (1, 4), (4, 1), (5, 2)]
        };
        let guided = self.guide.as_ref().is_some_and(|sheet| {
            player
                .scroll_art
                .guide(pixels, sheet, entries, player.settings.window_alpha)
        });
        let mut line = |label: &str, x, y| {
            super::super::paint_lines(pixels, 480, &mut player.font, label, [x, y, 18, 16, 14])
        };
        if self.editing {
            line(&format!("{:03}/128", count), 370, 130)?;
        }
        if guided && !self.editing && info < 24 {
            let order = if self.shuffle {
                "ランダム"
            } else {
                "通常"
            };
            let repeat = ["１曲", "リピート", "連続再生"][self.repeat as usize];
            line(&format!("{order}   {repeat}"), 20, 124 + info)?;
        }
        if !guided {
            if self.editing {
                line("追加", 24, 260)?;
                line("初期化", 132, 260)?;
                line("完了", 252, 260)?;
                line("末尾削除", 368, 260)?;
            } else {
                line(
                    if self.shuffle {
                        "ランダム"
                    } else {
                        "通常"
                    },
                    24,
                    260,
                )?;
                line(
                    ["１曲", "リピート", "連続再生"][self.repeat as usize],
                    132,
                    260,
                )?;
                line("編集", 252, 260)?;
                line("停止", 368, 260)?;
            }
        }
        player
            .scroll_art
            .draw(pixels, [448, 150, 76], first, count, ROWS);
        player.scroll_art.draw(
            pixels,
            [448, 26 - shift, 76],
            base,
            self.choices.len(),
            OPTIONS,
        );
        Ok(true)
    }
}
