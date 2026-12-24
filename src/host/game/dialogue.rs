use super::{Game, Panel, Script};
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct Page {
    pub append: bool,
    pub boundary: Boundary,
    pub text: String,
    pub reveal: Reveal,
}

#[derive(Default, Clone, Copy, PartialEq)]
pub(super) enum WaitFor {
    #[default]
    Input,
    Voice,
    Nothing,
    AfterClear,
}

#[derive(Default, Clone, Copy)]
pub(super) struct Boundary {
    pub wait: WaitFor,
    pub clear: Option<usize>,
}

/// UTF-8 offsets are local to the displayed string. The PC and columns
/// always refer to the original SC3 byte stream, including control bytes.
pub(super) enum Edit {
    Advance(i32),
    Newline,
    Control {
        code: u8,
        operands: Vec<crate::vm::Expression>,
        bookmark: Option<usize>,
    },
    Cursor,
}
struct Mark {
    visible: usize,
    address: usize,
    edit: Edit,
}

impl Page {
    pub fn has_content(&self) -> bool {
        !self.text.is_empty()
            || self
                .reveal
                .marks
                .iter()
                .any(|m| matches!(m.edit, Edit::Control { .. }))
    }
    pub fn mark(&mut self, address: usize, edit: Edit) {
        self.reveal.marks.push_back(Mark {
            visible: self.text.len(),
            address,
            edit,
        });
    }
    pub fn run(&mut self, bytes: &[u8], base: usize, encoding: &'static encoding_rs::Encoding) {
        let mut offset = 0;
        while offset < bytes.len() {
            let width = if bytes[offset] & 128 == 0 { 1 } else { 2 };
            let end = (offset + width).min(bytes.len());
            let decoded = encoding.decode_without_bom_handling(&bytes[offset..end]).0;
            self.text.push_str(&decoded);
            self.mark(base + end, Edit::Advance((end - offset) as i32));
            offset = end;
        }
    }

    pub fn finish(&mut self, queue: &mut VecDeque<Self>, wait: WaitFor) {
        self.boundary.wait = wait;
        queue.push_back(std::mem::take(self));
        self.append = true;
    }
}

/// A580 / 10AC0 draw immediately into a bitmap. Keep the layout of
/// previously drawn cells stable when later controls move the cursor.
pub(super) struct Placement {
    pub batch: usize,
    pub end: usize,
    pub column: i32,
    pub row: i32,
    pub shadow: Option<u32>,
    pub foreground: u32,
    pub font: usize,
}

/// All positions are UTF-8 boundaries in the decoded page. The native
/// script cursor and history still refer to the original encoded bytes.
#[derive(Default)]
pub(super) struct Reveal {
    visible: usize,
    marks: VecDeque<Mark>,
    pub(super) placements: Vec<Placement>,
    pub styles: Vec<(usize, (i32, i32))>,
    wait: u32,
}

impl Reveal {
    pub fn style(&mut self, at: usize, style: (i32, i32)) {
        // The first 05 initializes the history row even if another 05
        // changes the display before the first glyph.
        if self.styles.last() != Some(&(at, style)) {
            self.styles.push((at, style))
        }
    }
    pub fn prefix(&mut self, bytes: usize, previous: &mut Self) {
        for (at, _) in &mut self.styles {
            *at += bytes;
        }
        previous.styles.append(&mut self.styles);
        self.styles = std::mem::take(&mut previous.styles);
        self.visible = bytes;
        self.placements = std::mem::take(&mut previous.placements);
        for mark in &mut self.marks {
            mark.visible += bytes;
        }
    }
    // N A19A / 18B55 decrement only on a glyph dispatch. The two
    // interpreters have separate counters and different bypass conditions.
    pub(super) fn countdown(wait: &mut u32, instant: bool) -> bool {
        *wait = if instant { 0 } else { wait.saturating_sub(1) };
        *wait == 0
    }
    fn glyph_ready(&mut self, interval: u32) -> bool {
        if !Self::countdown(&mut self.wait, false) {
            return false;
        }
        self.wait = interval;
        true
    }
    pub(super) fn append_char(&mut self, text: &mut String, ch: char) {
        text.push(ch);
        self.visible = text.len();
    }
    pub fn shown<'a>(&self, text: &'a str) -> &'a str {
        &text[..self.visible.min(text.len())]
    }
}
impl Game {
    pub(super) fn dialogue_mode(&mut self, enabled: bool) -> std::io::Result<()> {
        self.state.publish_stack(enabled);
        let flags = self
            .state
            .task_value(self.state.task_id(), 0)
            .unwrap_or_default();
        if enabled {
            self.state.local(74, 3)?;
            self.state.local(0, flags | i32::MIN)
        } else {
            self.state.local(81, 0)?;
            self.state.local(0, flags & i32::MAX)
        }
    }
    pub(super) fn reveal_text(&mut self, complete: bool) -> std::io::Result<()> {
        // A1B7 checks skip before A1D3 checks the held confirm.
        // Fast output starts after any pending character delay has expired.
        let interval = if self.pad.fast_text() {
            0
        } else {
            self.state.task_value(self.state.task_id(), 74).unwrap_or(3) as u32
        };
        let id = self.state.task_id();
        // An input wait does not reset the glyph timer. The owner task
        // retains field 81 across successive chunks of the same conversation.
        self.reveal.wait = self.state.task_value(id, 81).unwrap_or_default() as u32;
        let fast = interval == 0 || complete;
        let mut batch = self.reveal.placements.len();
        while let Some(next) = self.reveal.marks.front() {
            if matches!(next.edit, Edit::Advance(_)) {
                // A19A / 1070D touch the countdown only on a glyph.
                // Choice capture bypasses it. Skip cancels it immediately.
                if complete {
                    if self.options.is_empty() {
                        self.reveal.wait = 0;
                    }
                } else if !self.reveal.glyph_ready(interval) {
                    break;
                }
            }
            let Some(mark) = self.reveal.marks.pop_front() else {
                break;
            };
            if !matches!(mark.edit, Edit::Advance(_)) {
                batch = self.reveal.placements.len();
            }
            self.reveal.visible = mark.visible;
            self.state.local(8, mark.address as i32)?;
            let field = |key| self.state.task_value(id, key).unwrap_or_default();
            match mark.edit {
                Edit::Cursor => {}
                Edit::Advance(width) => {
                    let column = field(79);
                    let shadow = (self.state.task_value(id, 82).unwrap_or(1) != 0).then(|| {
                        self.state
                            .task_value(id, 73)
                            .map(|v| v as u32)
                            .unwrap_or_else(|| self.typography.color_ref(self.style.1 as usize))
                    });
                    self.reveal.placements.push(Placement {
                        batch,
                        end: mark.visible,
                        column,
                        row: field(80),
                        // A5C6/A786 and 10B06/10CC3 draw into a persistent
                        // bitmap with the task values at the time of output.
                        font:
                            self.typography.resolve(
                                self.state.task_value(id, 76).unwrap_or(self.style.0) as usize,
                            ),
                        foreground: self.state.task_value(id, 72).unwrap_or(0xffffff) as u32,
                        shadow,
                    });
                    // A24A / 107BD split fast runs on unsigned column
                    // bounds. A split calls the painter again without yielding.
                    let end = column.wrapping_add(width);
                    if !fast || (self.options.is_empty() && end as u32 >= field(70) as u32) {
                        batch = self.reveal.placements.len();
                    }
                    self.state.local(79, end)?;
                }
                Edit::Newline => {
                    let next = field(80).wrapping_add(1);
                    self.state
                        .set_task_fields(id, &[(79, field(78)), (80, next)])?;
                    // A34A / 108BD yield at a normal line break even during skip.
                    if self.options.is_empty() {
                        // A terminal newline must yield before the 00 return.
                        if self.reveal.marks.is_empty() {
                            self.reveal.marks.push_back(Mark {
                                visible: mark.visible,
                                address: mark.address,
                                edit: Edit::Cursor,
                            });
                        }
                        break;
                    }
                }
                Edit::Control {
                    code,
                    operands,
                    bookmark,
                } => {
                    // Evaluate in source order, after all earlier glyphs and
                    // task register writes. Never re-evaluate across a wait.
                    if let Some(pos) = bookmark {
                        self.bookmark_text(pos)?;
                    }
                    let mut values = operands.iter().map(|v| v.evaluate(&mut self.state));
                    let a = values.next().ok_or_else(crate::invalid)??;
                    let b = values.next().transpose()?;
                    match (code, b) {
                        (4, None) => self.reveal.wait = a as u32,
                        (5, Some(color)) => {
                            self.style = (a, color);
                            self.reveal.style(mark.visible, self.style);
                            let rgb = self.typography.color_ref(color as usize) as i32;
                            self.state.set_task_fields(id, &[(76, a), (73, rgb)])?;
                        }
                        (6, Some(h)) => self.state.set_task_fields(id, &[(70, a), (71, h)])?,
                        (7, Some(y)) => self.state.set_task_fields(id, &[(79, a), (80, y)])?,
                        (9, None) => self.state.local(78, a)?,
                        (10, None) if a == -1 => self.state.local(82, 0)?,
                        (10, None) => self.state.set_task_fields(id, &[(82, 1), (73, a)])?,
                        _ => return Err(crate::invalid()),
                    }
                }
            }
        }
        self.state.local(81, self.reveal.wait as i32)?;
        if self.dialogue_owner == Some(self.state.task_id())
            && !self.revealing()
            && self.boundary.wait == WaitFor::Input
            && self.options.is_empty()
        {
            self.publish_wait_cursor(self.boundary.clear.is_some(), None)?;
        }
        Ok(())
    }
    // 9E6D / A355 and 103CD / 108CE. The indicator is an existing
    // script task. Guest positions are half-width units, not UTF-8 bytes.
    pub(super) fn publish_wait_cursor(
        &mut self,
        clear: bool,
        append: Option<(i32, i32)>,
    ) -> std::io::Result<()> {
        let (column, row) = if let Some(position) = append {
            position
        } else {
            self.state.local(75, 1)?;
            let id = self.state.task_id();
            (
                self.state.task_value(id, 79).unwrap_or_default(),
                self.state.task_value(id, 80).unwrap_or_default(),
            )
        };
        self.state.set_flag(6, true);
        self.state.set_flag(7, clear);
        let task = self.state.get(93)?;
        let text = self.state.get(75)?;
        if self.state.task_value(task, 7).is_some() {
            let origin = |reg| self.state.task_value(text, reg).unwrap_or(0) >> 16;
            let (column, row) = if column == 48 {
                (0, row.wrapping_add(1))
            } else {
                (column, row)
            };
            let font = if append.is_some() {
                self.style.0
            } else {
                self.state
                    .task_value(self.state.task_id(), 76)
                    .unwrap_or(self.style.0)
            };
            let cell = self.typography.cell(font as usize);
            let (height, width) = (cell.height, cell.half);
            let x = origin(32).wrapping_add(column.wrapping_mul(width));
            let y = origin(33).wrapping_add(row.wrapping_mul(height));
            self.state
                .set_task_fields(task, &[(32, x << 16), (33, y << 16)])?;
        }
        Ok(())
    }
    fn finish_group(&mut self) {
        let duplicate =
            self.restored_group && self.controls.last_page() == Some(self.message.as_str());
        self.restored_group = false;
        // A506 flushes even a style-only group on 03. A299 checks
        // for nonempty text on 00 instead.
        let styled_clear = self.boundary.clear.is_some() && !self.reveal.styles.is_empty();
        if !duplicate && (!self.message.is_empty() || styled_clear) && self.options.is_empty() {
            self.controls.remember(&self.message);
            self.history.append_styled(
                self.encoding,
                &self.message,
                self.style,
                &self.reveal.styles,
            );
        }
    }
    pub(crate) fn revealing(&self) -> bool {
        self.controls.panel == Panel::Story
            && (self.reveal.visible < self.message.len() || !self.reveal.marks.is_empty())
    }
}

impl Game {
    pub(crate) fn dialogue_ticks(&self) -> bool {
        if self.exiting_choices.is_some() && self.controls.panel == Panel::Story {
            return true;
        }
        self.controls.panel == Panel::Story
            && self.dialogue_owner.is_some()
            && (self.panel.as_ref().is_some_and(|p| p.moving(self.choice))
                || self.boundary.wait != WaitFor::Input
                || self.revealing()
                || !self.suspended.is_empty()
                || !self.parents.is_empty()
                || self.pending_frame.is_some()
                || self.state.has_animation())
    }
    pub(super) fn detach_dialogue(&mut self, id: i32) {
        if self.dialogue_owner == Some(id) {
            self.dialogue_owner = None;
            self.state.set_flag(6, false);
            self.state.set_flag(7, false);
            self.boundary = Default::default();
            self.pages.clear();
            self.options.clear();
            self.message.clear();
            self.choice = 0;
            self.panel = None;
            self.reveal = Reveal::default();
        }
    }
    pub(super) fn dialogue_turn(
        &mut self,
        script: &Script<'_>,
        confirm: bool,
    ) -> std::io::Result<bool> {
        let id = self.state.task_id();
        if self.dialogue_owner.is_some_and(|owner| owner != id) {
            return Ok(self.state.pending_talk.is_some() || self.state.saved_text.is_some());
        }
        let starting = self.state.saved_text.is_some() || self.state.pending_talk.is_some();
        if !starting && self.dialogue_owner != Some(id) {
            return Ok(false);
        }
        if self.state.flag(8) || self.state.get(141)? != 0 {
            return Ok(true);
        }
        if let Some(delay) = self.state.task_value(id, 101)
            && delay != 0
        {
            self.state.local(101, delay.wrapping_sub(1))?;
        }
        let mut waiting_at_entry =
            !starting && !self.revealing() && self.boundary.wait == WaitFor::Input;
        if let Some((text, pos)) = self.state.saved_text.take() {
            self.display_saved_page(text, pos)?;
        } else if let Some(n) = self.state.pending_talk.take() {
            self.read_text(script, n, 0)?;
            self.show_page()?;
        } else if self.boundary.wait == WaitFor::AfterClear {
            if self.pages.is_empty() {
                return self.end_dialogue_turn();
            }
            self.show_page()?;
        } else if self.revealing() {
            self.reveal_text(self.skipping())?;
        }

        // 9E6D / 103CD first publish the wait indicator and return.
        // An edge used to reveal the last glyph cannot consume that wait.
        while self.dialogue_owner == Some(id) && !self.revealing() {
            match self.boundary.wait {
                WaitFor::Input if !waiting_at_entry || !(confirm || self.skipping()) => {
                    return Ok(true);
                }
                WaitFor::Voice => {
                    let playing = self.audio.playing(2);
                    #[cfg(debug_assertions)]
                    if (confirm || !playing) && std::env::var_os("KID_SC3_EVENTS").is_some() {
                        eprintln!(
                            "SC3 voice wait member={} dialogue={} confirm={confirm} blocked={playing} position={}",
                            self.state.script(),
                            self.dialogue_id,
                            self.audio.position(2)
                        );
                    }
                    if playing {
                        return Ok(true);
                    }
                }
                WaitFor::Input if self.options.is_empty() => {
                    self.state.set_flag(6, false);
                    self.state.set_flag(7, false);
                    self.state.local(75, 0)?;
                    self.state.local(101, 8)?;
                    self.pad.consumed_wait();
                }
                _ => {}
            }
            waiting_at_entry = false;
            if self.boundary.clear.is_some() || self.pages.is_empty() {
                self.finish_group();
            }
            if let Some(address) = self.boundary.clear.take() {
                // A42D / 109A0 advance past 03, clear the surface and yield.
                self.state.set_task_fields(
                    id,
                    &[
                        (8, address.wrapping_add(1) as i32),
                        (75, 0),
                        (78, 0),
                        (79, 0),
                        (80, 0),
                    ],
                )?;
                #[cfg(debug_assertions)]
                if std::env::var_os("KID_SC3_EVENTS").is_some() && self.audio.position(2) > 0.0 {
                    eprintln!(
                        "SC3 clear member={} dialogue={} confirm={confirm} playing={} seconds={}",
                        self.state.script(),
                        self.dialogue_id,
                        self.audio.playing(2),
                        self.audio.position(2)
                    );
                }
                self.audio.clear_voice();
                self.message.clear();
                self.reveal = Reveal::default();
                self.boundary.wait = WaitFor::AfterClear;
                return Ok(true);
            }
            if self.pages.is_empty() {
                return self.end_dialogue_turn();
            }
            self.show_page()?;
        }
        Ok(true)
    }

    fn end_dialogue_turn(&mut self) -> std::io::Result<bool> {
        if !self.options.is_empty() {
            let line = &self.options[self.choice];
            self.history
                .append_choice(self.encoding, &self.options, self.choice, self.style);
            self.controls.remember(line);
            self.choice_committed = true;
            self.state.set(0, self.choice as i32 + 1)?;
            self.state.set(86, 0)?;
            self.choice = 0;
            self.dismiss_choices();
            self.options.clear()
        }
        self.boundary = Default::default();
        self.dialogue_owner = None;
        self.dialogue_mode(false)?;
        Ok(true)
    }
}
