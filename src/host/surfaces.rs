use super::image::{Image, PixelMode};
use crate::{invalid, sc3::Script, vm::State};
use std::{collections::BTreeMap, io};

enum Regions {
    Whole,
    Grid(usize, usize),
    Rects(Vec<[usize; 4]>),
}
struct Surface {
    reserved: Option<u8>,
    image: Image,
    regions: Regions,
}
impl Surface {
    fn materialize_high(&mut self) {
        if let Some(high) = self.reserved.take() {
            for pixel in self.image.rgba.as_chunks_mut::<4>().0 {
                pixel[3] = high;
            }
        }
    }
    fn rect(&self, id: usize) -> Option<[usize; 4]> {
        let im = &self.image;
        match &self.regions {
            Regions::Whole => Some([0, 0, im.w, im.h]),
            Regions::Grid(w, h) => {
                let cols = im.w.checked_div(*w)?;
                let row = id.checked_div(cols)?;
                if row >= im.h.checked_div(*h)? {
                    return None;
                }
                Some([id % cols * w, row * h, *w, *h])
            }
            Regions::Rects(rects) => rects.get(id).copied(),
        }
    }
}
#[derive(Default)]
pub(super) struct Surfaces {
    pub(super) mode: PixelMode,
    // D 43B260 stores CPU bitmaps independently of texture records
    // at 4CD440. Classic rendering uses the same bank for both.
    bitmaps: BTreeMap<i32, Surface>,
    slots: BTreeMap<i32, Surface>,
    matte: super::matte::Matte,
    pub(super) strips: super::matte::Strips,
}
impl Surfaces {
    pub(super) fn new(mode: PixelMode) -> Self {
        Self {
            mode,
            ..Default::default()
        }
    }
    pub(super) fn image(&self, slot: i32) -> Option<&Image> {
        self.slots.get(&slot).map(|surface| &surface.image)
    }
    pub fn draw_whole(&self, slot: i32, pixels: &mut [u8], (x, y): (i32, i32)) -> bool {
        if let Some(asset) = self.slots.get(&slot) {
            let image = &asset.image;
            if self.mode.extended() {
                image.blit(
                    pixels,
                    (x, y),
                    [0, 0, image.w, image.h],
                    super::image::Blit::actor(0x8000, 256, self.mode, None)
                        .with_alpha_plane(asset.reserved.is_none()),
                );
            } else {
                image.draw(pixels, 800, x, y);
            }
            true
        } else {
            false
        }
    }
    fn layout(image: &Image, layout: i32, table: &[u8]) -> io::Result<Regions> {
        Ok(match layout {
            0 => Regions::Whole,
            1 => {
                let values = table.get(..4).ok_or_else(invalid)?;
                let w = u16::from_le_bytes([values[0], values[1]]) as usize;
                let h = u16::from_le_bytes([values[2], values[3]]) as usize;
                Regions::Grid(
                    if w == 0 { image.w } else { w },
                    if h == 0 { image.h } else { h },
                )
            }
            2 => Regions::Rects(
                table
                    .as_chunks::<16>()
                    .0
                    .iter()
                    .map(|r| std::array::from_fn(|i| crate::word(&r[4 * i..])))
                    .collect(),
            ),
            _ => return Err(invalid()),
        })
    }
    fn cpu(&self) -> &BTreeMap<i32, Surface> {
        if self.mode.extended() {
            &self.bitmaps
        } else {
            &self.slots
        }
    }
    fn cpu_mut(&mut self) -> &mut BTreeMap<i32, Surface> {
        if self.mode.extended() {
            &mut self.bitmaps
        } else {
            &mut self.slots
        }
    }
    pub fn set_layout(&mut self, slot: i32, kind: i32, table: &[u8]) -> io::Result<()> {
        if let Some(s) = self.cpu_mut().get_mut(&slot) {
            s.regions = Self::layout(&s.image, kind, table)?;
        }
        Ok(())
    }
    pub fn transfer(&mut self, src: i32, dst: i32) -> io::Result<()> {
        if !(0..100).contains(&dst) {
            return Err(invalid());
        }
        if src != dst
            && let Some(s) = self.cpu_mut().remove(&src)
        {
            if !self.mode.extended() && src == 23 {
                self.matte.reset()
            }
            if !self.mode.extended() && dst == 23 {
                self.matte.source(&s.image)
            }
            self.cpu_mut().insert(dst, s);
        }
        Ok(())
    }
    /// AC50 / 111A0 resolve task field 35 to a bitmap rectangle. Preserve
    /// adjacent cells when a script packs several pages into one surface.
    pub(super) fn clear_cell(&mut self, key: i32) -> io::Result<()> {
        let id = (key as u32 >> 16) as i32;
        let Some(surface) = self.cpu_mut().get_mut(&id) else {
            return Ok(());
        };
        let Some([x, y, w, h]) = surface.rect((key & 0xffff) as usize) else {
            return Ok(());
        };
        let width = surface.image.w;
        let height = surface.image.h;
        if [x, y, w, h] == [0, 0, width, height] {
            self.zero_surface(id);
            return Ok(());
        }
        let right = x.saturating_add(w).min(width);
        let bottom = y.saturating_add(h).min(height);
        if x >= right || y >= bottom {
            return Ok(());
        }
        surface.materialize_high();
        for row in y..bottom {
            let start = (row * width + x) * 4;
            surface.image.rgba[start..start + (right - x) * 4].fill(0);
        }
        if self.mode.extended() && self.slots.contains_key(&id) {
            self.upload(id, [x, y, right - x, bottom - y], 0)?;
        }
        Ok(())
    }

    /// Clear both representations while preserving dimensions and region tables.
    pub(super) fn zero_surface(&mut self, id: i32) {
        self.fill(id, 0);
        if self.mode.extended()
            && let Some(texture) = self.slots.get_mut(&id)
        {
            texture.image.rgba.fill(0);
            texture.reserved = None;
        }
    }
    pub fn fill(&mut self, id: i32, color: i32) {
        let classic = !self.mode.extended();
        if let Some(s) = self.cpu_mut().get_mut(&id) {
            let [b, g, r, high] = color.to_le_bytes();
            s.reserved = Some(high);
            for px in s.image.rgba.as_chunks_mut::<4>().0 {
                *px = [r, g, b, 255]
            }
        }
        if classic
            && id == 23
            && let Some(s) = self.slots.get(&id)
        {
            self.matte.source(&s.image)
        }
    }
    pub fn bounds(&self, state: &State, task: i32) -> Option<Bounds> {
        state.task_serial(task)?;
        let reg = |n| i64::from(state.task_value(task, n).unwrap_or_default());
        let (mut x, mut y) = (reg(32) >> 16, reg(33) >> 16);
        let (w, h) = if reg(97) != 0 && reg(98) != 0 {
            x += reg(95);
            y += reg(96);
            (reg(97), reg(98))
        } else {
            let frame = state.task_value(task, 35).unwrap_or_default();
            let [_, _, w, h] = self
                .cpu()
                .get(&(frame >> 16))?
                .rect((frame & 65535) as usize)?;
            (w as i64, h as i64)
        };
        (w >= 0 && h >= 0 && w + h > 0).then_some(Bounds { x, y, w, h })
    }
    pub fn remove(&mut self, slot: i32) {
        self.bitmaps.remove(&slot);
        self.slots.remove(&slot);
    }
    pub fn clear(&mut self) {
        self.matte.reset();
        self.strips = Default::default();
        self.bitmaps.clear();
        self.slots.clear()
    }
    pub fn allocate(
        &mut self,
        slot: i32,
        w: i32,
        h: i32,
        layout: i32,
        table: &[u8],
    ) -> io::Result<()> {
        if !(1..=4096).contains(&w) || !(1..=4096).contains(&h) {
            return Err(invalid());
        }
        let (w, h) = (w as usize, h as usize);
        let size = w * h * 4;
        let dual = self.mode.extended();
        self.check_budget(slot, true, dual, size * if dual { 2 } else { 1 })?;
        let image = Image {
            w,
            h,
            rgba: vec![0; size],
        };
        let regions = Self::layout(&image, layout, table)?;
        // D 143B7 allocates the CPU bitmap, 143CD the alpha texture.
        // Only the texture receives the script layout via 87D0.
        if dual {
            self.bitmaps.insert(
                slot,
                Surface {
                    image: Image {
                        w,
                        h,
                        rgba: vec![0; size],
                    },
                    regions: Regions::Whole,
                    reserved: Some(0),
                },
            );
        } else if slot == 23 {
            self.matte.source(&image);
        }
        self.slots.insert(
            slot,
            Surface {
                image,
                regions,
                reserved: None,
            },
        );
        Ok(())
    }
    fn check_budget(
        &self,
        slot: i32,
        replace_texture: bool,
        replace_bitmap: bool,
        bytes: usize,
    ) -> io::Result<()> {
        let used = |bank: &BTreeMap<i32, Surface>, replace: bool| {
            bank.iter()
                .filter(|(i, _)| !replace || **i != slot)
                .map(|(_, v)| v.image.rgba.len())
                .sum::<usize>()
        };
        if !(0..100).contains(&slot)
            || used(&self.slots, replace_texture) + used(&self.bitmaps, replace_bitmap) + bytes
                > 256 * 1024 * 1024
        {
            return Err(invalid());
        }
        Ok(())
    }
    pub fn install_bitmap(
        &mut self,
        slot: i32,
        (image, reserved): (Image, Option<u8>),
        layout: i32,
        table: &[u8],
    ) -> io::Result<()> {
        self.check_budget(slot, false, true, image.rgba.len())?;
        let regions = Self::layout(&image, layout, table)?;
        self.bitmaps.insert(
            slot,
            Surface {
                image,
                reserved,
                regions,
            },
        );
        Ok(())
    }
    pub fn install_decoded(
        &mut self,
        slot: i32,
        decoded: (Image, Option<u8>),
        layout: i32,
        table: &[u8],
    ) -> io::Result<()> {
        self.install(slot, decoded.0, layout, table)?;
        self.slots.get_mut(&slot).ok_or_else(invalid)?.reserved = decoded.1;
        Ok(())
    }
    pub fn install(
        &mut self,
        slot: i32,
        image: Image,
        layout: i32,
        table: &[u8],
    ) -> io::Result<()> {
        self.check_budget(slot, true, false, image.rgba.len())?;
        let regions = Self::layout(&image, layout, table)?;
        if slot == 23 {
            self.matte.source(&image);
        }
        self.slots.insert(
            slot,
            Surface {
                image,
                regions,
                reserved: None,
            },
        );
        Ok(())
    }
    /// Display capture replaces pixels without replacing the existing
    /// frame layout or the independent CPU bitmap of an extended texture.
    pub(super) fn capture(&mut self, slot: i32, frame: Image) -> io::Result<()> {
        if let Some(dst) = self.slots.get_mut(&slot) {
            if frame.w != dst.image.w || frame.h != dst.image.h {
                return Err(invalid());
            }
            dst.image = frame;
            dst.reserved = None;
            return Ok(());
        }
        self.install(slot, frame, 0, &[])
    }
    /// D 4E50 reads the raw CPU bitmap and writes only the requested
    /// texture rectangle. A match clears RGBA; every other texel is opaque.
    fn upload(&mut self, id: i32, [x, y, w, h]: [usize; 4], key: u32) -> io::Result<()> {
        let src = self.bitmaps.get(&id).ok_or_else(invalid)?;
        let dst = self.slots.get_mut(&id).ok_or_else(invalid)?;
        let right = x.saturating_add(w).min(src.image.w).min(dst.image.w);
        let bottom = y.saturating_add(h).min(src.image.h).min(dst.image.h);
        if x >= right || y >= bottom {
            return Ok(());
        }
        let source = src.image.rgba.as_chunks::<4>().0;
        let target = dst.image.rgba.as_chunks_mut::<4>().0;
        for row in y..bottom {
            let from = row * src.image.w + x;
            let to = row * dst.image.w + x;
            for (&[r, g, b, a], out) in source[from..from + (right - x)]
                .iter()
                .zip(&mut target[to..])
            {
                let raw = u32::from_le_bytes([b, g, r, src.reserved.unwrap_or(a)]);
                *out = if raw == key { [0; 4] } else { [r, g, b, 255] };
            }
        }
        Ok(())
    }
    /// 12973 / 13B12 / 1B0BF upload completed text strips using key zero.
    pub(super) fn write_region(
        &mut self,
        id: i32,
        (x, y): (usize, usize),
        image: &Image,
    ) -> io::Result<()> {
        let extended = self.mode.extended();
        if extended && !self.slots.contains_key(&id) {
            return Err(invalid());
        }
        let surface = self.cpu_mut().get_mut(&id).ok_or_else(invalid)?;
        let dst = &mut surface.image;
        if x > dst.w || y > dst.h || image.w > dst.w - x || image.h > dst.h - y {
            return Err(invalid());
        }
        // Partial writes may introduce per-pixel high bytes. Materialize
        // the old constant before switching to the mixed representation.
        if extended {
            surface.materialize_high();
        }
        let dst = &mut surface.image;
        for row in 0..image.h {
            let from = row * image.w * 4;
            let to = ((y + row) * dst.w + x) * 4;
            dst.rgba[to..to + image.w * 4].copy_from_slice(&image.rgba[from..from + image.w * 4]);
        }
        if extended {
            self.upload(id, [x, y, image.w, image.h], 0)?;
        }
        Ok(())
    }
    pub(super) fn copy_within(
        &mut self,
        id: i32,
        (x, y): (usize, usize),
        [sx, sy, w, h]: [usize; 4],
        upload_key: u32,
    ) -> io::Result<()> {
        let Some(surface) = self.cpu_mut().get_mut(&id) else {
            return Ok(());
        };
        let image = &mut surface.image;
        if sx.saturating_add(w) > image.w
            || sy.saturating_add(h) > image.h
            || x.saturating_add(w) > image.w
            || y.saturating_add(h) > image.h
        {
            return Ok(());
        }
        for i in 0..h {
            let row = if sy < y { h - 1 - i } else { i };
            let from = ((sy + row) * image.w + sx) * 4;
            let to = ((y + row) * image.w + x) * 4;
            image.rgba.copy_within(from..from + 4 * w, to);
        }
        if self.mode.extended() && self.slots.contains_key(&id) {
            self.upload(id, [x, y, w, h], upload_key)?;
        }
        Ok(())
    }
    pub(super) fn copy_region(
        &self,
        id: i32,
        dst: &mut Image,
        (x, y): (usize, usize),
        [sx, sy, w, h]: [usize; 4],
    ) {
        let Some(surface) = self.cpu().get(&id) else {
            return;
        };
        let src = &surface.image;
        if sx + w > src.w || sy + h > src.h || x + w > dst.w || y + h > dst.h {
            return;
        }
        for row in 0..h {
            let from = ((sy + row) * src.w + sx) * 4;
            let to = ((y + row) * dst.w + x) * 4;
            let line = &mut dst.rgba[to..to + 4 * w];
            line.copy_from_slice(&src.rgba[from..from + 4 * w]);
            if self.mode.extended()
                && let Some(high) = surface.reserved
            {
                for px in line.as_chunks_mut::<4>().0 {
                    px[3] = high;
                }
            }
        }
    }
    /// N 1DDE0 / D 23B60 sample absolute bitmap coordinates, independent
    /// of the region table used to draw the highlighted texture.
    pub fn alpha_at(&self, slot: i32, x: usize, y: usize) -> u8 {
        let Some(s) = self.cpu().get(&slot) else {
            return 0;
        };
        if x >= s.image.w || y >= s.image.h {
            return 0;
        }
        s.reserved
            .unwrap_or(s.image.rgba[(y * s.image.w + x) * 4 + 3])
    }
    pub fn configure(&mut self, script: &Script<'_>, args: &[i32]) -> io::Result<()> {
        let &[slot, w, h, kind, label] = args else {
            return Err(invalid());
        };
        if matches!(kind, 1 | 2) {
            let bytes = script.block(label as usize).ok_or_else(invalid)?;
            self.allocate(slot, w, h, kind, bytes)
        } else {
            self.allocate(slot, w, h, 0, &[])
        }
    }
    pub fn transition(
        &mut self,
        op: u16,
        a: i32,
        b: i32,
        vm: &State,
        extended: bool,
    ) -> io::Result<bool> {
        if extended && matches!(op, 0x114 | 0x115) {
            let color = if vm.get(56)? == 1 { 0 } else { 255 };
            if op == 0x114 {
                self.strips.sweep(a, b, color, self.mode);
            } else if self.strips.texture_ready() {
                self.strips.threshold(a, b, color, self.mode);
            } else {
                return Ok(false);
            }
            return Ok(true);
        }
        if op == 0x117 {
            if extended {
                self.strips.advance(a, vm)?;
            } else {
                self.strips.actor_fade(b);
            }
            return Ok(true);
        }
        if extended && op == 0x116 {
            return Ok(self.strips.blinds(a, b));
        }
        let Some(layer) = self.slots.get_mut(&23) else {
            // Asset availability must not alter the guest RNG sequence.
            if op == 0x116 && matches!(a, 2 | 3) {
                self.matte.scatter(800, a == 3, b == 65535, vm)?;
            }
            return Ok(false);
        };
        let w = layer.image.w;
        match op {
            0x114 => self.matte.sweep(w, a, b),
            0x115 => self.matte.threshold(a, b, PixelMode::Classic),
            0x116 if matches!(a, 0 | 1) => self.matte.bands(w, b, a == 0),
            0x116 if matches!(a, 2 | 3) => self.matte.scatter(w, a == 3, b == 65535, vm)?,
            _ => return Ok(false),
        }
        self.matte.apply(&mut layer.image);
        Ok(true)
    }
    // N 1B538, 1B5FE precede keying, two-source and constant-alpha modes.
    pub(super) fn classic_mask(&self, flags: u32, selector: i32) -> Option<super::image::Blit<'_>> {
        if self.mode.extended() {
            return None;
        }
        if flags & 0x1000 != 0 {
            let mask = (self.strips.plane.as_slice(), selector != 0);
            Some(super::image::Blit::actor(0, 0, self.mode, Some(mask)))
        } else if flags & 0x2000 != 0 {
            let width = self.image(23).map_or(0, |im| im.w);
            Some(super::image::Blit::matte(self.matte.coverage(), width))
        } else {
            None
        }
    }

    /// 222E0..224B0 dispatches these flags before ordinary surface blits.
    pub(super) fn draw_special(
        &self,
        image: &Image,
        alpha_plane: bool,
        pixels: &mut [u8],
        pos: (i32, i32),
        reg: impl Fn(i32) -> i32,
    ) -> bool {
        let flags = reg(0) as u32;
        let mode = reg(37);
        let full = [0, 0, image.w, image.h];
        if flags & 0x80000 != 0 {
            let mask = Some((self.strips.plane.as_slice(), mode != 0));
            image.blit(
                pixels,
                pos,
                full,
                super::image::Blit::actor(flags, reg(36), self.mode, mask)
                    .with_alpha_plane(alpha_plane),
            );
        } else if flags & 0x40000 != 0 {
            match mode {
                1 => image.blit(
                    pixels,
                    pos,
                    full,
                    super::image::Blit::actor(0x4000, reg(36), self.mode, None)
                        .with_alpha_plane(alpha_plane),
                ),
                2..=4 => self.strips.overlay(mode, pixels),
                5..=8 => self
                    .strips
                    .draw_runs(self.mode, alpha_plane, mode, image, pos, pixels),
                _ => {} // 2232A skips drawing for selectors outside 1..=8.
            }
        } else if flags & 0x100000 != 0 {
            super::effects::fog(image, pixels, self.mode, reg);
        } else {
            return false;
        }
        true
    }
    pub fn draw_task(&self, state: &State, task: i32, pixels: &mut [u8], extended: bool) {
        let reg = |i| state.task_value(task, i).unwrap_or_default();
        let key = reg(35);
        let Some(surface) = self.slots.get(&(key >> 16)) else {
            return;
        };
        if extended
            && self.draw_special(
                &surface.image,
                surface.reserved.is_none(),
                pixels,
                (reg(32) >> 16, reg(33) >> 16),
                reg,
            )
        {
            return;
        }
        let Some(rect) = surface.rect((key & 65535) as usize) else {
            return;
        };
        if let Some(blit) = self.classic_mask(reg(0) as u32, reg(37)) {
            surface
                .image
                .blit(pixels, (reg(32) >> 16, reg(33) >> 16), rect, blit);
            return;
        }
        let second = if !extended && reg(0) & 0xc0000 == 0x80000 {
            let slot = ((reg(39) as u32) >> 16) as i32;
            let Some(layer) = self.slots.get(&slot) else {
                return;
            };
            Some(&layer.image)
        } else {
            None
        };
        surface.image.blit(
            pixels,
            (reg(32) >> 16, reg(33) >> 16),
            rect,
            super::image::Blit::new(reg, self.mode, surface.reserved, second),
        );
    }
}

pub(super) struct Bounds {
    x: i64,
    y: i64,
    w: i64,
    h: i64,
}
impl Bounds {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        (self.x..=self.x + self.w).contains(&i64::from(x))
            && (self.y..=self.y + self.h).contains(&i64::from(y))
    }
    pub fn intersects(&self, b: &Self) -> bool {
        let (dx, dy) = (
            (self.x + self.w / 2) - (b.x + b.w / 2),
            (self.y + self.h / 2) - (b.y + b.h / 2),
        );
        dx.abs() <= self.w / 2 + b.w / 2 && dy.abs() <= self.h / 2 + b.h / 2
    }
}
