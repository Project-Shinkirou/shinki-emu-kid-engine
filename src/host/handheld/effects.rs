use super::{Layer, Player, motion::Ratio};
use crate::{invalid, word};
use std::io;

#[derive(Clone, Default)]
pub(super) struct Queue {
    commands: Vec<Effect>,
}
#[derive(Clone, Default)]
struct Effect {
    kind: u8,
    duration: i16,
    curve: i16,
    x: i32,
    y: i32,
    age: i32,
    done: bool,
    initial: Option<i32>,
    tint: Option<[u8; 4]>,
}
impl Effect {
    fn parse(bytes: &[u8]) -> Self {
        Self {
            kind: bytes[1],
            duration: i16::from_le_bytes([bytes[4], bytes[5]]),
            curve: i16::from_le_bytes([bytes[6], bytes[7]]),
            x: word(&bytes[8..]) as i32,
            y: word(&bytes[12..]) as i32,
            ..Default::default()
        }
    }
}
impl Layer {
    pub(super) fn effects_active(&self) -> bool {
        self.effects.commands.iter().any(|c| !c.done)
    }
    pub(super) fn step_effects(&mut self, delta: i32) -> bool {
        let mut queue = std::mem::take(&mut self.effects);
        for c in &mut queue.commands {
            if c.done {
                continue;
            }
            let total = i32::from(c.duration).abs();
            c.age += delta;
            c.done = total == 0 || c.age > total;
            let ratio = Ratio::new(c.age.min(total), total, c.curve.into());
            match c.kind {
                1 if self.asset >> 12 != 3 => {
                    self.transform.effect_pair(4, [c.x, c.y], &ratio, c.done)
                }
                2 | 3 => {
                    if c.initial.is_none() {
                        self.commit_position();
                        c.initial = Some(0);
                    }
                    let (x, y) = if c.kind == 3 {
                        (self.x.wrapping_add(c.x), self.y.wrapping_add(c.y))
                    } else {
                        (c.x, c.y)
                    };
                    self.auto_position(x, y, &ratio);
                    if c.done {
                        self.commit_position();
                    }
                }
                4 => {
                    let from = *c.initial.get_or_insert(self.effect_alpha);
                    self.effect_alpha =
                        (from + (ratio.offset(from, c.x.clamp(0, 128)) >> 4)).clamp(0, 128);
                }
                5 => {
                    let size = [
                        (self.image.w as i32).wrapping_mul(c.x) / 1000,
                        (self.image.h as i32).wrapping_mul(c.y) / 1000,
                    ];
                    self.transform.effect_pair(2, size, &ratio, c.done);
                }
                10 => return true,
                11 => self.animation.set_plane_mode(c.x as u8),
                13 => self.priority = c.x.clamp(0, 254) as u16,
                16 => {
                    let start = *c.tint.get_or_insert(self.tint);
                    let [a, r, g, b] = c.x.to_be_bytes();
                    let target = [r, g, b, a];
                    let color = std::array::from_fn(|i| {
                        let from = i32::from(start[i]);
                        let to = i32::from(target[i]) * 128 / 255;
                        (from + (ratio.offset(from, to) >> 4)).clamp(0, 255) as u8
                    });
                    if self.tint != color {
                        self.modulate(color);
                    }
                }
                _ => {}
            }
            if c.duration > 0 && !c.done {
                break;
            }
        }
        self.effects = queue;
        false
    }
}
impl Player {
    pub(super) fn effect_command(&mut self, cmd: [u8; 16]) -> io::Result<bool> {
        let effect = Effect::parse(&cmd);
        let id = effect.x;
        let slot = if id == -1 {
            self.graphics_state.last
        } else {
            u8::try_from(id).unwrap_or(255)
        };
        match effect.kind {
            0 => {
                if slot >= 96 {
                    return Err(invalid());
                }
                let pending = std::mem::take(&mut self.pending_effects.commands);
                if let Some(layer) = self.layers.get_mut(&slot) {
                    let queue = &mut layer.effects.commands;
                    if matches!(effect.y, 1 | 2) && queue.len() + pending.len() > 32 {
                        return Err(invalid());
                    }
                    match effect.y {
                        1 => {
                            queue.splice(..0, pending);
                        }
                        2 => queue.extend(pending),
                        _ => *queue = pending,
                    }
                    if layer.step_effects(0) {
                        self.layers.remove(&slot);
                    }
                }
            }
            17 => {
                if id == -1 {
                    self.layers.clear();
                    self.clear_color = [0; 3];
                } else {
                    self.layers.remove(&slot);
                }
            }
            18 => self.layers.retain(|&n, _| i32::from(n) == id),
            19 => {
                if !(0..96).contains(&id) {
                    return Err(invalid());
                }
                self.graphics_state.last = slot;
            }
            20 => return Ok(self.layers.get(&slot).is_some_and(Layer::effects_active)),
            21 => self.clear_color = [cmd[10], cmd[9], cmd[8]],
            _ => {
                if self.pending_effects.commands.len() >= 32 {
                    return Err(invalid());
                }
                if !matches!(effect.kind, 1..=5 | 7 | 10 | 11 | 13 | 16) {
                    self.missing
                        .record("BIP effect command", 0x79, Some(effect.kind.into()))
                }
                if effect.kind == 10 {
                    self.cancel_skip();
                }
                self.pending_effects.commands.push(effect);
            }
        }
        Ok(false)
    }
}

impl Player {
    fn retire_actor(&mut self, slot: u8, duration: i16, curve: i16) {
        if duration == 0 {
            self.layers.remove(&slot);
            return;
        }
        if let Some(mut layer) = self.layers.remove(&slot) {
            layer.effects.commands = vec![
                Effect {
                    kind: 4,
                    duration,
                    curve,
                    ..Default::default()
                },
                Effect {
                    kind: 10,
                    ..Default::default()
                },
            ];
            self.layers.insert(slot + 32, layer);
        }
    }
    pub(super) fn layer_command(&mut self, cmd: [u8; 8]) -> io::Result<()> {
        let slot = cmd[1];
        let asset = u16::from_le_bytes([cmd[2], cmd[3]]);
        let old = self.layers.get(&slot).cloned();
        self.graphics_state.install(
            &mut self.layers,
            &mut self.graphics,
            &mut self.progress,
            slot,
            asset,
            Some((0, 0)),
        )?;
        if let Some(layer) = self.layers.get_mut(&slot) {
            layer.x = 0;
            if cmd[6..8] == [0, 0] {
                layer.priority = u16::from_le_bytes([cmd[4], cmd[5]]).min(254);
            } else if let Some(previous) = old {
                layer.x = previous.x;
                layer.y = previous.y;
                layer.transform = previous.transform;
                layer.motion = previous.motion;
                layer.priority = previous.priority;
                layer.layer_tag = previous.layer_tag;
                layer.effects = previous.effects;
                layer.effect_alpha = previous.effect_alpha;
            }
        }
        Ok(())
    }
    pub(super) fn stand_command(&mut self, cmd: [u8; 16]) -> io::Result<()> {
        let slot = cmd[1];
        let half = |n: usize| u16::from_le_bytes([cmd[n], cmd[n + 1]]);
        let asset = half(2);
        let x = i32::from(half(4) as i16);
        let y = i32::from(half(6) as i16);
        let scale = i32::from(half(8));
        let priority = half(10).min(254);
        let duration = half(12) as i16;
        let curve = i16::from(cmd[14] as i8);
        let reposition = cmd[15] != 0;
        if slot >= 32 && slot != 255 {
            return Err(invalid());
        }
        if asset == u16::MAX && slot != 255 {
            self.retire_actor(slot, duration, curve);
            return Ok(());
        }
        let previous = self.layers.get(&slot);
        if let Some(layer) = previous
            && layer.asset == asset
        {
            self.graphics_state.last = slot;
            if reposition {
                let x = x - layer.image.w as i32 / 2;
                let layer = self.layers.get_mut(&slot).ok_or_else(invalid)?;
                layer.priority = priority;
                layer.effects.commands = vec![
                    Effect {
                        kind: 2,
                        duration: duration.wrapping_neg(),
                        curve,
                        x,
                        y,
                        ..Default::default()
                    },
                    Effect {
                        kind: 5,
                        duration,
                        curve,
                        x: scale,
                        y: scale,
                        ..Default::default()
                    },
                ];
                layer.step_effects(0);
            }
            return Ok(());
        }
        let preserved = previous
            .filter(|_| !reposition)
            .map(|l| (l.x, l.y, l.priority, l.transform.clone()));
        let fresh = previous.is_none();
        if slot == 255 || fresh || reposition {
            for id in 0..32 {
                if id != slot
                    && self.layers.get(&id).is_some_and(|l| {
                        l.asset >> 12 == 3
                            && ((slot == 255 && x == -1 && y == -1)
                                || (l.x + l.image.w as i32 / 2 == x && l.y == y))
                    })
                {
                    self.retire_actor(id, duration, curve);
                }
            }
        }
        if slot == 255 {
            return Ok(());
        }
        self.graphics_state.install(
            &mut self.layers,
            &mut self.graphics,
            &mut self.progress,
            slot,
            asset,
            Some((x, y)),
        )?;
        if let Some(layer) = self.layers.get_mut(&slot) {
            if let Some((left, top, z, transform)) = preserved {
                layer.x = left;
                layer.y = top;
                layer.priority = z;
                layer.transform = transform;
            } else {
                layer.priority = priority;
                let size = [layer.image.w as i32, layer.image.h as i32]
                    .map(|v| v.wrapping_mul(scale) / 1000);
                layer
                    .transform
                    .effect_pair(2, size, &Ratio::new(1, 1, 0), true);
            }
            if fresh && duration != 0 {
                layer.effect_alpha = 0;
                layer.effects.commands.push(Effect {
                    kind: 4,
                    x: 128,
                    duration,
                    ..Default::default()
                });
            }
        }
        Ok(())
    }
}
