//! PSP trace history. Native rows have a 0x2bc stride and wrap at 1000.
use super::{Command, Player, panel::TextRun, quick::Record};
const VISIBLE: usize = 9;
use std::collections::VecDeque;
use std::{io, sync::Arc};

// 2744 / 2D58 relocate a zero-terminated table of text pointers and
// display classes. Keep this optional directory separate from live saves.
pub(super) fn promotion(data: &[u8]) -> Option<Vec<(String, u8)>> {
    let start = crate::word(data.get(0x88..0x8c)?);
    if start == 0 {
        return None;
    }
    let mut entries = VecDeque::new();
    for row in data.get(start..)?.as_chunks::<8>().0.iter().take(65536) {
        let offset = crate::word(row);
        if offset == 0 {
            return Some(entries.into());
        }
        let raw = data.get(offset..)?;
        let end = raw.iter().take(1024).position(|&c| c == 0)?;
        let text = super::super::message::decode_literal(&raw[..end]);
        let kind = match crate::word(&row[4..]) {
            1 => 5,
            3 => 7,
            _ => 1,
        };
        if entries.len() == 999 {
            entries.pop_front();
        }
        entries.push_back((text, kind));
    }
    None
}

#[derive(Clone)]
struct Row {
    kind: u8,
    group: u32,
    text: String,
    voice: Option<usize>,
    clips: usize,
    record: Option<Arc<Record>>,
}
#[derive(Clone, Copy)]
struct Replay {
    continuous: bool,
    last: Option<(u32, usize)>,
    next_clip: usize,
}

#[derive(Default, Clone)]
pub(super) struct Trace {
    // The view shares its rows with the ring, including the rewind snapshot.
    history: VecDeque<Arc<Row>>,
    rows: Vec<Arc<Row>>,
    filter: usize,
    active: bool,
    promotion: bool,
    current: Option<Row>,
    continuing: bool,
    continuation: Option<(usize, usize)>,
    group: u32,
    selected: Option<usize>,
    replay: Option<Replay>,
    first: usize,
    focus: super::focus::Focus,
    visible: Vec<(usize, Arc<TextRun>)>,
    confirm: Option<bool>,
}
impl Trace {
    pub(super) fn open(&self) -> bool {
        self.active
    }
    pub(super) fn open_history(&mut self) {
        self.close();
        self.active = true;
        self.rebuild();
    }
    pub(super) fn open_promotion(&mut self, entries: &[(String, u8)]) {
        self.close();
        self.active = true;
        self.promotion = true;
        self.rows.extend(entries.iter().map(|(text, kind)| {
            Arc::new(Row {
                kind: *kind,
                group: 0,
                text: text.clone(),
                voice: None,
                clips: 0,
                record: None,
            })
        }));
        self.selected = (!self.rows.is_empty()).then_some(0);
    }
    pub(super) fn close(&mut self) {
        self.active = false;
        self.promotion = false;
        self.filter = 0;
        self.rows.clear();
        self.replay = None;
        self.confirm = None;
        self.selected = None;
        self.first = 0;
        self.focus = Default::default();
        self.visible.clear();
    }
    // 49554 dispatches on the filter number. 4940C copies matching
    // rows while retaining their original ring index for rewind.
    fn rebuild(&mut self) {
        self.rows.clear();
        self.visible.clear();
        self.focus = Default::default();
        self.rows.extend(
            self.history
                .iter()
                .skip(self.history.len().saturating_sub(999))
                .filter(|row| match self.filter {
                    0 => true,
                    1 => (4..=5).contains(&row.kind),
                    2 => (6..=7).contains(&row.kind),
                    3 => (2..=3).contains(&row.kind),
                    4 => row.kind < 8 && row.kind & 1 == 0,
                    5 => row.kind < 8 && row.kind & 1 == 1,
                    6 => row.kind == 8,
                    _ => false,
                })
                .cloned(),
        );
        self.first = self.rows.len().saturating_sub(VISIBLE);
        self.selected = self.rows.len().checked_sub(1);
    }
    pub(super) fn entry(&mut self, kind: u8, text: &str) {
        for (tag, part) in [(10, ""), (kind, text), (10, "")] {
            if let Some(row) = &mut self.current {
                row.kind = tag;
            }
            self.emit(Some(part));
            self.emit(None);
        }
    }
    pub(super) fn browse(&mut self, delta: i32) {
        if !self.active && !self.history.is_empty() {
            self.open_history();
        }
        if self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() - 1;
        let end = self.rows.len().saturating_sub(VISIBLE);
        let Some(current) = self.selected else {
            self.first = end;
            self.selected = Some(last);
            return;
        };
        // 49104 keeps one neighboring row visible when the list can
        // still scroll. 48F80 scrolls the viewport first for page input.
        let index = current.saturating_add_signed(delta as isize).min(last);
        if delta < 0 {
            self.first = self.first.min(index.saturating_sub(1));
        } else if delta > 0 {
            self.first = self.first.max(index.saturating_sub(VISIBLE - 2)).min(end);
        }
        self.selected = Some(index);
    }
    fn page(&mut self, direction: i32) {
        let Some(index) = self.selected else {
            return;
        };
        let row = index - self.first;
        let end = self.rows.len().saturating_sub(VISIBLE);
        let target = self
            .first
            .saturating_add_signed(direction.signum() as isize * (VISIBLE - 1) as isize)
            .min(end);
        if target == self.first || target.abs_diff(self.first) < VISIBLE - 1 {
            self.selected = Some(if direction < 0 {
                0
            } else {
                self.rows.len() - 1
            });
        } else {
            self.selected = Some(target + row);
        }
        self.first = target;
    }
    #[cfg(debug_assertions)]
    pub(super) fn history_position(&self) -> String {
        format!(
            "{}-{}-{}",
            self.selected.map_or(0, |i| i + 1),
            self.rows.len(),
            self.replay.is_some()
        )
    }

    pub(super) fn replay_key(&self) -> Option<(u32, usize)> {
        let row = self.rows.get(self.selected?)?;
        Some((row.group, row.voice?))
    }
    // 4A6B0 tries moving the viewport first, then the cursor once
    // the last page is visible. Silent rows still consume one tick.
    fn next_replay_row(&mut self) -> bool {
        let Some(index) = self.selected else {
            return false;
        };
        if index + 1 >= self.rows.len() {
            return false;
        }
        if self.first + VISIBLE < self.rows.len() {
            self.first += 1;
        }
        self.selected = Some(index + 1);
        true
    }
    fn layout(&mut self, font: &mut super::super::font::Face) -> io::Result<()> {
        let end = (self.first + VISIBLE).min(self.rows.len());
        self.visible.retain(|(i, _)| (self.first..end).contains(i));
        for i in self.first..end {
            if !self.visible.iter().any(|(key, _)| *key == i) {
                let run = TextRun::new(font, &self.rows[i].text, 0x1000)?;
                self.visible.push((i, Arc::new(run)));
            }
        }
        Ok(())
    }
}
impl Trace {
    // The message parser calls this only for tokens it consumed. A delay
    // or a voice wait keeps the current line open, without exposing its tail.
    pub(super) fn marker(&mut self, label: &str) {
        // 48AC8 inserts three non-rewindable rows in the shared ring.
        // SAFETY: GetLocalTime takes no arguments and returns a value.
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let line = format!(
            "{label}　{:04}／{:02}／{:02}　{:02}：{:02}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute
        );
        self.group = self.group.wrapping_add(1);
        self.current = Some(Row {
            kind: 8,
            group: self.group,
            text: String::new(),
            voice: None,
            clips: 0,
            record: None,
        });
        self.continuing = false;
        self.entry(8, &line);
        self.group = self.group.wrapping_add(1);
        self.current = None;
        self.close();
    }
    pub(super) fn emit(&mut self, fragment: Option<&str>) {
        let Some(text) = fragment else {
            self.continuing = false;
            return;
        };
        if self.continuing
            && let Some(last) = self.history.back_mut()
        {
            Arc::make_mut(last).text.push_str(text);
            return;
        }
        let Some(mut row) = self.current.clone() else {
            return;
        };
        row.text.push_str(text);
        if self.history.len() == 1000 {
            self.history.pop_front();
        }
        self.history.push_back(Arc::new(row));
        self.continuing = true;
    }
}
impl Player {
    pub(super) fn begin_trace(&mut self, voice: Option<usize>) -> io::Result<()> {
        self.trace_at(voice, self.vm.pc)
    }
    // E248 and 184E4 keep the first voice and the maximum number
    // of clips across a run. A control-free text command can carry
    // directly into the next before a page or input boundary.
    pub(super) fn trace_message(
        &mut self,
        voice: Option<usize>,
        pc: usize,
        uninterrupted: bool,
    ) -> io::Result<()> {
        let prior = self.trace.continuation.take();
        if prior == Some((self.vm.member, pc))
            && self.trace.continuing
            && let Some(current) = self.trace.current.as_mut()
            && let (Some(base), Some(next)) = (current.voice, voice)
            && base.checked_add(current.clips) == Some(next)
        {
            current.clips += 1;
            for row in self
                .trace
                .history
                .iter_mut()
                .rev()
                .take_while(|row| row.group == current.group)
            {
                Arc::make_mut(row).clips = current.clips;
            }
            self.trace.continuing = false;
        } else {
            self.trace_at(voice, pc)?;
            if let Some(record) = self
                .trace
                .current
                .as_ref()
                .and_then(|row| row.record.clone())
            {
                self.stage_manual_line(pc, &record);
            }
        }
        if voice.is_some() && uninterrupted {
            self.trace.continuation = Some((self.vm.member, self.vm.pc));
        }
        Ok(())
    }
    pub(super) fn trace_at(&mut self, voice: Option<usize>, pc: usize) -> io::Result<()> {
        self.trace.continuation = None;
        let record = if self.vm.returns.len() <= 8 {
            let mut record = Record::capture(self)?;
            record.trace_cursor(pc)?;
            Some(Arc::new(record))
        } else {
            None
        };
        self.trace.current = Some(Row {
            kind: 2 * u8::from(voice.is_some()) + u8::from(self.already_read),
            group: self.trace.group,
            text: String::new(),
            voice,
            clips: usize::from(voice.is_some()),
            record,
        });
        self.trace.continuing = false;
        self.trace.group = self.trace.group.wrapping_add(1);
        Ok(())
    }
    pub(super) fn trace_space(&mut self, count: u8) -> io::Result<()> {
        self.begin_trace(None)?;
        if let Some(row) = &mut self.trace.current {
            row.kind = 8;
        }
        for _ in 0..count {
            self.trace.emit(Some(""));
            self.trace.emit(None);
        }
        Ok(())
    }
}

// 49E64 checks the selected snapshot's 6003. 4A430 restores a whole
// record. Exclude the selected group because its message will run again.
impl Player {
    // 491C0 compares both the voice number and the message group.
    // Consecutive wrapped rows can share a voice, separate messages
    // using the same archive entry must still play independently.
    fn replay_row(&mut self, mut replay: Replay, cancel: Option<&std::sync::atomic::AtomicBool>) {
        let mut started = false;
        if let Some(key) = self.trace.replay_key()
            && replay.last != Some(key)
        {
            replay.last = Some(key);
            replay.next_clip = 1;
            started = self.sound(super::TRACE_VOICE, key.1, cancel).is_some();
        }
        self.trace.replay = (started || replay.continuous).then_some(replay);
        if !started
            && !replay.continuous
            && let Some(cancel) = cancel
        {
            self.system_feedback(11, cancel);
        }
    }
    pub(super) fn trace_input(
        &mut self,
        cmd: Option<Command>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<bool> {
        // 49E20 allows scrolling and cancel in task 16, then returns
        // before replay, filter and rewind dispatch.
        if self.trace.promotion
            && !matches!(
                cmd,
                Some(
                    Command::Cancel | Command::Page(_) | Command::Move(_) | Command::Horizontal(_)
                )
            )
        {
            return Ok(false);
        }
        if self.trace.replay.is_none() && self.trace.confirm.is_none() {
            if matches!(cmd, Some(Command::ToggleSkip)) {
                self.trace.filter = (self.trace.filter + 1) % 7;
                self.trace.rebuild();
                if let Some(cancel) = cancel {
                    self.system_feedback(4, cancel);
                }
                return Ok(false);
            }
            if matches!(cmd, Some(Command::Cancel)) {
                self.close_trace();
                return Ok(false);
            }
        }
        let Some(i) = self.trace.selected else {
            return Ok(false);
        };
        // States 3 and 4 consume the stopping edge before navigation.
        if let Some(replay) = self.trace.replay {
            if !matches!(
                cmd,
                None | Some(Command::Move(0) | Command::Hold(false) | Command::Icon(0))
            ) {
                self.audio.stop(super::TRACE_VOICE);
                self.trace.replay = None;
                if let Some(cancel) = cancel {
                    self.system_feedback(2, cancel);
                }
            } else if !self.audio.playing(super::TRACE_VOICE) {
                // 4935C advances within the current voice span before
                // state 4 is allowed to scroll to the next history row.
                if let Some((_, base)) = replay.last
                    && replay.last == self.trace.replay_key()
                    && replay.next_clip < self.trace.rows[i].clips
                {
                    let mut next = replay;
                    next.next_clip += 1;
                    self.sound(super::TRACE_VOICE, base + replay.next_clip, cancel);
                    self.trace.replay = Some(next);
                } else if replay.continuous && self.trace.next_replay_row() {
                    self.replay_row(replay, cancel);
                } else {
                    self.trace.replay = None;
                }
            }
            return Ok(false);
        }
        if let Some(yes) = self.trace.confirm.as_mut() {
            if let Some(accept) = super::slots::confirm(yes, cmd) {
                self.trace.confirm = None;
                if accept {
                    let row = self.trace.rows.get(i).ok_or_else(crate::invalid)?;
                    let record = row.record.as_deref().ok_or_else(crate::invalid)?.clone();
                    let mut history = self.trace.clone();
                    if self.settings.log_init == 2 {
                        history = Default::default();
                    } else if self.settings.log_init == 3 {
                        let first = history
                            .history
                            .iter()
                            .position(|r| r.group == row.group)
                            .ok_or_else(crate::invalid)?;
                        history.history.truncate(first);
                        history.group = row.group;
                    }
                    history.current = None;
                    history.continuing = false;
                    history.close();
                    self.restore_history(record, history, cancel)?;
                    self.story_entry("▼テキストログ", None);
                    self.title = None;
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        match cmd {
            Some(Command::Move(d) | Command::Page(d) | Command::Horizontal(d)) if d != 0 => {
                if matches!(cmd, Some(Command::Move(_))) {
                    self.trace.browse(d);
                } else {
                    self.trace.page(d);
                }
                if let Some(cancel) = cancel {
                    self.system_feedback(
                        if self.trace.selected == Some(i) {
                            11
                        } else {
                            4
                        },
                        cancel,
                    );
                }
            }
            Some(Command::Hide)
                if self
                    .trace
                    .rows
                    .get(i)
                    .and_then(|r| r.record.as_ref())
                    .is_some_and(|r| r.trace_allowed()) =>
            {
                self.trace.confirm = Some(false)
            }
            Some(Command::Hide) => {
                if let Some(cancel) = cancel {
                    self.system_feedback(11, cancel);
                }
            }
            Some(Command::Advance | Command::Click(..) | Command::Start) => {
                if let Some(Command::Click(x, y)) = cmd {
                    if !(8..456).contains(&x) || !(12..228).contains(&y) {
                        return Ok(false);
                    }
                    let hit = self.trace.first + ((y - 12) / 24) as usize;
                    if hit >= self.trace.rows.len() {
                        return Ok(false);
                    }
                    self.trace.selected = Some(hit);
                }
                self.replay_row(
                    Replay {
                        continuous: matches!(cmd, Some(Command::Start)),
                        last: None,
                        next_clip: 0,
                    },
                    cancel,
                );
            }
            _ => {}
        }
        Ok(false)
    }
    fn trace_guide(&self, pixels: &mut [u8]) -> bool {
        let Some([labels, _]) = &self.scroll_art.trace_art else {
            return false;
        };
        let filter = [4, 5, 6, 7, 9, 8, 10][self.trace.filter];
        let entries = &[(0, 11), (1, 1), (5, filter), (4, 3), (2, 0)];
        self.scroll_art.guide(
            pixels,
            labels,
            if self.trace.promotion {
                &[]
            } else if self.trace.replay.is_some() {
                &[(3, 2)]
            } else {
                entries
            },
            self.settings.window_alpha,
        )
    }
    pub(super) fn draw_trace(&mut self, pixels: &mut [u8]) -> io::Result<()> {
        if !self.trace.open() {
            return Ok(());
        }
        let filter = [
            "すべて",
            "選択肢",
            "タイトル",
            "音声",
            "未読",
            "既読",
            "マーカー",
        ][self.trace.filter];
        if !self.scroll_art.backdrop(pixels) {
            for px in pixels.as_chunks_mut::<4>().0 {
                for c in &mut px[..3] {
                    *c /= 4;
                }
            }
        }
        let Some(index) = self.trace.selected else {
            self.scroll_art
                .window(pixels, [16, 16, 448, 216], 32, self.settings.window_alpha);
            if self.trace_guide(pixels) || self.trace.promotion {
                return Ok(());
            }
            return super::super::paint_lines(
                pixels,
                480,
                &mut self.font,
                &format!("F3  {filter}  0 / 0"),
                [16, 264, 18, 16, 14],
            );
        };
        let line = |font: &mut super::super::font::Face, pixels: &mut [u8], text: &str, x, y| {
            super::super::paint_lines(pixels, 480, font, text, [x, y, 18, 16, 14])
        };
        if let Some(yes) = self.trace.confirm {
            line(
                &mut self.font,
                pixels,
                "この位置から再開しますか？",
                144,
                121,
            )?;
            line(
                &mut self.font,
                pixels,
                if yes {
                    "▶ はい     いいえ"
                } else {
                    "   はい   ▶ いいえ"
                },
                154,
                164,
            )
        } else {
            // 49EF0 translates the entire log by -32 before drawing
            // 1329CC, nine row slots and the cursor at 4A0F8.
            self.scroll_art.tick(self.display_frame);
            self.scroll_art
                .window(pixels, [16, 16, 448, 216], 32, self.settings.window_alpha);
            self.trace.layout(&mut self.font)?;
            for row in 0..10 {
                let start = (10 + row * 24) * 1920 + 24 * 4;
                for px in pixels[start..start + 438 * 4].as_chunks_mut::<4>().0 {
                    px[..3].fill(128);
                }
            }
            if let Some([_, badge]) = &self.scroll_art.trace_art {
                // 49F20: one mark for each voiced group visible on the page.
                let mut last = None;
                for (n, row) in self
                    .trace
                    .rows
                    .iter()
                    .skip(self.trace.first)
                    .take(VISIBLE)
                    .enumerate()
                {
                    if row.voice.is_some() && last != Some(row.group) {
                        badge.draw(pixels, 480, 6, 16 + 24 * n as i32);
                        last = Some(row.group);
                    }
                }
            }
            for (id, run) in &self.trace.visible {
                let y = 16 + (*id - self.trace.first) as i32 * 24;
                let kind = self.trace.rows[*id].kind;
                let ink = match kind {
                    4 | 5 => [255, 192, 192],
                    6 | 7 => [192, 255, 192],
                    8 => [186, 255, 170],
                    10 => [255, 255, 128],
                    _ => [255; 3],
                };
                let shadow = if kind < 8 && (kind & 1 == 0 || !self.settings.mark_choices) {
                    128
                } else {
                    48
                };
                run.draw_rgb(pixels, (31, y), ink, [shadow; 3], 255, 255);
            }
            let row = &self.trace.rows[index];
            let mut first = index;
            let mut last = index;
            if self.trace.replay.is_some()
                && row.voice.is_some()
                && self.audio.playing(super::TRACE_VOICE)
            {
                while first > self.trace.first
                    && self.trace.rows[first - 1].voice == row.voice
                    && self.trace.rows[first - 1].group == row.group
                {
                    first -= 1;
                }
                while last + 1 < (self.trace.first + VISIBLE).min(self.trace.rows.len())
                    && self.trace.rows[last + 1].voice == row.voice
                    && self.trace.rows[last + 1].group == row.group
                {
                    last += 1;
                }
            }
            self.trace.focus.draw(
                pixels,
                [
                    8,
                    12 + 24 * (first - self.trace.first) as i32,
                    448,
                    24 * (last - first + 1) as i32,
                ],
                [0, 255, 255],
                self.display_frame,
            );
            self.scroll_art.draw(
                pixels,
                [464, 36, 184],
                self.trace.first,
                self.trace.rows.len(),
                VISIBLE,
            );
            if self.trace_guide(pixels) || self.trace.promotion {
                return Ok(());
            }
            let chapter = row.record.as_ref().map_or(0, |r| r.chapter() + 1);
            let status = format!(
                "F3 {filter}  {:03} / {:03}   ·   {:03}",
                index + 1,
                self.trace.rows.len(),
                chapter
            );
            line(&mut self.font, pixels, &status, 16, 264)?;
            if row.record.as_ref().is_some_and(|r| r.trace_allowed()) {
                line(&mut self.font, pixels, "F2  この位置から再開", 258, 264)?;
            }
            Ok(())
        }
    }
}
