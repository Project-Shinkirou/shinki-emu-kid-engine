//! Combined background and character display tasks (10868).
use super::{Layer, Player, motion};
use crate::invalid;
use std::io;

// The native display has 96 layer slots and one separate effect at 23C4.
pub(super) const BACKGROUND: u128 = 1 << 127;
use super::sampling::{H as HEIGHT, W as WIDTH};

pub(super) struct Transition {
    old: Vec<u8>,
    task: u8,
    elapsed: usize,
    duration: usize,
}

impl Transition {
    // AD74 selects the frame-count path in 67500. Keep the completed
    // frame before releasing the waiting child.
    pub(super) fn tick(&mut self) -> bool {
        self.elapsed += 1;
        self.elapsed > self.duration
    }

    pub(super) fn draw(&self, pixels: &mut [u8]) {
        draw_capture(
            self.task,
            self.elapsed * 128 / self.duration,
            &self.old,
            pixels,
        );
    }
}

// 134748 task numbers are shared by 33/5A and the full-screen 69 table.
pub(in crate::host) fn draw_capture(task: u8, progress: usize, old: &[u8], pixels: &mut [u8]) {
    if progress >= 128 || old.len() != pixels.len() {
        return;
    }
    if progress == 0 {
        pixels.copy_from_slice(old);
        return;
    }
    if (27..=30).contains(&task) {
        let scale = if task == 30 { 128 - progress } else { progress };
        let w = if task == 28 {
            WIDTH
        } else {
            WIDTH * scale / 128
        };
        let h = if task == 27 {
            HEIGHT
        } else {
            HEIGHT * scale / 128
        };
        let left = (WIDTH - w) / 2;
        let top = (HEIGHT - h) / 2;
        let incoming;
        let source = if task == 30 {
            old
        } else {
            incoming = pixels.to_vec();
            pixels.copy_from_slice(old);
            &incoming
        };
        super::sampling::stretch(
            source,
            pixels,
            [0, 0, WIDTH, HEIGHT],
            [left, top, w * 16, h * 16],
        );
        return;
    }
    let alpha: [u16; WIDTH] = std::array::from_fn(|x| {
        let a = match task {
            24 => 128 - progress,
            25 | 26 => {
                // 6BECC / 6C0A0 / 6C128 shorten the gradient quad
                // at the screen edge while retaining both endpoint alphas.
                let (x, edge) = if task == 25 {
                    (x, (WIDTH + 128) * (128 - progress) / 128)
                } else {
                    (WIDTH - 1 - x, WIDTH + 128 - (WIDTH + 128) * progress / 128)
                };
                let left = edge.saturating_sub(128);
                let right = edge.min(WIDTH);
                if x < left {
                    128
                } else if x >= right {
                    0
                } else {
                    ((right - x) * 2 - 1) * 64 / (right - left)
                }
            }
            31 | 32 => {
                if blind(x, progress, task == 31) {
                    0
                } else {
                    128
                }
            }
            _ => unreachable!(),
        };
        a as u16
    });
    for (i, (dst, src)) in pixels
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(old.as_chunks::<4>().0)
        .enumerate()
    {
        let weight = alpha[i % WIDTH];
        for (out, &old) in dst[..3].iter_mut().zip(src) {
            *out = ((u16::from(*out) * (128 - weight) + u16::from(old) * weight) >> 7) as u8;
        }
    }
}

// 6719C sets the horizontal strip pitch. Both the screen capture
// and solid-color tasks stagger the strips in steps of 32 pixels.
pub(super) fn blind(x: usize, level: usize, from_right: bool) -> bool {
    let strip = WIDTH * 15 / 320;
    let start = x / strip * strip;
    let delay = if from_right {
        (WIDTH - start) / 32
    } else {
        start / 32
    };
    let span = (level * strip / 64).saturating_sub(delay).min(strip);
    if from_right {
        x - start >= strip - span
    } else {
        x - start < span
    }
}

impl Player {
    pub(super) fn compose_scene(&self) -> Vec<u8> {
        self.compose_layers(None)
    }

    pub(super) fn compose_layers(&self, mut gpu: Option<&mut crate::host::gpu::Layers>) -> Vec<u8> {
        if let Some(plan) = gpu.as_mut() {
            plan.clear(self.clear_color);
        }
        let mut pixels = vec![0; 480 * 272 * 4];
        for p in pixels.as_chunks_mut::<4>().0 {
            p[..3].copy_from_slice(&self.clear_color);
            p[3] = 255
        }
        // O15: screen adjustment pans the scene independently of the text window.
        let (dx, dy) = self.tracks.offset();
        Layer::compose(
            &self.layers,
            &mut pixels,
            (dx, dy - self.positions[0]),
            self.tracks.desaturate(),
            gpu.as_deref_mut(),
        );
        if let Some(plan) = gpu {
            plan.seal(&pixels);
        }
        pixels
    }

    pub(super) fn display_batch(&mut self, bytes: [u8; 8], command_pc: usize) -> io::Result<bool> {
        let op = bytes[0];
        let stride = if op == 0x5a { 20 } else { 12 };
        let offset = crate::word(&bytes[4..]);
        let scene = self.scene.view();
        let records = scene
            .commands()
            .get(offset..)
            .and_then(|d| d.get(..usize::from(bytes[1]) * stride))
            .ok_or_else(invalid)?;
        // FE64 checks the preserve flag before bringing down the foreground.
        // Revisit the same instruction after the outgoing views release their slots.
        if bytes[2] == 0
            && let Some(bg) = records
                .chunks_exact(stride)
                .find(|r| r[0] == 0 && r[5] >> 4 != 3 && (r[5] & 15 != 15 || r[4] != 255))
        {
            if !self.message.hidden {
                self.duck_latched = false;
                self.message.hidden = true;
            }
            let frames = if bg[1] == 0 { 1 } else { 10 };
            let mut outgoing = 0u128;
            for (&slot, layer) in self.layers.range_mut(1..32) {
                layer.view.fade_away(3, frames);
                outgoing |= 1u128 << slot;
            }
            if outgoing != 0 {
                self.vm.pc = command_pc;
                self.wait_display = outgoing;
                return Ok(true);
            }
        }
        let mut display = 0u128;
        for row in records.chunks_exact(stride) {
            let slot = row[0];
            let id = u16::from_le_bytes([row[4], row[5]]);
            let character = id >> 12 == 3;
            if slot >= 32 {
                return Err(invalid());
            }
            let remove = id & 4095 == 4095;
            let duration = match u16::from_le_bytes([row[6], row[7]]) {
                0 => 10,
                n => n,
            };
            // 23BC suppresses the normal window dismissal. Character
            // replacement can keep the window when a layer exists.
            if bytes[2] == 0
                && !self.message.hidden
                && (!character || !self.layers.contains_key(&slot) || remove)
            {
                self.duck_latched = false;
                self.message.hidden = true;
            }
            let x = i32::from(i16::from_le_bytes([row[8], row[9]]));
            let y = i32::from(i16::from_le_bytes([row[10], row[11]]));
            // 10578..10608 retire the outgoing character only
            // after its view has finished. FFF is bank-relative.
            if character && remove {
                if let Some(layer) = self.layers.get_mut(&slot) {
                    let mode = if row[1] == 255 { 3 } else { row[1] };
                    if mode <= 7 {
                        layer.view.fade_away(mode, duration);
                        display |= 1u128 << slot;
                    } else {
                        self.missing
                            .record("BIP character view", op.into(), Some(mode.into()));
                    }
                }
                continue;
            }
            if !character && !remove && matches!(row[1], 2..=7) {
                // 5DDC captures the outgoing frame before installing the new layer.
                self.graphics_state.transition = Some(Transition {
                    old: self.compose_scene(),
                    task: [24, 25, 26, 31, 32, 28][usize::from(row[1] - 2)],
                    elapsed: 0,
                    duration: usize::from(u16::from_le_bytes([row[6], row[7]]).max(1)),
                });
                display |= BACKGROUND;
            }
            // 101D0 copies the current background into slot + 32.
            if !character
                && !remove
                && row[1] == 1
                && let Some(mut old) = self.layers.remove(&slot)
            {
                old.view.fade_away(3, u16::from_le_bytes([row[6], row[7]]));
                self.layers.insert(slot + 32, old);
                display |= 1u128 << (slot + 32);
            }
            let previous = if character && row[1] == 255 {
                self.layers.remove(&slot)
            } else {
                None
            };
            self.graphics_state.install(
                &mut self.layers,
                &mut self.graphics,
                &mut self.progress,
                slot,
                id,
                Some((x, y)),
            )?;
            if let Some(layer) = self.layers.get_mut(&slot) {
                // The ordinary centered PSP backdrop starts 16 logical rows
                // above the viewport, before the 5A camera transform.
                if matches!(op, 0x33 | 0x5a)
                    && slot == 0
                    && (x, y) == (0, 0)
                    && matches!(id >> 12, 1 | 2)
                    && (layer.image.w, layer.image.h) == (480, 360)
                {
                    layer.y = -16;
                }
                if character && y == 0 && (layer.image.w, layer.image.h) == (480, 360) {
                    layer.y = -16;
                }
                if row[2] != 255 {
                    layer.priority = row[2].into();
                }
                if character {
                    // 106F0 clones the old sprite to slot + 32.
                    // Replacement keeps its anchor unless byte 3 requests new coordinates.
                    if let Some(mut old) = previous {
                        if row[3] == 0 {
                            let (ox, oy) = old.position();
                            layer.x = ox + old.image.w as i32 / 2 - layer.image.w as i32 / 2;
                            layer.y = oy;
                        }
                        old.view.fade_away(7, duration);
                        layer.view.start(6, duration);
                        self.layers.insert(slot + 32, old);
                    } else {
                        let mode = if row[1] == 255 { 2 } else { row[1] };
                        if mode <= 7 {
                            layer.view.start(mode, duration);
                        } else {
                            self.missing
                                .record("BIP character view", op.into(), Some(mode.into()));
                        }
                    }
                    display |= 1u128 << slot;
                }
            }
            // 10274 resolves the four extra words through 95CC,
            // then calls the same transform and commit as 56/57.
            if op == 0x5a
                && !character
                && let Some(layer) = self.layers.get_mut(&slot)
            {
                let values = std::array::from_fn(|i| {
                    let at = 12 + i * 2;
                    i32::from(
                        self.vm
                            .registers
                            .read(u16::from_le_bytes([row[at], row[at + 1]])),
                    )
                });
                layer.auto_transform(true, values, &motion::Ratio::new(1, 1, 0));
                layer.transform.commit();
            }
        }

        self.wait_display = display;
        Ok(display != 0)
    }
}
