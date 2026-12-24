use super::image::{Image, PixelMode};
use crate::vm::State;

/// The SC3 transition surface is an eight-bit coverage plane. Keep the
/// source separate, since threshold sweeps are applied to it repeatedly.
#[derive(Default)]
pub(super) struct Matte {
    original: Vec<u8>,
    plane: Vec<u8>,
    rows: Vec<(i32, i32, i32)>,
}
use crate::vm::trig;
impl Matte {
    pub(super) fn coverage(&self) -> &[u8] {
        &self.plane
    }
    pub fn reset(&mut self) {
        // The scanline tables live outside bitmap 23.
        self.original.clear();
        self.plane.clear();
    }
    pub fn source(&mut self, image: &Image) {
        self.original = image.rgba.as_chunks::<4>().0.iter().map(|p| p[2]).collect();
        self.plane = self.original.clone()
    }
    pub fn threshold(&mut self, lo: i32, hi: i32, mode: PixelMode) {
        let inclusive = matches!(mode, PixelMode::Argb8888 { .. });
        let mut map = [0; 256];
        // N 1EB1B and D 7510 exclude both endpoints. D 7571 includes
        // both endpoints and increments before storing the lookup value.
        let (lo, hi) = (lo as u32, hi as u32);
        let step = (255u32 + u32::from(mode.extended()))
            .checked_div(hi.wrapping_sub(lo))
            .unwrap_or(255);
        let mut value = 0u32;
        for (i, v) in map.iter_mut().enumerate() {
            let i = i as u32;
            *v = if i < lo || (!inclusive && i == lo) {
                0
            } else if i > hi || (!inclusive && i == hi) {
                255
            } else {
                value = (value + step).min(255);
                value as u8
            };
        }
        for (v, src) in self.plane.iter_mut().zip(&self.original) {
            let a = map[*src as usize];
            *v = if mode.low_color() { (a / 17) * 17 } else { a }
        }
    }
    pub fn sweep(&mut self, width: usize, offset: i32, phase: i32) {
        wave(&mut self.plane, width, offset, phase, PixelMode::Classic)
    }
    pub fn bands(&mut self, width: usize, progress: i32, reverse: bool) {
        if width == 0 {
            return;
        }
        for row in self.plane.chunks_exact_mut(width) {
            for (x, v) in row.iter_mut().enumerate() {
                let at = if reverse { width - 1 - x } else { x };
                *v = if progress == 65535 {
                    0
                } else {
                    ramp(progress, at, 32, 10)
                };
            }
        }
    }
    pub fn scatter(
        &mut self,
        width: usize,
        reverse: bool,
        reset: bool,
        vm: &State,
    ) -> std::io::Result<()> {
        // N 1EE30 clears the mask on every invocation. Only an explicit
        // FFFF initializes the separate 600-element position/speed tables.
        self.plane.fill(0);
        self.rows.resize(600, (0, 0, 0));
        if reset {
            for row in &mut self.rows {
                let n = vm.random_below(100)?;
                *row = (
                    (800 + n) << 16,
                    ((100 - n) << 16) / 10,
                    ((150 - n) << 16) / 10 + (vm.random_below(1024)? << 8),
                );
            }
            return Ok(());
        }
        let mut lines = self.plane.chunks_exact_mut(width.max(1));
        for (pos, speed, delta) in &mut self.rows {
            if let Some(line) = lines.next() {
                let edge = *pos >> 16;
                for (x, v) in line.iter_mut().take(800).enumerate() {
                    let t = if reverse { 799 - x } else { x };
                    // Negative columns add one, on-screen columns two.
                    *v = ((t as i32 - edge.max(0)) * 2 - edge.min(0)).clamp(0, 255) as u8;
                }
            }
            *pos = pos.wrapping_sub(*speed);
            *speed = speed.wrapping_add(*delta);
        }
        Ok(())
    }
    pub fn apply(&self, image: &mut Image) {
        for (p, &a) in image
            .rgba
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(&self.plane)
        {
            p[3] = a
        }
    }
}

// N 1ECEA / D 736A. The secondary pass restarts its row angle
// but retains the phase accumulator advanced by the entire first pass.
fn wave(plane: &mut [u8], width: usize, offset: i32, phase: i32, mode: PixelMode) {
    let extended = mode.extended();
    if width == 0 {
        return;
    }
    let height = (plane.len() / width) as i32;
    let (left, right, angle_step, phase_step, row_step, slope) = if extended {
        (98, 114, 128, 0x900, 0xc00, 8)
    } else {
        (306, 356, 41, 0x300, 0x400, 2)
    };
    for (y, line) in plane.chunks_exact_mut(width).enumerate() {
        let y = y as i32;
        let center = |base: i32, angle: i32, row: i32, cosine: bool| {
            let amplitude = trig(phase.wrapping_add(row * phase_step), cosine);
            let sine = trig(angle + y * angle_step, false);
            let (bias, magnitude) = if extended {
                (
                    (sine.wrapping_add(base << 8)) << 8,
                    (amplitude * 6 + 0x1a0000) >> 16,
                )
            } else {
                (
                    (base << 16).wrapping_add(sine * 800),
                    ((amplitude + 0x40000) * 20) >> 16,
                )
            };
            bias.wrapping_add(magnitude * trig(y * row_step, cosine)) >> 16
        };
        let a = center(offset.wrapping_add(left), 0x9000, y, true);
        let b = center(
            offset.wrapping_neg().wrapping_add(right),
            0x1800,
            y + height,
            false,
        );
        let half = 128 / slope;
        for (x, v) in line.iter_mut().enumerate() {
            let x = x as i32;
            let from_left = ((a + 3 * half - 1 - x) * slope).clamp(0, 255);
            let from_right = ((x - b + half + 1) * slope).clamp(0, 255);
            *v = if mode.low_color() {
                // 6F80 and 706F each store only the high alpha nibble.
                ((from_left / 16 + from_right / 16).min(15) * 17) as u8
            } else {
                (from_left + from_right).min(255) as u8
            };
        }
    }
}

fn ramp(progress: i32, at: usize, period: usize, fade: i32) -> u8 {
    let phase = at / period + at % period;
    (progress.saturating_sub(phase as i32).clamp(0, fade) * 255 / fade) as u8
}

// The row and column tables are screen-space data, independent of the
// image in slot 23. D 76D0 and 7BC0 share the first 600 entries.
#[derive(Default)]
pub(super) struct Strips {
    pub(super) plane: Vec<i32>,
    sweep: Vec<u8>,
    threshold: Matte,
    sweep_color: u8,
    threshold_color: u8,
    velocity: Vec<(i32, i32)>,
}
impl Strips {
    pub(super) fn texture_ready(&self) -> bool {
        !self.threshold.original.is_empty()
    }
    pub(super) fn texture(&mut self, image: &Image) {
        self.threshold.source(image);
    }
    pub(super) fn threshold(&mut self, a: i32, b: i32, color: u8, mode: PixelMode) {
        self.threshold_color = color;
        self.threshold.threshold(a, b, mode);
    }
    // D 733B / 73E0 generate two overlapping ramps. The phase for
    // the second pass continues after the first 192 rows.
    pub(super) fn sweep(&mut self, offset: i32, phase: i32, color: u8, mode: PixelMode) {
        self.sweep_color = color;
        self.sweep.resize(256 * 192, 0);
        wave(&mut self.sweep, 256, offset, phase, mode);
    }
    pub(super) fn overlay(&self, mode: i32, pixels: &mut [u8]) {
        let (plane, color) = if mode == 2 {
            (self.sweep.as_slice(), self.sweep_color)
        } else {
            (self.threshold.coverage(), self.threshold_color)
        };
        if plane.len() != 256 * 192 {
            return;
        }
        for (y, line) in pixels.as_chunks_mut::<3200>().0.iter_mut().enumerate() {
            let row = ((2 * y + 1) * 192 / 1200) * 256;
            for (x, pixel) in line.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let alpha = u32::from(plane[row + (2 * x + 1) * 256 / 1600]);
                for channel in &mut pixel[..3] {
                    *channel = ((u32::from(*channel) * (255 - alpha) + u32::from(color) * alpha)
                        / 255) as u8;
                }
            }
        }
    }

    pub(super) fn actor_fade(&mut self, progress: i32) {
        // N 1F150 starts at screen y=599, decreasing once per entry.
        self.plane = (0..600)
            .rev()
            .map(|y| i32::from(ramp(progress, y, 20, 20)))
            .collect();
    }
    pub(super) fn blinds(&mut self, mode: i32, progress: i32) -> bool {
        // D 76D0 clears all 800 dwords before checking the mode. The
        // separate velocity and acceleration tables survive this operation.
        self.plane.clear();
        self.plane.resize(800, 0);
        if !(0..=3).contains(&mode) {
            return false;
        }
        let (count, period) = if mode < 2 { (800, 32) } else { (600, 30) };
        for (at, value) in self.plane[..count].iter_mut().enumerate() {
            let index = if mode & 1 == 0 { count - 1 - at } else { at };
            *value = i32::from(ramp(progress, index, period, 1) != 0);
        }
        true
    }
    pub(super) fn advance(&mut self, mode: i32, vm: &State) -> std::io::Result<()> {
        // D 7BC0 reads both operands in the dispatcher but only uses mode.
        // The first 600 strip entries double as signed 16.16 edge positions.
        self.plane.resize(800, 0);
        self.velocity.resize(600, (0, 0));
        for (x, (speed, delta)) in self.plane.iter_mut().zip(&mut self.velocity) {
            if matches!(mode, 0 | 1) {
                *x = x.wrapping_add(*speed);
                *speed = speed.wrapping_add(*delta);
            } else {
                *x = -(vm.random_below(100)? << 16);
                *speed = 0x50000 + (vm.random_below(4096)? << 8);
                *delta = *speed;
            }
        }
        Ok(())
    }
    /// 7820 and 7A90 select screen-space runs, then subtract the task
    /// origin to address the source. Clipped runs leave the lower layers intact.
    pub(super) fn draw_runs(
        &self,
        format: PixelMode,
        alpha_plane: bool,
        mode: i32,
        image: &Image,
        (x, y): (i32, i32),
        pixels: &mut [u8],
    ) {
        let left = x.clamp(0, 800) as usize;
        let right = (x + image.w as i32).clamp(0, 800) as usize;
        let top = y.clamp(0, 600) as usize;
        let bottom = (y + image.h as i32).clamp(0, 600) as usize;
        if left >= right || top >= bottom {
            return;
        }
        let mut runs = Vec::new();
        if matches!(mode, 5 | 6) {
            let mut start = None;
            for col in left..=right {
                if col < right && self.plane.get(col).copied().unwrap_or(0) != 0 {
                    start.get_or_insert(col);
                } else if let Some(begin) = start.take() {
                    runs.push(begin..col);
                }
            }
        }
        for row in top..bottom {
            let source = (row as i32 - y) as usize * image.w;
            let mut copy = |start: usize, end: usize| {
                if start >= end {
                    return;
                }
                let src = (source + (start as i32 - x) as usize) * 4;
                let dst = (row * 800 + start) * 4;
                let len = (end - start) * 4;
                pixels[dst..dst + len].copy_from_slice(&image.rgba[src..src + len]);
                for pixel in pixels[dst..dst + len].as_chunks_mut::<4>().0 {
                    if alpha_plane {
                        format.alpha_rgb(pixel);
                        pixel[3] = 255;
                    } else {
                        format.opaque(pixel);
                    }
                }
            };
            if matches!(mode, 5 | 6) {
                for run in &runs {
                    copy(run.start, run.end);
                }
            } else {
                let extent = self.plane.get(row).map_or(0, |v| v >> 16).clamp(0, 800) as usize;
                if mode == 7 {
                    copy(left.max(800 - extent), right);
                } else {
                    copy(left, right.min(extent));
                }
            }
        }
    }
}
