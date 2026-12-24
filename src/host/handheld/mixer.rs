//! Volumes in the VM and saves are independent of the user mixer.
use super::{Command, Player, TRACE_VOICE, screens};
use crate::{invalid, texture};
use std::{io, sync::atomic::AtomicBool};

const UI: [usize; 2] = [usize::MAX - 1, usize::MAX - 2];

#[derive(Clone, Copy, Default, PartialEq)]
enum Phase {
    #[default]
    Idle,
    Playing,
    Start,
    Stop,
    Change,
}

#[derive(Clone, Copy)]
pub(super) enum AudioWait {
    Music,
    Voice { confirmable: bool },
    Sound { slot: usize, mode: u16 },
}

// 22580..22680 use five 12-byte records. Only resource and target
// volume are persisted. The request clock is independent of task waits.
#[derive(Clone, Copy)]
pub(super) struct SoundSlot<T = usize> {
    pub asset: Option<T>,
    pub target: u16,
    previous: u16,
    phase: Phase,
    elapsed: u16,
    duration: u16,
}
impl<T> Default for SoundSlot<T> {
    fn default() -> Self {
        Self {
            asset: None,
            target: 128,
            previous: 128,
            phase: Phase::Idle,
            elapsed: 0,
            duration: 32,
        }
    }
}
impl<T> SoundSlot<T> {
    fn request(&mut self, mode: u8) -> bool {
        self.phase = match mode {
            0 => Phase::Idle,
            1 => Phase::Playing,
            2 => Phase::Start,
            3 => Phase::Stop,
            4 => Phase::Change,
            _ => return false,
        };
        self.elapsed = 0;
        true
    }
    fn set_target(&mut self, value: u8) {
        self.previous = self.target;
        self.target = value.into();
    }
    fn moving(&self) -> bool {
        matches!(self.phase, Phase::Start | Phase::Stop | Phase::Change)
    }
    fn level(&self) -> u16 {
        let (from, to) = match self.phase {
            Phase::Start => (0, self.target),
            Phase::Stop => (self.target, 0),
            Phase::Change => (self.previous, self.target),
            _ => return self.target,
        };
        let duration = i64::from(self.duration.max(1));
        // 224C4 / 22ABC submit zero gain on the first driver tick.
        // The counter points to the next sample after each update.
        let elapsed = i64::from(self.elapsed.saturating_sub(1)).min(duration);
        (i64::from(from) + (i64::from(to) - i64::from(from)) * elapsed / duration) as u16
    }
    fn advance(&mut self, skip: bool) -> bool {
        if !self.moving() {
            return false;
        }
        if !skip
            && (self.elapsed < self.duration || (self.phase == Phase::Start && self.elapsed == 0))
        {
            self.elapsed += 1;
            return false;
        }
        let stop = self.phase == Phase::Stop;
        self.phase = if stop { Phase::Idle } else { Phase::Playing };
        stop
    }
}

impl Player {
    pub(super) fn audio_waiting(&mut self, wait: AudioWait, confirm: bool) -> bool {
        let skip = self.skip_active();
        match wait {
            AudioWait::Music => self.bgm.moving(),
            AudioWait::Voice { confirmable } => {
                if !confirmable && skip {
                    self.audio.stop(2);
                    return false;
                }
                !(confirmable && confirm) && self.audio.playing(2)
            }
            AudioWait::Sound { slot, mode } => {
                let s = &mut self.sounds[slot];
                match mode {
                    2 if skip => {
                        self.audio.stop(4 + slot);
                        *s = SoundSlot {
                            target: s.target,
                            previous: s.previous,
                            duration: s.duration,
                            ..Default::default()
                        };
                        false
                    }
                    // 11DCC / 22680 poll both the request state and
                    // class-zero playback. Mode 2 adds a skip cancellation.
                    0 | 2 => {
                        s.moving()
                            || (s.phase == Phase::Playing
                                && s.asset
                                    .is_some_and(|id| !self.directory.persistent_sound(id))
                                && self.audio.playing(4 + slot))
                    }
                    3 => s.phase == Phase::Change,
                    // The host submits PCM synchronously. Only wait for the
                    // initial sound tick, not for the entire fade-in.
                    _ => s.phase == Phase::Start && (skip || s.elapsed == 0),
                }
            }
        }
    }
    pub(super) fn start_sound(&mut self, slot: usize, cancel: Option<&AtomicBool>) {
        let s = &mut self.sounds[slot];
        s.elapsed = 0;
        s.phase = Phase::Start;
        let asset = s.asset;
        if asset
            .and_then(|id| self.sound(4 + slot, id, cancel))
            .is_none()
        {
            self.sounds[slot].phase = Phase::Idle;
        }
    }
    pub(super) fn music_command(
        &mut self,
        bytes: [u8; 4],
        cancel: Option<&AtomicBool>,
    ) -> io::Result<bool> {
        match bytes[0] {
            0x34 => {
                if let Some((0, asset)) = self.pending_asset
                    && asset >> 12 == 4
                {
                    self.unlock_music(asset);
                    self.bgm.asset = u8::try_from(asset & 4095).ok().filter(|&v| v != 255);
                    self.audio.stop(0);
                }
            }
            0x35 => self.bgm.asset = None,
            0x36 => {
                if !self.bgm.request(bytes[1]) {
                    self.missing.record("BIP", 0x36, Some(bytes[1].into()));
                } else if self.bgm.phase == Phase::Start {
                    self.play_bgm(cancel)?;
                }
            }
            0x37 => {
                if self.bgm.moving() {
                    self.wait_channel = Some(AudioWait::Music);
                    return Ok(true);
                }
            }
            // Both 11B64 and 12174 store to 4C688.
            0x38 | 0x44 => self.bgm.duration = u16::from_le_bytes([bytes[2], bytes[3]]),
            0x39 => self.bgm.set_target(bytes[1]),
            _ => unreachable!(),
        }
        Ok(false)
    }
    pub(super) fn restore_music(
        &mut self,
        asset: u8,
        target: u8,
        pcm: Option<kira::sound::static_sound::StaticSoundData>,
    ) {
        self.bgm = Default::default();
        if asset != 255 {
            self.bgm.asset = Some(asset);
            self.bgm.target = target.into();
            self.unlock_music(0x4000 | u16::from(asset));
            self.bgm.request(2);
            // A missing output device cannot undo an already committed load.
            if let Err(e) = self.output_bgm(pcm)
                && !self.audio_error
            {
                self.audio_error = true;
                eprintln!("KID restored music output: {e}");
            }
        }
    }
    pub(super) fn sound_command(
        &mut self,
        bytes: [u8; 4],
        cancel: Option<&AtomicBool>,
    ) -> io::Result<bool> {
        let op = bytes[0];
        let slot = usize::from(bytes[1]);
        let channel = 4 + slot;
        let value = u16::from_le_bytes([bytes[2], bytes[3]]);
        let s = self.sounds.get_mut(slot).ok_or_else(invalid)?;
        match op {
            0x3a => {
                if let Some((0, asset)) = self.pending_asset
                    && asset >> 12 == 5
                {
                    let index = usize::from(asset & 4095);
                    self.audio.stop(channel);
                    s.asset = Some(index);
                    s.phase = Phase::Idle;
                    self.unlock_sound(index);
                }
            }
            0x3b => s.asset = None,
            0x3c => {
                if !s.request(bytes[2]) {
                    self.missing.record("BIP", 0x3c, Some(bytes[2].into()));
                    return Ok(false);
                }
                if s.phase == Phase::Start {
                    self.start_sound(slot, cancel);
                }
            }
            0x3d => {
                let wait = AudioWait::Sound { slot, mode: value };
                if self.audio_waiting(wait, false) {
                    self.wait_channel = Some(wait);
                    return Ok(true);
                }
            }
            0x3e => s.duration = value,
            0x3f => s.set_target(bytes[2]),
            _ => unreachable!(),
        }
        Ok(false)
    }
}

#[derive(Default)]
pub(super) struct Feedback {
    data: Option<Vec<u8>>,
    next: usize,
    last: [Option<u64>; 2],
}
impl Player {
    pub(super) fn mixed_level(&self, channel: usize) -> u16 {
        let (bank, level) = match channel {
            0 => (0, self.bgm.level()),
            super::music::CHANNEL => (0, 128),
            2 | TRACE_VOICE => (2, u16::from(self.voice_level)),
            3 => (4, 128),
            ch if UI.contains(&ch) => (3, 128),
            ch => {
                let slot = ch.saturating_sub(4) as u8;
                let Some(sound) = self.sounds.get(usize::from(slot)) else {
                    return 0;
                };
                let music = sound
                    .asset
                    .is_some_and(|id| self.directory.sound_classes.get(id) == Some(&2));
                (if music { 0 } else { 1 }, sound.level())
            }
        };
        let mut volume = u32::from(self.settings.volume[bank]);
        if (4..9).contains(&channel) {
            let phase = u32::from(self.attenuation[channel - 4]);
            let minimum = u32::from(self.settings.voice_down.min(128));
            let gain = minimum + (128 - minimum) * (120 - phase) / 120;
            volume = (volume * gain) >> 7;
        }
        ((u32::from(level) * volume) >> 7) as u16
    }
    fn ducking(&self) -> bool {
        // 22BA8 clears 610 on silence. 22BF4 leaves it set until
        // a window transition explicitly clears it (D878, 138B4).
        match self.settings.voice_mode {
            1 => self.audio.playing(2),
            2 => self.duck_latched || self.audio.playing(2),
            _ => false,
        }
    }
    pub(in crate::host) fn mixer_pending(&self) -> bool {
        self.bgm.moving()
            || self.sounds.iter().any(SoundSlot::moving)
            || if self.ducking() {
                !self.duck_latched
                    || self
                        .attenuation
                        .iter()
                        .enumerate()
                        .any(|(slot, &n)| n < 120 && self.audio.playing(4 + slot))
            } else {
                self.duck_latched || self.attenuation.iter().any(|&n| n != 0)
            }
    }
    // 22848..22B48 use a per-slot 120-step envelope. Only the five
    // sequenced sound slots pass through the two scaled volume banks.
    pub(in crate::host) fn mixer_tick(&mut self) {
        let active = self.ducking();
        self.duck_latched = active && self.settings.voice_mode == 2;
        let skip = self.skip_active();
        if self.bgm.moving() {
            // 222F0 ignores skip for startup, 22338 also stops on an empty bank.
            let finish = match self.bgm.phase {
                Phase::Start => false,
                Phase::Stop => skip || self.bgm.asset.is_none(),
                _ => skip,
            };
            if self.bgm.advance(finish) {
                self.audio.stop(0);
            } else {
                self.audio.volume(0, self.mixed_level(0), 0);
            }
        }
        for index in 0..self.sounds.len() {
            let ch = index + 4;
            let old = self.mixed_level(ch);
            if self.sounds[index].advance(skip) {
                self.audio.stop(ch);
            }
            if !self.audio.playing(ch) {
                self.attenuation[index] = 0;
                continue;
            }
            let phase = self.attenuation[index];
            self.attenuation[index] = if active {
                (phase + 1).min(120)
            } else {
                phase.saturating_sub(1)
            };
            let level = self.mixed_level(ch);
            if old != level {
                self.audio.volume(ch, level, 0);
            }
        }
    }
    pub(super) fn refresh_mix(&mut self) {
        self.audio.set_mono(self.settings.mono);
        for ch in [0, 2, TRACE_VOICE, UI[0], UI[1], super::music::CHANNEL]
            .into_iter()
            .chain(4..9)
        {
            self.audio.volume(ch, self.mixed_level(ch), 0)
        }
    }
    pub(super) fn menu_feedback(&mut self, action: Option<Command>, cancel: Option<&AtomicBool>) {
        let Some(cancel) = cancel else { return };
        if self.movie.is_some()
            || self.settings.volume[3] == 0
            || self.slots_open()
            || !(self.on_title() || self.screen_open())
        {
            return;
        }
        if matches!(
            self.screen,
            Some(screens::Screen::Help { .. } | screens::Screen::Music(_))
        ) {
            return;
        }
        if self.on_title() && !self.screen_open() && !self.slots_open() {
            if !self.tracing()
                && let Some(index) = self.title_feedback(action)
            {
                self.system_feedback(index, cancel);
            }
            return;
        }
        let index = match action {
            Some(Command::Move(n) | Command::Horizontal(n) | Command::Page(n)) if n != 0 => 4,
            Some(Command::Advance | Command::Click(..) | Command::Start) => 5,
            Some(Command::Cancel) => 2,
            _ => return,
        };
        self.system_feedback(index, cancel);
    }
    pub(super) fn system_feedback(&mut self, index: usize, cancel: &AtomicBool) {
        if self.settings.volume[3] == 0 {
            return;
        }
        if let Err(e) = self.play_feedback(index, cancel)
            && !self.audio_error
        {
            self.audio_error = true;
            eprintln!("KID menu audio: {e}");
        }
    }
    fn play_feedback(&mut self, index: usize, cancel: &AtomicBool) -> io::Result<()> {
        let slot = self.feedback.next;
        // 3C34 checks the independently ticking 6AC984 counter against
        // the last start on this slot. The seventh tick permits reuse.
        let now = self.play_time.session_ticks();
        if self.feedback.last[slot].is_some_and(|t| now.saturating_sub(t) <= 6) {
            return Ok(());
        }
        if self.feedback.data.is_none() {
            let root = self.movie_root.parent().ok_or_else(invalid)?;
            self.feedback.data = Some(screens::bundle(root, b"SSE.BIP")?.unwrap_or_default());
        }
        let data = self.feedback.data.as_deref().ok_or_else(invalid)?;
        if data.is_empty() {
            return Ok(());
        }
        let packet = texture::member(data, index)?;
        let pcm = super::super::cri::decode(packet, cancel)?;
        let ch = UI[slot];
        let gain = 20. * (f32::from(self.mixed_level(ch)) / 128.).max(0.0001).log10();
        self.audio.play(ch, pcm.volume(kira::Decibels(gain)))?;
        self.feedback.last[slot] = Some(self.play_time.session_ticks());
        self.feedback.next = 1 - slot;
        Ok(())
    }
}
