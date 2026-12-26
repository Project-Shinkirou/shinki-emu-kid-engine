use super::{Game, Image, anchor};
use std::sync::Arc;

pub(super) type Actor = (Arc<Image>, i32);

/// One outstanding handoff from a temporary drawing task to the
/// persistent task for this character slot.
#[derive(Default)]
pub(super) struct Swap {
    resident: i32,
    pub(super) old: Option<Actor>,
    task: Option<i32>,
}

impl Game {
    pub(super) fn stage_actor(&mut self, slot: i32) -> std::io::Result<()> {
        let target = self.state.get(68 + slot)?;
        // The resident can be live before the script assigns priority 34.
        self.actor_swaps[slot as usize] = self.state.task_serial(target).map(|_| Swap {
            resident: target,
            old: self.sprites.get(&slot).cloned(),
            task: None,
        });
        Ok(())
    }

    pub(super) fn detach_visual_task(&mut self, id: i32) {
        // Task IDs can be reused after release. Never bind retained
        // content to the next occupant of a released slot.
        if let Some(scene) = &mut self.transition.resident {
            if scene.tasks[0] == id {
                self.transition.resident = None;
            } else {
                for (slot, task) in scene.tasks[1..].iter().enumerate() {
                    if *task == id {
                        scene.actors[slot] = None;
                    }
                }
            }
        }
        if self.transition.layer_task == Some(id) {
            self.transition.layer_task = None;
        }
        for swap in &mut self.actor_swaps {
            if let Some(item) = swap {
                if item.resident == id {
                    *swap = None;
                } else if item.task == Some(id) {
                    // A temporary task disappearing is not a 1020 commit.
                    // Keep the resident bitmap until mode 4/5 publishes.
                    item.task = None;
                }
            }
        }
    }
    pub(super) fn start_actor(&mut self, slot: i32) {
        if let Some(swap) = &mut self.actor_swaps[slot as usize] {
            swap.task = Some(self.state.task_id());
        }
    }

    pub(super) fn draw_layers(
        &mut self,
        pixels: &mut [u8],
        include_system: bool,
    ) -> std::io::Result<()> {
        if include_system && !self.extended {
            self.cache_draw_state(None)?;
        }
        let text_task = if include_system {
            self.text_task()
        } else {
            None
        };
        use super::scheduler::{DRAW, order_tasks};
        let resident = [
            self.state.get(68).unwrap_or_default(),
            self.state.get(69).unwrap_or_default(),
        ];
        let background = self.state.get(67).unwrap_or_default();
        let previous = if self.state.layer_busy(55).unwrap_or(false) {
            self.transition
                .resident
                .as_ref()
                .filter(|s| s.tasks[0] == background)
        } else {
            None
        };
        let temporary = self.transition.layer_task;
        let mut actors = Vec::with_capacity(4);
        for (slot, &task) in resident.iter().enumerate() {
            let current = self.sprites.get(&(slot as i32));
            let retained = previous
                .filter(|scene| scene.tasks[slot + 1] == task)
                .and_then(|scene| scene.actors[slot].as_ref());
            if let Some(swap) = &self.actor_swaps[slot] {
                if let (Some(id), Some(actor)) = (swap.task, current) {
                    actors.push((id, actor, true));
                }
                if let Some(old) = swap.old.as_ref().or(retained) {
                    actors.push((swap.resident, old, false));
                }
            } else if let Some(actor) = retained.or(current) {
                actors.push((
                    if task == 0 { -1 - slot as i32 } else { task },
                    actor,
                    false,
                ));
            }
        }
        let mut draws = Vec::new();
        for (id, group) in self.task_groups() {
            if self.controls.panel == super::Panel::Hidden
                && [75, 93, 142]
                    .iter()
                    .any(|&key| self.state.get(key).ok() == Some(id))
            {
                continue;
            }
            let bits = self.groups.get(&group).copied().unwrap_or(DRAW);
            let reg = |key| self.state.task_value(id, key).unwrap_or_default();
            if bits & (DRAW | super::scheduler::SECOND_PASS) != DRAW
                || reg(0) as u32 & DRAW == 0
                || reg(35) == -1
            {
                continue;
            }
            if include_system
                || id == background
                || temporary == Some(id)
                || actors.iter().any(|a| a.0 == id)
            {
                draws.push((reg(34), group, id));
            }
        }
        let mut gpu = if include_system {
            self.gpu_layers.take()
        } else {
            None
        };
        if let Some(plan) = &mut gpu {
            plan.clear([self.fill; 3]);
        }
        let actor_pass = self.transition.drawing_actors();
        if actor_pass {
            self.draw_background(background, pixels, previous, gpu.as_mut());
            if let Some(plan) = &mut gpu {
                plan.seal(pixels);
            }
            self.transition.draw_actors(pixels);
        } else if background == 0 {
            self.draw_background(0, pixels, None, gpu.as_mut());
        }
        // Direct slot restoration can supply artwork without a task list.
        for &(id, _, _) in &actors {
            if id < 0 {
                draws.push((if id == -1 { 120 } else { 100 }, 0, id));
            }
        }
        order_tasks(&self.state, &mut draws, true);
        for (_, _, task) in draws {
            if actor_pass
                && (task == background
                    || temporary == Some(task)
                    || resident.contains(&task)
                    || actors.iter().any(|a| a.0 == task))
            {
                continue;
            }
            if task == background {
                self.draw_background(task, pixels, previous, gpu.as_mut());
            } else if Some(task) == temporary {
                self.draw_background(task, pixels, None, gpu.as_mut());
            } else if let Some(&(_, actor, temporary)) = actors.iter().find(|a| a.0 == task) {
                self.draw_actor(pixels, actor, task, temporary, gpu.as_mut());
            } else if Some(task) == text_task {
                if let Some(plan) = &mut gpu {
                    plan.seal(pixels);
                }
                super::window::draw_text(
                    pixels,
                    &mut self.font,
                    self.reveal.layer(
                        &self.message,
                        self.style,
                        self.dialogue_owner.unwrap_or(self.state.task_id()),
                        &self.typography,
                        self.encoding,
                    ),
                    &self.state,
                    task,
                    self.surfaces.mode,
                )?;
            } else if include_system {
                if let Some(plan) = &mut gpu {
                    plan.seal(pixels);
                }
                self.surfaces
                    .draw_task(&self.state, task, pixels, self.extended);
            }
        }
        if let Some(mut plan) = gpu {
            plan.seal(pixels);
            self.gpu_layers = Some(plan);
        }
        Ok(())
    }

    fn draw_actor(
        &self,
        pixels: &mut [u8],
        (image, position): &Actor,
        task: i32,
        temporary: bool,
        gpu: Option<&mut crate::host::gpu::Layers>,
    ) {
        let Some(anchor) = anchor(*position) else {
            return;
        };
        let field = |key| self.state.task_value(task, key);
        let flags = field(0).unwrap_or(super::scheduler::DRAW as i32) as u32;
        if flags & super::scheduler::DRAW == 0 || (temporary && field(0).is_none()) {
            return;
        }
        let x = field(32).map_or(anchor - image.w as i32 / 2, |v| v >> 16);
        let y = field(33).map_or(600 - image.h as i32, |v| v >> 16);
        if let Some(plan) = gpu {
            // A plain actor (0x8000) uses source alpha. Other effects remain native.
            if flags & 0x1f7000 == 0 && !self.surfaces.mode.low_color() {
                plan.push(image, (x, y), 255, true);
            } else {
                plan.seal(pixels);
            }
        }
        if self.extended
            && self
                .surfaces
                .draw_special(image, true, pixels, (x, y), |k| {
                    field(k).unwrap_or_default()
                })
        {
            return;
        }
        let mode = self
            .surfaces
            .classic_mask(flags, field(37).unwrap_or_default())
            .unwrap_or_else(|| {
                super::super::image::Blit::actor(
                    flags,
                    field(36).unwrap_or_default(),
                    self.surfaces.mode,
                    None,
                )
            });
        image.blit(pixels, (x, y), [0, 0, image.w, image.h], mode);
    }
}
