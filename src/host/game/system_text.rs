use super::{Game, Image};
use std::io;

// Both PC renderers advance by encoded bytes in the active ANSI code page.
pub(super) fn columns(codec: &'static encoding_rs::Encoding, ch: char) -> i32 {
    if ch.is_ascii()
        || (codec == encoding_rs::SHIFT_JIS && ('\u{ff61}'..='\u{ff9f}').contains(&ch))
        || (codec == encoding_rs::GBK && ch == '€')
    {
        1
    } else {
        2
    }
}
impl Game {
    pub(super) fn system_text(
        &mut self,
        im: &mut Image,
        text: &str,
        [left, y, advance, size]: [usize; 4],
    ) -> io::Result<()> {
        self.tinted_text(
            im,
            text,
            [left, y, advance, size].map(|n| n as i32),
            Some(self.typography.color(2)),
            None,
        )
    }
    pub(super) fn choice_text(&mut self, im: &mut Image, text: &str, x: i32) -> io::Result<()> {
        let cell = self.typography.cell(0);
        let size = cell.height - 2;
        self.tinted_text(
            im,
            text,
            [x, size - 2, cell.half * 2, size],
            Some(self.typography.color(2)),
            Some(0),
        )
    }
    // C1E4 / 12704 use font 2 with a -1 shadow. D6F8 and D723
    // use font 0 and pass literal COLORREFs for the five preview rows.
    pub(super) fn slot_text(
        &mut self,
        im: &mut Image,
        text: &str,
        top: usize,
        preview: Option<usize>,
    ) -> io::Result<()> {
        let style = if preview.is_some() { 0 } else { 2 };
        let cell = self.typography.cell(style);
        let size = cell.height - 2;
        let shadow = preview.map(|row| super::typography::rgb(if row == 0 { 3 } else { 2 }));
        self.tinted_text(
            im,
            text,
            [0, top as i32 + size - 2, 2 * cell.half, size],
            shadow,
            Some(style),
        )
    }
    fn tinted_text(
        &mut self,
        im: &mut Image,
        text: &str,
        [left, y, advance, size]: [i32; 4],
        shadow: Option<[u8; 3]>,
        style: Option<usize>,
    ) -> io::Result<()> {
        let mut pen = left;
        let mut run = Vec::new();
        for ch in text.chars() {
            let glyph = self.typography.glyph(&mut self.font, ch, style, size)?;
            run.push((pen, glyph));
            pen += columns(self.encoding, ch) * advance / 2;
            if pen >= im.w as i32 {
                break;
            }
        }
        // A810 / 10D60 draw a full shadow run before the foreground.
        for (offset, color) in shadow
            .into_iter()
            .map(|c| (2, c))
            .chain([(0, [255, 255, 255])])
        {
            for (x, glyph) in &run {
                let base_x = *x + glyph.origin.0;
                let base_y = y - size + 2 + glyph.origin.1;
                for (pos, &a) in glyph.mask.iter().enumerate() {
                    if a == 0 {
                        continue;
                    }
                    let x = base_x + offset + (pos % glyph.width) as i32;
                    let y = base_y + offset + (pos / glyph.width) as i32;
                    if !(0..im.w as i32).contains(&x) || !(0..im.h as i32).contains(&y) {
                        continue;
                    }
                    let at = (y as usize * im.w + x as usize) * 4;
                    let pixel = &mut im.rgba[at..at + 4];
                    for (dst, channel) in pixel[..3].iter_mut().zip(color) {
                        *dst = if self.extended {
                            channel
                        } else {
                            (u16::from(channel) * u16::from(a) / 255) as u8
                        };
                    }
                    pixel[3] = if self.extended { a } else { 0 };
                }
            }
        }
        Ok(())
    }
}

impl Game {
    pub(super) fn paint_review(
        &mut self,
        im: &mut Image,
        lines: &[super::super::history::ReviewLine],
        top: usize,
        spacing: usize,
    ) -> io::Result<()> {
        for (i, line) in lines.iter().enumerate() {
            let shadow = Some(self.typography.color(line.color));
            let cell = self.typography.cell(line.style);
            // 8D6A / F24C and C899 center the original bytes in
            // a 720-pixel strip, with separate 30-pixel star cells.
            let width = line.encoded_len as i32 * 15;
            let left = if line.centered { (720 - width) / 2 } else { 0 };
            let size = cell.height - 2;
            let y = (top + i * spacing) as i32 + size - 2;
            let mut draw = |x, text: &str| {
                self.tinted_text(
                    im,
                    text,
                    [x, y, cell.half * 2, size],
                    shadow,
                    Some(line.style),
                )
            };
            if line.centered {
                draw(left - 30, "★")?;
            }
            draw(left, &line.text)?;
            if line.centered {
                draw(left + width, "★")?;
            }
        }
        Ok(())
    }
    pub(super) fn review_command(&mut self, mode: i32) -> io::Result<()> {
        match mode {
            0 => {
                // SAFETY: GetSystemTime returns a SYSTEMTIME by value.
                let utc = unsafe { windows::Win32::System::SystemInformation::GetSystemTime() };
                let name = format!("review{}", utc.wHour % 4);
                let bg = super::image(&mut self.system, name.as_bytes())?;
                self.surfaces.install(28, bg, 0, &[])?;
                if let Ok(key) = super::image(&mut self.system, b"meskey") {
                    self.surfaces.install(30, key, 1, &[30, 0, 30, 0])?;
                } else {
                    self.missing.record("SC3 review key", 0x1025, None)
                }
                // 89FE / 8A28 load both streams once. Scrolling uses the
                // same buffers until 8AE0 / EFC0 releases them.
                let history = self.history.clone();
                let lines = history.line_count();
                self.review_history = Some(history);
                self.state.set(94, lines as i32)?;
                self.state.set(95, lines.saturating_sub(16) as i32)?;
            }
            1 => {}
            2 => {
                self.review_history = None;
                for slot in 28..=30 {
                    self.surfaces.remove(slot)
                }
                return Ok(());
            }
            _ => return Ok(()),
        }
        let Some(history) = &self.review_history else {
            return Ok(());
        };
        // 8CFE / F1E2 use the guest's unsigned line limit, which
        // may change independently from the scroll position.
        let limit = self.state.get(94)? as u32;
        let first = self.state.get(95)? as u32;
        let count = limit.saturating_sub(first).min(16);
        let lines = if count == 0 {
            Vec::new()
        } else {
            history.review(self.encoding, first as usize, count as usize)?
        };
        let mut strip = Image {
            w: 720,
            h: 512,
            rgba: vec![0; 720 * 512 * 4],
        };
        self.paint_review(&mut strip, &lines, 0, 32)?;
        self.surfaces.install(29, strip, 0, &[])
    }
}
