//! SC3 101B and SCRIP-400 Calender share script task 90. The task
//! animates surface 25 and requests the closing transition by writing 2.
use super::{Game, Image, image};
use std::io;

// AD69..ADB1 and 11289..112D1 build a digit table in reverse storage
// order. Four aligned strings immediately precede it in both PC builds.
pub(super) struct DateFormat {
    suffix: String,
    separator: String,
    prefix: [String; 2],
}
impl DateFormat {
    pub(super) fn find(data: &[u8], codec: &'static encoding_rs::Encoding) -> Option<Self> {
        let mut digits = Vec::with_capacity(40);
        for ch in "９８７６５４３２１０".chars() {
            let mut buf = [0; 4];
            let (bytes, _, loss) = codec.encode(ch.encode_utf8(&mut buf));
            if loss || bytes.len() != 2 {
                return None;
            }
            digits.extend_from_slice(&bytes);
            digits.extend_from_slice(&[0, 0]);
        }
        for (at, _) in data
            .windows(digits.len())
            .enumerate()
            .filter(|(_, w)| *w == digits)
        {
            let Some(block) = at.checked_sub(60).and_then(|start| data.get(start..at)) else {
                continue;
            };
            let field = |range: std::ops::Range<usize>| {
                let raw = &block[range];
                let end = raw.iter().position(|&b| b == 0)?;
                if end == 0 || raw[end..].iter().any(|&b| b != 0) {
                    return None;
                }
                let (text, loss) = codec.decode_without_bom_handling(&raw[..end]);
                (!loss && !text.chars().any(char::is_control)).then(|| text.into_owned())
            };
            if let (Some(suffix), Some(separator), Some(short), Some(long)) =
                (field(0..8), field(8..12), field(12..36), field(36..60))
                && short.starts_with('　')
                && long.ends_with('１')
            {
                return Some(Self {
                    suffix,
                    separator,
                    prefix: [short, long],
                });
            }
        }
        None
    }
    fn label(&self, month: i32, day: i32) -> String {
        let mut result = self.prefix[usize::from(month >= 10)].clone();
        let digit = |n: i32| char::from_u32('０' as u32 + n as u32).unwrap_or('０');
        result.push(digit(month % 10));
        result.push_str(&self.separator);
        if day >= 10 {
            result.push(digit(day / 10));
        }
        result.push(digit(day % 10));
        result.push_str(&self.suffix);
        result
    }
}

impl Game {
    fn calendar_strip(&mut self, month: i32, day: i32) -> io::Result<Image> {
        let mut strip = Image {
            w: 425,
            h: 150,
            rgba: vec![0; 425 * 150 * 4],
        };
        if !self.extended {
            for pixel in strip.rgba.as_chunks_mut::<4>().0 {
                *pixel = [0, 255, 0, 0]
            }
        }
        if let Ok(atlas) = image(&mut self.system, b"calender")
            && let Ok(d @ 1..=31) = usize::try_from(day)
            && atlas.w >= 350.max(50 * d)
            && atlas.h >= 225 + d * 75
        {
            for row in 0..2 {
                for (x, sx, sy, w) in [
                    (0, (d - 1) * 50, row * 75, 50),
                    (75, row * 175, 150, 175),
                    (275, row * 150, 150 + d * 75, 150),
                ] {
                    for y in 0..75 {
                        let src = ((sy + y) * atlas.w + sx) * 4;
                        let dst = ((row * 75 + y) * 425 + x) * 4;
                        strip.rgba[dst..dst + w * 4].copy_from_slice(&atlas.rgba[src..src + w * 4]);
                    }
                }
            }
        } else {
            self.missing.record("SC3 calendar atlas", 0x101b, None);
            let label = match &self.date_format {
                Some(fmt) if (0..=19).contains(&month) && (0..=39).contains(&day) => {
                    fmt.label(month, day)
                }
                _ => format!("{month}月{day}日"),
            };
            let columns: usize = label
                .chars()
                .map(|ch| super::system_text::columns(self.encoding, ch) as usize)
                .sum();
            let half = (400 / columns.max(1)).clamp(1, 25);
            let left = 425usize.saturating_sub(half * columns) / 2;
            for top in [0, 75] {
                self.system_text(
                    &mut strip,
                    &label,
                    [left, top + 58, half * 2, (half * 2).min(48)],
                )?;
            }
        }
        // 1F0CE uploads the strip with the same green key as the indicators.
        if self.extended {
            super::indicators::key_green(&mut strip, true);
        } else {
            for px in strip.rgba.as_chunks_mut::<4>().0 {
                px[3] = 0;
            }
        }
        Ok(strip)
    }

    /// True keeps the caller on the same instruction for its next turn.
    pub(super) fn calendar_step(&mut self, file: &[u8]) -> io::Result<bool> {
        let phase = self.state.get(90)?;
        match phase {
            1 => return Ok(true),
            3 => {
                if self.state.get(55)? != 0 {
                    return Ok(true);
                }
                self.state.set(90, 0)?;
                return Ok(false);
            }
            2 => {
                self.background_transition(7, 2)?;
                self.state.set(8, 24)?;
                self.state.set(7, self.state.get(13)?)?;
                self.state.set(56, 1)?;
                self.background = None;
                self.fill = 0;
                self.bg_name.clear();
                self.state.set(90, 3)?;
            }
            _ => {
                let month = self.state.get(250)?;
                let day = self.state.get(251)?;
                let strip = self.calendar_strip(month, day)?;
                self.surfaces.install(25, strip, 1, &[169, 1, 75, 0])?;
                self.background_transition(8, 2)?;
                self.load_background(file, 0, 0x101b)?;
                self.state.set(8, self.state.get(13)?)?;
                self.state.set(7, 24)?;
                self.state.set(56, 0)?;
                let label = match &self.date_format {
                    Some(fmt) if (0..=19).contains(&month) && (0..=39).contains(&day) => {
                        fmt.label(month, day)
                    }
                    _ => format!("　　　{month}月{day}日"),
                };
                self.history.append_date(self.encoding, &label);
                self.controls.remember(&label);
                self.state.set(90, 1)?;
            }
        }
        self.state.set(55, 1)?;
        self.state.set(59, 0)?;
        self.origin = (0, 0);
        // 11195 / 17D23 and 17F6E / 1EE72 set phase 3 but leave the
        // decoded cursor in place. Only the initial request rewinds here.
        Ok(phase != 2)
    }
}
