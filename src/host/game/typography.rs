//! SC3 GDI text styles. The six LOGFONT records follow the shadow palette.
//! Guest pointers are only checked within the same initialized data section.
use super::companion::{self, value};
use std::{path::Path, sync::Arc};
#[cfg(windows)]
mod gdi;
#[cfg(not(windows))]
mod gdi {
    pub(crate) struct Glyph {
        pub width: usize,
        pub origin: (i32, i32),
        pub mask: Vec<u8>,
    }
    pub(super) struct Family {
        pub name: String,
    }
    pub(super) fn families() -> Vec<Family> {
        vec![Family {
            name: "Noto Sans JP".into(),
        }]
    }
    #[derive(Default)]
    pub(super) struct Fonts;
    impl Fonts {
        pub(super) fn install(&mut self, _: usize, _: &[u8; 64], _: &str) -> Option<i32> {
            None
        }
        pub(super) fn variant(
            &mut self,
            _: usize,
            _: usize,
            _: &Family,
            height: i32,
            _: i32,
        ) -> Option<i32> {
            Some(height)
        }
        // The caller rasterizes the chosen style with fontdue.
        pub(super) fn glyph(&self, _: usize, _: char) -> Option<std::sync::Arc<Glyph>> {
            None
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Cell {
    pub height: i32,
    pub half: i32,
}

pub(super) struct Typography {
    cells: [Cell; 6],
    colors: [u32; 9],
    pub simsun: bool,
    pub prompt_labels: Vec<Vec<u8>>,
    native: gdi::Fonts,
    families: Vec<gdi::Family>,
    chosen: [Option<usize>; 2],
    variants: std::collections::BTreeMap<usize, Cell>,
}
impl Default for Typography {
    fn default() -> Self {
        Self {
            cells: [30, 30, 16, 24, 24, 24].map(|height| Cell {
                height,
                half: height / 2,
            }),
            colors: [
                0x887722, 0x775588, 0x778877, 0x558844, 0x8b99d4, 0x626c72, 0x5c989c, 0x65a2c4,
                0xa36f6d,
            ],
            simsun: false,
            prompt_labels: Vec::new(),
            native: Default::default(),
            families: Vec::new(),
            chosen: [None; 2],
            variants: Default::default(),
        }
    }
}

pub(super) fn rgb(color: u32) -> [u8; 3] {
    let [r, g, b, _] = color.to_le_bytes();
    [r, g, b]
}
impl Typography {
    pub fn load(source: &Path) -> Self {
        companion::find(source, |d, base| {
            d.as_chunks::<4>()
                .0
                .iter()
                .enumerate()
                .filter(|(_, b)| **b == [13, 10, 0, 0])
                .find_map(|(i, _)| Self::parse(d, base, 4 * i + 4))
        })
        .unwrap_or_else(|| Self {
            families: gdi::families(),
            ..Self::default()
        })
    }
    fn parse(d: &[u8], base: usize, at: usize) -> Option<Self> {
        let mut result = Self::default();
        let entries = d.get(at..at + 36 + 64 * 6)?;
        for (dst, raw) in result
            .colors
            .iter_mut()
            .zip(entries[..36].as_chunks::<4>().0)
        {
            *dst = u32::from_le_bytes(*raw);
            if *dst > 0xffffff {
                return None;
            }
        }
        for (idx, row) in entries[36..].as_chunks::<64>().0.iter().enumerate() {
            let height = value(row, 0)?;
            let half = value(row, 4)?;
            if !(8..=64).contains(&height)
                || !(1..=height).contains(&half)
                || value(row, 16)? > 1000
            {
                return None;
            }
            let ptr = value(row, 52)?.checked_sub(base)?;
            let raw = d.get(ptr..)?;
            let end = raw.iter().take(64).position(|&b| b == 0)?;
            if end == 0 {
                return None;
            }
            if idx == 0 {
                result.simsun = &raw[..end] == b"\xcb\xce\xcc\xe5";
            }
            let name = if &raw[..end] == b"\xcb\xce\xcc\xe5" {
                std::borrow::Cow::Borrowed("宋体")
            } else {
                encoding_rs::SHIFT_JIS
                    .decode_without_bom_handling(&raw[..end])
                    .0
            };
            let measured = result.native.install(idx, row, &name);
            result.cells[idx] = Cell {
                height: measured.unwrap_or(height as i32),
                half: half as i32,
            };
        }
        result.prompt_labels = super::prompt::labels(d, at).unwrap_or_default();
        result.families = gdi::families();
        // Two zero-string-terminated preference lists follow the six
        // style records. Search by substring, as in 9C20 / 10180.
        let mut pos = at + 36 + 64 * 6;
        for group in 0..2 {
            let mut pick = None;
            for _ in 0..100 {
                let Some(ptr) = value(d, pos).and_then(|v| v.checked_sub(base)) else {
                    break;
                };
                pos += 4;
                let Some(raw) = d.get(ptr..) else { break };
                let Some(n) = raw.iter().take(64).position(|&b| b == 0) else {
                    break;
                };
                if n == 0 {
                    break;
                }
                let encoding = if result.simsun {
                    encoding_rs::GBK
                } else {
                    encoding_rs::SHIFT_JIS
                };
                let name = encoding.decode_without_bom_handling(&raw[..n]).0;
                if pick.is_none() {
                    pick = result
                        .families
                        .iter()
                        .position(|family| family.name.contains(name.as_ref()));
                }
            }
            if let Some(idx) = pick {
                result.select(group, idx);
            }
        }
        Some(result)
    }
    pub(super) fn families(&self) -> impl Iterator<Item = &str> {
        self.families.iter().map(|f| f.name.as_str())
    }
    pub(super) fn inherit_choices(&mut self, prior: &Self) {
        for (group, selected) in prior.chosen.into_iter().enumerate() {
            if let Some(id) = selected
                && let Some(index) = self
                    .families
                    .iter()
                    .position(|face| face.name == prior.families[id].name)
            {
                self.select(group, index);
            }
        }
    }
    pub(super) fn chosen(&self, group: usize) -> Option<usize> {
        self.chosen[group]
    }
    pub(super) fn select(&mut self, group: usize, index: usize) -> bool {
        let Some(family) = self.families.get(index) else {
            return false;
        };
        if group >= 2 {
            return false;
        }
        for style in [group, group + 2] {
            let key = 6 + index * 4 + style;
            if self.variants.contains_key(&key) {
                continue;
            }
            let height = [30, 30, 16, 24][style];
            let half = height / 2;
            let Some(measured) = self.native.variant(key, style, family, height, half) else {
                return false;
            };
            self.variants.insert(
                key,
                Cell {
                    height: measured,
                    half,
                },
            );
        }
        self.chosen[group] = Some(index);
        true
    }
    pub(super) fn resolve(&self, style: usize) -> usize {
        if style < 4
            && let Some(index) = self.chosen[style % 2]
        {
            6 + index * 4 + style
        } else if style < 6 {
            style
        } else {
            usize::MAX
        }
    }
    pub fn glyph(
        &self,
        font: &mut super::super::font::Face,
        ch: char,
        style: Option<usize>,
        size: i32,
    ) -> std::io::Result<Arc<gdi::Glyph>> {
        self.glyph_at(font, ch, style.map(|s| self.resolve(s)), size)
    }
    pub(super) fn glyph_at(
        &self,
        font: &mut super::super::font::Face,
        ch: char,
        style: Option<usize>,
        size: i32,
    ) -> std::io::Result<Arc<gdi::Glyph>> {
        if let Some(style) = style
            && let Some(glyph) = self.native.glyph(style, ch)
        {
            return Ok(glyph);
        }
        let (metrics, mask) = font.glyph(ch, size)?;
        Ok(Arc::new(gdi::Glyph {
            width: metrics.width,
            mask,
            origin: (
                metrics.xmin,
                size - 2 - metrics.ymin - metrics.height as i32,
            ),
        }))
    }
    pub fn cell(&self, style: usize) -> Cell {
        self.cell_at(self.resolve(style))
    }
    pub(super) fn cell_at(&self, style: usize) -> Cell {
        self.cells
            .get(style)
            .or_else(|| self.variants.get(&style))
            .copied()
            .unwrap_or(self.cells[0])
    }
    pub fn color(&self, style: usize) -> [u8; 3] {
        rgb(self.color_ref(style))
    }
    pub fn color_ref(&self, style: usize) -> u32 {
        self.colors.get(style).copied().unwrap_or(self.colors[2])
    }
}
