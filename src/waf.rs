//! KID WAF wraps Microsoft ADPCM without the RIFF chunk directory.
//! Build a WAVE stream for the shared decoder, retaining the source blocks.
use crate::{Result, invalid, word};

pub struct Wave {
    pub bytes: Vec<u8>,
    pub frames: usize,
    pub rate: u32,
    pub channels: u16,
}

pub fn unpack(data: &[u8]) -> Result<Wave> {
    // 2E4F / 97AF: a case-insensitive, NUL-terminated identifier.
    let header = data.get(..0x38).ok_or_else(invalid)?;
    if !header[..4].eq_ignore_ascii_case(b"WAF\0") {
        return Err(invalid());
    }
    let short = |offset: usize| u16::from_le_bytes([header[offset], header[offset + 1]]);
    let channels = short(6);
    let rate = u32::from_le_bytes(header[8..12].try_into().unwrap());
    let block = usize::from(short(16));
    let samples = usize::from(short(20));
    let coefficients = usize::from(short(22));
    let length = word(&header[52..]);
    let preamble = 7 * usize::from(channels);
    if !(1..=2).contains(&channels)
        || !(8000..=192000).contains(&rate)
        || short(18) != 4
        || block <= preamble
        || !(1..=7).contains(&coefficients)
        || samples != 2 + (block - preamble) * 2 / usize::from(channels)
        || length < preamble
        || length > crate::LIMIT
    {
        return Err(invalid());
    }
    let payload = data.get(56..56 + length).ok_or_else(invalid)?;
    // The SDK decoder uses the standard MS predictor coefficients.
    // Reject a different table instead of decoding with the wrong predictor.
    let standard: [(i16, i16); 7] = [
        (256, 0),
        (512, -256),
        (0, 0),
        (192, 64),
        (240, 0),
        (460, -208),
        (392, -232),
    ];
    for (i, &(a, b)) in standard.iter().take(coefficients).enumerate() {
        if (short(24 + 4 * i) as i16, short(26 + 4 * i) as i16) != (a, b) {
            return Err(std::io::ErrorKind::Unsupported.into());
        }
    }
    let mut frames = 0usize;
    for chunk in payload.chunks(block) {
        if chunk.len() < preamble
            || chunk[..usize::from(channels)]
                .iter()
                .any(|&i| usize::from(i) >= coefficients)
        {
            return Err(invalid());
        }
        frames += 2 + (chunk.len() - preamble) * 2 / usize::from(channels);
    }
    let padded = length.next_multiple_of(block);
    if padded > crate::LIMIT || frames > 48000 * 600 {
        return Err(invalid());
    }
    let size = 90 + padded + (padded & 1);
    let mut bytes = Vec::with_capacity(size);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&((size - 8) as u32).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&50u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&header[6..20]);
    bytes.extend_from_slice(&32u16.to_le_bytes());
    bytes.extend_from_slice(&header[20..52]);
    bytes.extend_from_slice(b"fact");
    bytes.extend_from_slice(&4u32.to_le_bytes());
    bytes.extend_from_slice(&(frames as u32).to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&(padded as u32).to_le_bytes());
    bytes.extend_from_slice(payload);
    bytes.resize(size, 0);
    Ok(Wave {
        bytes,
        frames,
        rate,
        channels,
    })
}
