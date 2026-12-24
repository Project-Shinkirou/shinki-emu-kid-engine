//! BIP task slots share the register bank, scene memory and presentation.
//! Only the execution cursor, call stack and pending waits switch.
use super::{Player, timing::Wait};
use crate::{bip::decompress, invalid};
use std::{collections::BTreeMap, io, sync::atomic::AtomicBool};

const SLOTS: u8 = 5;
#[derive(Default)]
struct Context {
    member: usize,
    pc: usize,
    returns: Vec<(usize, usize)>,
    timer: Option<Wait>,
    disc: Option<DiscStep>,
    motion: Option<super::motion::MotionWait>,
    display: u128,
    audio: Option<super::mixer::AudioWait>,
    waiting: usize,
}
#[derive(Default)]
pub(super) struct Tasks {
    active: u8,
    owner: Option<u8>,
    parked: BTreeMap<u8, Context>,
    scenes: BTreeMap<usize, crate::bip::SceneBuffer>,
    retired: bool,
    ready: [bool; SLOTS as usize],
}
impl Player {
    pub(crate) fn concurrent(&self) -> bool {
        !self.tasks.parked.is_empty() && self.quick.selected.is_none() && !self.tracing()
    }
    pub(super) fn owns_ui(&self) -> bool {
        self.tasks.owner.is_none_or(|id| id == self.tasks.active)
    }
    pub(super) fn spawn_task(&mut self, slot: u8, pc: usize) -> io::Result<()> {
        let id = if slot == 255 {
            let Some(id) =
                (0..SLOTS).find(|&i| i != self.tasks.active && !self.tasks.parked.contains_key(&i))
            else {
                self.missing.record("BIP task slots", 0x4d, None);
                return Ok(());
            };
            id
        } else {
            slot
        };
        if id >= SLOTS || !pc.is_multiple_of(4) || pc >= self.scene.view().commands().len() {
            return Err(invalid());
        }
        if id == self.tasks.active || self.tasks.parked.contains_key(&id) {
            self.missing
                .record("BIP occupied task", 0x4d, Some(id.into()));
            return Ok(());
        }
        self.tasks.parked.insert(
            id,
            Context {
                member: self.vm.member,
                pc,
                ..Default::default()
            },
        );
        Ok(())
    }
    pub(super) fn delete_task(&mut self, slot: u8) -> io::Result<bool> {
        let id = if slot == 255 { self.tasks.active } else { slot };
        if id >= SLOTS {
            return Err(invalid());
        }
        self.tasks.ready[id as usize] = false;
        if self.tasks.owner == Some(id) {
            self.tasks.owner = None;
            self.options.clear();
            self.results.clear();
            self.choice = 0;
            self.selection = Default::default();
            self.message = Default::default();
            self.caption = None;
            self.event_notice = None;
        }
        if id == self.tasks.active {
            self.tasks.retired = true;
            Ok(true)
        } else {
            self.tasks.parked.remove(&id);
            Ok(false)
        }
    }
    pub(super) fn load_member(&mut self, previous: usize, next: usize) -> io::Result<()> {
        let bytes = if let Some(bytes) = self.tasks.scenes.remove(&next) {
            bytes
        } else {
            crate::bip::SceneBuffer::new(decompress(&self.scripts.read(next)?)?)?
        };
        let old = std::mem::replace(&mut self.scene, bytes);
        if previous != next && self.tasks.parked.values().any(|c| c.member == previous) {
            self.tasks.scenes.insert(previous, old);
        }
        Ok(())
    }
    fn activate_task(&mut self, id: u8) -> io::Result<()> {
        if id == self.tasks.active {
            return Ok(());
        }
        let mut next = self.tasks.parked.remove(&id).ok_or_else(invalid)?;
        let previous = self.vm.member;
        std::mem::swap(&mut self.vm.member, &mut next.member);
        std::mem::swap(&mut self.vm.pc, &mut next.pc);
        std::mem::swap(&mut self.vm.returns, &mut next.returns);
        std::mem::swap(&mut self.timing.pending, &mut next.timer);
        std::mem::swap(&mut self.disc_step, &mut next.disc);
        std::mem::swap(&mut self.wait_display, &mut next.display);
        std::mem::swap(&mut self.wait_motion, &mut next.motion);
        std::mem::swap(&mut self.wait_channel, &mut next.audio);
        std::mem::swap(&mut self.waiting, &mut next.waiting);
        if !self.tasks.retired {
            self.tasks.parked.insert(self.tasks.active, next);
        }
        self.tasks.active = id;
        self.tasks.retired = false;
        if previous != self.vm.member {
            self.load_member(previous, self.vm.member)?;
        }
        Ok(())
    }
    pub(super) fn advance(&mut self, confirm: bool, cancel: Option<&AtomicBool>) -> io::Result<()> {
        let foreground = self.tasks.owner.unwrap_or(self.tasks.active);
        self.tasks.ready = [false; SLOTS as usize];
        self.tasks.ready[self.tasks.active as usize] = true;
        for &id in self.tasks.parked.keys() {
            self.tasks.ready[id as usize] = true;
        }
        // Deletion clears the snapshot bit so a newly created task
        // cannot inherit the deleted occupant's remaining turn.
        for id in 0..SLOTS {
            if !self.tasks.ready[id as usize] {
                continue;
            }
            self.activate_task(id)?;
            let input = confirm && id == foreground;
            if self.tasks.owner == Some(id)
                && self.waiting == 0
                && !input
                && !self.choice_transition()
                && !self.auto_choice_pending()
                && !self.skip_active()
            {
                continue;
            }
            self.dispatch_task(input, cancel)?;
            if self.ended {
                return Ok(());
            }
            if self.tasks.retired {
                if self.tasks.parked.is_empty() {
                    self.ended = true;
                    return Ok(());
                }
            } else if self.owns_ui() {
                self.tasks.owner = (self.waiting == 0
                    || self.event_notice.is_some()
                    || self.message.ticks != 0
                    || self.message.voice_wait
                    || self.message.input_wait
                    || self.message.hiding)
                    .then_some(id);
            }
            if self.movie.is_some() {
                break;
            }
        }
        let preferred = self.tasks.owner.unwrap_or(0);
        if self.tasks.parked.contains_key(&preferred) {
            self.activate_task(preferred)?;
        } else if self.tasks.retired
            && let Some(&id) = self.tasks.parked.keys().next()
        {
            self.activate_task(id)?;
        }
        self.tasks
            .scenes
            .retain(|member, _| self.tasks.parked.values().any(|t| t.member == *member));
        Ok(())
    }
}

/// The extracted PSP edition has a no-op drive service. Retain the
/// visual sequence without changing mounts or the active resource root.
pub(super) enum DiscStep {
    Prompt(u16, u8),
    Close(u8),
    Restore(u8),
    Done(u8),
}
impl Player {
    pub(super) fn disc_step(&mut self) -> io::Result<bool> {
        use DiscStep::*;
        let Some(step) = self.disc_step.take() else {
            return Ok(false);
        };
        match step {
            Prompt(asset, disc) => {
                self.graphics_state.install(
                    &mut self.layers,
                    &mut self.graphics,
                    &mut self.progress,
                    0,
                    asset,
                    Some((0, 0)),
                )?;
                self.fade.start(0, 10, 0);
                self.disc_step = Some(Close(disc));
                self.waiting = 10;
            }
            Close(disc) => {
                self.fade.start(128, 10, 0);
                self.disc_step = Some(Restore(disc));
                self.waiting = 10;
            }
            Restore(disc) => {
                self.graphics_state.install(
                    &mut self.layers,
                    &mut self.graphics,
                    &mut self.progress,
                    0,
                    0x1000,
                    Some((0, 0)),
                )?;
                self.fade.start(0, 1, 0);
                self.disc_step = Some(Done(disc));
                self.waiting = 1;
            }
            Done(disc) => {
                self.requested_disc = disc;
                return Ok(false);
            }
        }
        Ok(true)
    }
}
