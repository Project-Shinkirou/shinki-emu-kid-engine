//! Read AVI stream timing without decoding or seeking into the movie.
use std::time::Duration;

#[derive(Clone, Copy)]
pub(super) struct Timeline {
    pub scale: u32,
    pub rate: u32,
    pub length: Duration,
    pub audio: bool,
    pub h264: bool,
}
impl Timeline {
    pub fn at(&self, frame: u64) -> Duration {
        stream_time(frame, self.scale, self.rate)
    }
}
fn stream_time(index: u64, scale: u32, rate: u32) -> Duration {
    let ns = u128::from(index) * u128::from(scale) * 1_000_000_000 / u128::from(rate);
    Duration::from_nanos(ns.min(u128::from(u64::MAX)) as u64)
}

fn chunks(mut data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let tag = data.get(..4)?;
        let size = crate::word(data.get(4..8)?);
        let payload = data.get(8..8usize.checked_add(size)?)?;
        data = data.get(8 + size + (size & 1)..).unwrap_or_default();
        Some((tag, payload))
    })
}
fn list<'a>(data: &'a [u8], kind: &[u8]) -> Option<&'a [u8]> {
    chunks(data).find_map(|(tag, payload)| {
        if tag == b"LIST" {
            payload.strip_prefix(kind)
        } else {
            None
        }
    })
}
pub(super) fn timeline(bytes: &[u8]) -> Option<Timeline> {
    let (tag, riff) = chunks(bytes).next()?;
    if tag != b"RIFF" {
        return None;
    }
    let header = list(riff.strip_prefix(b"AVI ")?, b"hdrl")?;
    let mut audio = false;
    let mut soundtrack = Duration::ZERO;
    let mut video = None;
    let mut total = 0;
    if let Some(odml) = list(header, b"odml") {
        total = chunks(odml)
            .find(|(tag, _)| *tag == b"dmlh")
            .and_then(|(_, body)| body.get(..4))
            .map_or(0, crate::word);
    }
    for (tag, body) in chunks(header) {
        if tag != b"LIST" {
            continue;
        }
        let Some(stream) = body.strip_prefix(b"strl") else {
            continue;
        };
        let (_, info) = chunks(stream).find(|(id, _)| *id == b"strh")?;
        match info.get(..4)? {
            b"auds" if !audio => {
                audio = true;
                let scale = crate::word(info.get(20..24)?) as u32;
                let rate = crate::word(info.get(24..28)?) as u32;
                let count = crate::word(info.get(32..36)?) as u64;
                if rate != 0 && scale != 0 {
                    soundtrack = stream_time(count, scale, rate);
                }
            }
            b"vids" if video.is_none() => video = Some(info),
            _ => {}
        }
    }
    let info = video?;
    let scale = crate::word(info.get(20..24)?) as u32;
    let rate = crate::word(info.get(24..28)?) as u32;
    if scale == 0 || rate == 0 {
        return None;
    }
    // avih may cover only the first RIFF segment of an OpenDML file.
    let frames = total.max(crate::word(info.get(32..36)?));
    let mut result = Timeline {
        scale,
        rate,
        length: Duration::ZERO,
        audio,
        h264: info[4..8].eq_ignore_ascii_case(b"h264"),
    };
    result.length = result.at(frames as u64).max(soundtrack);
    if frames == 0 || result.length > Duration::from_secs(24 * 3600) {
        return None;
    }
    Some(result)
}
