use super::{Frame, Image, Packet, StaticSoundData};
use std::{
    io::{self, Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
    },
};

/// Only an absolute host-supplied executable may be used. No shell, PATH
/// lookup, game-relative filenames, URL inputs or persistent media files.
fn decoder() -> io::Result<PathBuf> {
    let p = std::env::var_os("KID_ENGINE_FFMPEG")
        .or_else(|| option_env!("KID_ENGINE_FFMPEG").map(Into::into))
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_file());
    p.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "Video requires a configured FFmpeg executable",
        )
    })
}
fn decode<T>(
    kind: &str,
    bytes: &[u8],
    flags: &[&str],
    consumer: impl FnOnce(&mut dyn Read) -> io::Result<T>,
) -> io::Result<T> {
    let mut command = Command::new(decoder()?);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x08000000);
    let mut process = command
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "pipe",
            "-threads",
            "2",
            "-f",
            kind,
            "-i",
            "pipe:0",
        ])
        .args(flags)
        .arg("pipe:1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = process.stdin.take().ok_or_else(crate::invalid)?;
    let mut output = process.stdout.take().ok_or_else(crate::invalid)?;
    std::thread::scope(|scope| {
        let writer = scope.spawn(move || input.write_all(bytes));
        let result = consumer(&mut output);
        drop(output);
        if result.is_err() {
            let _ = process.kill();
        }
        let status = process.wait()?;
        let write_result = writer.join().map_err(|_| crate::invalid())?;
        let value = result?;
        write_result?;
        if !status.success() {
            return Err(crate::invalid());
        }
        Ok(value)
    })
}
pub(super) fn available() -> bool {
    decoder().is_ok()
}
#[derive(Clone, Copy)]
enum Timing<'a> {
    Avi(super::avi::Timeline),
    Pmf(&'a crate::psmf::Timing),
}
pub(super) fn read_pmf(bytes: &[u8], tx: &SyncSender<Packet>, stop: &AtomicBool) -> io::Result<()> {
    let data = crate::psmf::split(bytes, stop)?;
    let audio = (!data.oma.is_empty()).then_some(("oma", data.oma.as_slice()));
    let mut published = false;
    read_streams(
        "h264",
        &data.avc,
        audio,
        Timing::Pmf(&data.timing),
        tx,
        stop,
        &mut published,
    )
}
pub(super) fn read_avi(
    bytes: &[u8],
    timeline: super::avi::Timeline,
    tx: &SyncSender<Packet>,
    stop: &AtomicBool,
    published: &mut bool,
) -> io::Result<()> {
    read_streams(
        "avi",
        bytes,
        timeline.audio.then_some(("avi", bytes)),
        Timing::Avi(timeline),
        tx,
        stop,
        published,
    )
}
fn read_streams(
    kind: &str,
    video: &[u8],
    sound: Option<(&str, &[u8])>,
    timeline: Timing<'_>,
    tx: &SyncSender<Packet>,
    stop: &AtomicBool,
    published: &mut bool,
) -> io::Result<()> {
    let check = || {
        if stop.load(Ordering::Acquire) {
            Err(io::ErrorKind::Interrupted.into())
        } else {
            Ok::<(), io::Error>(())
        }
    };
    let mut audio = if let Some((format, bytes)) = sound {
        let pcm = decode(
            format,
            bytes,
            &["-vn", "-ac", "2", "-ar", "44100", "-f", "s16le"],
            |src| {
                let mut buf = [0u8; 16384];
                let mut raw = Vec::new();
                loop {
                    check()?;
                    let n = src.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    if raw.len() + n > 44100 * 4 * 600 {
                        return Err(crate::invalid());
                    }
                    raw.extend_from_slice(&buf[..n]);
                }
                if raw.is_empty() || raw.len() % 4 != 0 {
                    return Err(crate::invalid());
                }
                let offset = match timeline {
                    Timing::Avi(_) => 0,
                    Timing::Pmf(timing) => timing.audio_samples(44100),
                };
                let samples = raw.as_chunks::<4>().0;
                let trim = usize::try_from((-offset).max(0)).map_err(|_| crate::invalid())?;
                let pad = usize::try_from(offset.max(0)).map_err(|_| crate::invalid())?;
                if trim >= samples.len() || pad > 44100 * 600 - samples.len() {
                    return Err(crate::invalid());
                }
                let decoded = samples[trim..].iter().map(|&[a, b, c, d]| Frame {
                    left: i16::from_le_bytes([a, b]) as f32 / 32768.,
                    right: i16::from_le_bytes([c, d]) as f32 / 32768.,
                });
                let frames = std::iter::repeat_n(Frame::ZERO, pad)
                    .chain(decoded)
                    .collect();
                Ok(StaticSoundData {
                    sample_rate: 44100,
                    frames,
                    settings: Default::default(),
                    slice: None,
                })
            },
        )?;
        Some(pcm)
    } else {
        None
    };
    let (w, h) = match timeline {
        Timing::Avi(_) => (800, 600),
        Timing::Pmf(_) => (480, 272),
    };
    let scale = format!("scale={w}:{h}");
    decode(
        kind,
        video,
        &[
            "-an",
            "-vf",
            &scale,
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "rgba",
            "-f",
            "rawvideo",
        ],
        |src| {
            let mut number = 0u64;
            loop {
                check()?;
                let mut rgba = vec![0; w * h * 4];
                if src.read(&mut rgba[..1])? == 0 {
                    break;
                }
                src.read_exact(&mut rgba[1..])?;
                *published = true;
                if let Some(pcm) = audio.take() {
                    tx.send(Packet::Audio(Box::new(pcm)))
                        .map_err(|_| crate::invalid())?;
                }
                let pts = match timeline {
                    Timing::Pmf(timing) => timing.at(number),
                    Timing::Avi(timing) => timing.at(number),
                };
                tx.send(Packet::Picture(pts, Image { w, h, rgba }))
                    .map_err(|_| crate::invalid())?;
                number += 1;
            }
            if number == 0 {
                return Err(crate::invalid());
            }
            Ok(())
        },
    )
}
