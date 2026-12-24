//! Incremental BIP selection (20..24) and table selection (25/62/72/73).
use super::Player;
use crate::{invalid, scene::ChoiceOutcome};
use std::io;

// 116A0/116BC advance the notice for six ticks in each direction.
// The script already has its result when confirmation is requested.
#[derive(Default)]
pub(super) struct EventNotice {
    step: u8,
    closing: bool,
}
impl EventNotice {
    pub(super) fn closing(&self) -> bool {
        self.closing
    }
    pub(super) fn animating(&self) -> bool {
        self.closing || self.step < 6
    }
    pub(super) fn tick(&mut self, confirm: bool) -> bool {
        if self.closing {
            if self.step == 0 {
                return false;
            }
            self.step -= 1;
        } else {
            self.closing = confirm;
            self.step = (self.step + 1).min(6);
        }
        true
    }
}
// 3994 binds descriptors 23..26, 32 and 35 from the shared TEX bank.
#[derive(Default)]
pub(super) struct ChoiceArt {
    gauge: Option<super::Image>,
    base: Option<super::Image>,
    colors: [Option<super::Image>; 3],
    check: Option<super::Image>,
    pointer: Option<super::Image>,
}
impl ChoiceArt {
    // 630C8: the 384-pixel fill excludes both five-pixel caps.
    // Only the center four source columns stretch as time elapses.
    fn draw_gauge(&self, pixels: &mut [u8], x: i32, y: i32, elapsed: u16) {
        let filled = 384 * (180 - usize::from(elapsed.min(180))) / 180;
        let Some(sheet) = &self.gauge else {
            if (0..272).contains(&y) {
                for px in pixels.as_chunks_mut::<1920>().0[y as usize]
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .skip(x as usize)
                    .take(filled)
                {
                    *px = [125, 210, 255, 255];
                }
            }
            return;
        };
        let mut segment = |start: usize, width: usize, src: usize, cols: usize, full: bool| {
            super::sampling::sprite(
                sheet,
                pixels,
                [src as i32, if full { 16 } else { 0 }, cols as i32, 16],
                [(x + start as i32) * 16, y * 16, width as i32 * 16, 9 * 16],
                [255; 4],
            );
        };
        segment(0, 5, 0, 5, filled != 0);
        segment(5, filled, 5, 4, true);
        segment(5 + filled, 384 - filled, 5, 4, false);
        segment(389, 5, 9, 5, filled == 384);
    }

    pub(super) fn load(bundle: &[u8]) -> Self {
        let picture = |id, w, h| {
            super::screens::picture(bundle, id)
                .ok()
                .filter(|im| im.w == w && im.h == h)
        };
        Self {
            gauge: super::screens::atlas(bundle, 11)
                .ok()
                .filter(|v| (v.w, v.h) == (14, 32)),
            base: picture(24, 384, 24),
            colors: [25, 42, 45].map(|id| picture(id, 384, 24)),
            check: picture(26, 16, 16),
            pointer: picture(27, 16, 16).or_else(|| picture(27, 12, 12)),
        }
    }
}

#[derive(Default)]
pub(super) struct Selection {
    pub(super) check: Option<usize>,
    pub(super) manual: bool,
    elapsed: u16,
    labels: Vec<String>,
    entries: Vec<Option<(usize, u32)>>,
    view: u8,
    transition_tick: u8,
    slides: Vec<super::screens::PageSlide>,
    focus: super::focus::Focus,
    runs: Vec<super::panel::TextRun>,
    pub(super) focused: bool,
    pub(super) staged: bool,
    pub(super) system: bool,
}

pub(super) fn decode(bytes: &[u8]) -> String {
    let bytes = bytes
        .strip_prefix(&[0x81, 0x9b])
        .or_else(|| bytes.strip_prefix(&[0x81, 0x7e]))
        .unwrap_or(bytes);
    encoding_rs::SHIFT_JIS
        .decode_without_bom_handling(bytes)
        .0
        .into_owned()
}
impl Selection {
    pub(super) fn label(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.labels.len() >= 32 {
            return Err(invalid());
        }
        self.labels.push(decode(bytes));
        Ok(())
    }
    pub(super) fn entry(&mut self, bytes: &[u8]) -> io::Result<()> {
        let slot = if bytes[1] == 255 {
            self.entries.len()
        } else {
            usize::from(bytes[1])
        };
        let label = if bytes[2] == 255 {
            self.labels.len()
        } else {
            usize::from(bytes[2])
        };
        if slot >= 32 || label >= 32 {
            return Err(invalid());
        }
        self.entries.resize(self.entries.len().max(slot + 1), None);
        self.entries[slot] = Some((label, crate::word(&bytes[4..]) as u32));
        Ok(())
    }
    pub(super) fn view(&mut self, mode: u8) {
        self.view = mode;
        self.transition_tick = 0;
        if mode == 2 || mode == 0 {
            self.focused = false;
            self.focus = Default::default();
            self.runs.clear();
            self.slides.clear();
        }
    }
}
impl Player {
    pub(in crate::host) fn choice_transition(&self) -> bool {
        !self.options.is_empty() && matches!(self.selection.view, 2 | 3)
    }
    fn transition_length(&self) -> u8 {
        if self.message.primary().mode == 5 {
            30
        } else {
            6
        }
    }
    // 1AE90 selects a six- or thirty-tick transition. 1C05C polls
    // controls only in state 1. The owner remains parked until state 0.
    pub(super) fn choice_ready(
        &mut self,
        confirm: bool,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> bool {
        if self.selection.system {
            return confirm && self.selection.focused;
        }
        if self.choice_transition() {
            if self.selection.transition_tick < self.transition_length() {
                self.selection.transition_tick += 1;
                return false;
            }
            if self.selection.view == 3 {
                return true;
            }
            self.selection.view(1);
            return false;
        }
        if confirm && !self.selection.focused {
            if let Some(cancel) = cancel {
                self.system_feedback(11, cancel);
            }
            return false;
        }
        if confirm || self.auto_choose() {
            if let Some(cancel) = cancel {
                self.system_feedback(5, cancel);
            }
            self.selection.view(3);
        }
        false
    }
    pub(super) fn staged_choice(&mut self, dest: u16) -> io::Result<bool> {
        self.dest = dest;
        for (index, entry) in self.selection.entries.iter().enumerate() {
            let Some((label, target)) = entry else {
                continue;
            };
            let text = self.selection.labels.get(*label).ok_or_else(invalid)?;
            self.options.push(text.clone());
            self.results.push(ChoiceOutcome {
                index: index as i16,
                target: Some(*target as usize),
                marker: u16::MAX,
            });
        }
        self.selection.staged = true;
        if self.selection.view == 2 {
            self.choice = 0;
        }
        if self.options.is_empty() {
            self.vm.registers.write(dest, -1)?;
            self.selection = Selection::default();
            return Ok(false);
        }
        Ok(true)
    }
    fn checked_row(&self) -> Option<usize> {
        let value = self.checks[self.selection.check?].checked_sub(1)?;
        self.results
            .iter()
            .position(|r| r.index == i16::from(value))
    }
    pub(super) fn toggle_check(&mut self) {
        if !self.selection.focused {
            return;
        }
        if let Some(slot) = self.selection.check
            && let Some(row) = self.results.get(self.choice)
            && let Ok(index) = u8::try_from(row.index)
            && let Some(value) = index.checked_add(1)
        {
            self.checks[slot] = if self.checks[slot] == value { 0 } else { value };
            self.selection.elapsed = 0;
            self.selection.manual = false;
        }
    }
    pub(in crate::host) fn auto_choice_pending(&self) -> bool {
        self.quick.selected.is_none()
            && self.options.len() > 1
            && !self.selection.staged
            && !self.selection.system
            && !self.selection.manual
            && self.auto_active()
            && match self.settings.select_auto {
                1 => self.checked_row().is_some(),
                2 | 3 => true,
                _ => false,
            }
    }
    pub(super) fn auto_choose(&mut self) -> bool {
        if !self.auto_choice_pending() {
            return false;
        }
        // 1B0C8 draws the gauge from a 180-frame span.
        self.selection.elapsed = self.selection.elapsed.saturating_add(1).min(180);
        if self.selection.elapsed < 180 {
            return false;
        }
        let index = if self.settings.select_auto == 1 {
            let Some(i) = self.checked_row() else {
                return false;
            };
            i
        } else {
            let mut pool = Vec::new();
            if self.settings.select_auto == 3 {
                for (i, row) in self.results.iter().enumerate() {
                    if row.marker >> 12 <= 1
                        && !self.read.contains(&(self.vm.member, row.marker | 0x2000))
                    {
                        pool.push(i);
                    }
                }
            }
            if pool.is_empty() {
                pool.extend(0..self.results.len());
            }
            pool[self.vm.next_random() as usize % pool.len()]
        };
        self.choice = index;
        self.selection.focused = true;
        true
    }
    pub(super) fn finish_choice(&mut self) -> io::Result<()> {
        let result = *self.results.get(self.choice).ok_or_else(invalid)?;
        #[cfg(test)]
        if std::env::var_os("KID_CHAPTER_AUDIT").is_some() {
            eprintln!(
                "selection {}:{} options={} index={} marker={} seen={}",
                self.vm.member,
                self.vm.pc,
                self.options.len(),
                result.index,
                result.marker,
                self.read
                    .contains(&(self.vm.member, result.marker | 0x2000))
            );
        }
        self.vm.choose(&self.scene.view(), self.dest, result)?;
        if self.selection.staged || (self.options.len() > 1 && result.marker != u16::MAX) {
            let seen = if !self.selection.staged && result.marker >> 12 <= 1 {
                !self.read.insert((self.vm.member, result.marker | 0x2000))
            } else {
                false
            };
            self.begin_trace(None)?;
            self.trace
                .entry(4 + u8::from(seen), &self.options[self.choice]);
        }
        if self.selection.staged || self.selection.system {
            self.selection = Selection::default()
        } else {
            self.message.clear()
        }
        self.selection.check = None;
        self.selection.manual = false;
        self.selection.elapsed = 0;
        self.selection.view(0);
        self.choice = 0;
        self.options.clear();
        self.results.clear();
        Ok(())
    }
}

const PAGE: usize = 10;
const SPACING: i32 = 24;
impl Player {
    fn standard_choice(&self) -> bool {
        !self.selection.system && !matches!(self.message.primary().mode, 4 | 5)
    }
    pub(in crate::host) fn choice_pulse(&self) -> bool {
        !self.selection.system && self.selection.focused && !self.options.is_empty()
    }
    fn special_choice(&self) -> bool {
        !self.selection.system && matches!(self.message.primary().mode, 4 | 5)
    }
    fn special_spacing(&self) -> i32 {
        32.min(128 / self.options.len().max(1) as i32)
    }
    fn choice_area(&self) -> (usize, usize, i32) {
        if self.standard_choice() {
            let count = self.options.len().min(14);
            let first = self
                .choice
                .saturating_sub(count / 2)
                .min(self.options.len() - count);
            return (first, count, 126 - 9 * count as i32);
        }
        if self.special_choice() {
            let count = self.options.len();
            return (
                0,
                count,
                126 - self.special_spacing() * count as i32 / 2 - 4,
            );
        }
        let count = self.options.len().min(PAGE);
        let first = self
            .choice
            .saturating_sub(PAGE / 2)
            .min(self.options.len() - count);
        (first, count, (272 - count as i32 * SPACING) / 2)
    }
    pub(super) fn pick_choice(&self, x: i32, y: i32) -> Option<usize> {
        let (first, count, top) = self.choice_area();
        if !(0..480).contains(&x) || !(0..272).contains(&y) {
            return None;
        }
        if self.special_choice() {
            let row = (y - top + 4).div_euclid(self.special_spacing().max(1));
            if !(0..count as i32).contains(&row) {
                return None;
            }
            let shift = self
                .selection
                .slides
                .get(row as usize)
                .map_or(0, |slide| slide.position());
            return (40 + shift..424 + shift)
                .contains(&x)
                .then_some(row as usize);
        }
        let spacing = if self.standard_choice() { 18 } else { SPACING };
        if !(0..480).contains(&x) || y < top || y >= top + count as i32 * spacing {
            return None;
        }
        Some(first + ((y - top) / spacing) as usize)
    }
    // 1AF30 sizes the window from the widest label. 1B140 places
    // each row relative to the total line count, in 18-pixel steps.
    fn paint_standard_choices(
        &mut self,
        pixels: &mut [u8],
        first: usize,
        count: usize,
        top: i32,
    ) -> io::Result<()> {
        let width = self
            .selection
            .runs
            .iter()
            .map(|run| run.width + 16)
            .max()
            .unwrap_or(90)
            .clamp(90, 480);
        let height = count as i32 * 18;
        let tick = i32::from(self.selection.transition_tick.min(self.transition_length()));
        let factor = match self.selection.view {
            2 => tick * 32 / 6,
            3 => (6 - tick) * 32 / 6,
            _ => 32,
        };
        self.scroll_art.window(
            pixels,
            [(480 - width) / 2, top, width, height],
            factor,
            self.settings.window_alpha,
        );
        if self.choice_transition() {
            return Ok(());
        }
        let checked = self.checked_row();
        for i in first..first + count {
            let run = &self.selection.runs[i];
            let x = (480 - run.width) / 2;
            let y = top + (i - first) as i32 * 18;
            let marker = self.results[i].marker;
            let seen = self.settings.mark_choices
                && marker >> 12 <= 1
                && self.read.contains(&(self.vm.member, marker | 0x2000));
            let colors = if seen {
                [96, 255, 192, 255]
            } else {
                [255, 255, 32, 255]
            };
            run.draw(pixels, (x, y), colors);
            if self.selection.focused && i == self.choice {
                self.selection.focus.draw(
                    pixels,
                    [x - 4, y, run.width + 4, 18],
                    [0, 255, 255],
                    self.display_frame,
                );
            }
            if checked == Some(i) {
                super::super::paint_lines(
                    pixels,
                    480,
                    &mut self.font,
                    "○",
                    [(x - 22).max(0), y + 16, 18, 0, 16],
                )?;
            }
        }
        if self.auto_choice_pending() {
            self.scroll_art.choices.draw_gauge(
                pixels,
                120,
                106 + 32 * count as i32,
                self.selection.elapsed,
            );
        }
        Ok(())
    }
    // 1B330 lays out independent strips. Only the selected strip
    // remains in place during the first half of the closing animation.
    fn paint_special_choices(&mut self, pixels: &mut [u8], top: i32) {
        let spacing = self.special_spacing();
        let tick = i32::from(self.selection.transition_tick.min(30));
        let travel = super::motion::wave(tick * 16384 / 30, false) * 48 / 65536;
        let checked = self.checked_row();
        let art = &self.scroll_art.choices;
        if self.auto_choice_pending() && self.selection.view == 1 {
            art.draw_gauge(
                pixels,
                40,
                top + spacing * self.options.len() as i32 - 12,
                self.selection.elapsed,
            );
        }
        self.selection
            .slides
            .resize_with(self.options.len(), Default::default);
        for (i, run) in self.selection.runs.iter().enumerate() {
            let selected = self.selection.focused && self.choice == i;
            let (slide, alpha) = match self.selection.view {
                2 => (48 - travel, tick * 128 / 30),
                3 if selected => (0, 128 - (tick - 15).max(0) * 128 / 15),
                3 => (travel, 128 - tick.min(7) * 128 / 7),
                _ => (0, 128),
            };
            let offset = self.selection.slides[i].toward(if selected { -32 } else { 0 });
            let x = 64 + offset + slide;
            let y = top + i as i32 * spacing;
            let opacity = (alpha * 2).min(255) as u8;
            let compact = art.pointer.as_ref().is_some_and(|icon| icon.w == 12);
            let strip = (x - 24, y - 4);
            let rect = [0, 0, 384, 24];
            let border = |pixels: &mut [u8]| {
                if let Some(base) = &art.base {
                    base.region(pixels, 480, strip, rect, opacity);
                }
            };
            if !compact {
                border(pixels);
            }
            if let Some(Some(color)) = art.colors.get(self.message.primary().color as usize) {
                let tint = (alpha * i32::from(self.settings.window_alpha) / 128 * 2).min(255) as u8;
                // The 12px pointer sheet uses the same dim fill before
                // and after focus. Estimate from uncovered strip ends.
                let light = if compact { 158 } else { 255 };
                color.modulated_region(pixels, 480, strip, rect, [light, light, light, tint]);
            }
            if compact {
                border(pixels);
            }
            let marker = self.results[i].marker;
            let seen = self.settings.mark_choices
                && marker >> 12 <= 1
                && self.read.contains(&(self.vm.member, marker | 0x2000));
            let (ink, outline) = if seen {
                ([192, 192, 255], [32, 32, 64])
            } else {
                ([255; 3], [32; 3])
            };
            let a = if selected { opacity } else { alpha as u8 };
            run.draw_rgb(pixels, (x + 16, y), ink, outline, a, a);
            if checked == Some(i)
                && let Some(icon) = &art.check
            {
                icon.region(pixels, 480, (x - 38, y), [0, 0, 16, 16], opacity);
            }
            if selected && let Some(icon) = &art.pointer {
                let phase = (self.display_frame.wrapping_shl(16) as i32) / 60;
                let bounce = (super::motion::wave(phase, false) / 16384).abs();
                icon.region(
                    pixels,
                    480,
                    (x - 4 + bounce, y + 2),
                    [0, 0, icon.w, icon.h],
                    opacity,
                );
            }
        }
    }
    pub(super) fn paint_choices(&mut self, pixels: &mut [u8]) -> io::Result<()> {
        let (first, count, top) = self.choice_area();
        if !self.selection.system && self.selection.runs.len() != self.options.len() {
            self.selection.runs = self
                .options
                .iter()
                .map(|text| {
                    if matches!(self.message.primary().mode, 4 | 5) {
                        super::panel::TextRun::choice(&mut self.font, text)
                    } else {
                        super::panel::TextRun::new(&mut self.font, text, 0x1000)
                    }
                })
                .collect::<io::Result<_>>()?;
        }
        if self.special_choice() {
            self.paint_special_choices(pixels, top);
            return Ok(());
        }
        if self.standard_choice() {
            return self.paint_standard_choices(pixels, first, count, top);
        }
        for i in first..first + count {
            let y = top + (i - first) as i32 * SPACING;
            let selected = self.selection.focused && self.choice == i;
            let marker = self.results[i].marker;
            let seen = self.settings.mark_choices
                && marker >> 12 <= 1
                && self.read.contains(&(self.vm.member, marker | 0x2000));
            for row in pixels
                .as_chunks_mut::<1920>()
                .0
                .iter_mut()
                .skip(y as usize)
                .take((SPACING - 1) as usize)
            {
                for pixel in row.as_chunks_mut::<4>().0.iter_mut().take(468).skip(12) {
                    for (channel, bias) in pixel[..3].iter_mut().zip(if selected {
                        [36, 84, 128]
                    } else if seen {
                        [35, 32, 52]
                    } else {
                        [12, 20, 32]
                    }) {
                        *channel = *channel / 4 + bias;
                    }
                }
            }
            if self.checked_row() == Some(i) {
                for y in y + 7..y + 15 {
                    let start = y as usize * 1920 + 16 * 4;
                    for px in pixels[start..start + 32].as_chunks_mut::<4>().0 {
                        px.copy_from_slice(&[255, 205, 64, 255]);
                    }
                }
            }
            let label = &self.options[i];
            let size = (424 / label.chars().count().max(1) as i32).clamp(8, 16);
            super::super::paint_lines(
                &mut pixels[..((y + SPACING) as usize * 1920)],
                480,
                &mut self.font,
                label,
                [28, y + 18, SPACING, 20, size],
            )?;
        }
        Ok(())
    }
}

impl Player {
    pub(super) fn system_choice(
        &mut self,
        count: usize,
        dest: u16,
        mut labels: Vec<String>,
    ) -> io::Result<()> {
        if count == 0 {
            return Err(invalid());
        }
        if labels.len() < count {
            self.missing
                .record("BIP system choice labels", 0x5e, Some(count as i32));
        }
        self.cancel_skip();
        labels.resize(count, String::new());
        self.options = labels;
        self.results = (0..count)
            .map(|i| ChoiceOutcome {
                index: i as i16,
                target: None,
                marker: u16::MAX,
            })
            .collect();
        self.selection = Selection {
            system: true,
            focused: true,
            ..Default::default()
        };
        self.dest = dest;
        self.choice = 0;
        Ok(())
    }
}

/// The link service iterates 22 register slots. Only accept an unambiguous
/// permutation from the supplied ELF, never execute it or assume a file RVA.
fn link_order(root: &std::path::Path) -> io::Result<Vec<u16>> {
    const COUNT: usize = 22;
    let data = super::boot_data(root)?;
    let mut order = None;
    for row in data.as_chunks::<4>().0.windows(COUNT) {
        let mut seen = 0u32;
        for word in row {
            let index = u32::from_le_bytes(*word);
            if index >= COUNT as u32 || seen & (1 << index) != 0 {
                break;
            }
            seen |= 1 << index;
        }
        if seen == (1 << COUNT) - 1 {
            if order.is_some() {
                return Err(invalid());
            }
            order = Some(row.iter().map(|v| u32::from_le_bytes(*v) as u16).collect());
        }
    }
    order.ok_or_else(invalid)
}
impl Player {
    pub(super) fn start_link(&mut self, dest: u16, pc: usize) -> io::Result<()> {
        if self.locks.save == 0 {
            self.stage_record(pc)?;
        }
        self.cancel_skip();
        if self.link_order.is_none() {
            let root = self.movie_root.parent().ok_or_else(invalid)?;
            self.link_order = Some(link_order(root).unwrap_or_else(|_| {
                self.missing.record("BIP link order", 0x7d, None);
                (0..22).collect()
            }));
        }
        let order = self.link_order.as_ref().ok_or_else(invalid)?;
        for &index in order {
            if self.vm.registers.read(0x6000 + index) == 0 {
                continue;
            }
            self.options.push(format!("{:02}", index + 1));
            self.results.push(ChoiceOutcome {
                index: index as i16,
                target: None,
                marker: u16::MAX,
            });
        }
        if self.options.is_empty() {
            // The original selector returns -1 while no point is selected.
            self.vm.pc = pc;
            self.waiting = 1;
            return Ok(());
        }
        self.dest = dest;
        self.choice = 0;
        self.selection = Selection {
            staged: true,
            ..Default::default()
        };
        Ok(())
    }
    pub(super) fn event_prompt(&mut self, dest: u16, pc: usize) -> io::Result<bool> {
        let response = if self.vm.registers.read(dest) == 0 {
            0
        } else {
            self.settings.event_skip
        };
        if response == 1 {
            if self.locks.save == 0 {
                self.stage_record(pc)?;
            }
            self.cancel_skip();
            self.message.hidden = true;
            let title = encoding_rs::SHIFT_JIS
                .decode_without_bom_handling(&self.notices.saved_title)
                .0;
            self.caption = Some(format!("『{title}』\nはすでに見ていますのでスキップします"));
            self.event_notice = Some(EventNotice::default());
            self.waiting = 1;
        }
        if matches!(dest >> 14, 1 | 2) {
            self.vm.registers.write(dest, response.into())?;
        }
        Ok(response == 1)
    }
}
