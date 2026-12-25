use crate::{Archive, bip, invalid, word};
use std::{io, path::Path};

/// Glyph pairs are interleaved in a single four-bit texel. The stride
/// comes from the block header, including unused bytes on narrow faces.
struct PairFont {
    data: Vec<u8>,
    metrics: usize,
    compact_ascii: bool,
    bitmaps: usize,
    count: usize,
    block: usize,
    w: usize,
    h: usize,
}
impl PairFont {
    fn parse(data: Vec<u8>) -> io::Result<Self> {
        if data.len() < 30 {
            return Err(invalid());
        }
        let metrics = word(&data[8..]);
        let len = word(&data[12..]);
        let bitmaps = word(&data[16..]);
        let bytes = word(&data[20..]);
        let block = u16::from_le_bytes([data[24], data[25]]) as usize;
        let w = data[27] as usize;
        let h = data[28] as usize;
        if block == 0
            || h == 0
            || w == 0
            || !block.is_multiple_of(h)
            || block / h < w.div_ceil(2)
            || metrics > data.len()
            || len > data.len() - metrics
            || bitmaps > data.len()
            || bytes > data.len() - bitmaps
        {
            return Err(invalid());
        }
        let count = (len / 2).min(bytes / block * 2);
        let mut face = Self {
            compact_ascii: false,
            data,
            metrics,
            bitmaps,
            count,
            block,
            w,
            h,
        };
        face.compact_ascii = face.has_compact_metrics();
        Ok(face)
    }
    fn index(&self, ch: char) -> Option<usize> {
        let mut buf = [0; 4];
        let (bytes, _, loss) = encoding_rs::SHIFT_JIS.encode(ch.encode_utf8(&mut buf));
        if loss {
            return None;
        }
        let n = match bytes.as_ref() {
            [b @ 32..=126] => 751 + usize::from(*b - 32),
            [a, b] if (64..=252).contains(b) && *b != 127 => {
                let row = match a {
                    129..=159 => a - 129,
                    224..=239 => a - 224 + 31,
                    _ => return None,
                };
                usize::from(row) * 188 + usize::from(*b - 64 - u8::from(*b > 127))
            }
            _ => return None,
        };
        (n < self.count).then_some(n)
    }
    fn has_compact_metrics(&self) -> bool {
        let pair = |ch| {
            self.index(ch).map(|id| {
                let at = self.metrics + 2 * id;
                (self.data[at], self.data[at + 1])
            })
        };
        pair(' ') == Some((0, 0)) && pair('.') == Some((2, 1)) && pair('i') == Some((4, 3))
    }
    fn coverage(&self, id: usize, x: usize, y: usize) -> u8 {
        let start = self.bitmaps + (id / 2) * self.block;
        let packed = self.data[start + y * (self.block / self.h) + x / 2];
        // 59864 selects one of the two 16-entry CLUTs by glyph parity.
        let index = (packed >> (4 * (x % 2) + 2 * (id % 2))) & 3;
        [0, 255, 192, 96][usize::from(index)]
    }
    fn raster(&self, ch: char, size: usize) -> Option<(fontdue::Metrics, Vec<u8>)> {
        let id = self.index(ch)?;
        let left = self.data[self.metrics + id * 2] as usize;
        let right = self.data[self.metrics + id * 2 + 1] as usize;
        let mut alpha = Vec::with_capacity(size * size);
        for y in 0..size {
            for x in 0..size {
                alpha.push(self.coverage(id, x * self.w / size, y * self.h / size));
            }
        }
        let advance = if ch.is_ascii() && right > left {
            (right - left + 1).min(self.w)
        } else {
            self.w
        };
        let metrics = fontdue::Metrics {
            width: size,
            height: size,
            advance_width: (advance * size) as f32 / self.w as f32,
            ..Default::default()
        };
        Some((metrics, alpha))
    }
    // 5E5A4 selects linear filtering. Sample texel centers using the
    // original 12-bit scale, before rounding the destination extent.
    fn filtered(&self, id: usize, scale: usize) -> (fontdue::Metrics, Vec<u8>) {
        let axis = |extent: usize| {
            let count = ((extent * scale + 2048) / 4096).max(1);
            (0..count)
                .map(|i| {
                    let pos = ((2 * i + 1) * 2048 * 256 / scale)
                        .saturating_sub(128)
                        .min((extent - 1) * 256);
                    (
                        pos / 256,
                        (pos / 256 + 1).min(extent - 1),
                        (pos % 256) as u32,
                    )
                })
                .collect::<Vec<_>>()
        };
        let xs = axis(self.w);
        let ys = axis(self.h);
        let mut mask = Vec::with_capacity(xs.len() * ys.len());
        for &(y0, y1, fy) in &ys {
            for &(x0, x1, fx) in &xs {
                let row = |y| {
                    u32::from(self.coverage(id, x0, y)) * (256 - fx)
                        + u32::from(self.coverage(id, x1, y)) * fx
                };
                mask.push(((row(y0) * (256 - fy) + row(y1) * fy + 32768) >> 16) as u8);
            }
        }
        (
            fontdue::Metrics {
                width: xs.len(),
                height: ys.len(),
                advance_width: xs.len() as f32,
                ..Default::default()
            },
            mask,
        )
    }
}
#[derive(Default)]
pub(super) struct Face {
    original: Option<PairFont>,
    system: Option<fontdue::Font>,
    pub scale: u16,
    pub centered: bool,
    pub japanese: bool,
    pub simsun: bool,
    pub handheld_style: u8,
}
impl Face {
    pub(super) fn compact_ascii(&self) -> bool {
        self.original
            .as_ref()
            .is_some_and(|face| face.compact_ascii)
    }

    pub fn handheld(root: &Path) -> io::Result<Self> {
        let mut archive = Archive::open(root.join("etc.afs"))?;
        let mut original = None;
        for i in 0..archive.entries().len() {
            let name = &archive.entries()[i].name;
            if !name.to_ascii_lowercase().ends_with(b".fop") {
                continue;
            }
            let Ok(data) = bip::decompress(&archive.read(i)?) else {
                continue;
            };
            let Ok(face) = PairFont::parse(data) else {
                continue;
            };
            if face.h == 16 {
                original = Some(face);
                break;
            }
        }
        Ok(Self {
            original,
            handheld_style: 2,
            japanese: true,
            ..Self::default()
        })
    }
    // 5FCA8 advances by the scaled inclusive ink bounds with a
    // separate margin on each side. Keep the bitmap origin independent.
    pub(super) fn spaced_glyph(
        &mut self,
        ch: char,
        scale: i32,
        margin: i32,
    ) -> io::Result<(fontdue::Metrics, Vec<u8>)> {
        let scale = scale.clamp(1, 16384);
        let scaled = |value: i32| value * scale / 4096;
        if let Some(face) = &self.original
            && let Some(id) = face.index(ch)
        {
            let (mut metrics, mask) = face.filtered(id, scale as usize);
            let pos = face.metrics + id * 2;
            let left = i32::from(face.data[pos]);
            let right = i32::from(face.data[pos + 1]);
            // The English ULJM05433 face uses exclusive ASCII spans.
            // Narrow glyphs can encode right = left - 1. Retain signed
            // bearings and the fixed margins instead of falling back to 16.
            let compact = ch.is_ascii() && face.compact_ascii;
            if left <= right + i32::from(compact) && right <= face.w as i32 {
                metrics.xmin -= scaled(left) + margin;
                metrics.advance_width =
                    (scaled(right - left + i32::from(!compact)) + 2 * margin) as f32;
            }
            return Ok((metrics, mask));
        }
        self.glyph(ch, ((16 * scale + 2048) / 4096).max(1))
    }
    pub fn glyph(&mut self, ch: char, size: i32) -> io::Result<(fontdue::Metrics, Vec<u8>)> {
        if let Some(glyph) = self
            .original
            .as_ref()
            .and_then(|f| f.raster(ch, size as usize))
        {
            return Ok(glyph);
        }
        #[cfg(not(windows))]
        if self.system.is_none() {
            let bytes = include_bytes!("../../Resources/NotoSansJP-Variable.ttf");
            self.system = Some(
                fontdue::Font::from_bytes(&bytes[..], Default::default())
                    .map_err(io::Error::other)?,
            );
        }
        #[cfg(windows)]
        if self.system.is_none() {
            let folder = std::env::var_os("WINDIR").ok_or_else(invalid)?;
            let candidates = if self.simsun {
                ["simsun.ttc", "msyh.ttc", "msgothic.ttc"]
            } else if self.japanese {
                ["msgothic.ttc", "msyh.ttc", "simsun.ttc"]
            } else {
                ["simsun.ttc", "msyh.ttc", "msgothic.ttc"]
            };
            for file in candidates {
                let Ok(bytes) = std::fs::read(Path::new(&folder).join("Fonts").join(file)) else {
                    continue;
                };
                if let Ok(font) = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default())
                {
                    self.system = Some(font);
                    break;
                }
            }
        }
        self.system
            .as_ref()
            .map(|f| f.rasterize(ch, size as f32))
            .ok_or_else(invalid)
    }
}

pub(super) fn draw_clock(
    font: &mut Face,
    pixels: &mut [u8],
    stride: usize,
    text: &str,
) -> io::Result<()> {
    let mut x = stride.saturating_sub(8 + text.chars().count() * 16);
    for ch in text.chars() {
        let (m, alpha) = font.glyph(ch, 16)?;
        for (i, a) in alpha.into_iter().enumerate() {
            let col = x + i % m.width;
            if col >= stride {
                continue;
            }
            let index = ((8 + i / m.width) * stride + col) * 4;
            if let Some(rgb) = pixels.get_mut(index..index + 3) {
                for c in rgb {
                    *c += (((255 - *c) as u16 * u16::from(a)) / 255) as u8;
                }
            }
        }
        x += m.advance_width.round() as usize;
    }
    Ok(())
}

pub(super) fn clock_label(hour: i32, minute: i32) -> Option<String> {
    if !(0..24).contains(&hour) || !(0..60).contains(&minute) {
        return None;
    }
    Some(format!(
        "{}{:02}：{minute:02}",
        if hour >= 12 { "ＰＭ" } else { "ＡＭ" },
        hour % 12
    ))
}
