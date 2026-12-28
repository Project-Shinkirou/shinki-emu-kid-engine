use super::game::lookup;
use crate::Archive;
use kira::{
    AudioManager, AudioManagerSettings, Tween,
    sound::static_sound::{StaticSoundData, StaticSoundHandle},
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

use kira::backend::{Backend, Renderer};
use shinki_emu_sdk::{host_audio::HostAudioSink, runtime::AudioSink};
use std::sync::{Arc, mpsc};

/// Kira only mixes. Manager owns device selection, including clocked null output.
/// For isolated tests with no services the same renderer uses a wall-clock sink.
struct PlaybackBackend {
    sink: Option<Arc<HostAudioSink>>,
    frames: usize,
    worker: Option<(mpsc::Sender<()>, std::thread::JoinHandle<()>)>,
}
impl Backend for PlaybackBackend {
    type Settings = Option<Arc<HostAudioSink>>;
    type Error = io::Error;
    fn setup(sink: Self::Settings, frames: usize) -> io::Result<(Self, u32)> {
        Ok((
            Self {
                sink,
                frames,
                worker: None,
            },
            48000,
        ))
    }
    fn start(&mut self, mut renderer: Renderer) -> io::Result<()> {
        use std::time::{Duration, Instant};
        let frames = self.frames;
        let sink = self.sink.clone();
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("kid-pcm".into())
            .spawn(move || {
                let mut samples = vec![0.0; frames * 2];
                let period = Duration::from_secs_f64(frames as f64 / 48000.0);
                let mut deadline = Instant::now();
                loop {
                    renderer.on_start_processing();
                    renderer.process(&mut samples, 2);
                    if let Some(host) = &sink {
                        match host.write(samples) {
                            Ok(Some(buffer)) => samples = buffer,
                            _ => break,
                        }
                    }
                    deadline += period;
                    if !matches!(
                        rx.recv_timeout(deadline.saturating_duration_since(Instant::now())),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        break;
                    }
                }
            })?;
        self.worker = Some((tx, worker));
        Ok(())
    }
}
impl Drop for PlaybackBackend {
    fn drop(&mut self) {
        if let Some((tx, worker)) = self.worker.take() {
            drop(tx);
            if let Some(host) = &self.sink {
                let _ = host.cancel();
            }
            let _ = worker.join();
        }
    }
}

// Apply changes to active sounds as well as newly started channels.
#[derive(Clone, Default)]
struct OutputMode(std::sync::Arc<AtomicBool>);
impl kira::effect::Effect for OutputMode {
    fn process(&mut self, input: &mut [kira::Frame], _dt: f64, _info: &kira::info::Info) {
        if self.0.load(std::sync::atomic::Ordering::Relaxed) {
            for frame in input {
                *frame = frame.as_mono();
            }
        }
    }
}
pub(super) enum PreparedMusic {
    Stop,
    Track(u8, Box<kira::sound::static_sound::StaticSoundData>),
}
// Digit controls belong to the file-backed PC audio edition. No
// companion DLL is loaded. Timing and gain curves still need comparison.
#[derive(Clone)]
struct FilePlayback {
    volume: u8,
    speed: u8,
    last: Option<StaticSoundData>,
}
impl FilePlayback {
    fn gain(&self) -> kira::Decibels {
        if self.volume == 0 {
            return kira::Decibels(-100.0);
        }
        kira::Decibels(20.0 * (f32::from(self.volume) / 9.0).log10())
    }
}
const MUSIC_FADE: u16 = 30;
const REPLAY_CHANNEL: usize = 4;

// Opt-in local diagnostics. Never log or allocate from the mixer callback.
#[cfg(debug_assertions)]
#[derive(Default)]
struct Peak(std::sync::atomic::AtomicU32);
#[cfg(debug_assertions)]
struct PeakReport(std::sync::Arc<Peak>);
#[cfg(debug_assertions)]
impl Drop for PeakReport {
    fn drop(&mut self) {
        eprintln!(
            "KID mixed PCM peak={}",
            f32::from_bits(self.0.0.load(std::sync::atomic::Ordering::Relaxed))
        );
    }
}
#[cfg(debug_assertions)]
struct Meter(std::sync::Arc<Peak>);
#[cfg(debug_assertions)]
impl kira::effect::Effect for Meter {
    fn process(&mut self, input: &mut [kira::Frame], _: f64, _: &kira::info::Info) {
        let peak = input
            .iter()
            .fold(0.0f32, |v, f| v.max(f.left.abs()).max(f.right.abs()));
        self.0
            .0
            .fetch_max(peak.to_bits(), std::sync::atomic::Ordering::Relaxed);
    }
}

pub struct Audio {
    mode: OutputMode,
    #[cfg(debug_assertions)]
    report: Option<PeakReport>,
    root: PathBuf,
    track: Option<u8>,
    sc3: Sc3Playback,
    file_playback: Option<FilePlayback>,
    retiring_music: Option<StaticSoundHandle>,
    voice: Option<Archive>,
    effects: Option<Archive>,
    pub(super) sink: Option<Arc<HostAudioSink>>,
    output: Option<Arc<std::sync::Mutex<AudioManager<PlaybackBackend>>>>,
    active: std::collections::BTreeMap<usize, StaticSoundHandle>,
}
impl Drop for Audio {
    fn drop(&mut self) {
        for handle in self
            .active
            .values_mut()
            .chain(self.retiring_music.iter_mut())
        {
            handle.stop(Self::ramp(0));
        }
    }
}
impl Audio {
    #[cfg(all(test, debug_assertions))]
    pub(super) fn take_mix_peak(&self) -> Option<f32> {
        self.report
            .as_ref()
            .map(|report| f32::from_bits(report.0.0.swap(0, std::sync::atomic::Ordering::Relaxed)))
    }

    pub(super) fn open_pc(
        root: &Path,
        ranges: std::collections::BTreeMap<usize, (usize, usize)>,
    ) -> io::Result<Self> {
        let mut audio = Self::open(root)?;
        audio.sc3.ranges = ranges;
        if root.join("bass_aac.dll").is_file() && root.join("bgm").is_dir() {
            audio.file_playback = Some(FilePlayback {
                volume: 9,
                speed: 1,
                last: None,
            });
        }
        Ok(audio)
    }
    pub fn open(root: &Path) -> io::Result<Self> {
        let archive = |name: &str| match Archive::open(root.join(name)) {
            Ok(a) => Ok(Some(a)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        };
        Ok(Self {
            root: root.into(),
            track: None,
            sc3: Default::default(),
            file_playback: None,
            retiring_music: None,
            voice: archive("wave.dat")?,
            effects: archive("se.dat")?,
            mode: Default::default(),
            #[cfg(debug_assertions)]
            report: None,
            sink: None,
            output: None,
            active: Default::default(),
        })
    }
    pub(super) fn inherit_playback(&mut self, other: &Self) {
        // Restores may start a new track before the previous game is dropped.
        // Share its single producer and retire only the old game’s handles.
        self.sink.clone_from(&other.sink);
        self.output.clone_from(&other.output);
        self.mode.clone_from(&other.mode);
        if self.file_playback.is_some() {
            self.file_playback.clone_from(&other.file_playback);
        }
    }
    pub(super) fn pc_period_ms(&self) -> u32 {
        self.file_playback
            .as_ref()
            .map_or(16, |p| (16 * u32::from(p.speed)).max(1))
    }
    pub(super) fn has_file_controls(&self) -> bool {
        self.file_playback.is_some()
    }
    pub(super) fn pc_digit(&mut self, digit: u8, shift: bool) {
        let Some(settings) = &mut self.file_playback else {
            return;
        };
        if shift {
            settings.speed = digit;
        } else {
            settings.volume = digit;
            for music in self
                .active
                .get_mut(&0)
                .into_iter()
                .chain(&mut self.retiring_music)
            {
                music.set_volume(settings.gain(), Self::ramp(0));
            }
        }
    }
    pub(super) fn replay_last(&mut self) -> io::Result<()> {
        if let Some(pcm) = self.file_playback.as_ref().and_then(|s| s.last.clone()) {
            // Manual replay must not satisfy or extend script channel waits.
            self.play(REPLAY_CHANNEL, pcm)?;
        }
        Ok(())
    }
    fn finish_music_fade(&mut self) {
        if let Some(mut outgoing) = self.retiring_music.take() {
            outgoing.stop(Self::ramp(0));
        }
    }
    fn stop_music(&mut self) {
        if self.file_playback.is_none() {
            self.stop(0);
            return;
        }
        self.track = None;
        if let Some(mut outgoing) = self.active.remove(&0) {
            self.finish_music_fade();
            outgoing.stop(Self::ramp(MUSIC_FADE));
            self.retiring_music = Some(outgoing);
        }
    }
    pub fn music_number(&self) -> u8 {
        self.track.unwrap_or(255)
    }
    pub fn ramp(ticks: u16) -> Tween {
        Tween {
            duration: std::time::Duration::from_nanos(u64::from(ticks) * 1_000_000_000 / 60),
            ..Tween::default()
        }
    }
    pub fn volume(&mut self, ch: usize, level: u16, ticks: u16) {
        if let Some(handle) = self.active.get_mut(&ch) {
            handle.set_volume(
                kira::Decibels(20. * (f32::from(level) / 128.).max(0.0001).log10()),
                Self::ramp(ticks),
            );
        }
    }
    pub fn stop_all(&mut self) {
        self.finish_music_fade();
        self.track = None;
        self.sc3.reset();
        for (_, mut handle) in std::mem::take(&mut self.active) {
            handle.stop(Self::ramp(0))
        }
    }
    pub fn stop(&mut self, channel: usize) {
        self.fade_out(channel, 0)
    }
    pub fn fade_out(&mut self, channel: usize, ticks: u16) {
        if channel == 0 {
            self.track = None;
        }
        if let Some(mut h) = self.active.remove(&channel) {
            h.stop(Self::ramp(ticks))
        }
    }
    pub fn position(&self, ch: usize) -> f64 {
        self.active.get(&ch).map_or(0., StaticSoundHandle::position)
    }
    pub fn playing(&self, ch: usize) -> bool {
        self.active
            .get(&ch)
            .is_some_and(|h| h.state() != kira::sound::PlaybackState::Stopped)
    }
    pub fn pause_channel(&mut self, ch: usize, paused: bool) {
        if let Some(sound) = self.active.get_mut(&ch) {
            if paused {
                sound.pause(Self::ramp(0))
            } else {
                sound.resume(Self::ramp(0))
            }
        }
    }
    pub fn pause(&mut self, paused: bool) {
        // Pausing a stopping Kira handle would resurrect the old song on resume.
        if paused {
            self.finish_music_fade();
        }
        for h in self.active.values_mut() {
            if paused {
                h.pause(Tween::default())
            } else {
                h.resume(Tween::default())
            }
        }
    }
    // Native music index is the slot byte (B4AA / B692). Both music
    // interpreters compare this value before converting to a CD track.
    pub(super) fn play_music(&mut self, id: u8, cancel: &AtomicBool) -> io::Result<()> {
        if self.track == Some(id) {
            return Ok(());
        }
        let music = self.prepare_music(id, cancel)?;
        self.start_music(music)
    }
    pub(super) fn prepare_music(&self, id: u8, cancel: &AtomicBool) -> io::Result<PreparedMusic> {
        if id == u8::MAX {
            return Ok(PreparedMusic::Stop);
        }
        let number = u16::from(id) + 1;
        let file = self.root.join("bgm").join(format!("Track{number:02}.m4a"));
        if !file.is_file() {
            return Err(io::ErrorKind::NotFound.into());
        }
        if file.metadata()?.len() > 32 * 1024 * 1024 {
            return Err(crate::invalid());
        }
        let data = std::fs::read(file)?;
        let trace = cfg!(debug_assertions) && std::env::var_os("KID_BGM_TRACE").is_some();
        let cancelled = || cancel.load(std::sync::atomic::Ordering::Acquire);
        if trace {
            eprintln!("BGM track={number} begin cancel={}", cancelled());
        }
        let pcm = Self::decode_pc(&data, cancel);
        if trace {
            eprintln!(
                "BGM track={number} end cancel={} frames={:?}",
                cancelled(),
                pcm.as_ref().map(|p| p.frames.len())
            );
        }
        let pcm = pcm?;
        Ok(PreparedMusic::Track(id, Box::new(pcm)))
    }
    pub(super) fn start_music(&mut self, music: PreparedMusic) -> io::Result<()> {
        match music {
            PreparedMusic::Stop => self.stop_music(),
            PreparedMusic::Track(id, pcm) => {
                let pcm = match &self.file_playback {
                    Some(settings) => pcm
                        .volume(settings.gain())
                        .fade_in_tween(Self::ramp(MUSIC_FADE)),
                    None => *pcm,
                };
                self.play(0, pcm)?;
                self.track = Some(id);
                if cfg!(debug_assertions) && std::env::var_os("KID_BGM_TRACE").is_some() {
                    eprintln!("BGM playing track={}", u16::from(id) + 1);
                }
            }
        }
        Ok(())
    }
    pub(super) fn decode_pc(
        data: &[u8],
        cancel: &AtomicBool,
    ) -> io::Result<kira::sound::static_sound::StaticSoundData> {
        let decoded = shinki_emu_sdk::decode_audio(data, 48000 * 600, cancel);
        #[cfg(windows)]
        let decoded = decoded.or_else(|_| super::media::audio(data, cancel));
        decoded.map_err(io::Error::other)
    }
    pub fn cue(
        &mut self,
        op: u16,
        args: &[i32],
        names: &[&[u8]],
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        let (channel, data) = match op {
            0x1006 => {
                // F7FF / 15F9F: only SC3 skips index 20.
                let script = *args.first().ok_or_else(crate::invalid)?;
                let native = script
                    .checked_add(i32::from(script >= 20))
                    .and_then(|n| u8::try_from(n).ok())
                    .ok_or_else(crate::invalid)?;
                return self.play_music(native, cancel);
            }
            0x1007 => {
                self.stop_music();
                return Ok(());
            }
            0x1009 => {
                self.clear_effect();
                return Ok(());
            }
            0x1008 | 0x100b => {
                // 3200 / 9B30 release the old DirectSound buffer before
                // resolving its replacement, including failed lookups.
                if op == 0x1008 {
                    self.stop(1);
                    self.sc3.effect = None;
                    self.sc3.refresh_volume[1] = false;
                } else {
                    self.stop(2);
                    self.sc3.refresh_volume[0] = false;
                }
                let (ch, a) = if op == 0x1008 {
                    (1, &mut self.effects)
                } else {
                    (2, &mut self.voice)
                };
                let a = a.as_mut().ok_or(io::ErrorKind::NotFound)?;
                (ch, a.read(lookup(a, names[0])?)?)
            }
            _ => return Ok(()),
        };
        let (mut pcm, byte_rate) = if crate::identify(&data) == crate::Payload::Waf {
            let wave = crate::waf::unpack(&data)?;
            let mut pcm = Self::decode_pc(&wave.bytes, cancel)?;
            let (start, end) = pcm.slice.unwrap_or((0, pcm.frames.len()));
            if pcm.sample_rate != wave.rate || end.saturating_sub(start) < wave.frames {
                return Err(crate::invalid());
            }
            pcm.slice = Some((start, start + wave.frames));
            (
                pcm,
                Some(f64::from(wave.rate) * f64::from(wave.channels) * 2.0),
            )
        } else {
            (Self::decode_pc(&data, cancel)?, pcm_bytes_per_second(&data))
        };
        let duration = pcm.duration().as_secs_f64();
        if let Some(rate) = byte_rate {
            // 3014 / 9969 clear 32 DWORDs and start copying at 0x80.
            // Express that source PCM offset on the decoder's sample clock.
            let silent = (128.0 * f64::from(pcm.sample_rate) / rate).round() as usize;
            if silent != 0 {
                let (start, end) = pcm.slice.take().unwrap_or((0, pcm.frames.len()));
                let frames = pcm.frames.get(start..end).ok_or_else(crate::invalid)?;
                pcm.frames = std::iter::repeat_n(kira::Frame::ZERO, silent)
                    .chain(frames.iter().copied())
                    .collect();
            }
        }
        // SC3 1008 passes DirectSound's looping flag only for mode
        // zero. Do not apply this to voice or to the handheld channels.
        let replay = self.file_playback.as_ref().map(|_| pcm.clone());
        let pcm = if op == 0x1008 && args.first() == Some(&0) {
            pcm.loop_region(..)
        } else {
            pcm
        };
        // 346C / 9D9C set 100 (0 dB) on the same successful Play call.
        // The shared counter schedules a second volume write.
        let pcm = pcm.volume(kira::Decibels(0.0));
        let checks = (args.first().copied().unwrap_or(1) as u32).saturating_sub(1);
        let pending = if channel == 1 && checks != 0 {
            // 3647 / 9F77 substitute the unpadded buffer length when
            // no explicit end is installed. Positions include the lead-in.
            let range = match effect_id(names[0]).and_then(|id| self.sc3.ranges.get(&id)) {
                Some(&(start, end)) => byte_rate.and_then(|rate| {
                    let restart = start as f64 / rate;
                    let threshold = if end == 0 {
                        duration
                    } else {
                        end as f64 / rate
                    };
                    (restart < threshold && threshold <= duration + 128.0 / rate)
                        .then_some((restart, threshold))
                }),
                None => Some((0.0, duration)),
            };
            Some(EffectPoll {
                remaining: checks,
                range,
                pcm: pcm.clone(),
            })
        } else {
            None
        };
        #[cfg(debug_assertions)]
        let voice = if channel == 2 && std::env::var_os("KID_SC3_EVENTS").is_some() {
            let peak = pcm
                .frames
                .iter()
                .map(|frame| frame.left.abs().max(frame.right.abs()))
                .fold(0.0f32, f32::max);
            Some((pcm.frames.len(), pcm.sample_rate, peak))
        } else {
            None
        };
        self.play(channel, pcm)?;
        #[cfg(debug_assertions)]
        if let Some((frames, rate, peak)) = voice {
            eprintln!("SC3 voice submitted frames={frames} rate={rate} source_peak={peak}");
        }
        if let Some(settings) = &mut self.file_playback {
            settings.last = replay;
        }
        self.sc3.delay = 5;
        self.sc3.refresh_volume[usize::from(channel == 1)] = true;
        if channel == 1 {
            self.sc3.effect = pending;
        }
        Ok(())
    }
    pub(super) fn set_mono(&self, mono: bool) {
        self.mode
            .0
            .store(mono, std::sync::atomic::Ordering::Relaxed);
    }
    pub fn play(
        &mut self,
        channel: usize,
        pcm: kira::sound::static_sound::StaticSoundData,
    ) -> io::Result<()> {
        if self.output.is_none() {
            let mut settings = AudioManagerSettings::<PlaybackBackend>::default();
            settings.backend_settings = self.sink.clone();
            settings
                .main_track_builder
                .add_built_effect(Box::new(self.mode.clone()));
            #[cfg(debug_assertions)]
            if std::env::var_os("KID_ENGINE_MIX_PEAK").is_some() {
                let peak = std::sync::Arc::new(Peak::default());
                settings
                    .main_track_builder
                    .add_built_effect(Box::new(Meter(peak.clone())));
                self.report = Some(PeakReport(peak));
            }
            self.output = Some(Arc::new(std::sync::Mutex::new(
                AudioManager::new(settings).map_err(io::Error::other)?,
            )))
        }
        let sound = if channel == 0 && pcm.settings.loop_region.is_none() {
            pcm.loop_region(..)
        } else {
            pcm
        };
        // Preserve the old channel if the output rejects its replacement.
        let handle = self
            .output
            .as_ref()
            .ok_or_else(crate::invalid)?
            .lock()
            .map_err(|_| crate::invalid())?
            .play(sound)
            .map_err(io::Error::other)?;
        if channel == 0 {
            self.stop_music();
        } else {
            self.stop(channel);
        }
        self.active.insert(channel, handle);
        Ok(())
    }
}

// The DirectSound buffer stays available for a zero-position restart.
// Kira retires a completed handle, so retain its shared PCM only while polled.
struct EffectPoll {
    remaining: u32,
    range: Option<(f64, f64)>,
    pcm: StaticSoundData,
}

#[derive(Default)]
struct Sc3Playback {
    refresh_volume: [bool; 2],
    delay: u8,
    effect: Option<EffectPoll>,
    ranges: std::collections::BTreeMap<usize, (usize, usize)>,
}
impl Sc3Playback {
    fn reset(&mut self) {
        *self = Self {
            ranges: std::mem::take(&mut self.ranges),
            ..Default::default()
        };
    }
}

fn effect_id(name: &[u8]) -> Option<usize> {
    let digits = name.get(2..5)?;
    std::str::from_utf8(digits).ok()?.parse().ok()
}

// Source PCM byte rate before host resampling. ADTS channel configuration
// zero requires a program config element and cannot be inferred here.
fn pcm_bytes_per_second(data: &[u8]) -> Option<f64> {
    if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WAVE") {
        // 2D20 / 9680 walk chunks, including metadata before fmt.
        let limit = crate::word(&data[4..]).checked_add(8)?.min(data.len());
        let mut chunks = data.get(12..limit)?;
        while let Some(header) = chunks.get(..8) {
            let size = crate::word(&header[4..]);
            let chunk = chunks.get(8..8usize.checked_add(size)?)?;
            if &header[..4] == b"fmt " {
                let fmt = chunk.get(..16)?;
                let rate = crate::word(&fmt[8..]);
                return (fmt[..2] == [1, 0] && rate > 0).then_some(rate as f64);
            }
            chunks = chunks.get(8usize.checked_add(size)?.checked_add(size & 1)?..)?;
        }
        return None;
    }
    let h = data.get(..7)?;
    if h[0] != 255 || h[1] & 0xf6 != 0xf0 {
        return None;
    }
    let rate = *[
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ]
    .get(usize::from((h[2] >> 2) & 15))?;
    let channels = match ((h[2] & 1) << 2) | (h[3] >> 6) {
        0 => return None,
        7 => 8,
        n => n,
    };
    Some(f64::from(rate) * f64::from(channels) * 2.0)
}

impl Audio {
    pub(super) fn clear_effect(&mut self) {
        self.sc3.delay = 0;
        self.sc3.effect = None;
        self.sc3.refresh_volume[1] = false;
        self.stop(1);
    }
    // E894 / 14F5A stop music and reset the effect replay count
    // without releasing live voice and effect buffers.
    pub(super) fn reset_scene(&mut self) {
        self.stop_music();
        self.sc3.effect = None;
    }
    // A42D / 10A1B cancel the voice refresh and release the shared delay.
    pub(super) fn clear_voice(&mut self) {
        self.stop(2);
        self.sc3.refresh_volume[0] = false;
        self.sc3.delay = 0;
    }
    pub(super) fn sc3_pending(&self) -> bool {
        self.sc3.refresh_volume.contains(&true) || self.sc3.effect.is_some()
    }
    pub(super) fn sc3_tick(&mut self) -> io::Result<()> {
        // These two channels consume a shared counter once per pending
        // channel, including the frame in which voice brings it to zero.
        for (index, ch) in [2, 1].into_iter().enumerate() {
            if !self.sc3.refresh_volume[index] {
                continue;
            }
            if self.sc3.delay > 0 {
                self.sc3.delay -= 1;
            } else {
                self.sc3.refresh_volume[index] = false;
                self.volume(ch, 128, 0);
            }
        }
        let Some(poll) = self.sc3.effect.as_mut() else {
            return Ok(());
        };
        // 5164 / BB04 consume a check even if no seek is necessary.
        poll.remaining -= 1;
        let mut restart = None;
        if let Some(handle) = self.active.get_mut(&1) {
            let position = handle.position();
            if handle.state() == kira::sound::PlaybackState::Stopped {
                // 36B9 / 9FE9 restart a completed buffer at position zero.
                restart = Some(poll.pcm.clone());
            } else if position == 0.0 {
                handle.seek_to(0.0);
            } else if let Some((start, end)) = poll.range
                && position >= end
            {
                handle.seek_to(start);
            }
        }
        if poll.remaining == 0 {
            self.sc3.effect = None;
        }
        if let Some(pcm) = restart {
            self.play(1, pcm)?;
        }
        Ok(())
    }
}

#[cfg(all(test, debug_assertions))]
#[test]
fn synthetic_output_boundary() {
    use kira::backend::{Backend, Renderer};
    use std::sync::{Arc, Mutex};
    #[derive(Default)]
    struct Sink(Option<Mutex<Renderer>>);
    impl Backend for Sink {
        type Settings = ();
        type Error = ();

        fn setup(_: (), _: usize) -> Result<(Self, u32), ()> {
            Ok((Self::default(), 48000))
        }

        fn start(&mut self, renderer: Renderer) -> Result<(), ()> {
            self.0 = Some(Mutex::new(renderer));
            Ok(())
        }
    }

    for (voices, gain) in [(1, 1.0f32), (2, 1.0), (2, 0.5)] {
        let peak = Arc::new(Peak::default());
        let mut settings = AudioManagerSettings::<Sink>::default();
        settings
            .main_track_builder
            .add_built_effect(Box::new(OutputMode::default()));
        settings
            .main_track_builder
            .add_built_effect(Box::new(Meter(peak.clone())));
        let mut manager = AudioManager::new(settings).unwrap();
        let wave = StaticSoundData {
            sample_rate: 48000,
            frames: (0..4800)
                .map(|i| {
                    let x = 0.625 * (std::f32::consts::TAU * i as f32 / 48.0).sin();
                    kira::Frame::new(x, -x)
                })
                .collect(),
            settings: Default::default(),
            slice: None,
        };
        let _handles: Vec<_> = (0..voices)
            .map(|_| {
                manager
                    .play(wave.clone().volume(kira::Decibels(20.0 * gain.log10())))
                    .unwrap()
            })
            .collect();
        let renderer = manager.backend_mut().0.as_mut().unwrap().get_mut().unwrap();
        let mut out = [0.0f32; 4096];
        renderer.on_start_processing();
        renderer.process(&mut out, 2);
        let pre = f32::from_bits(peak.0.load(std::sync::atomic::Ordering::Relaxed));
        let post = out.iter().fold(0.0f32, |v, x| v.max(x.abs()));
        let rails = out.iter().filter(|x| x.abs() == 1.0).count();
        eprintln!("voices={voices} gain={gain} pre={pre} post={post} rails={rails}");
        assert!((pre - 0.625 * voices as f32 * gain).abs() < 0.001);
        assert!((post - pre.min(1.0)).abs() < 0.001);
        assert_eq!(rails > 0, pre > 1.0);
    }
}

#[test]
fn reject_invalid_pc_music_without_cancellation() {
    let cancel = AtomicBool::new(false);
    assert!(Audio::decode_pc(b"invalid audio fixture", &cancel).is_err());
}

#[test]
#[ignore = "requires isolated Never7 Track22.m4a"]
fn title_music_after_cancellation() {
    let path = std::path::PathBuf::from(std::env::var_os("KID_SAMPLE").unwrap());
    let data = std::fs::read(path.join("bgm/Track22.m4a")).unwrap();
    assert!(Audio::decode_pc(&data, &AtomicBool::new(true)).is_err());
    let pcm = Audio::decode_pc(&data, &AtomicBool::new(false)).unwrap();
    let peak = pcm
        .frames
        .iter()
        .fold(0.0f32, |p, f| p.max(f.left.abs()).max(f.right.abs()));
    eprintln!(
        "Track22 decoded frames={} rate={} peak={peak}",
        pcm.frames.len(),
        pcm.sample_rate
    );
    assert!(peak.is_finite() && peak > 0.0);
}
