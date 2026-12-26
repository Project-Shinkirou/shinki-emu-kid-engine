//! SC3 scene transition progress in native 800 x 600 coordinates.
use super::{Game, actors::Actor, anchor, stem};
use crate::vm::State;
use std::io;

/// The three current layers own distinct buffers. Select replacements
/// before retiring any old layers, including unchanged members of a pair.
/// 255 denotes an unallocated layer on the extended renderer.
fn free_buffers(vm: &State) -> io::Result<[i32; 2]> {
    let current = [vm.get(13)?, vm.get(14)?, vm.get(15)?];
    let mut available = (0..5).filter(|id| !current.contains(id));
    Ok([available.next().unwrap(), available.next().unwrap()])
}

fn rotate_background(vm: &mut State) -> io::Result<()> {
    let next = free_buffers(vm)?[0];
    vm.set(8, vm.get(13)?)?;
    vm.set(7, next)?;
    vm.set(13, next)?;
    vm.set(55, 1)
}

/// Load saved characters sequentially. Unlike a paired placement, the
/// second character may reuse the former buffer of the first one.
pub(super) fn restore_character(vm: &mut State, slot: i32, effect: i32) -> io::Result<()> {
    vm.set(7 + slot, vm.get(14 + slot)?)?;
    vm.set(14 + slot, free_buffers(vm)?[0])?;
    vm.set(63 + slot, effect)
}

pub(super) fn actor_effect(request: i32, occupied: bool, remove: bool) -> i32 {
    if request == 3 {
        1 + i32::from(occupied && !remove)
    } else {
        request
    }
}

// 0111 composites actor bitmaps against the current background, before
// window slots 5 and 6. Preserve both source images across the handoff.
#[derive(Default)]
struct ActorPass {
    old: [Option<Actor>; 2],
    next: [Option<Actor>; 2],
    selected: u8,
}

impl ActorPass {
    fn paint(pixels: &mut [u8], actor: &Actor, alpha: Option<i32>, rows: Option<(usize, bool)>) {
        use super::super::image::{Blit, PixelMode};
        let (image, position) = actor;
        let Some(center) = anchor(*position) else {
            return;
        };
        let x = center - image.w as i32 / 2;
        let y = 600 - image.h as i32;
        let blit = || {
            Blit::actor(
                if alpha.is_some() { 0x4000 } else { 0x8000 },
                alpha.unwrap_or(256),
                PixelMode::Classic,
                None,
            )
        };
        if let Some((step, incoming)) = rows {
            for line in 0..image.h.min(600) {
                if (line / 20 + line % 20 < step) == incoming {
                    image.blit(
                        pixels,
                        (x, 599 - line as i32),
                        [0, image.h - 1 - line, image.w, 1],
                        blit(),
                    );
                }
            }
        } else {
            image.blit(pixels, (x, y), [0, 0, image.w, image.h], blit());
        }
    }

    fn draw(&self, pixels: &mut [u8], mode: i32, step: usize) {
        // N 75CE/762E, 7CAE/7CD0, 82D7/8314 and D DA9E/DAFE,
        // E17E/E1A0, E7A7/E7E4 always put slot one over slot zero.
        // 82BD and 82F9 (D E78D and E7C9) load the same counter.
        // The first selected slot determines the direction for both.
        let lead = usize::from(self.selected & 1 == 0);
        let progress = step as i32 * 32;
        let weight = if self.next[lead].is_some() {
            progress
        } else {
            256 - progress
        };
        for slot in 0..2 {
            let old = self.old[slot].as_ref();
            let next = self.next[slot].as_ref();
            if self.selected & (1 << slot) == 0 {
                if let Some(actor) = old {
                    Self::paint(pixels, actor, None, None);
                }
            } else if mode == 8 {
                for (actor, incoming) in [(old, false), (next, true)] {
                    if let Some(actor) = actor {
                        Self::paint(pixels, actor, None, Some((step, incoming)));
                    }
                }
            } else if let Some(actor) = next.or(old) {
                Self::paint(pixels, actor, Some(weight), None);
            }
        }
    }
}

// 1020 stages an independent buffer. Resident tasks retain the old
// resources, but their draw flags, positions and opacity remain live.
pub(super) struct ResidentScene {
    pub(super) image: Option<std::sync::Arc<super::Image>>,
    pub(super) origin: (i32, i32),
    pub(super) fill: u8,
    pub(super) actors: [Option<Actor>; 2],
    pub(super) tasks: [i32; 3],
}

#[derive(Default)]
pub(super) struct Transition {
    previous: Vec<u8>,
    pub(super) resident: Option<ResidentScene>,
    mode: i32,
    rows: Vec<(usize, usize)>,
    step: usize,
    blend_step: usize,
    running: bool,
    actors: Option<ActorPass>,
    pub(super) layer_task: Option<i32>,
}

impl Game {
    pub(super) fn prepare_background(&mut self, mode: i32, speed: i32) -> io::Result<()> {
        self.background_transition(mode, speed)?;
        rotate_background(&mut self.state)
    }
    pub(super) fn background_transition(&mut self, mode: i32, speed: i32) -> io::Result<()> {
        let tasks = [
            self.state.get(67)?,
            self.state.get(68)?,
            self.state.get(69)?,
        ];
        let resident = self.state.task_serial(tasks[0]).map(|_| ResidentScene {
            tasks,
            image: self.background.clone(),
            origin: self.origin,
            fill: self.fill,
            actors: std::array::from_fn(|i| match &self.actor_swaps[i] {
                Some(swap) => swap.old.clone(),
                None => self.sprites.get(&(i as i32)).cloned(),
            }),
        });
        self.transition = Transition {
            mode,
            resident,
            previous: if (1..=7).contains(&mode) {
                self.scene_pixels()?
            } else {
                Vec::new()
            },
            ..Default::default()
        };
        self.state.set(57, mode)?;
        self.state.set(58, speed)?;
        Ok(())
    }

    pub(super) fn prepare_sprite_transition(&mut self, effect: i32) {
        self.sprite_transition = Transition {
            actors: (effect != 0).then(|| ActorPass {
                old: std::array::from_fn(|i| self.sprites.get(&(i as i32)).cloned()),
                ..Default::default()
            }),
            ..Default::default()
        };
    }

    pub(super) fn change_characters(
        &mut self,
        op: u16,
        args: &[i32],
        names: &[&[u8]],
        lighting: Option<super::Lighting>,
    ) -> io::Result<()> {
        let paired = matches!(op, 0x1014 | 0x1015);
        let remove = matches!(op, 0x1012 | 0x1015);
        let slot = i32::from(args[0] != 0);
        let effect = match op {
            0x1011 => args[2],
            0x1012 | 0x1014 => args[1],
            0x1015 => args[0],
            _ => 0,
        };
        let reserved = free_buffers(&self.state)?;
        let mut mask = 0;

        for index in 0..2 {
            if !paired && index != slot {
                continue;
            }
            let occupied = self.sprites.contains_key(&index);
            let managed = self
                .state
                .task_serial(self.state.get(68 + index)?)
                .is_some();
            let position = match op {
                0x1011 | 0x1013 => args[1],
                0x1014 if index == 0 => args[0],
                0x1014 if lighting.is_some() => {
                    if args[0] == 0 {
                        2
                    } else {
                        0
                    }
                }
                0x1014 => match args[0] {
                    0 => 2,
                    2 => 0,
                    _ => self.state.get(65 + index)?,
                },
                _ => 255,
            };
            let name_index = if paired { index as usize } else { 0 };
            if remove {
                // 1091C / 17320 and 10FB3 / 17AB3 check the resident
                // visibility word. Detached streams have no such task.
                let visible = if managed {
                    self.state.get(77 + index)? != 0
                } else {
                    occupied
                };
                if !visible {
                    self.sprite_names.remove(&index);
                    self.sprites.remove(&index);
                    if self.extended {
                        self.state.set(14 + index, 255)?;
                    }
                    continue;
                }
            } else if op == 0x1013 {
                if self.state.get(65 + index)? == position {
                    continue;
                }
            } else if self
                .sprite_names
                .get(&index)
                .is_some_and(|n| n.eq_ignore_ascii_case(stem(names[name_index])))
            {
                continue;
            }
            if mask == 0 {
                self.prepare_sprite_transition(effect);
            }
            self.stage_actor(index)?;
            mask |= 1 << index;
            let resolved = actor_effect(effect, occupied, remove);
            self.state.set(63 + index, resolved)?;
            self.state.set(7 + index, self.state.get(14 + index)?)?;

            if remove {
                self.state.set(65 + index, 255)?;
                self.sprite_names.remove(&index);
                self.sprites.remove(&index);
                // The 3D renderer releases a managed buffer only on
                // the final pass, once the hide task has committed.
                if self.extended && !managed {
                    self.state.set(14 + index, 255)?;
                }
                if !managed {
                    self.state.set(77 + index, 0)?;
                }
            } else if op == 0x1013 {
                self.state.set(65 + index, position)?;
                if let Some((_, pos)) = self.sprites.get_mut(&index) {
                    *pos = position;
                }
            } else {
                self.place_character(index, position, names[name_index], lighting)?;
                self.state.set(14 + index, reserved[name_index])?;
                if !managed {
                    self.state.set(77 + index, 1)?;
                }
            }
        }
        self.finish_actor_request(mask)
    }
    pub(super) fn finish_actor_request(&mut self, mask: i32) -> io::Result<()> {
        if mask != 0 {
            self.state.set(62, mask - 1)?;
            self.state.set(76, 1)?;
            // 6FB0 / D480 select by the first active slot. A paired
            // routine is used only for two requests of the same family.
            let family = |n| match n {
                1 => 8,
                2 | 3 => 5,
                _ => 0,
            };
            let first = if mask & 1 != 0 {
                family(self.state.get(63)?)
            } else {
                0
            };
            let second = if mask & 2 != 0 {
                family(self.state.get(64)?)
            } else {
                0
            };
            let t = &mut self.sprite_transition;
            t.mode = if first != 0 { first } else { second };
            if t.mode == 0 {
                t.actors = None;
            }
            if let Some(pass) = &mut t.actors {
                pass.selected = if first == second {
                    3
                } else if first != 0 {
                    1
                } else {
                    2
                };
                pass.next = std::array::from_fn(|i| self.sprites.get(&(i as i32)).cloned());
            }
        }
        Ok(())
    }
    pub(super) fn begin_transition(&mut self, sprite: bool) -> io::Result<()> {
        self.state.set(9, 1)?;
        self.state.set(5, if sprite { 4 } else { 1 })?;
        if sprite {
            self.transition = std::mem::take(&mut self.sprite_transition);
        } else {
            // 0110 uses the saved flat frame as its source. The destination
            // must be rendered from the new scene, not from that source again.
            self.transition.resident = None;
        }
        let t = &mut self.transition;
        t.step = 0;
        t.blend_step = 0;
        t.rows.clear();
        if matches!(t.mode, 1 | 2) {
            for _ in 0..600 {
                t.rows.push((0, 4 + self.state.random_below(8)? as usize));
            }
        }
        t.running = !t.previous.is_empty() || (t.actors.is_some() && t.mode != 0);
        Ok(())
    }

    pub(super) fn step_transition(&mut self) -> io::Result<bool> {
        let skip = self.controls.effective_skip;
        let t = &mut self.transition;
        if !t.running {
            return Ok(false);
        }
        t.step += 1;
        t.running = match t.mode {
            1 | 2 => {
                let mut changed = false;
                for (x, speed) in &mut t.rows {
                    changed |= *x < 800;
                    *x += *speed;
                    *speed += usize::from(self.state.random_below(3)? == 1);
                }
                changed
            }
            3 | 4 => t.step <= 50 + 15,
            // Actor blends alone consult the input latch. 4AAFF8 /
            // 4B04D8 in the wipe handlers is row 599, not the skip key.
            5 if t.actors.is_some() => t.step < 8 && !skip,
            5 => {
                // 6AB3 / CF83 skip only the intermediate bitmap blend.
                // The counter and the final copy still advance.
                if self.late_polls == 0 {
                    t.blend_step = t.step;
                }
                t.step < 8
            }
            8 => t.step <= 30 + 19,
            6 | 7 => t.step <= 25 + 15,
            _ => false,
        };
        if !t.running {
            t.actors = None;
        }
        Ok(t.running)
    }
}

impl Transition {
    pub(super) fn commit_background(&mut self) {
        self.layer_task = None;
        self.resident = None;
        if !self.running {
            self.previous = Vec::new();
        }
    }
    pub(super) fn owns_frame(&self) -> bool {
        self.running
    }
    pub(super) fn drawing_actors(&self) -> bool {
        self.running && self.actors.is_some()
    }
    pub(super) fn draw_actors(&self, pixels: &mut [u8]) {
        if let Some(pass) = &self.actors {
            pass.draw(pixels, self.mode, self.step);
        }
    }
    pub(super) fn composite(&self, pixels: &mut [u8]) {
        if !self.running {
            return;
        }
        if self.actors.is_some() {
            return;
        }
        if self.mode == 5 {
            let alpha = self.blend_step * 32;
            for (dst, &src) in pixels.iter_mut().zip(&self.previous) {
                *dst = ((*dst as usize * alpha + src as usize * (256 - alpha)) >> 8) as u8;
            }
            return;
        }
        if matches!(self.mode, 1 | 2) {
            for ((row, old), &(end, _)) in pixels
                .as_chunks_mut::<3200>()
                .0
                .iter_mut()
                .zip(self.previous.as_chunks::<3200>().0)
                .zip(&self.rows)
            {
                let edge = end.min(800) * 4;
                let keep = if self.mode == 1 {
                    edge..3200
                } else {
                    0..3200 - edge
                };
                row[keep.clone()].copy_from_slice(&old[keep]);
            }
            return;
        }
        // Each new block starts one tick later. Earlier blocks advance
        // by one column on the same tick, mirrored for the paired wipes.
        for x in 0usize..800 {
            let column = match self.mode {
                4 => 799 - x,
                6 => x.min(799 - x),
                7 => 399 - x.min(799 - x),
                _ => x,
            };
            if column / 16 + column % 16 >= self.step {
                for offset in (x * 4..pixels.len()).step_by(3200) {
                    pixels[offset..offset + 4].copy_from_slice(&self.previous[offset..offset + 4]);
                }
            }
        }
    }
}
