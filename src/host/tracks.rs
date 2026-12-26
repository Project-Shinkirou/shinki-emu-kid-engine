mod visual;
use crate::{invalid, scene::Registers};
use std::{collections::BTreeMap, io};

#[derive(Default)]
pub(super) struct Tracks(
    BTreeMap<u8, Effect>,
    Option<Vec<u8>>,
    visual::Art,
    Option<(Vec<u8>, u32, u32)>,
    Option<Vec<u8>>,
);
struct Effect {
    visual: visual::State,
    kind: u8,
    mode: u8,
    operands: [u16; 16],
    params: [i16; 16],
    phase: [i32; 2],
    level: i32,
    age: u32,
    span: u32,
    waiting_for_removal: bool,
    leaving: bool,
    vignette_start: bool,
}
impl Effect {
    fn white_vignette(&self) -> bool {
        (self.kind == 11 || self.kind == 13 && self.span == 0 && self.vignette_start)
            && self.mode <= 1
            && self.params[..4] == [15; 4]
            && self.params[4..] == [0; 12]
            && !self.leaving
    }

    fn grade(&self, pixels: &mut [u8], mask: Option<&[u8]>) {
        // Apply the GAME mask before the message and menu layers.
        // Type 11 also desaturates the scene. ULJM05433 3/536 keeps
        // its color, with alpha 2 * ((128 * p0) >> 4) at full level.
        if self.white_vignette()
            && let Some(mask) = mask
            && mask.len() * 4 == pixels.len()
        {
            for (p, &a) in pixels.chunks_exact_mut(4).zip(mask) {
                if self.kind == 13 {
                    let opacity = 2 * ((128 * self.params[0] as u32) >> 4);
                    let alpha = (u32::from(a) * opacity + 127) / 255;
                    for channel in &mut p[..3] {
                        let value = u32::from(*channel);
                        *channel = (value + ((255 - value) * alpha + 127) / 255) as u8;
                    }
                    continue;
                }
                // The source textures were graded before composition.
                // Bucket 5 adds a quarter-white fill and then GAME 7.
                for channel in &mut p[..3] {
                    let value = u32::from(*channel);
                    let white = value + ((255 - value) * 64 + 127) / 255;
                    *channel = (white + ((255 - white) * u32::from(a) + 127) / 255) as u8;
                }
            }
        }
    }
    fn sine(phase: i32) -> i32 {
        super::handheld::motion::wave(phase, false)
    }
    // 28080 / 279EC: phase accumulates even while amplitude changes.
    fn shake(&self) -> ([i32; 2], i32) {
        let step = 1024 / i32::from(self.params[4]).max(1) + 1;
        let level = (self.level + if self.leaving { -step } else { step }).clamp(0, 1024);
        let phase = std::array::from_fn(|i| {
            (self.phase[i] + 512 / i32::from(self.params[i + 2]).max(1)) & 1023
        });
        (phase, level)
    }
    fn dark_step(&self) -> i32 {
        0x40000 / self.span.max(1) as i32
    }
    fn blend(&mut self) -> Option<([u8; 3], u32)> {
        match self.kind {
            3 => {
                (self.phase, self.level) = self.shake();
                None
            }
            10 => {
                let delta = self.dark_step();
                self.level = (self.level.min(0x40000) + if self.leaving { -delta } else { delta })
                    .clamp(-1, 0x40001);
                Some(([0; 3], (self.level.clamp(0, 0x40000) >> 12) as u32 * 2))
            }
            8 => {
                let color = std::array::from_fn(|i| ((self.params[i] as u8) & 15) * 16);
                self.phase[0] = (self.phase[0] + 2048 / i32::from(self.params[4]).max(1)) & 4095;
                let strength =
                    i32::from(self.params[3] & 15) * Self::sine(self.phase[0] << 4).abs();
                Some((color, (strength >> 13) as u32 * 2))
            }
            _ => None,
        }
    }
}
impl Tracks {
    pub fn with_vignette(mask: Option<Vec<u8>>) -> Self {
        Self(BTreeMap::new(), mask, Default::default(), None, None)
    }
    pub fn set_preview_mask(&mut self, mask: Option<Vec<u8>>) {
        self.4 = mask;
    }
    // 4DE30 dispatches on saved channel kind, independently of the
    // live animation phase. Do not consume any RNG or advance tasks here.
    pub fn preview(&self, rows: &[u8], pixels: &mut [u8]) {
        for row in rows.chunks_exact(32) {
            match row[0] {
                10 => {
                    for px in pixels.chunks_exact_mut(4) {
                        for c in &mut px[..3] {
                            *c = ((u32::from(*c) * 127 + 127) / 255) as u8;
                        }
                    }
                }
                kind @ (11 | 13) => {
                    let Some(mask) = self.4.as_ref().filter(|m| m.len() * 4 == pixels.len()) else {
                        continue;
                    };
                    for (p, &a) in pixels.chunks_exact_mut(4).zip(mask) {
                        for c in &mut p[..3] {
                            let mut value = u32::from(*c);
                            if kind == 11 {
                                value += ((255 - value) * 64 + 127) / 255;
                            }
                            *c = (value + ((255 - value) * u32::from(a) + 127) / 255) as u8;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    pub fn desaturate(&self) -> bool {
        self.0.values().any(|e| e.kind == 11 && e.white_vignette())
    }
    pub fn memory(&self, key: u8) -> bool {
        self.0.get(&key).is_some_and(|e| e.kind == 11)
    }
    pub fn capture(&mut self, mut old: Vec<u8>, bytes: &[u8]) {
        let span = u32::from(u16::from_le_bytes([bytes[4], bytes[5]]));
        // Capture the outgoing grade before 006C removes the channel.
        // Never tick particles or advance the VM while composing this copy.
        if span > 0 {
            for effect in self.0.values() {
                effect.grade(&mut old, self.1.as_deref());
            }
        }
        self.3 = (span > 0).then_some((old, 0, span))
    }
    pub fn install(&mut self, n7: bool, load: impl Fn(usize) -> Option<super::image::Image>) {
        self.2 = visual::Art::load(n7, load)
    }

    pub fn set(&mut self, bytes: &[u8], regs: &Registers) -> io::Result<bool> {
        let record = bytes.get(..40).ok_or_else(invalid)?;
        let channel = record[1];
        let update = record[2] == 254;
        let kind = if update {
            self.0.get(&channel).ok_or_else(invalid)?.kind
        } else {
            record[2]
        };
        if kind == 0 {
            self.0.remove(&channel);
            return Ok(true);
        }
        let operands = std::array::from_fn(|i| {
            let off = 6 + i * 2;
            u16::from_le_bytes([record[off], record[off + 1]])
        });
        let params = operands.map(|v| regs.read(v));
        let span = u16::from_le_bytes([record[4], record[5]]) as u32;
        let age = 0;
        if update {
            let e = self.0.get_mut(&channel).ok_or_else(invalid)?;
            e.operands = operands;
            e.params = params;
            e.mode = record[3];
            e.span = span;
            return Ok(self.2.available(kind)
                || matches!(kind, 3 | 8 | 10)
                || self.1.is_some() && e.white_vignette());
        }
        self.0.insert(
            channel,
            Effect {
                visual: Default::default(),
                kind,
                mode: record[3],
                operands,
                params,
                phase: [0; 2],
                level: if kind == 3 && record[3] == 1 { 1024 } else { 0 },
                age,
                span,
                waiting_for_removal: false,
                leaving: false,
                vignette_start: span == 0 && record[3] == 0,
            },
        );
        Ok(self.2.available(kind)
            || matches!(kind, 3 | 8 | 10)
            || self.1.is_some() && self.0[&channel].white_vignette())
    }
    pub fn waiting_for_removal(&self) -> bool {
        self.0.values().any(|e| e.waiting_for_removal)
    }
    pub fn command(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let data = bytes.get(..8).ok_or_else(invalid)?;
        let key = data[1];
        if data[2] == 255 {
            self.0.remove(&key);
            return Ok(0);
        }
        let Some(effect) = self.0.get_mut(&key) else {
            return Ok(0);
        };
        match data[2] {
            // 12FD0..13084 tears down memory immediately. The duration
            // belongs to the script-side transition, not a mask fade.
            252 if matches!(effect.kind, 3 | 10) => {
                effect.leaving = true;
                effect.level = effect.level.min(0x40000);
                effect.age = 0;
                effect.mode = data[3];
                effect.span = u32::from(u16::from_le_bytes([data[4], data[5]]));
                Ok(0)
            }
            // 2A140 starts exit at full level. For the observed zero
            // span it displays zero first, then retires below zero.
            252 if effect.kind == 13 && effect.white_vignette() && data[4..6] == [0, 0] => {
                effect.leaving = true;
                effect.age = 0;
                effect.mode = data[3];
                Ok(0)
            }
            252 if effect.kind == 11 => {
                self.0.remove(&key);
                Ok(usize::from(u16::from_le_bytes([data[4], data[5]])))
            }
            252 if matches!(effect.kind, 1 | 2 | 4 | 6) && data[3] != 1 => {
                effect.leaving = true;
                effect.age = 0;
                // The drain watchdog is separate from the saved start span.
                Ok(0)
            }
            252 if matches!(effect.kind, 1 | 2 | 4 | 5 | 6 | 9 | 25 | 36) => {
                self.0.remove(&key);
                Ok(0)
            }
            252 => {
                effect.leaving = true;
                effect.span = u16::from_le_bytes([data[4], data[5]]) as u32;
                effect.mode = data[3];
                effect.age = 0;
                if effect.span == 0 {
                    self.0.remove(&key);
                }
                Ok(0)
            }
            // 13090 polls the channel, not its duration. Eyecatch
            // ends via 29DE4; draining particles retire asynchronously.
            253 if effect.kind == 9
                || (effect.span != 0 && matches!(effect.kind, 1 | 2 | 4 | 6))
                || (effect.leaving && matches!(effect.kind, 1 | 2 | 3 | 4 | 6)) =>
            {
                effect.waiting_for_removal = true;
                Ok(1)
            }
            253 if effect.kind == 10 => {
                if effect.level > 0x40000 {
                    return Ok(0);
                }
                let distance = if effect.leaving {
                    effect.level
                } else {
                    0x40000 - effect.level
                };
                Ok((distance / effect.dark_step() + 1) as usize)
            }
            253 if effect.kind == 36 => {
                Ok((effect.params[4].max(0) as u32).saturating_sub(effect.age) as usize)
            }
            253 if effect.kind == 13 && effect.vignette_start && effect.span == 0 => {
                Ok(2u32.saturating_sub(effect.age) as usize)
            }
            253 if effect.kind == 11 => Ok(0),
            253 => Ok(effect.span.saturating_sub(effect.age) as usize),
            _ => Err(invalid()),
        }
    }
    pub fn offset(&self) -> (i32, i32) {
        let Some(e) = self.0.values().find(|e| e.kind == 3) else {
            return (0, 0);
        };
        let (phase, level) = e.shake();
        let coord = |i: usize| {
            let amp = i32::from(e.params[i]);
            let sample = amp.wrapping_mul(Effect::sine(phase[i] << 6));
            // E17 281A8 / 28224 and N7 27B14 / 27B90 bias negative
            // products before the first shift (division toward zero).
            let position = ((sample / 16 + 2048) / 2 + (amp << 11)) >> 12;
            position * level / 1024
        };
        (coord(0), coord(1))
    }
    #[cfg(test)]
    fn compose(&mut self, pixels: &mut [u8]) {
        if self.desaturate() {
            super::handheld::gray_texture(pixels)
        }
        self.advance_particles(&mut 0);
        self.compose_at(pixels, 0)
    }
    pub(super) fn has_postprocess(&self) -> bool {
        !self.0.is_empty() || self.3.is_some()
    }
    pub fn animating(&self) -> bool {
        self.3.is_some()
            || self.0.values().any(|e| {
                e.leaving
                    || match e.kind {
                        10 => e.level < 0x40000,
                        11 => false,
                        13 => !e.white_vignette(),
                        _ => true,
                    }
            })
    }
    pub fn advance_particles(&mut self, seed: &mut u64) {
        // Task registration appends siblings. The priority walk prepends
        // them, so simulation runs high channel first. GE insertion reverses
        // equal-bucket submission once again. Never consume RNG while drawing.
        for effect in self.0.values_mut().rev() {
            visual::advance(effect, seed)
        }
    }
    pub fn compose_at(&mut self, pixels: &mut [u8], frame: u32) {
        for bucket in [1, 4, 5] {
            for effect in self.0.values_mut() {
                if effect.kind == 4 && bucket == 4 {
                    visual::flush_petals(effect, &self.2, pixels, bucket);
                    continue;
                }
                if visual::bucket(effect, &self.2) != bucket {
                    continue;
                }
                if pixels.len() == 480 * 272 * 4 && self.2.available(effect.kind) {
                    visual::draw(effect, &self.2, pixels, frame);
                    if effect.kind == 4 {
                        visual::flush_petals(effect, &self.2, pixels, bucket);
                    }
                }
                effect.grade(pixels, self.1.as_deref());
                if let Some((rgb, alpha)) = effect.blend()
                    && alpha != 0
                {
                    for p in pixels.as_chunks_mut::<4>().0 {
                        for (v, color) in p.iter_mut().zip(rgb) {
                            *v = ((u32::from(*v) * (255 - alpha) + u32::from(color) * alpha + 127)
                                / 255) as u8;
                        }
                    }
                }
                effect.age = effect.age.saturating_add(1);
            }
        }
        self.0.retain(|_, e| match e.kind {
            1 | 2 | 4 | 6 => visual::alive(e),
            3 if e.leaving => e.level > 0,
            3 | 8 => e.span == 0 || e.age < e.span,
            10 => e.level >= 0,
            13 if e.leaving && e.span == 0 => e.age < 2,
            _ => visual::alive(e) && (!e.leaving || e.age < e.span),
        });
        if let Some((old, t, n)) = &mut self.3 {
            super::handheld::display::draw_capture(24, (*t * 128 / *n) as usize, old, pixels);
            *t += 1;
            if *t >= *n {
                self.3 = None
            }
        }
    }
}
impl Tracks {
    pub fn snapshot(&self, bytes: &mut [u8]) {
        for (id, row) in bytes.as_chunks_mut::<32>().0.iter_mut().enumerate() {
            let Some(effect) = self.0.get(&(id as u8)) else {
                continue;
            };
            row[0] = effect.kind;
            row[1] = effect.mode;
            row[2..4].copy_from_slice(&(effect.span as u16).to_le_bytes());
            for (i, &value) in effect.operands[..12].iter().enumerate() {
                row[4 + i * 2..6 + i * 2].copy_from_slice(&value.to_le_bytes())
            }
            for (v, &p) in row[28..].iter_mut().zip(&effect.operands[12..]) {
                *v = p as u8
            }
        }
    }
    pub fn restore(&mut self, bytes: &[u8], regs: &Registers) {
        self.3 = None;
        self.0.clear();
        for (id, row) in bytes.as_chunks::<32>().0.iter().enumerate() {
            if row[0] == 0 {
                continue;
            }
            // 26DD4 / 26740 restart a fresh task in mode 1. Only raw
            // operand words and four unsigned tail bytes survive a save.
            let span = if matches!(row[0], 10 | 12) {
                1
            } else {
                u32::from(u16::from_le_bytes([row[2], row[3]]))
            };
            let operands = std::array::from_fn(|i| {
                if i < 12 {
                    u16::from_le_bytes([row[4 + i * 2], row[5 + i * 2]])
                } else {
                    u16::from(row[16 + i])
                }
            });
            self.0.insert(
                id as u8,
                Effect {
                    visual: Default::default(),
                    kind: row[0],
                    mode: 1,
                    operands,
                    params: operands.map(|v| regs.read(v)),
                    span,
                    phase: [0; 2],
                    level: if row[0] == 3 { 1024 } else { 0 },
                    age: 0,
                    waiting_for_removal: false,
                    leaving: false,
                    vignette_start: span == 0,
                },
            );
        }
    }
}

#[test]
fn white_vignette_lifetime_and_restore() {
    let mut t = Tracks::with_vignette(Some(vec![0, 255]));
    let mut record = [0u8; 40];
    record[..3].copy_from_slice(&[107, 2, 11]);
    for i in 0..4 {
        record[6 + 2 * i] = 15;
    }
    let regs = Registers::default();
    let original = [100, 80, 20, 147, 1, 2, 3, 255];
    let mut pixels = original;
    assert!(t.set(&record, &regs).unwrap());
    let mut bytes = [0; 96];
    t.snapshot(&mut bytes);
    t.compose(&mut pixels);
    assert_eq!(pixels, [123, 123, 123, 147, 255, 255, 255, 255]);
    t.command(&[108, 2, 252, 0, 1, 0, 0, 0]).unwrap();
    t.compose(&mut pixels);
    pixels = original;
    t.compose(&mut pixels);
    assert_eq!(pixels, original);
    t.restore(&bytes, &regs);
    t.compose(&mut pixels);
    assert_eq!(pixels[0], 123);
    record[6] = 14;
    assert!(!t.set(&record, &regs).unwrap());
    pixels = original;
    t.compose(&mut pixels);
    assert_eq!(pixels, original);
    record[6] = 15;
    assert!(!Tracks::default().set(&record, &regs).unwrap());
    for span in [30, 60] {
        record[4] = span;
        assert!(t.set(&record, &regs).unwrap());
        pixels = original;
        t.compose(&mut pixels);
        assert_eq!(pixels[0], 123);
    }
    pixels = original;
    t.command(&[108, 2, 252, 0, 1, 0, 0, 0]).unwrap();
    t.compose(&mut pixels);
    assert_eq!(pixels, original);
}

#[test]
fn color_vignette_restore_clear_and_unmatched_controls() {
    let mut t = Tracks::with_vignette(Some(vec![0, 255]));
    let mut record = [0u8; 40];
    record[..3].copy_from_slice(&[107, 2, 13]);
    for off in [6, 8, 10, 12] {
        record[off] = 15;
    }
    let regs = Registers::default();
    let original = [100, 80, 20, 147, 34, 85, 170, 255];
    let mut pixels = original;
    assert!(t.set(&record, &regs).unwrap());
    let mut bytes = [0; 96];
    t.snapshot(&mut bytes);
    t.compose(&mut pixels);
    assert_eq!(pixels, [100, 80, 20, 147, 242, 245, 250, 255]);
    let mut restored = Tracks::with_vignette(Some(vec![0, 255]));
    restored.restore(&bytes, &regs);
    let mut again = original;
    restored.compose(&mut again);
    assert_eq!(pixels, again);
    restored.command(&[108, 2, 252, 0, 0, 0, 0, 0]).unwrap();
    again = original;
    restored.compose(&mut again);
    assert_eq!(again, original);
    assert!(!Tracks::default().set(&record, &regs).unwrap());
    // Kind 1 now has a procedural renderer. It replaces the vignette.
    let mut replacement = record;
    replacement[2] = 1;
    assert!(t.set(&replacement, &regs).unwrap());
    assert!(!t.0[&2].white_vignette());
    for i in [3, 4, 6, 14] {
        let mut other = record;
        other[i] = 1;
        assert!(!t.set(&other, &regs).unwrap());
        t.compose(&mut again);
        assert_eq!(again, original);
    }
}
