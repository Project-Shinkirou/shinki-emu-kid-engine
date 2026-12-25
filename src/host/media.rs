use kira::{Frame, sound::static_sound::StaticSoundData};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(windows)]
use windows::Win32::{
    Foundation::{E_FAIL, E_INVALIDARG},
    Media::MediaFoundation::*,
    System::Com::*,
    UI::Shell::SHCreateMemStream,
};
#[cfg(windows)]
pub(super) struct Apartment;
#[cfg(windows)]
impl Apartment {
    pub fn enter() -> windows::core::Result<Option<Self>> {
        // A device backend may already own a different apartment. In that case
        // borrow it without balancing another component's initialization.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == windows::Win32::Foundation::RPC_E_CHANGED_MODE {
            return Ok(None);
        }
        hr.ok()?;
        Ok(Some(Self))
    }
}
#[cfg(windows)]
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}
#[cfg(windows)]
struct Foundation;
#[cfg(windows)]
impl Drop for Foundation {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}
/// Run on the native worker. Stream owns a copy and all COM references are
/// released before the platform is shut down on the same thread.
#[cfg(windows)]
pub fn audio(data: &[u8], cancel: &AtomicBool) -> windows::core::Result<StaticSoundData> {
    unsafe {
        let _apt = Apartment::enter()?;
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let _mf = Foundation;
        let stream = SHCreateMemStream(Some(data)).ok_or(E_FAIL)?;
        let source = MFCreateMFByteStreamOnStream(&stream)?;
        let reader = MFCreateSourceReaderFromByteStream(&source, None)?;
        let id = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
        let fmt = MFCreateMediaType()?;
        fmt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        fmt.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        fmt.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        reader.SetCurrentMediaType(id, None, &fmt)?;
        let output = reader.GetCurrentMediaType(id)?;
        let channels = output.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)? as usize;
        let rate = output.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?;
        if !(1..=2).contains(&channels)
            || !(8000..=192000).contains(&rate)
            || output.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)? != 16
        {
            return Err(E_INVALIDARG.into());
        }
        let mut frames = vec![];
        loop {
            if cancel.load(Ordering::Acquire) {
                if cfg!(debug_assertions) && std::env::var_os("KID_BGM_TRACE").is_some() {
                    eprintln!("MF audio cancel branch E_FAIL");
                }
                return Err(E_FAIL.into());
            }
            let mut flags = 0;
            let mut sample = None;
            reader.ReadSample(id, 0, None, Some(&mut flags), None, Some(&mut sample))?;
            if flags
                & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0) as u32
                != 0
            {
                return Err(E_FAIL.into());
            }
            if let Some(s) = sample {
                let buffer = s.ConvertToContiguousBuffer()?;
                let mut ptr = std::ptr::null_mut();
                let mut len = 0;
                buffer.Lock(&mut ptr, None, Some(&mut len))?;
                if len > 0 && !ptr.is_null() {
                    let bytes = std::slice::from_raw_parts(ptr, len as usize);
                    for pair in bytes.chunks_exact(channels * 2) {
                        let left = i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.;
                        let right = if channels == 2 {
                            i16::from_le_bytes([pair[2], pair[3]]) as f32 / 32768.
                        } else {
                            left
                        };
                        frames.push(Frame { left, right });
                    }
                }
                buffer.Unlock()?;
                if frames.len() > 48000 * 600 {
                    return Err(E_INVALIDARG.into());
                }
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
        if frames.is_empty() {
            return Err(E_FAIL.into());
        }
        Ok(StaticSoundData {
            sample_rate: rate,
            frames: frames.into(),
            settings: Default::default(),
            slice: None,
        })
    }
}
use super::{audio::Audio, image::Image};
use std::{
    io,
    path::Path,
    sync::{
        Arc,
        mpsc::{Receiver, sync_channel},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
mod avi;
mod ffmpeg;
enum Packet {
    Timeline(avi::Timeline),
    Audio(Box<StaticSoundData>),
    Picture(Duration, Image),
    Failed(String),
}
pub struct Movie {
    pub volume: u8,
    stop: Arc<AtomicBool>,
    rx: Option<Receiver<Packet>>,
    worker: Option<JoinHandle<()>>,
    started: Option<Instant>,
    paused: Option<Instant>,
    current: Option<Image>,
    pending: Option<(Duration, Image)>,
    extent: (usize, usize),
    frame_time: Duration,
    frame_duration: Duration,
    audio_end: Duration,
    finished: bool,
    length: Option<Duration>,
}
impl Drop for Movie {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.rx.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}
impl Movie {
    pub fn start(dir: &Path, name: &[u8]) -> io::Result<Self> {
        let name = std::str::from_utf8(name).map_err(|_| crate::invalid())?;
        if name.is_empty()
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
        {
            return Err(crate::invalid());
        }
        let name = if name
            .get(name.len().saturating_sub(4)..)
            .is_some_and(|s| s.eq_ignore_ascii_case(".avi"))
        {
            &name[..name.len() - 4]
        } else {
            name
        };
        if name.is_empty() {
            return Err(crate::invalid());
        }
        let path = dir.join(format!("{name}.avi"));
        let path = if path.try_exists()? {
            path
        } else {
            dir.join(format!("{name}_95.avi"))
        };
        Self::open(path, false)
    }
    pub fn pmf(path: std::path::PathBuf) -> io::Result<Self> {
        Self::open(path, true)
    }
    fn open(path: std::path::PathBuf, handheld: bool) -> io::Result<Self> {
        if path.metadata()?.len() > 256 * 1024 * 1024 {
            return Err(crate::invalid());
        }
        let (tx, rx) = sync_channel(3);
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let worker = std::thread::Builder::new()
            .name("kid-video".into())
            .spawn(move || {
                let result = std::fs::read(path).and_then(|bytes| {
                    if handheld {
                        return ffmpeg::read_pmf(&bytes, &tx, &cancel);
                    }
                    if let Some(timeline) = avi::timeline(&bytes) {
                        tx.send(Packet::Timeline(timeline))
                            .map_err(|_| crate::invalid())?;
                        if (!cfg!(windows) || timeline.h264) && ffmpeg::available() {
                            let mut published = false;
                            let result =
                                ffmpeg::read_avi(&bytes, timeline, &tx, &cancel, &mut published);
                            if !cfg!(windows)
                                || result.is_ok()
                                || published
                                || cancel.load(Ordering::Acquire)
                            {
                                return result;
                            }
                            // The native reader can still start if no packet
                            // reached the player. Never replay a partial clip.
                            eprintln!("KID AVI decoder unavailable, trying Media Foundation");
                        }
                    }
                    #[cfg(not(windows))]
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "KID AVI requires FFmpeg and a valid timeline",
                    ));
                    #[cfg(windows)]
                    read_movie(&bytes, &tx, &cancel).map_err(io::Error::other)
                });
                if let Err(e) = result {
                    let _ = tx.send(Packet::Failed(e.to_string()));
                }
            })?;
        Ok(Self {
            stop,
            rx: Some(rx),
            worker: Some(worker),
            started: None,
            paused: None,
            current: None,
            pending: None,
            extent: if handheld { (480, 272) } else { (800, 600) },
            frame_time: Duration::ZERO,
            audio_end: Duration::ZERO,
            frame_duration: Duration::from_millis(33),
            finished: false,
            length: None,
            volume: 128,
        })
    }
    pub fn pause(&mut self, value: bool) {
        if value {
            self.paused.get_or_insert_with(Instant::now);
        } else if let Some(at) = self.paused.take()
            && let Some(begin) = &mut self.started
        {
            *begin += at.elapsed();
        }
    }
    fn elapsed(&self) -> Duration {
        self.started.map_or(Duration::ZERO, |start| {
            let elapsed = self
                .paused
                .unwrap_or_else(Instant::now)
                .saturating_duration_since(start);
            elapsed.min(self.length.unwrap_or(Duration::MAX))
        })
    }
    pub fn before(&self, limit: i32) -> bool {
        !self.finished && self.centiseconds() < limit
    }
    fn centiseconds(&self) -> i32 {
        (self.elapsed().as_millis() / 10).min(i32::MAX as u128) as i32
    }
    #[cfg(test)]
    pub(super) fn presented_time(&self) -> Duration {
        self.frame_time
    }
    pub fn playing(&self) -> bool {
        // 137F0 / 1A3D0 compare stream position + 10 ms against duration.
        !self.finished
            && self
                .length
                .is_none_or(|end| self.elapsed().saturating_add(Duration::from_millis(10)) < end)
    }
    pub fn poll(&mut self, audio: &mut Audio) -> io::Result<()> {
        if self.finished {
            return Ok(());
        }
        let rx = self.rx.as_ref().ok_or_else(crate::invalid)?;
        while self.paused.is_none() {
            if let Some((due, _)) = &self.pending {
                if self.started.get_or_insert_with(Instant::now).elapsed() < *due {
                    break;
                }
                if *due > self.frame_time {
                    self.frame_duration = *due - self.frame_time
                }
                self.frame_time = *due;
                self.current = self.pending.take().map(|v| v.1);
            }
            match rx.try_recv() {
                Ok(Packet::Timeline(timing)) => {
                    self.length = Some(timing.length);
                    self.frame_duration = timing.at(1);
                }
                Ok(Packet::Audio(pcm)) => {
                    self.audio_end = pcm.duration();
                    let level = if self.volume == 0 {
                        -999.0
                    } else {
                        20.0 * (f32::from(self.volume) / 128.).log10()
                    };
                    if let Some(length) = self.length.as_mut() {
                        *length = (*length).max(self.audio_end);
                    }
                    if let Err(e) = audio.play(3, pcm.volume(kira::Decibels(level))) {
                        eprintln!("KID movie audio output unavailable: {}", e.kind());
                    }
                    self.started = Some(Instant::now());
                }
                Ok(Packet::Picture(at, img)) => self.pending = Some((at, img)),
                Ok(Packet::Failed(msg)) => return Err(io::Error::other(msg)),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    // The 10 ms margin belongs to SC3's status query,
                    // not the decoder. Keep the final picture until both
                    // the video cadence and aligned PCM have ended.
                    let end = self.length.unwrap_or_else(|| {
                        self.frame_time
                            .saturating_add(self.frame_duration)
                            .max(self.audio_end)
                    });
                    if self.started.is_none_or(|start| start.elapsed() >= end) {
                        self.finished = true;
                        return Ok(());
                    }
                    break;
                }
            }
        }
        Ok(())
    }
    pub fn update(&mut self, audio: &mut Audio) -> io::Result<Option<Vec<u8>>> {
        self.poll(audio)?;
        Ok(self.frame())
    }
    pub fn frame(&self) -> Option<Vec<u8>> {
        if self.finished {
            return None;
        }
        let (w, h) = self.extent;
        if let Some(im) = &self.current
            && (im.w, im.h) == (w, h)
        {
            return Some(im.rgba.clone());
        }
        let mut out = vec![0; w * h * 4];
        for px in out.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        if let Some(im) = &self.current {
            for (i, px) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let pos = (i / w * im.h / h * im.w + i % w * im.w / w) * 4;
                px.copy_from_slice(&im.rgba[pos..pos + 4]);
            }
        }
        Some(out)
    }
}

#[cfg(windows)]
fn read_movie(
    bytes: &[u8],
    tx: &std::sync::mpsc::SyncSender<Packet>,
    cancel: &AtomicBool,
) -> windows::core::Result<()> {
    // All native sample and reader objects stay on this thread. Only owned
    // decoded buffers cross the channel. Closing the receiver unblocks send.
    unsafe {
        let _apt = Apartment::enter()?;
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let _mf = Foundation;
        let stream = SHCreateMemStream(Some(bytes)).ok_or(E_FAIL)?;
        let source = MFCreateMFByteStreamOnStream(&stream)?;
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.ok_or(E_FAIL)?;
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromByteStream(&source, &attrs)?;
        let id = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let fmt = MFCreateMediaType()?;
        fmt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        fmt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        reader.SetCurrentMediaType(id, None, &fmt)?;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(id, true)?;
        let output = reader.GetCurrentMediaType(id)?;
        let size = output.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (w, h) = ((size >> 32) as usize, size as u32 as usize);
        if w == 0 || h == 0 || w > 4096 || h > 4096 {
            return Err(E_INVALIDARG.into());
        }
        let stride = output
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .unwrap_or((w * 4) as u32) as i32;
        let pitch = stride.unsigned_abs() as usize;
        if pitch < w * 4 || pitch > 65536 {
            return Err(E_INVALIDARG.into());
        }
        let mut soundtrack = audio(bytes, cancel).ok();
        let mut base = None;
        while !cancel.load(Ordering::Acquire) {
            let (mut sample, mut status, mut stamp) = (None, 0, 0);
            reader.ReadSample(
                id,
                0,
                None,
                Some(&mut status),
                Some(&mut stamp),
                Some(&mut sample),
            )?;
            if status
                & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0) as u32
                != 0
            {
                return Err(E_FAIL.into());
            }
            if let Some(sample) = sample {
                let buf = sample.ConvertToContiguousBuffer()?;
                let mut ptr = std::ptr::null_mut();
                let mut len = 0;
                let mut rgba = vec![255; w * h * 4];
                buf.Lock(&mut ptr, None, Some(&mut len))?;
                if ptr.is_null() || (len as usize) < pitch * h {
                    buf.Unlock()?;
                    return Err(E_FAIL.into());
                }
                let src = std::slice::from_raw_parts(ptr, pitch * h);
                for y in 0..h {
                    let row = if stride < 0 { h - y - 1 } else { y };
                    for x in 0..w {
                        let pos = row * pitch + x * 4;
                        let dst = (y * w + x) * 4;
                        rgba[dst..dst + 3].copy_from_slice(&[src[pos + 2], src[pos + 1], src[pos]]);
                    }
                }
                buf.Unlock()?;
                if let Some(pcm) = soundtrack.take()
                    && tx.send(Packet::Audio(Box::new(pcm))).is_err()
                {
                    break;
                }
                let at = Duration::from_micros(
                    stamp.saturating_sub(*base.get_or_insert(stamp)).max(0) as u64 / 10,
                );
                if tx.send(Packet::Picture(at, Image { w, h, rgba })).is_err() {
                    break;
                }
            }
            if status & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
        }
        Ok(())
    }
}

#[test]
#[ignore = "requires staged PC movie bank and a configured host decoder"]
fn local_movie_bank() -> io::Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("KID_AVI").unwrap());
    let mut audio = Audio::open(&root)?;
    assert!(Movie::start(&root, b"../opening").is_err());
    assert!(Movie::start(&root, b"missing").is_err());
    for name in [
        "yuuka", "haruka", "izumi", "kurumi", "saki", "opening", "end1", "end2",
    ] {
        let mut movie = Movie::start(&root, name.as_bytes())?;
        let start = Instant::now();
        let mut first = None;
        let mut changed = false;
        let mut audible = false;
        let full = name == "yuuka" || std::env::var_os("KID_FULL_AVI").is_some();
        while !movie.finished && start.elapsed() < Duration::from_secs(if full { 360 } else { 60 })
        {
            movie.poll(&mut audio)?;
            audible |= audio.playing(3);
            if let Some(im) = movie.current.as_ref() {
                if let Some(old) = &first {
                    changed |= old != &im.rgba;
                } else {
                    first = Some(im.rgba.clone());
                }
            }
            if !full && changed {
                break;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        eprintln!(
            "movie={name} frame={} changed={changed} audio_channel={audible} duration={:?} finished={}",
            first.is_some(),
            movie.length,
            movie.finished
        );
        assert!(changed && (!full || movie.finished));
        if matches!(name, "opening" | "end1" | "end2") {
            assert!(audible);
        }
        if full {
            assert!(!movie.playing() && movie.frame().is_none());
        }
        drop(movie);
        audio.stop(3);
    }
    Ok(())
}

#[test]
#[ignore = "requires staged PSMF movies and configured host decoder"]
fn local_psp_movies() -> io::Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("KID_PMF").unwrap());
    let mut failures = 0;
    for (name, count) in [
        ("mov01a", 150),
        ("mov02a", 180),
        ("op00", 3478),
        ("op01", 4090),
        ("mov_end00", 3930),
        ("mov_end01", 9360),
        ("end_sa_n", 6780),
        ("end_so_n", 6780),
        ("end_tu_n", 6780),
        ("end_yu_n", 6780),
    ] {
        let movie = Movie::pmf(root.join(format!("{name}.pmf")))?;
        let rx = movie.rx.as_ref().unwrap();
        let mut frames = 0;
        let mut last = None;
        let mut peak = 0f32;
        let mut ok = true;
        for packet in rx {
            match packet {
                Packet::Audio(pcm) => {
                    peak = pcm
                        .frames
                        .iter()
                        .map(|f| f.left.abs().max(f.right.abs()))
                        .fold(peak, f32::max);
                }
                Packet::Picture(pts, im) => {
                    ok &= last.is_none_or(|v| pts > v)
                        && (im.w, im.h) == (480, 272)
                        && im.rgba.len() == 480 * 272 * 4;
                    last = Some(pts);
                    frames += 1;
                }
                Packet::Failed(msg) => {
                    eprintln!("decoder error {name} {msg}");
                    ok = false;
                }
                Packet::Timeline(_) => {
                    ok = false;
                }
            }
        }
        eprintln!("PSMF {name} frames={frames}/{count} last={last:?} peak={peak} valid={ok}");
        failures += usize::from(!ok || frames != count || peak == 0.);
    }
    assert_eq!(failures, 0);
    Ok(())
}
