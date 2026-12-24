//! PSP focus rectangle, shared by menu and thumbnail tasks.
use super::{motion::wave, screens::PageSlide};

type Rect = [i32; 4];

#[derive(Default, Clone)]
pub(super) struct Focus {
    edges: [PageSlide; 4],
    target: Option<Rect>,
    recent: [Rect; 16],
    next: usize,
    count: usize,
}

impl Focus {
    pub(super) fn draw(&mut self, pixels: &mut [u8], target: Rect, color: [u8; 3], frame: u32) {
        // 62268 advances toward the previous target before accepting
        // this frame's rectangle. 62418 initializes without interpolation.
        let rect = if let Some(previous) = self.target {
            std::array::from_fn(|i| self.edges[i].toward(previous[i]))
        } else {
            self.edges = target.map(PageSlide::at);
            target
        };
        self.target = Some(target);
        self.recent[self.next] = rect;
        // 621C8 starts with the newly written record at half opacity.
        for age in 0..self.count {
            let r = self.recent[(self.next + 16 - age) % 16];
            border(pixels, r, color, 128 - 8 * age as u8);
        }
        self.next = (self.next + 1) % 16;
        self.count = (self.count + 1).min(16);
        border(pixels, rect, color, 255);
        // 61E08 uses the absolute sine of the shared display counter.
        let pulse = (wave(((frame & 127) << 9) as i32, false) / 512)
            .unsigned_abs()
            .min(128);
        if pulse != 0 {
            glow(pixels, rect, color, pulse);
        }
    }
}

fn fill(pixels: &mut [u8], [x, y, w, h]: Rect, color: [u8; 3], alpha: u8) {
    let a = u16::from(alpha);
    for row in y.max(0)..(y + h).min(272) {
        for col in x.max(0)..(x + w).min(480) {
            let at = (row * 480 + col) as usize * 4;
            for (dst, src) in pixels[at..at + 3].iter_mut().zip(color) {
                *dst = ((u16::from(*dst) * (255 - a) + u16::from(src) * a + 127) / 255) as u8;
            }
        }
    }
}

// 61C28 draws four independent strips, leaving out the corners.
fn border(pixels: &mut [u8], [x, y, w, h]: Rect, color: [u8; 3], alpha: u8) {
    for rect in [
        [x, y - 2, w, 2],
        [x, y + h, w, 2],
        [x - 2, y, 2, h],
        [x + w, y, 2, h],
    ] {
        fill(pixels, rect, color, alpha);
    }
}

// 61F44..62160 use four gradient strips and four triangle-strip
// corners with only the inner vertex opaque.
fn glow(pixels: &mut [u8], [x, y, w, h]: Rect, color: [u8; 3], pulse: u32) {
    let alpha = |v: i32| (pulse * v as u32 / 10).min(255) as u8;
    for d in 0..10 {
        let a = alpha(19 - 2 * d);
        for rect in [
            [x, y - 1 - d, w, 1],
            [x, y + h + d, w, 1],
            [x - 1 - d, y, 1, h],
            [x + w + d, y, 1, h],
        ] {
            fill(pixels, rect, color, a);
        }
        for e in 0..9 - d {
            let a = alpha(18 - 2 * (d + e));
            for col in [x - 1 - d, x + w + d] {
                for row in [y - 1 - e, y + h + e] {
                    fill(pixels, [col, row, 1, 1], color, a);
                }
            }
        }
    }
}
