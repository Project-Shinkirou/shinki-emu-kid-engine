/// Read the movie list from the relocatable initialization directory.
/// Paths are leaf names. The caller owns the media directory.
pub fn names(init: &[u8]) -> crate::Result<Vec<String>> {
    Ok(directory(init)?.into_iter().map(|m| m.name).collect())
}
pub(crate) struct MovieEntry {
    pub name: String,
    pub playback: u16,
    pub transition: [u8; 2],
    pub thumbnail: u16,
    pub gallery: u16,
    pub music: u16,
    pub volume_bank: u8,
}
pub(crate) fn directory(init: &[u8]) -> crate::Result<Vec<MovieEntry>> {
    let offset = crate::word(init.get(0x78..0x7c).ok_or_else(crate::invalid)?);
    let mut names = vec![];
    for row in init
        .get(offset..)
        .ok_or_else(crate::invalid)?
        .as_chunks::<16>()
        .0
        .iter()
        .take(64)
    {
        let pos = crate::word(row);
        if pos == 0 {
            break;
        }
        let raw = init.get(pos..).ok_or_else(crate::invalid)?;
        let end = raw
            .iter()
            .take(256)
            .position(|&b| b == 0)
            .ok_or_else(crate::invalid)?;
        let name = std::str::from_utf8(&raw[..end]).map_err(|_| crate::invalid())?;
        if !name.to_ascii_lowercase().ends_with(".pmf")
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(crate::invalid());
        }
        names.push(MovieEntry {
            name: name.to_owned(),
            transition: [row[12], row[13]],
            playback: u16::from_le_bytes([row[4], row[5]]),
            thumbnail: u16::from_le_bytes([row[6], row[7]]),
            gallery: u16::from_le_bytes([row[8], row[9]]),
            volume_bank: row[14],
            music: u16::from_le_bytes([row[10], row[11]]),
        })
    }
    Ok(names)
}
use crate::{Result, invalid};
use std::sync::atomic::{AtomicBool, Ordering};
pub struct Streams {
    pub avc: Vec<u8>,
    pub oma: Vec<u8>,
    pub timing: Timing,
}
// MPEG-2 PES presentation timestamps use a 33-bit 90 kHz clock.
fn pts(packet: &[u8]) -> Option<u64> {
    if packet[1] & 0x80 == 0 || packet[2] < 5 {
        return None;
    }
    let v = packet.get(3..8)?;
    if !matches!(v[0] >> 4, 2 | 3) || (v[0] & v[2] & v[4] & 1) == 0 {
        return None;
    }
    Some(
        (u64::from(v[0] & 14) << 29)
            | (u64::from(v[1]) << 22)
            | (u64::from(v[2] & 254) << 14)
            | (u64::from(v[3]) << 7)
            | u64::from(v[4] >> 1),
    )
}
fn difference(value: u64, origin: u64) -> i64 {
    ((value.wrapping_sub(origin) << 31) as i64) >> 31
}
#[derive(Default)]
pub struct Timing {
    anchors: Vec<(u64, u64)>,
    audio_offset: i64,
}
impl Timing {
    fn from_packets(
        avc: &[u8],
        points: Vec<(usize, u64)>,
        audio: Option<u64>,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        let mut timing = Self::default();
        let mut packets = points.into_iter().peekable();
        let mut frame = 0;
        let mut origin = None;
        // Each PES timestamp applies to the first access unit beginning
        // in that packet. A start code can cross a packet boundary.
        for (at, bytes) in avc.windows(4).enumerate() {
            if at % 65536 == 0 {
                if packets.peek().is_none() {
                    break;
                }
                if cancel.load(Ordering::Relaxed) {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
            }
            if bytes != [0, 0, 1, 9] {
                continue;
            }
            let start = if at > 0 && avc[at - 1] == 0 {
                at - 1
            } else {
                at
            };
            let mut stamp = None;
            while packets.peek().is_some_and(|&(offset, _)| offset <= start) {
                stamp = packets.next().map(|(_, v)| v);
            }
            if let Some(value) = stamp {
                let first = *origin.get_or_insert_with(|| value.wrapping_sub(frame * 3003));
                let ticks = difference(value, first);
                if ticks >= 0
                    && timing
                        .anchors
                        .last()
                        .is_none_or(|&(_, last)| ticks as u64 > last)
                {
                    timing.anchors.push((frame, ticks as u64));
                }
            }
            frame += 1;
        }
        if let (Some(video), Some(sound)) = (origin, audio) {
            timing.audio_offset = difference(sound, video);
        }
        Ok(timing)
    }
    pub fn audio_samples(&self, rate: u32) -> i64 {
        let shift = i128::from(self.audio_offset) * i128::from(rate);
        ((shift + shift.signum() * 45_000) / 90_000) as i64
    }
    pub fn at(&self, frame: u64) -> std::time::Duration {
        // Interpolate sparse anchors. Extend only the last known cadence
        // after the last stamp; the container end time may be stale.
        let ticks = if self.anchors.len() >= 2 {
            let right = self
                .anchors
                .partition_point(|&(n, _)| n <= frame)
                .clamp(1, self.anchors.len() - 1);
            let (a, ta) = self.anchors[right - 1];
            let (b, tb) = self.anchors[right];
            if frame < a {
                frame.saturating_mul(3003)
            } else {
                ta.saturating_add((frame - a).saturating_mul(tb - ta) / (b - a))
            }
        } else {
            frame.saturating_mul(3003)
        };
        let nanos = u128::from(ticks) * 1_000_000_000 / 90_000;
        std::time::Duration::from_nanos(nanos.min(u128::from(u64::MAX)) as u64)
    }
}
fn be(d: &[u8]) -> usize {
    u32::from_be_bytes(d[..4].try_into().unwrap()) as usize
}
fn length(d: &[u8]) -> usize {
    u16::from_be_bytes([d[0], d[1]]) as usize
}
pub fn split(d: &[u8], cancel: &AtomicBool) -> Result<Streams> {
    if d.len() < 16 || !d.starts_with(b"PSMF") {
        return Err(invalid());
    }
    let offset = be(&d[8..]);
    let bytes = be(&d[12..]);
    let mut rest = d
        .get(offset..)
        .and_then(|v| v.get(..bytes))
        .ok_or_else(invalid)?;
    let mut avc = vec![];
    let mut sound = vec![];
    let mut video_pts = Vec::new();
    let mut audio_pts = None;
    while rest.len() >= 6 {
        if cancel.load(Ordering::Acquire) {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        if !rest.starts_with(&[0, 0, 1]) {
            let skip = rest
                .windows(3)
                .position(|v| v == [0, 0, 1])
                .unwrap_or(rest.len());
            rest = &rest[skip..];
            continue;
        }
        let stream = rest[3];
        if stream == 0xb9 {
            break;
        }
        if stream == 0xba {
            let stuffing = usize::from(*rest.get(13).ok_or_else(invalid)? & 7);
            rest = rest.get(14 + stuffing..).ok_or_else(invalid)?;
            continue;
        }
        let size = length(&rest[4..]);
        let (payload, tail) = rest[6..].split_at_checked(size).ok_or_else(invalid)?;
        rest = tail;
        if !matches!(stream, 0xbd | 0xe0) {
            continue;
        }
        let start = 3 + usize::from(*payload.get(2).ok_or_else(invalid)?);
        let data = payload.get(start..).ok_or_else(invalid)?;
        if stream == 0xe0 {
            if let Some(time) = pts(payload) {
                video_pts.push((avc.len(), time));
            }
            avc.extend_from_slice(data)
        } else if data.first() == Some(&0) {
            if sound.is_empty() {
                audio_pts = pts(payload);
            }
            sound.extend_from_slice(data.get(4..).ok_or_else(invalid)?)
        }
    }
    if avc.is_empty() {
        return Err(invalid());
    }
    let mut oma = vec![];
    if !sound.is_empty() {
        let mut src = &sound[..];
        if src.len() < 8 || !src.starts_with(&[15, 208]) {
            return Err(invalid());
        }
        let params = length(&src[2..]);
        let block = 8 * ((params & 1023) + 1);
        oma.resize(96, 0);
        oma[..8].copy_from_slice(b"EA3\0\0\x60\xff\xff");
        oma[32] = 1;
        oma[34..36].copy_from_slice(&src[2..4]);
        while src.len() >= 8 + block {
            if !src.starts_with(&[15, 208]) || length(&src[2..]) != params {
                return Err(invalid());
            }
            oma.extend_from_slice(&src[8..8 + block]);
            src = &src[8 + block..];
        }
    }
    let timing = Timing::from_packets(&avc, video_pts, audio_pts, cancel)?;
    Ok(Streams { avc, oma, timing })
}
