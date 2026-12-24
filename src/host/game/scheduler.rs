//! SC3 task ordering. A frame snapshots runnable IDs before the first
//! dispatch. A child runs synchronously on spawn, but a yielded child
//! cannot take a second turn until the next snapshot.
use super::{Game, Task};
use crate::vm::State;

pub(super) const GROUP_COUNT: i32 = 10;
pub(crate) const DRAW: u32 = 0x2000_0000;
pub(super) const SECOND_PASS: u32 = 0x0400_0000;
const DESTROY: u32 = 0x0800_0000;
const SLEEP: u32 = 0x4000_0000;

/// The native inner loop swaps immediately with every better candidate.
/// Equal priorities can therefore move indirectly across another item.
pub(super) fn order_tasks(state: &State, list: &mut [(i32, i32, i32)], drawing: bool) {
    list.sort_unstable_by_key(|&(_, group, id)| (group, state.task_serial(id), id));
    for first in 0..list.len() {
        for candidate in first + 1..list.len() {
            let a = list[first].0;
            let b = list[candidate].0;
            let precedes = if drawing { b < a } else { b > a };
            if precedes {
                list.swap(first, candidate);
            }
        }
    }
}
#[derive(Default)]
pub(super) struct Frame {
    ordered: Vec<(i32, u64)>,
    cursor: usize,
}
impl Frame {
    fn next(&mut self, game: &mut Game) -> Option<Task> {
        while let Some(&(id, serial)) = self.ordered.get(self.cursor) {
            self.cursor += 1;
            if game.state.task_serial(id) != Some(serial) {
                continue;
            }
            if let Some(idx) = game.suspended.iter().position(|t| t.state.task_id() == id) {
                return game.suspended.remove(idx);
            }
        }
        None
    }
    // N 1C55B / D 228DB sweep only the original snapshot. A newly
    // spawned task remains addressable by its parent until the next scan.
    fn finish(self, game: &mut Game, retired: bool) {
        let active = game.state.task_id();
        // Reclaim in snapshot order: the last released record will be
        // the first available to the next allocator request.
        for (id, serial) in self.ordered {
            if game.state.task_serial(id) == Some(serial)
                && game
                    .state
                    .task_value(id, 0)
                    .is_some_and(|flags| flags as u32 & DESTROY != 0)
            {
                game.release_task(id);
            }
        }
        game.suspended
            .retain(|task| game.state.task_serial(task.state.task_id()).is_some());
        if retired || game.state.task_serial(active).is_none() {
            if let Some(next) = game.suspended.pop_front() {
                game.activate(next);
            } else {
                game.ended = true
            }
        }
        game.waiting = !game.ended && game.dialogue_owner.is_none();
    }
}
impl Game {
    pub(super) fn polls_flag(&self, flag: u16) -> bool {
        self.has_listener(|state, script| state.polls_flag(script, flag))
    }
    pub(super) fn has_listener(
        &self,
        predicate: impl Fn(&State, &crate::sc3::Script<'_>) -> crate::Result<bool>,
    ) -> bool {
        let listening = |state: &State, group: i32, data: &[u8]| {
            let id = state.task_id();
            let group_bits = self.groups.get(&group).copied().unwrap_or(DRAW);
            let local = self.state.task_value(id, 0).unwrap_or_default() as u32;
            if (group_bits | local) & (DESTROY | SLEEP) != 0 || self.state.task_serial(id).is_none()
            {
                return false;
            }
            crate::sc3::Script::parse(data).is_ok_and(|s| predicate(state, &s).unwrap_or(false))
        };
        listening(&self.state, self.group, &self.data)
            || self
                .suspended
                .iter()
                .chain(&self.parents)
                .any(|t| listening(&t.state, t.group, &t.data))
    }

    pub(super) fn task_groups(&self) -> impl Iterator<Item = (i32, i32)> + '_ {
        self.suspended
            .iter()
            .chain(&self.parents)
            .map(|t| (t.state.task_id(), t.group))
            .chain([(self.state.task_id(), self.group)])
    }

    pub(super) fn group_command(&mut self, group: i32, mode: i32, op: u16) -> std::io::Result<()> {
        if !(0..GROUP_COUNT).contains(&group) {
            return Err(crate::invalid());
        }
        let bits = self.groups.entry(group).or_insert(DRAW);
        match mode {
            0 => *bits |= DESTROY,
            1 => *bits |= SLEEP,
            2 => *bits &= !SLEEP,
            3 => *bits &= !DRAW,
            4 => *bits |= DRAW,
            5 => *bits |= SECOND_PASS,
            6 => *bits &= !SECOND_PASS,
            _ => self.missing.record("SC3", op, Some(mode)),
        }
        // Only the software renderer invalidates visible members now
        // (1C63F). Both versions reclaim the group on the next scan.
        if mode == 0 && !self.extended {
            self.cache_draw_state(Some(group))?;
        }
        Ok(())
    }

    // 1C774 / 1BC70. The original software renderer tracks the previous
    // bounds in guest-visible fields even when the host redraws the frame.
    pub(super) fn cache_draw_state(&mut self, destroying: Option<i32>) -> std::io::Result<()> {
        let ids: Vec<_> = self
            .task_groups()
            .filter_map(|(id, group)| {
                let selected = match destroying {
                    Some(target) => group == target,
                    None => {
                        self.groups.get(&group).copied().unwrap_or(DRAW) & (DRAW | SECOND_PASS)
                            == DRAW
                    }
                };
                (selected && self.state.task_serial(id).is_some()).then_some(id)
            })
            .collect();
        for id in ids {
            let read = |key| self.state.task_value(id, key).unwrap_or_default();
            let flags = read(0);
            let visible = flags as u32 & DRAW != 0;
            let refresh = if visible {
                read(35) != -1
            } else {
                destroying.is_none() && read(48) as u32 & DRAW != 0 && read(52) != -1
            };
            if refresh {
                let clean = flags & !0x0040_0000;
                let mut fields = [(0, clean); 14];
                fields[1] = (48, clean);
                for (slot, key) in fields[2..].iter_mut().zip((32..=39).chain(44..=47)) {
                    *slot = (key + 17, read(key));
                }
                if fields.iter().any(|&(key, value)| read(key) != value) {
                    self.state.set_task_fields(id, &fields)?;
                }
            } else if destroying.is_none() && read(48) != flags {
                self.state.set_task_fields(id, &[(48, flags)])?;
            }
        }
        Ok(())
    }

    pub(super) fn release_task(&mut self, id: i32) {
        self.detach_dialogue(id);
        self.detach_visual_task(id);
        self.state.release(id);
    }
    pub(super) fn yield_task(&mut self) -> bool {
        // 0001/8001 invoke the child interpreter directly. Only the
        // outer scheduler performs the post-turn animation dispatch.
        (self.parents.is_empty() && self.state.run_animation()) || self.dispatch_next(false)
    }
    pub(super) fn frame(&mut self) -> Option<Frame> {
        let mut order = Vec::with_capacity(self.suspended.len() + 1);
        let mut dead = Vec::new();
        let mut inspect = |id, group| {
            let group_bits = self.groups.get(&group).copied().unwrap_or(DRAW);
            let local = self.state.task_value(id, 0).unwrap_or_default() as u32;
            if group_bits & DESTROY != 0 || (group_bits & SLEEP == 0 && local & DESTROY != 0) {
                dead.push((group, self.state.task_serial(id), id));
            } else if (group_bits | local) & SLEEP == 0 {
                order.push((self.state.task_value(id, 4).unwrap_or(0), group, id));
            }
        };
        let active = self.state.task_id();
        inspect(active, self.group);
        for t in &self.suspended {
            inspect(t.state.task_id(), t.group)
        }
        for bits in self.groups.values_mut() {
            *bits &= !DESTROY
        }
        // The pre-frame sweep traverses the group lists in insertion
        // order, before the separate execution-priority sort.
        dead.sort_unstable();
        for (_, _, id) in dead {
            self.release_task(id)
        }
        self.suspended
            .retain(|task| self.state.task_serial(task.state.task_id()).is_some());
        order_tasks(&self.state, &mut order, false);
        let mut frame = Frame {
            ordered: order
                .into_iter()
                .filter_map(|(_, _, id)| Some((id, self.state.task_serial(id)?)))
                .collect(),
            cursor: 0,
        };
        let active_live = self.state.task_serial(active).is_some();
        if frame.ordered.first().is_some_and(|&(id, _)| id == active) {
            frame.cursor = 1;
        } else if let Some(next) = frame.next(self) {
            let previous = self.activate(next);
            if active_live {
                self.suspended.push_back(previous)
            }
        } else {
            if !active_live {
                if let Some(next) = self.suspended.pop_front() {
                    self.activate(next);
                } else {
                    self.ended = true;
                }
            }
            self.waiting = !self.ended && self.dialogue_owner.is_none();
            return None;
        }
        Some(frame)
    }
    pub(super) fn dispatch_next(&mut self, retire: bool) -> bool {
        let mut frame = self.pending_frame.take().expect("dispatch inside frame");
        let id = self.state.task_id();
        if retire {
            self.release_task(id)
        }
        if let Some(next) = self.parents.pop().or_else(|| frame.next(self)) {
            let previous = self.activate(next);
            if !retire {
                self.suspended.push_back(previous)
            }
            self.pending_frame = Some(frame);
            return true;
        }
        frame.finish(self, retire);
        false
    }
}
