use super::{Command, Player};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(super) enum Wait {
    Pad(u32, bool),
    Counter(u8, u16),
    Relative(u8, u32, u32),
}

/// PSP 521600 is a wrapping frame counter. A count wait uses its
/// absolute value, whereas a time wait snapshots it on entry.
#[derive(Default)]
pub(super) struct Timing {
    since: Option<Instant>,
    elapsed: Duration,
    latched: bool,
    skipped: bool,
    held: bool,
    toggle: bool,
    paused_on_unread: bool,
    auto: bool,
    jump: u16,
    requested: bool,
    pub(super) pending: Option<Wait>,
}
impl Timing {
    pub(super) fn start_mode(&mut self, mode: u8) {
        self.held = false;
        self.paused_on_unread = false;
        self.auto = mode == 1;
        self.toggle = mode == 2;
    }
    pub(super) fn freeze(&mut self, paused: bool) {
        if paused {
            if let Some(start) = self.since.take() {
                self.elapsed += start.elapsed();
            }
        } else {
            self.since.get_or_insert_with(Instant::now);
        }
    }
    fn frames(&self) -> u32 {
        let active = self.elapsed + self.since.map_or(Duration::ZERO, |start| start.elapsed());
        (active.as_nanos() * 60 / 1_000_000_000) as u32
    }
}
impl Player {
    pub(crate) fn pause_timing(&mut self, paused: bool) {
        self.timing.freeze(
            paused
                || self.tracing()
                || self.quick.selected.is_some()
                || self.panel_open()
                || self.screen_open()
                || self.slots_open(),
        );
    }
    // A180 checks the previous bit before marking it. A2D8 selects
    // temporary automatic play, manual waiting, or cancellation.
    pub(super) fn visit_message(
        &mut self,
        key: u16,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) {
        if key >> 12 > 1 {
            return;
        }
        self.already_read = !self.read.insert((self.vm.member, key));
        let notify = !self.already_read
            && self.settings.info_mask & 1 != 0
            && self.vm.registers.read(0x801d) != 0;
        if notify
            && !self.notices.unread_message
            && let Some(cancel) = cancel
        {
            self.system_feedback(9, cancel);
        }
        self.notices.unread_message = notify;
        if self.already_read || self.settings.skip_unread {
            self.timing.paused_on_unread = false;
            return;
        }
        if !self.timing.toggle || self.timing.paused_on_unread {
            return;
        }
        if self.settings.skip_info & 1 != 0 {
            self.notices.unread()
        }
        if self.settings.skip_info & 2 != 0
            && let Some(cancel) = cancel
        {
            self.system_feedback(11, cancel)
        }
        if self.settings.skip_stop == 2 {
            self.timing.toggle = false;
        } else {
            self.timing.paused_on_unread = true;
        }
    }
    pub(super) fn keys_locked(&self) -> bool {
        self.locks.keys != 0
    }
    pub(super) fn fast_message(&self, confirm: bool) -> bool {
        // E348 / E3A0 suppress both manual reveal and wait bypass.
        !self.keys_locked() && (confirm || self.skip_active())
    }
    pub(super) fn auto_active(&self) -> bool {
        !matches!(self.locks.keys, 1 | 2)
            && (self.timing.auto
                || (self.timing.toggle
                    && self.timing.paused_on_unread
                    && self.settings.skip_stop == 0))
    }
    pub(super) fn cancel_skip(&mut self) {
        self.timing.paused_on_unread = false;
        self.timing.toggle = false;
        self.timing.held = false;
    }
    pub(super) fn skip_toggled(&self) -> bool {
        self.timing.toggle
    }
    pub(super) fn can_toggle_skip(&self) -> bool {
        self.timing.toggle
            || self.already_read
            || self.settings.skip_unread
            || self.settings.skip_stop != 2
    }
    pub(crate) fn skip_active(&self) -> bool {
        (self.timing.held || self.timing.toggle)
            && (self.already_read || self.settings.skip_unread)
            && self.locks.skip == 0
            && self.locks.keys != 1
            && !self.tracing()
            && self.quick.selected.is_none()
            && self.options.is_empty()
            && self.event_notice.is_none()
    }
    // 14788 / 14920 and 14C94 / 14E10 swap Start and Square.
    // Keep the dedicated host skip command independent of this mapping.
    pub(super) fn story_button(&self, cmd: Option<Command>) -> Option<Command> {
        if matches!(cmd, Some(Command::Start))
            && self.timing.jump == 0
            && !self.tracing()
            && self.quick.selected.is_none()
        {
            return Some(if self.settings.start_skips {
                Command::ToggleSkip
            } else {
                Command::Cancel
            });
        }
        cmd
    }
    pub(crate) fn accepts_timer_input(&self, cmd: &Command) -> bool {
        ((self.event_notice.is_some()
            || (!self.keys_locked() && (self.message.revealing() || self.message.ticks != 0))
            || matches!(
                self.wait_channel,
                Some(super::mixer::AudioWait::Voice { confirmable: true })
            ))
            && matches!(cmd, Command::Advance | Command::Space | Command::Click(..)))
            || matches!(cmd, Command::Hold(_) | Command::ToggleSkip | Command::Auto)
            || (matches!(cmd, Command::Start)
                && (self.timing.jump != 0 || self.settings.start_skips))
            || (matches!(cmd, Command::Advance | Command::Click(..) | Command::Space)
                && matches!(
                    self.timing.pending,
                    Some(Wait::Pad(..) | Wait::Relative(0 | 2, _, _) | Wait::Counter(2, _))
                ))
    }
    pub(super) fn timing_input(&mut self, action: Option<Command>) -> Option<Command> {
        self.pause_timing(false);
        // 14C30 and 14738 -> 14840 cancel both modes at poll time.
        // 14D3C cancels automatic play but continues to poll skip.
        if self.locks.keys == 2 {
            self.timing.auto = false;
        }
        if self.locks.skip != 0 || self.locks.keys == 1 {
            self.cancel_skip();
            self.timing.auto = false;
            if matches!(
                action,
                Some(Command::Hold(_) | Command::ToggleSkip | Command::Auto)
            ) {
                return Some(Command::Move(0));
            }
        }
        match action {
            Some(Command::Auto)
                if self.options.is_empty()
                    && !self.tracing()
                    && self.quick.selected.is_none()
                    && !matches!(self.locks.keys, 1 | 2) =>
            {
                self.timing.auto = !self.auto_active();
                self.timing.paused_on_unread = false;
                self.timing.toggle = false;
                if matches!(self.timing.pending, Some(Wait::Pad(..))) {
                    self.waiting = usize::from(self.timing.auto);
                }
            }
            Some(Command::Hold(v)) => self.timing.held = v,
            Some(Command::ToggleSkip) if self.options.is_empty() => {
                self.timing.auto = false;
                let unread = !self.already_read && !self.settings.skip_unread;
                self.timing.toggle = !self.timing.toggle && self.can_toggle_skip();
                self.timing.paused_on_unread = unread && self.timing.toggle;
                if matches!(self.timing.pending, Some(Wait::Pad(..))) {
                    self.waiting = usize::from(self.auto_active());
                }
            }
            // Both lock branches call 14A68 before suppressing other input.
            Some(Command::Start) if self.timing.jump != 0 => {
                self.timing.requested = true;
                self.timing.toggle = false;
                self.timing.held = false;
            }
            Some(Command::Start | Command::ToggleSkip | Command::Auto) => {}
            other => return other,
        }
        Some(Command::Move(0))
    }
}
impl Timing {
    pub(super) fn command(&mut self, op: u8, bytes: &[u8], registers: &crate::scene::Registers) {
        let mode = bytes[1];
        let word = u16::from_le_bytes([bytes[2], bytes[3]]);
        match op {
            0x0a => {
                self.since = Some(Instant::now());
                self.elapsed = Duration::ZERO;
                self.latched = mode != 0;
                self.skipped = false;
            }
            0x0b => self.pending = Some(Wait::Counter(mode, word)),
            0x0c => {
                let ticks = registers.read(word).max(0) as u32;
                self.pending = Some(Wait::Relative(mode, self.frames(), ticks));
            }
            0x0d => self.pending = Some(Wait::Pad(self.frames(), false)),
            0x4b => {
                self.jump = u16::from_le_bytes([bytes[4], bytes[5]]);
                self.requested = false;
            }
            0x4c => {
                self.jump = 0;
                self.requested = false;
            }
            _ => unreachable!(),
        }
    }
}
impl Player {
    pub(super) fn wait_for_message(&mut self) {
        if self.message.input_wait {
            self.timing.pending = Some(Wait::Pad(self.timing.frames(), self.message.unvoiced));
            self.waiting = usize::from(self.auto_active());
        } else {
            self.waiting = usize::from(self.message.ticks != 0 || self.message.voice_wait);
        }
    }
    pub(super) fn timer_pending(&mut self, confirm: bool) -> std::io::Result<bool> {
        let skip = self.skip_active();
        self.timing.skipped |= skip;
        let Some(wait) = self.timing.pending else {
            return Ok(false);
        };
        let now = self.timing.frames();
        let done = match wait {
            // D5D4 passes zero for opcode 0D. Inline input at 157EC
            // passes the voice reference, doubling the delay for FFFF.
            Wait::Pad(start, unvoiced) => {
                confirm
                    || skip
                    || (self.auto_active()
                        && now.wrapping_sub(start)
                            >= (if unvoiced { 6 } else { 3 }) * u32::from(self.settings.auto_delay))
            }
            Wait::Relative(mode, start, duration) => {
                let delta = now.wrapping_sub(start) as i32;
                delta < 0
                    || delta as u32 >= duration
                    || (skip && matches!(mode, 0 | 1))
                    || (confirm && matches!(mode, 0 | 2))
            }
            Wait::Counter(mode, target) => {
                if mode == 1 && self.timing.jump != 0 && self.timing.requested {
                    let dest = usize::from(self.timing.jump);
                    let scene = self.scene.view();
                    if !dest.is_multiple_of(4) || dest >= scene.commands().len() {
                        return Err(crate::invalid());
                    }
                    self.vm.pc = dest;
                    self.timing.jump = 0;
                    self.timing.requested = false;
                    true
                } else {
                    (now as i32) < 0
                        || now >= u32::from(target)
                        || match mode {
                            1 => skip,
                            2 => confirm,
                            3 => false,
                            _ => self.timing.latched && self.timing.skipped,
                        }
                }
            }
        };
        if done {
            self.timing.pending = None;
        }
        if !done {
            self.waiting = usize::from(!matches!(wait, Wait::Pad(..)) || self.auto_active());
        }
        Ok(!done)
    }
}
