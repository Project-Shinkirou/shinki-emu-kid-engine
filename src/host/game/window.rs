//! SC3 message window. The script owns both draw tasks and clears
//! global 53 after the transition. No host countdown is involved.
use super::super::image::PixelMode;
use super::{Game, Image, lookup};
use std::io;

impl Game {
    fn window_task(&self, register: i32, slot: i32) -> Option<i32> {
        let id = self.state.get(register).ok()?;
        (self.state.task_value(id, 35)? >> 16 == slot).then_some(id)
    }

    pub(super) fn window_managed(&self) -> bool {
        self.window_task(142, 5).is_some() || self.window_task(75, 6).is_some()
    }

    // 103C0/10400 and 16D40/16D80 retry even a matching request
    // while another task is changing visibility.
    pub(super) fn hide_dialogue(&mut self, hide: bool) -> io::Result<()> {
        // 5374 / BD14. These are task draw flags, distinct from the
        // script visibility request in 52. No new opening animation.
        let text = if self.extended {
            0x20008000
        } else {
            0x20020000
        };
        for (field, visible) in [(93, 0x30008000), (142, 0x20008000), (75, text)] {
            let task = self.state.get(field)?;
            if self.state.task_value(task, 7).is_some() {
                self.state
                    .set_task_fields(task, &[(0, if hide { 0 } else { visible })])?;
            }
        }
        self.state.set(141, i32::from(hide))
    }
    pub(super) fn window_request(&mut self, visible: bool) -> io::Result<bool> {
        let managed = self.window_managed();
        if self.state.get(53)? != 0 {
            if managed {
                return Ok(true);
            }
            // A direct slot restore can lack the script that clears 53.
            self.state.set(53, 0)?;
        }
        if (self.state.get(52)? != 0) == visible {
            return Ok(false);
        }
        self.set_window(visible)?;
        Ok(managed)
    }

    pub(super) fn ensure_window_image(&mut self) -> io::Result<()> {
        let style = self.state.get(54)?;
        if self.surfaces.image(5).is_none() || self.state.get(89)? != style {
            let name: &[u8] = if style == 0 { b"mess" } else { b"fullwin" };
            let idx = lookup(&self.system, name)?;
            let image = Image::decode_surface(&self.system.read(idx)?)?;
            self.surfaces.install_decoded(5, image, 0, &[])?;
            self.state.set(89, style)?;
        }
        Ok(())
    }

    pub(super) fn set_window(&mut self, visible: bool) -> io::Result<()> {
        if !visible && self.state.get(52)? == 0 {
            return Ok(());
        }
        if visible {
            self.ensure_window_image()?;
        }
        self.state.set(52, i32::from(visible))?;
        self.state.set(53, i32::from(self.window_managed()))
    }

    pub(super) fn open_window(&mut self) -> io::Result<()> {
        if self.state.get(52)? == 0 || self.surfaces.image(5).is_none() {
            self.set_window(true)?;
        }
        Ok(())
    }

    pub(super) fn draw_detached_window(&mut self, pixels: &mut [u8]) -> io::Result<bool> {
        if !self.options.is_empty() || self.panel.is_some() || self.state.get(52)? == 0 {
            return Ok(false);
        }
        if self.surfaces.image(5).is_none() {
            return Ok(false);
        }
        // The resident tasks are absent after direct slot restore. Use
        // the two layouts observed in the window task's opening branches.
        let full = self.state.get(89)? != 0;
        if self.window_task(142, 5).is_none() {
            let (x, y) = if full { (0, 0) } else { (24, 416) };
            self.surfaces.draw_whole(5, pixels, (x, y));
        }
        self.reveal
            .layer(
                &self.message,
                self.style,
                self.dialogue_owner.unwrap_or(self.state.task_id()),
                &self.typography,
                self.encoding,
            )
            .paint(
                pixels,
                &mut self.font,
                &self.state,
                (40, if full { 105 } else { 433 }),
                (self.surfaces.mode, self.surfaces.mode.level(256)),
            )?;
        Ok(true)
    }
    pub(super) fn text_task(&self) -> Option<i32> {
        if self.options.is_empty() && self.panel.is_none() {
            self.window_task(75, 6)
        } else {
            None
        }
    }
}

pub(super) struct TextLayer<'a> {
    pub encoding: &'static encoding_rs::Encoding,
    pub text: &'a str,
    placements: &'a [super::dialogue::Placement],
    pub styles: &'a [(usize, (i32, i32))],
    pub fallback: (i32, i32),
    pub owner: i32,
    pub typography: &'a super::typography::Typography,
}

impl super::dialogue::Reveal {
    pub(super) fn layer<'a>(
        &'a self,
        text: &'a str,
        fallback: (i32, i32),
        owner: i32,
        typography: &'a super::typography::Typography,
        encoding: &'static encoding_rs::Encoding,
    ) -> TextLayer<'a> {
        TextLayer {
            encoding,
            text: self.shown(text),
            styles: &self.styles,
            placements: &self.placements,
            fallback,
            owner,
            typography,
        }
    }
}

pub(super) fn draw_text(
    pixels: &mut [u8],
    font: &mut super::super::font::Face,
    layer: TextLayer<'_>,
    state: &crate::vm::State,
    id: i32,
    mode: PixelMode,
) -> io::Result<()> {
    let reg = |key| state.task_value(id, key).unwrap_or_default();
    let level = if reg(0) & 0x14000 == 0 { 256 } else { reg(36) };
    let opacity = (mode, mode.level(level));
    layer.paint(pixels, font, state, (reg(32) >> 16, reg(33) >> 16), opacity)
}

impl TextLayer<'_> {
    pub fn paint(
        &self,
        pixels: &mut [u8],
        font: &mut super::super::font::Face,
        state: &crate::vm::State,
        (left, top): (i32, i32),
        (mode, opacity): (PixelMode, u32),
    ) -> io::Result<()> {
        if self.text.is_empty() || opacity == 0 {
            return Ok(());
        }
        let local = |key| state.task_value(self.owner, key);
        let foreground = super::typography::rgb(local(72).unwrap_or(0xffffff) as u32);
        let shadowed = local(82).unwrap_or(1) != 0;
        let mut style = self.fallback;
        let mut runs = self.styles.iter().peekable();
        let mut cells = self.placements.iter().peekable();
        let mut draws = Vec::new();
        let mut column = 0i32;
        let mut row = 0i32;
        // A580 / 10AC0: output each double-byte cell at the script origin.
        // TextOutA receives the shadow at (+2,+2) and then the foreground.
        for (at, ch) in self.text.char_indices() {
            while runs.peek().is_some_and(|(start, _)| *start <= at) {
                if let Some((_, next)) = runs.next() {
                    style = *next
                }
            }
            if ch == '\n' {
                row += 1;
                column = 0;
                continue;
            }
            while cells.peek().is_some_and(|p| p.end <= at) {
                cells.next();
            }
            let (cx, cy, shadow, foreground, face, batch) = if let Some(p) = cells.peek() {
                (
                    p.column,
                    p.row,
                    p.shadow.map(super::typography::rgb),
                    super::typography::rgb(p.foreground),
                    p.font,
                    Some(p.batch),
                )
            } else {
                let cx = column;
                column += super::system_text::columns(self.encoding, ch);
                (
                    cx,
                    row,
                    shadowed.then(|| self.typography.color(style.1 as usize)),
                    foreground,
                    self.typography.resolve(style.0 as usize),
                    None,
                )
            };
            let cell = self.typography.cell_at(face);
            let x = left.saturating_add(cx.saturating_mul(cell.half));
            let y = top.saturating_add(cy.saturating_mul(cell.height));
            if x >= 800 || y >= 600 || x + 2 * cell.half + 2 < 0 || y + cell.height + 2 < 0 {
                continue;
            }
            let size = cell.height - 2;
            let glyph = self.typography.glyph_at(font, ch, Some(face), size)?;
            let (origin_x, origin_y) = (x + glyph.origin.0, y + glyph.origin.1);
            draws.push((batch, glyph, origin_x, origin_y, shadow, foreground));
        }
        // N A73A / A7A7 and D 10C77 / 10CE4 issue two loops per run.
        // Append text lacks SC3 placements and keeps its single-glyph passes.
        for run in draws.chunk_by(|a, b| a.0.is_some() && a.0 == b.0) {
            for offset in [2, 0] {
                for &(_, ref glyph, origin_x, origin_y, shadow, foreground) in run {
                    let color = if offset == 0 {
                        foreground
                    } else if let Some(color) = shadow {
                        color
                    } else {
                        continue;
                    };
                    for (index, &coverage) in glyph.mask.iter().enumerate() {
                        if coverage == 0 {
                            continue;
                        }
                        let px = origin_x + offset + (index % glyph.width) as i32;
                        let py = origin_y + offset + (index / glyph.width) as i32;
                        if !(0..800).contains(&px) || !(0..600).contains(&py) {
                            continue;
                        }
                        let dst = (py as usize * 800 + px as usize) * 4;
                        let alpha = mode.alpha(u32::from(coverage), opacity);
                        for (out, value) in pixels[dst..dst + 3].iter_mut().zip(color) {
                            *out =
                                ((u32::from(*out) * (255 - alpha) + u32::from(value) * alpha + 127)
                                    / 255) as u8;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
