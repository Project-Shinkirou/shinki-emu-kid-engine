//! SC3 score and time surfaces are consumed by resident script tasks.
use super::{Game, Image, image};
use std::io;

fn canvas(w: usize, h: usize) -> Image {
    Image {
        w,
        h,
        rgba: vec![0; w * h * 4],
    }
}

fn text(
    image: &mut Image,
    font: &mut super::super::font::Face,
    label: &str,
    x: i32,
    baseline: i32,
    size: i32,
) -> io::Result<()> {
    super::super::paint_lines(
        &mut image.rgba,
        image.w as i32,
        font,
        label,
        [x, baseline, size + 2, 0, size],
    )?;
    for pixel in image.rgba.as_chunks_mut::<4>().0 {
        *pixel = [255, 255, 255, pixel[0]];
    }
    Ok(())
}

// D 181AA / 18473 apply a green key to the composed bitmap.
pub(super) fn key_green(image: &mut Image, extended: bool) {
    for pixel in image.rgba.as_chunks_mut::<4>().0 {
        if pixel[3] == 0 || matches!(*pixel, [0, 255, 0, _]) {
            *pixel = if extended { [0; 4] } else { [0, 255, 0, 0] };
        }
    }
}

impl Game {
    pub(super) fn request_score(&mut self, left: i32, right: i32) -> io::Result<()> {
        let mut score = canvas(380, 100);
        if let Ok(atlas) = image(&mut self.system, b"score")
            && atlas.w >= 510
            && atlas.h >= 100
        {
            for (value, x) in [(left, 0), (right, 230)] {
                let src = match value {
                    15 => 0,
                    30 => 150,
                    _ => 300,
                };
                atlas.region(&mut score.rgba, 380, (x, 0), [src, 0, 150, 100], 255);
            }
            atlas.region(&mut score.rgba, 380, (160, 0), [450, 0, 60, 100], 255);
        } else {
            self.missing.record("SC3 score atlas", 0x1016, None);
            text(
                &mut score,
                &mut self.font,
                &format!("{left} : {right}"),
                72,
                73,
                64,
            )?;
        }
        key_green(&mut score, self.extended);
        self.surfaces.install(25, score, 0, &[])?;
        // The script animates 25 and sets word 91 to 2. Only standalone
        // streams without that listener need host completion.
        self.standalone_score = !self.has_listener(|state, script| state.polls_word(script, 91, 1));
        self.state.set(91, 1)
    }

    pub(super) fn request_clock(&mut self, hour: i32, minute: i32) -> io::Result<()> {
        self.clock_text = None;
        let Some(label) = super::super::font::clock_label(hour, minute) else {
            self.missing.record("SC3 clock range", 0x1017, Some(hour));
            return Ok(());
        };
        let mut face = canvas(144, 72);
        if let Ok(atlas) = image(&mut self.system, b"clock_font")
            && atlas.w >= 322
            && atlas.h >= 36
        {
            let h = hour as usize % 12;
            let m = minute as usize;
            // 116C1..11839 / 182B1..18429 copy the same glyph twice.
            // Only the first frame has the separator.
            for (src, x, width) in [
                (if hour >= 12 { 260 } else { 286 }, 0, 26),
                (h / 10 * 26, 28, 26),
                (h % 10 * 26, 54, 26),
                (312, 80, 10),
                (m / 10 * 26, 90, 26),
                (m % 10 * 26, 116, 26),
            ] {
                if x == 28 && h < 10 {
                    continue;
                }
                for y in [0, 36] {
                    if x == 80 && y != 0 {
                        continue;
                    }
                    atlas.region(&mut face.rgba, 144, (x, y), [src, 0, width, 36], 255);
                }
            }
        } else {
            self.missing.record("SC3 clock atlas", 0x1017, None);
            // Draw onto the task surface so clipping and timing remain script driven.
            // Use the same cells as the atlas. A proportional space in
            // place of the separator used to shift the blinking minutes.
            let h = hour % 12;
            for (glyph, x, size) in [
                (
                    if hour >= 12 {
                        "PM".to_owned()
                    } else {
                        "AM".to_owned()
                    },
                    0,
                    15,
                ),
                (
                    if h >= 10 {
                        "1".to_owned()
                    } else {
                        String::new()
                    },
                    33,
                    26,
                ),
                ((h % 10).to_string(), 59, 26),
                ((minute / 10).to_string(), 95, 26),
                ((minute % 10).to_string(), 121, 26),
            ] {
                super::super::paint_lines(
                    &mut face.rgba[..144 * 36 * 4],
                    144,
                    &mut self.font,
                    &glyph,
                    [x, 27, 30, 0, size],
                )?;
            }
            for pixel in face.rgba[..144 * 36 * 4].as_chunks_mut::<4>().0 {
                *pixel = [255, 255, 255, pixel[0]];
            }
            finish_clock(&mut face);
        }
        key_green(&mut face, self.extended);
        self.surfaces.install(27, face, 1, &[144, 0, 36, 0])?;
        if let Ok(frame) = image(&mut self.system, b"clock") {
            self.surfaces.install(26, frame, 0, &[])?;
        } else {
            self.surfaces.remove(26);
            self.missing.record("SC3 clock frame", 0x1017, None);
        }
        if !self.has_listener(|state, script| {
            let surface = self
                .state
                .task_value(state.task_id(), 35)
                .unwrap_or_default()
                >> 16;
            Ok(matches!(surface, 26 | 27) || state.polls_word(script, 92, 1)?)
        }) {
            self.clock_text = Some(label);
        }
        self.state.set(92, 1)
    }
}

// Both phases share the same glyphs. Only the first includes the colon.
fn finish_clock(face: &mut Image) {
    face.rgba.copy_within(..144 * 36 * 4, 144 * 36 * 4);
    for y in [12, 22] {
        for dy in 0..3 {
            let start = ((y + dy) * 144 + 83) * 4;
            face.rgba[start..start + 12].fill(255);
        }
    }
}

#[test]
fn blink_keeps_minute_cells_stationary() {
    let mut face = canvas(144, 72);
    face.rgba[100 * 4 + 3] = 127;
    finish_clock(&mut face);
    let (lit, dark) = face.rgba.split_at(144 * 36 * 4);
    assert_eq!(dark[100 * 4 + 3], 127);
    let changes: Vec<_> = lit
        .chunks_exact(4)
        .zip(dark.chunks_exact(4))
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, _)| i % 144)
        .collect();
    assert_eq!(changes.len(), 18);
    assert!(changes.iter().all(|x| (80..90).contains(x)));
}
