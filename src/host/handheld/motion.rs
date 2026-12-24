use super::{Layer, Player};

#[derive(Clone, Copy)]
pub(super) enum MotionWait {
    Move(u8),
    Poll(u8, u8),
}

#[derive(Clone, Default)]
pub(super) struct Motion {
    from: [i32; 2],
    offset: [i32; 2],
    duration: i32,
    elapsed: i32,
}
impl Layer {
    pub(super) fn move_to(&mut self, x: i32, y: i32, duration: i32) {
        self.motion = Motion {
            from: [self.x, self.y],
            duration: duration.max(0),
            ..Default::default()
        };
        self.x = x;
        self.y = y;
        self.update_offset();
    }
    fn update_offset(&mut self) {
        let m = &mut self.motion;
        let remaining = m.duration - m.elapsed;
        if remaining <= 0 {
            *m = Motion::default();
            return;
        }
        for (i, target) in [self.x, self.y].into_iter().enumerate() {
            let distance = m.from[i].wrapping_sub(target);
            m.offset[i] = (distance.wrapping_mul(remaining) << 4) / m.duration;
        }
    }
    pub(super) fn moving(&self) -> bool {
        self.motion.duration != 0
    }
    pub(super) fn motion_tick(&mut self, skip: bool) -> bool {
        if !self.moving() {
            return false;
        }
        let old = self.position();
        // N7 1C8B8 clears the counters and both offsets when skipping.
        if skip {
            self.motion = Motion::default();
        } else {
            self.motion.elapsed += 1;
        }
        self.update_offset();
        old != self.position()
    }
    pub(super) fn position(&self) -> (i32, i32) {
        (
            self.x.wrapping_add(self.motion.offset[0] >> 4),
            self.y.wrapping_add(self.motion.offset[1] >> 4),
        )
    }
    pub(super) fn commit_position(&mut self) {
        (self.x, self.y) = self.position();
        self.motion.offset = [0; 2];
    }
}
impl Player {
    pub(super) fn layer_busy(&self, slot: u8, mode: u8) -> bool {
        self.layers.iter().any(|(&id, layer)| {
            (slot == 255 || id == slot)
                && ((matches!(mode, 0 | 1) && layer.moving())
                    || (matches!(mode, 0 | 3) && layer.view.busy()))
        })
    }
    pub(super) fn transfer_layer(&mut self, op: u8, dst: u8, src: u8) {
        if dst == src {
            return;
        }
        let incoming = if op == 0x28 {
            self.layers.get(&src).cloned()
        } else {
            self.layers.remove(&src)
        };
        let old = self.layers.remove(&dst);
        if let Some(layer) = incoming {
            self.layers.insert(dst, layer);
        }
        if op == 0x2a
            && let Some(layer) = old
        {
            self.layers.insert(src, layer);
        }
    }
}

#[derive(Clone)]
pub(super) struct View {
    retire: bool,
    mode: u8,
    ticks: u32,
    duration: u32,
    pub(super) opacity: u8,
}
impl Default for View {
    fn default() -> Self {
        Self {
            retire: false,
            mode: 1,
            ticks: 0,
            duration: 1,
            opacity: 255,
        }
    }
}
impl View {
    pub(super) fn start(&mut self, mode: u8, duration: u16) {
        self.retire = false;
        self.mode = mode;
        self.ticks = 0;
        self.duration = u32::from(duration.max(1));
        self.tick();
    }
    pub(super) fn fade_away(&mut self, mode: u8, duration: u16) {
        self.start(mode, duration);
        self.retire = true;
    }
    pub(super) fn expired(&self) -> bool {
        self.retire && !self.busy()
    }
    pub(super) fn visible(&self) -> bool {
        self.mode == 1
    }
    pub(super) fn busy(&self) -> bool {
        self.mode >= 2
    }
    pub(super) fn replacement(&self) -> bool {
        matches!(self.mode, 6 | 7)
    }
    pub(super) fn advance(&mut self, skip: bool) -> bool {
        if skip && matches!(self.mode, 2..=7) {
            self.ticks = self.duration;
        }
        self.tick()
    }
    pub(super) fn tick(&mut self) -> bool {
        let old = self.opacity;
        if self.ticks >= self.duration {
            self.mode = match self.mode {
                2 | 4 | 6 => 1,
                3 | 5 | 7 => 0,
                m => m,
            };
        }
        self.ticks = self.ticks.saturating_add(1);
        let t = (self.ticks.min(self.duration) * 128 / self.duration) as u8;
        let alpha = match self.mode {
            0 => 0,
            1 | 9 => 128,
            2 | 6 => t,
            3 | 7 => 128 - t,
            4 => t.saturating_mul(2).min(128),
            5 if t <= 64 => t.saturating_mul(2),
            5 => 128,
            _ => return false,
        };
        if self.mode == 9 {
            self.mode = 1
        }
        self.opacity = alpha.saturating_mul(2);
        old != self.opacity
    }
}

/// Ratio used by the PSP automatic transform handlers (1FF2C).
/// Preserve the original single precision evaluation and truncation.
pub(super) struct Ratio(i32, i32);
impl Ratio {
    pub(super) fn new(step: i32, total: i32, curve: i32) -> Self {
        if step >= total || total <= 0 {
            return Self(1, 1);
        }
        let mut t = step as f32 / total as f32;
        if curve != 0 {
            let factor = if curve < 0 {
                1.0 - curve as f32
            } else {
                1.0 / (curve as f32 + 1.0)
            };
            let delta = factor - 1.0;
            t = 1.0 - (factor / (t * delta + 1.0) - 1.0) / delta;
        }
        Self((t * total as f32 * 16.0) as i32, total << 4)
    }
    pub(super) fn offset(&self, start: i32, target: i32) -> i32 {
        (target.wrapping_sub(start).wrapping_mul(self.0) << 4) / self.1
    }
}

#[derive(Clone)]
pub(super) struct Transform {
    // Source displacement, displayed dimensions, and pivot, in pixels.
    base: [i32; 6],
    delta: [i32; 6],
    saved: [i32; 6],
}
impl Transform {
    pub(super) fn new(w: usize, h: usize) -> Self {
        Self {
            base: [0, 0, w as i32, h as i32, 0, 0],
            delta: [0; 6],
            saved: [0; 6],
        }
    }
    pub(super) fn restore(&mut self, values: [i32; 4], character: bool) {
        let at = if character { 4 } else { 0 };
        self.base[at..at + 2].copy_from_slice(&values[..2]);
        self.base[2..4].copy_from_slice(&values[2..]);
    }
    pub(super) fn record(&self, character: bool) -> [i32; 4] {
        let at = if character { 4 } else { 0 };
        [self.base[at], self.base[at + 1], self.base[2], self.base[3]]
    }
    pub(super) fn commit(&mut self) {
        for i in 0..6 {
            self.saved[i] = self.delta[i] >> 4;
            self.base[i] = self.base[i].wrapping_add(self.saved[i]);
            self.delta[i] = 0;
        }
    }
    fn set(&mut self, i: usize, target: i32, ratio: &Ratio) {
        if i < 4 && target == 0 {
            self.base[i] = self.saved[i];
        }
        self.delta[i] = ratio.offset(self.base[i], target);
    }
    fn fixed(&self, i: usize) -> i32 {
        (self.base[i] << 4).wrapping_add(self.delta[i])
    }
    pub(super) fn rect(&self) -> [i32; 4] {
        [
            self.fixed(0).wrapping_add(self.fixed(4)),
            self.fixed(1).wrapping_add(self.fixed(5)),
            self.fixed(2),
            self.fixed(3),
        ]
    }
}
impl Layer {
    pub(super) fn auto_position(&mut self, x: i32, y: i32, ratio: &Ratio) {
        self.motion.offset = [ratio.offset(self.x, x), ratio.offset(self.y, y)];
    }
    pub(super) fn auto_transform(&mut self, uv: bool, values: [i32; 4], ratio: &Ratio) {
        for i in 0..2 {
            let (native, canvas) = if i == 0 {
                (self.original.w as i32, 480)
            } else {
                (self.original.h as i32, 360)
            };
            if uv {
                let span = values[i + 2];
                // Avoid the native divide trap on malformed zero extents.
                if span != 0 {
                    self.transform
                        .set(i + 2, native.wrapping_mul(canvas) / span, ratio);
                }
                let scaled = self.transform.fixed(i + 2);
                let shift = scaled.wrapping_mul(values[i]) / (canvas * 16);
                self.transform.set(i, shift, ratio);
                self.transform.set(i + 4, 0, &Ratio(1, 1));
            } else {
                self.transform.set(i + 2, values[i], ratio);
                self.transform.set(i + 4, values[i + 2], ratio);
            }
        }
    }
}

use crate::vm::trig;
pub(in crate::host) fn wave(phase: i32, cosine: bool) -> i32 {
    // 79F80 and 79FD0 truncate to a 2048-step turn. Three magnitudes
    // in the handheld quarter table are one below the shared table.
    let angle = (phase / 32).rem_euclid(2048) + if cosine { 512 } else { 0 };
    let value = trig(angle << 5, false);
    let folded = angle & 1023;
    match folded.min(1024 - folded) {
        111 | 210 | 284 => value - value.signum(),
        _ => value,
    }
}

impl Layer {
    /// 10AEC writes temporary offsets in sixteenths of a pixel.
    pub(super) fn bounce(&mut self, cmd: &[u8], step: i32) -> std::io::Result<()> {
        let arg = |i: usize| i32::from(u16::from_le_bytes([cmd[i], cmd[i + 1]]));
        let (target, height, cycles, total) = (arg(2), arg(4), arg(6), arg(10));
        if cycles == 0 || total == 0 {
            return Err(crate::invalid());
        }
        let progress = step.wrapping_mul(cycles);
        let x_wave = wave((step << 14) / total, false);
        let y_wave = wave((progress << 15) / total, false);
        let x = target.wrapping_sub(self.x) << 4;
        let y = (height.wrapping_mul(cycles - progress / total) << 4) / cycles;
        self.motion.offset = [
            x.wrapping_mul(x_wave) / 65536,
            (y.wrapping_mul(y_wave) / 65536).abs(),
        ];
        Ok(())
    }
}

impl Player {
    pub(super) fn position_window(&mut self, cmd: [u8; 8]) {
        let [x, y] = [2, 4].map(|at| i32::from(i16::from_le_bytes([cmd[at], cmd[at + 1]])));
        let [mut left, mut top] = self.message.origin;
        if x != -1000 {
            left = x
        }
        if y != -1000 {
            top = y
        }
        if cmd[1] != 0 {
            let actor = self.layers.values().find(|layer| {
                layer.asset >> 12 == 3
                    && layer.view.visible()
                    && self.directory.actors.get(usize::from(layer.asset & 4095))
                        == Some(&u16::from(cmd[1]))
            });
            if let Some(layer) = actor {
                let (width, height) = (layer.image.w as i32, layer.image.h as i32);
                left = match x {
                    -1004 => layer.x + width / 4,
                    -1003 => layer.x - width / 4,
                    ..=-1001 => layer.x + x + 2000,
                    _ => left,
                };
                top = match y {
                    -1002 => height / 2 - layer.y + height / 4,
                    -1001 => height / 2 - layer.y - height / 4,
                    ..=-1003 => y - layer.y + 2000,
                    _ => top,
                };
            } else {
                if x <= -1000 {
                    left = 320;
                }
                if y <= -1000 {
                    top = 224;
                }
            }
        }
        self.message.origin = [left, top];
    }
}

impl Transform {
    pub(super) fn effect_pair(&mut self, at: usize, target: [i32; 2], ratio: &Ratio, commit: bool) {
        for (n, v) in target.into_iter().enumerate() {
            let i = at + n;
            self.set(i, v, ratio);
            if commit {
                self.saved[i] = self.delta[i] >> 4;
                self.base[i] = self.base[i].wrapping_add(self.saved[i]);
                self.delta[i] = 0;
            }
        }
    }
}
