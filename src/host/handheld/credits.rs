use crate::{bip::Scene, invalid};
use std::io;

struct Line {
    align: u8,
    style: u8,
    text: String,
}
#[derive(Default)]
pub(super) struct Credits {
    lines: Vec<Line>,
    ticks: u32,
    duration: u32,
}
impl Credits {
    pub(super) fn load(scene: &Scene<'_>, cmd: &[u8]) -> io::Result<Self> {
        let duration = u32::from(u16::from_le_bytes([cmd[2], cmd[3]])) * 60;
        let at = crate::word(&cmd[4..]);
        let mut data = scene.bytes().get(at..).ok_or_else(invalid)?;
        let mut lines = Vec::new();
        while lines.len() < 512 {
            if data.first() == Some(&255) {
                break;
            }
            let row = data.get(..4).ok_or_else(invalid)?;
            let offset = usize::from(u16::from_le_bytes([row[2], row[3]]));
            let text = scene.string(offset)?;
            lines.push(Line {
                align: row[0],
                style: row[1],
                text: encoding_rs::SHIFT_JIS
                    .decode_without_bom_handling(text)
                    .0
                    .into_owned(),
            });
            data = &data[4..];
        }
        if !lines.is_empty() && duration == 0 {
            return Err(invalid());
        }
        Ok(Self {
            lines,
            ticks: 0,
            duration,
        })
    }
    pub(super) fn active(&self) -> bool {
        !self.lines.is_empty() && self.ticks <= self.duration
    }
    fn position(&self) -> i32 {
        let distance = 0x1c00 + 0x1a0 * self.lines.len() as i64;
        (0x1c00 - (distance * i64::from(self.ticks) / i64::from(self.duration))) as i32 >> 4
    }
    pub(super) fn tick(&mut self) -> bool {
        if !self.active() {
            return false;
        }
        let before = self.position();
        self.ticks += 1;
        !self.active() || before != self.position()
    }
    pub(super) fn draw(
        &self,
        pixels: &mut [u8],
        font: &mut super::super::font::Face,
    ) -> io::Result<()> {
        if !self.active() {
            return Ok(());
        }
        let mut line = vec![0u8; 480 * 20 * 4];
        for (i, row) in self.lines.iter().enumerate() {
            let y = self.position() + 26 * i as i32;
            if y > 448 {
                break;
            }
            if y < -24 || row.text.is_empty() {
                continue;
            }
            let width = row
                .text
                .chars()
                .map(|ch| {
                    font.glyph(ch, 15)
                        .map(|(m, _)| m.advance_width.round() as i32)
                })
                .sum::<io::Result<i32>>()?;
            let left = match row.align {
                1 => (480 - width) / 2,
                2 => 432 - width,
                _ => 48,
            };
            line.fill(0);
            super::super::paint_lines(&mut line, 480, font, &row.text, [left, 15, 20, 0, 15])?;
            let alpha = (y + 24).min(448 - y).clamp(0, 64) as u32;
            let tone = if row.style == 0 { 0 } else { 255 };
            for (r, src) in line.as_chunks::<1920>().0.iter().enumerate() {
                let screen_y = y * 272 / 448 + r as i32;
                if !(0..272).contains(&screen_y) {
                    continue;
                }
                let start = screen_y as usize * 1920;
                for (a, b) in src
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(pixels[start..].as_chunks_mut::<4>().0)
                {
                    let opacity = u32::from(a[0]) * alpha / 64;
                    for c in &mut b[..3] {
                        *c = ((u32::from(*c) * (255 - opacity) + tone * opacity) / 255) as u8;
                    }
                }
            }
        }
        Ok(())
    }
}
