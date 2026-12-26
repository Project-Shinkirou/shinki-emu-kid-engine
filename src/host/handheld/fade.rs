mod shade;
use crate::{Archive, bip::decompress, invalid, texture};
use std::{io, path::Path};

#[derive(Default)]
pub(super) struct Fade {
    rgb: [u8; 3],
    pub(super) mode: u8,
    pub(super) color: u16,
    to: u8,
    total: usize,
    pub(super) left: usize,
    previous: Vec<u8>,
    last: Vec<u8>,
    mask: Vec<u8>,
    scanlines: Vec<usize>,
    rewind: Vec<(usize, i32)>,
    auxiliary: Vec<u8>,
}
// 68138 emits 24 x 18 triangle strips in 20-pixel cells. The
// 480 x 360 mesh extends beyond the visible 272 scanlines.
struct Iris([[u32; 25]; 19]);

impl Iris {
    fn new(level: u32, wave: bool, frame: u32) -> Self {
        let radius = (320 - 4 * level as i32) << 16;
        let phase = (frame.wrapping_shl(16) as i32) / 30;
        Self(std::array::from_fn(|row| {
            let shift = if wave {
                super::motion::wave(phase + row as i32 * 0x2aa8, false) as f32 * (52.0 / 65536.0)
            } else {
                0.0
            };
            let y = (row as f32 * 20.0) - 136.0;
            std::array::from_fn(|col| {
                let x = (col as f32 * 20.0) - 240.0 + shift;
                let distance = (f64::from(x * x + y * y).sqrt() * 65536.0) as i32;
                let delta = (distance - radius).clamp(0, 192 << 16);
                // 73724 doubles vertex alpha, saturating at 255.
                ((((delta / 192) * 255) >> 16) * 2).min(255) as u32
            })
        }))
    }
    fn alpha(&self, x: usize, y: usize) -> u32 {
        let (col, row) = (x / 20, y / 20);
        let (u, v) = ((x % 20) as u32 * 2 + 1, (y % 20) as u32 * 2 + 1);
        let [a, b, c, d] = [
            self.0[row][col],
            self.0[row + 1][col],
            self.0[row][col + 1],
            self.0[row + 1][col + 1],
        ];
        let weighted = if u + v <= 40 {
            (40 - u - v) * a + v * b + u * c
        } else {
            (u + v - 40) * d + (40 - u) * b + (40 - v) * c
        };
        (weighted * 128 + 5100) / (40 * 255)
    }
}

// 69F98 and 6A22C cover a cell with four triangles. Test the
// pixel center against the two edges nearest its corner.
fn lozenge(x: usize, y: usize, amount: usize, reverse: bool) -> bool {
    const W: usize = 480 * 14 / 320;
    const H: usize = 272 * 14 / 240;
    let (left, top) = (x / W * W, y / H * H);
    let delay = if reverse {
        (480 - left) / 64 + (272 - top) / 32
    } else {
        left / 64 + top / 32
    };
    let dy = amount.saturating_sub(delay);
    if dy >= 14 {
        return true;
    }
    let dx = dy * 480 / 360;
    let u = 2 * (x - left) + 1;
    let v = 2 * (y - top) + 1;
    // The bottom and right vertices are the top and left vertices
    // rotated by half a turn, not reflections about one axis.
    let pair = |u: usize, v: usize| {
        let horizontal = v * (W - dx) <= (2 * W - u) * dy && v * dx <= u * dy;
        let vertical = u * (H - dy) <= (2 * H - v) * dx && u * dy <= v * dx;
        horizontal || vertical
    };
    pair(u, v) || pair(2 * W - u, 2 * H - v)
}

impl Fade {
    pub(super) fn load(&mut self, movie_root: &Path, id: u16) -> io::Result<()> {
        let mut archive = Archive::open(movie_root.with_file_name("etc.afs"))?;
        let bytes = decompress(&archive.read(47 + usize::from(id))?)?;
        let image = texture::tim2(&bytes)?;
        if image.width == 0 || image.height == 0 {
            return Err(invalid());
        }
        self.mask = (0..480 * 272)
            .map(|i| {
                let row = (i / 480) * image.height / 272;
                let col = (i % 480) * image.width / 480;
                image.pixels[4 * (row * image.width + col)]
            })
            .collect();
        Ok(())
    }
    pub(super) fn owns_frame(&self) -> bool {
        // Holds can outlive the final animation tick. Covered black pixels
        // cannot be recovered from a difference against a black background.
        self.left != 0 || self.to != 0 || self.level() != 0 || !self.previous.is_empty()
    }
    fn level(&self) -> u8 {
        if self.total == 0 {
            return self.to;
        }
        let progress = ((self.total - self.left) * 128 / self.total) as u8;
        if self.to == 0 {
            128 - progress
        } else {
            progress
        }
    }
    pub(super) fn tick(&mut self, vm: &mut crate::scene::Machine) -> bool {
        if self.left == 0 {
            return false;
        }
        // 69B8C / 69DA8 sample once per visible row, 69558 / 697C8
        // once per four rows of the full 448-line source. Repaints reuse them.
        let lines = match self.mode & 127 {
            23 | 24 => Some((272, 240)),
            33 | 34 => Some((448 / 4, 320)),
            _ => None,
        };
        if let Some((count, range)) = lines {
            self.scanlines.resize(count, 0);
            for offset in &mut self.scanlines {
                *offset = vm.next_random() as usize % range;
            }
        }
        self.left -= 1;
        if matches!(self.mode & 127, 43 | 44) {
            // 6C564..6C65C uses the shared script RNG even for rows
            // outside the PSP's visible rectangle. Keep the full sequence.
            self.rewind.clear();
            let base = usize::from(self.level()) * 448 / 128;
            for band in 0..8 {
                let y = base + band * 56 + vm.next_random() as usize % 30;
                for line in y..y + 20 {
                    let shift = vm.next_random() % 32 - 16;
                    self.rewind.push((line % 448, shift));
                }
            }
        }
        true
    }
    pub(super) fn finish(&mut self) {
        self.left = 0;
    }
    // 131C0 and 4E57C expand nibbles, then 71630 doubles each
    // unsigned channel below 128 and clamps the rest.
    pub(super) fn rgb444(color: u16) -> [u8; 3] {
        [8, 4, 0].map(|s| (((color >> s) & 15) * 32).min(255) as u8)
    }
    pub(super) fn start(&mut self, mode: u8, duration: usize, color: u16) {
        if color & 0xf000 == 0 {
            self.color = color;
            self.rgb = Self::rgb444(color);
        }
        let mode = if mode == 127 { self.mode & 127 } else { mode };
        self.mode = mode;
        self.scanlines.clear();
        self.rewind.clear();
        let capture = matches!(mode & 127, 10..=18 | 32..=43);
        if capture {
            self.previous.clone_from(&self.last);
        } else {
            self.previous.clear();
        }
        self.to = if mode & 128 != 0 { 128 } else { 0 };
        self.total = duration.max(1);
        // Task 37 (686AC) holds the captured screen immediately.
        self.left = if mode & 128 != 0 && capture {
            0
        } else {
            self.total
        };
    }
    pub(super) fn restore(&mut self, color: u16, mode: u16) {
        *self = Self::default();
        self.start(mode as u8, 1, color);
        self.left = 0;
    }
    fn fill(&self, pixels: &mut [u8], weight: u32) {
        Self::solid(pixels, self.rgb, weight);
    }
    // System screens use 67140 with an opacity increment, not a frame count.
    pub(super) fn system_step(pixels: &mut [u8], value: u8, mode: u8, incoming: bool) -> u8 {
        let next = value.saturating_add(10).min(128);
        let weight = if incoming { 128 - next } else { next };
        if matches!(mode, 2 | 3 | 5 | 6) {
            let rgb = if mode >= 5 { [255; 3] } else { [0; 3] };
            Self::solid(pixels, rgb, u32::from(weight));
        }
        next
    }
    pub(super) fn solid(pixels: &mut [u8], rgb: [u8; 3], weight: u32) {
        let alpha = (2 * weight).min(255);
        if alpha == 0 {
            return;
        }
        for dst in pixels.as_chunks_mut::<4>().0 {
            for (value, color) in dst.iter_mut().zip(rgb) {
                *value =
                    ((u32::from(*value) * (255 - alpha) + u32::from(color) * alpha) / 255) as u8;
            }
        }
    }

    fn glow(&self, pixels: &mut [u8], kind: u8, level: u32) {
        // 750C -> 7250 saturates all four modulation components
        // (128 + nonnegative gain). 712B0 / 71508 select a full
        // source copy, leaving only the surrounding solid passes.
        match kind {
            25 | 29 if level > 96 => self.fill(pixels, (4 * level - 128) & 255),
            27 | 28 => {
                let weight = level * level / 128;
                if kind == 27 {
                    self.fill(pixels, weight);
                }
                self.fill(pixels, weight);
            }
            _ => {}
        }
    }

    fn draw_lines(&self, pixels: &mut [u8], level: u32) {
        let fill = (2 * level).saturating_sub(128);
        let mix = (2 * level).min(128);
        for (y, row) in pixels
            .as_chunks_mut::<{ 480 * 4 }>()
            .0
            .iter_mut()
            .enumerate()
        {
            let shift = self.scanlines.get(y).copied().unwrap_or(0);
            let src = *row;
            for (x, dst) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (u, span) = if self.mode & 127 == 23 {
                    (x, 640)
                } else {
                    (x + shift, 480)
                };
                let pos = (u * span / (480 + shift)).min(479);
                for i in 0..3 {
                    let shade =
                        |a: u8| (u32::from(a) * (128 - fill) + u32::from(self.rgb[i]) * fill) >> 7;
                    dst[i] =
                        ((shade(dst[i]) * (128 - mix) + shade(src[pos * 4 + i]) * mix) >> 7) as u8;
                }
            }
        }
    }
    // The two jagged wipes use opposite alpha gradients and different
    // starting coordinates. A 320-pixel ramp travels ten pixels per step.
    fn jag_alpha(&self, x: usize, y: usize, level: u32) -> u32 {
        let jitter = self.scanlines.get(y / 4).copied().unwrap_or(0) as i32;
        let distance = if self.mode & 127 == 33 {
            10 * level as i32 - jitter - x as i32
        } else {
            x as i32 + 320 + jitter - 10 * (128 - level) as i32
        };
        (distance.clamp(0, 320) * 128 / 320) as u32
    }

    // 6C4CC first displaces individual rows, then wraps the frame on
    // a 448-line period. The software target only stores 272 visible rows.
    fn draw_rewind(&self, pixels: &mut [u8], level: u32, captured: bool) {
        if !captured {
            self.fill(pixels, level);
        }
        if level == 0 {
            return;
        }
        if self.rewind.is_empty() {
            if captured && self.previous.len() == pixels.len() {
                pixels.copy_from_slice(&self.previous);
            }
            return;
        }
        let pitch = 480 * 4;
        let weight = (level * 128 / 10).min(128);
        for &(line, shift) in &self.rewind {
            if line >= 272 {
                continue;
            }
            let start = line * pitch;
            let row = &mut pixels[start..start + pitch];
            let mut source = [0u8; 480 * 4];
            if captured && self.previous.len() >= start + pitch {
                source.copy_from_slice(&self.previous[start..start + pitch]);
            } else {
                source.copy_from_slice(row);
            }
            for (x, dst) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let sx = x as i32 - shift;
                if !(0..480).contains(&sx) {
                    continue;
                }
                let offset = sx as usize * 4;
                for (v, &sample) in dst[..3].iter_mut().zip(&source[offset..]) {
                    *v = ((u32::from(*v) * (128 - weight) + u32::from(sample) * weight) >> 7) as u8;
                }
            }
        }
        if level >= 32 {
            let phase = (128 - ((level - 32) * 128 / 96)) << 7;
            let roll = (super::motion::wave(phase as i32, false) * 448 * 15 / 65536) as usize % 448;
            let offset = if self.to == 0 && !captured {
                roll
            } else {
                (448 - roll) % 448
            };
            if offset != 0 {
                let source = pixels.to_vec();
                for (y, row) in pixels
                    .as_chunks_mut::<{ 480 * 4 }>()
                    .0
                    .iter_mut()
                    .enumerate()
                {
                    let at = ((y + offset) % 448).min(271) * pitch;
                    row.copy_from_slice(&source[at..at + pitch]);
                }
            }
        }
        if captured && self.previous.len() == pixels.len() {
            super::display::draw_capture(24, 128 - level as usize, &self.previous, pixels);
        }
    }

    pub(super) fn apply(&mut self, pixels: &mut [u8], frame: u32, remember: bool) {
        let level = u32::from(self.level());
        let kind = self.mode & 127;
        let masked =
            self.to == 0 && (35..=38).contains(&kind) && self.mask.len() == pixels.len() / 4;

        // 6C170..6C230 and 670D0..67110 only advance the task clock.
        // The out path switches to a solid fill on completion. Captured
        // screen holds (task 37) remain visible until the reveal starts.
        let timer_only = matches!(kind, 30 | 45) && self.left != 0
            || matches!(kind, 32 | 39..=42) && self.to == 0;
        if self.to != 0 && self.previous.len() == pixels.len() {
            pixels.copy_from_slice(&self.previous);
        } else if !timer_only && (10..=18).contains(&kind) && self.previous.len() == pixels.len() {
            super::display::draw_capture(
                24 + kind - 10,
                128 - level as usize,
                &self.previous,
                pixels,
            );
        } else if level == 128 && self.to != 0 && self.left == 0 {
            self.fill(pixels, 128);
        } else if matches!(kind, 43 | 44) {
            self.draw_rewind(pixels, level, kind == 43);
        } else if kind == 31 && self.left != 0 {
            // 6C3B0/6C410 use the inverse of ordinary fade opacity.
            // 6C238 discards its sine results before the buffer copy.
            self.fill(pixels, 128 - level);
        } else if matches!(kind, 0 | 8 | 9 | 26) {
            // The post-process hooks 6DC8C and 6DC94 are empty here.
            self.fill(pixels, level);
        } else if matches!(kind, 19..=22) && level != 0 {
            self.shade(pixels, kind, level);
        } else if matches!(kind, 25 | 27..=29) {
            self.glow(pixels, kind, level);
        } else if matches!(kind, 23 | 24) && level != 0 {
            self.draw_lines(pixels, level);
        } else if !timer_only && level != 0 {
            let iris = matches!(kind, 1 | 2).then(|| Iris::new(level, kind == 2, frame));
            let spread = if matches!(kind, 6 | 7) {
                (super::motion::wave((level as i32) << 7, false) * 48 / 65536) as usize
            } else {
                0
            };
            let (mx, my) = (240 * level as usize / 128, 136 * level as usize / 128);
            for (i, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let old = self
                    .previous
                    .as_chunks::<4>()
                    .0
                    .get(i)
                    .map_or(&self.rgb[..], |v| &v[..3]);
                let (x, y) = (i % 480, i / 480);
                let alpha = if let Some(iris) = &iris {
                    iris.alpha(x, y)
                } else if kind == 3 {
                    u32::from(x < mx || x >= 480 - mx || y < my || y >= 272 - my) * 128
                } else if matches!(kind, 4 | 5) {
                    let from_right = (kind == 4) == (self.to != 0);
                    u32::from(super::display::blind(x, level as usize, from_right)) * 128
                } else if matches!(kind, 6 | 7) {
                    u32::from(lozenge(x, y, spread, (kind == 6) == (self.to == 0))) * 128
                } else if matches!(kind, 33 | 34) {
                    self.jag_alpha(x, y, level)
                } else if masked {
                    // 686D8 builds a 256-entry alpha table. Its reverse
                    // path subtracts from 256, not the maximum byte.
                    let sample = i32::from(self.mask[i]);
                    let threshold = if kind & 1 == 0 { 256 - sample } else { sample };
                    let edge = 2 * level as i32 - threshold / 2;
                    if kind >= 37 {
                        u32::from(edge >= 0) * 128
                    } else {
                        edge.clamp(0, 128) as u32
                    }
                } else {
                    level
                };
                for (v, &c) in pixel[..3].iter_mut().zip(old) {
                    *v = ((u32::from(*v) * (128 - alpha) + u32::from(c) * alpha) >> 7) as u8;
                }
            }
        }
        if remember {
            if self.left == 0 && self.to == 0 {
                self.previous.clear();
            }
            self.last.clear();
            self.last.extend_from_slice(pixels);
        }
    }
}
