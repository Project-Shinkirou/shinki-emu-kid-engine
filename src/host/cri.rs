use crate::invalid;
use kira::{Frame, sound::static_sound::StaticSoundData};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

fn be(data: &[u8]) -> usize {
    u32::from_be_bytes(data[..4].try_into().unwrap()) as usize
}

/// Standard unencrypted CRI type 3 frames. History is per channel.
pub fn decode(data: &[u8], cancel: &AtomicBool) -> io::Result<StaticSoundData> {
    if data.len() < 24 || data[..2] != [128, 0] || data[19] != 0 {
        return Err(invalid());
    }
    let off = u16::from_be_bytes([data[2], data[3]]) as usize + 4;
    let rate = be(&data[8..]);
    let samples = be(&data[12..]);
    if !(8000..=96000).contains(&rate)
        || samples == 0
        || samples > 48000 * 600
        || off < 24
        || off > data.len()
    {
        return Err(invalid());
    }
    if data[4] == 17 {
        return ahx(&data[off..], rate, samples, cancel);
    }
    let channels = data[7] as usize;
    if data[4..7] != [3, 18, 4] || !(1..=2).contains(&channels) {
        return Err(invalid());
    }
    let cutoff = u16::from_be_bytes([data[16], data[17]]) as f64;
    let root = std::f64::consts::SQRT_2;
    let a = root - (std::f64::consts::TAU * cutoff / rate as f64).cos();
    let b = root - 1.;
    let pole = (a - (a * a - b * b).max(0.).sqrt()) / b;
    let c1 = (8192. * pole).round() as i64;
    let c2 = (-4096. * pole * pole).round() as i64;
    let block = channels * 18;
    if (data.len() - off) / block < samples.div_ceil(32) {
        return Err(invalid());
    }
    let mut history = [[0i64; 2]; 2];
    // ADX v4 stores two signed predictors per channel before the loop
    // descriptor. The final six bytes of the header are the CRI marker.
    if data[18] == 4 {
        let end = 24 + channels * 4;
        if end + 6 > off {
            return Err(invalid());
        }
        for (hist, pair) in history.iter_mut().zip(data[24..end].as_chunks::<4>().0) {
            hist[0] = i64::from(i16::from_be_bytes([pair[0], pair[1]]));
            hist[1] = i64::from(i16::from_be_bytes([pair[2], pair[3]]));
        }
    }
    let mut frames = Vec::with_capacity(samples);
    for group in data[off..].chunks_exact(block).take(samples.div_ceil(32)) {
        if cancel.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut decoded = [[0f32; 32]; 2];
        for (ch, bytes) in group.as_chunks::<18>().0.iter().enumerate() {
            let code = u16::from_be_bytes([bytes[0], bytes[1]]);
            if code >= 32768 {
                return Err(invalid());
            }
            // Type 3 stores the step minus one, including for code zero.
            let scale = i64::from(code) + 1;
            let hist = &mut history[ch];
            for (j, v) in decoded[ch].iter_mut().enumerate() {
                let packed = bytes[2 + j / 2] as i8;
                let delta = if j % 2 == 0 {
                    packed >> 4
                } else {
                    (packed << 4) >> 4
                };
                let predicted = (hist[0] * c1 + hist[1] * c2) >> 12;
                let value = (predicted + scale * i64::from(delta)).clamp(-32768, 32767);
                *hist = [value, hist[0]];
                *v = value as f32 / 32768.;
            }
        }
        for j in 0..32.min(samples - frames.len()) {
            frames.push(Frame {
                left: decoded[0][j],
                right: decoded[channels - 1][j],
            })
        }
    }
    let pcm = StaticSoundData {
        sample_rate: rate as u32,
        frames: frames.into(),
        settings: Default::default(),
        slice: None,
    };
    // Version four stores sample indices paired with byte positions.
    // Validate both units before installing a loop. A short header may
    // already contain compressed audio at these offsets.
    if data[18] == 4 && off >= 62 && be(&data[36..]) == 1 {
        let start = be(&data[40..]);
        let end = be(&data[48..]);
        if start >= end
            || end > samples
            || be(&data[44..]) != off + start / 32 * block
            || be(&data[52..]) != off + end.div_ceil(32) * block
        {
            return Err(invalid());
        }
        use kira::sound::PlaybackPosition::Samples;
        return Ok(pcm.loop_region(Samples(start)..Samples(end)));
    }
    Ok(pcm)
}
/// The observed mono AHX profile omits MPEG layer II frame padding. Rebuild
/// the packet boundaries, then let the shared SDK decode the audio.
fn ahx(
    mut d: &[u8],
    rate: usize,
    samples: usize,
    cancel: &AtomicBool,
) -> io::Result<StaticSoundData> {
    let signature = [0xff, 0xf5, 0xe0, 0xc0];
    let span = 144 * 160000 / 22050;
    let mut packets = Vec::new();
    while d.starts_with(&signature) {
        if cancel.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let rest = &d[4..d.len().min(span + 4)];
        let usable = rest
            .windows(4)
            .position(|b| b == signature || b == [128, 1, 0, 12])
            .map_or(d.len(), |i| i + 4);
        if usable > span || packets.len() > 32 * 1024 * 1024 {
            return Err(invalid());
        }
        let end = packets.len() + span;
        packets.extend_from_slice(&d[..usable]);
        packets.resize(end, 0);
        d = &d[usable..];
    }
    if packets.is_empty() {
        return Err(invalid());
    }
    let mut pcm =
        shinki_emu_sdk::decode_audio(&packets, samples + 2304, cancel).map_err(|_| invalid())?;
    pcm.sample_rate = rate as u32;
    if pcm.frames.len() > samples {
        pcm.frames = pcm.frames[..samples].to_vec().into()
    }
    Ok(pcm)
}
