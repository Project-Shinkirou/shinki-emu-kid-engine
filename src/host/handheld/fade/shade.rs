//! PSP 6ACB4..6BB88. The texture at 04110000 is distinct from the draw buffer.
use super::Fade;

use super::super::sampling::{H, W, sample, stretch};

impl Fade {
    pub(super) fn shade(&mut self, pixels: &mut [u8], kind: u8, level: u32) {
        self.fill(pixels, level);
        let remaining = 128 - level as usize;
        self.auxiliary.resize(pixels.len(), 0);
        let aux = &mut self.auxiliary;
        match kind {
            19 => {
                let w = W * remaining / 128;
                let h = H * remaining / 128;
                aux.copy_from_slice(pixels);
                stretch(
                    aux,
                    pixels,
                    [(W - w) / 2, (H - h) / 2, w, h],
                    [0, 0, W * 16, H * 16],
                );
            }
            20 => {
                // 6AF88 doubles one third of the fixed-point width times
                // the pass index, then divides by the fade intensity.
                for pass in 1..=3 {
                    let width = (2 * (W * 16 / 3) * pass / level as usize).min(W * 16);
                    stretch(pixels, aux, [0, 0, W, H], [0, 0, width, H * 16]);
                    stretch(aux, pixels, [0, 0, width / 16, 448], [0, 0, W * 16, H * 16]);
                }
            }
            21 => {
                // 6B20C sets a single Z angle (512/65536 turn) and
                // submits the same centered rectangle three times.
                let (sin, cos) = (512.0_f32 * std::f32::consts::TAU / 65536.0).sin_cos();
                let alpha = (level * 2).min(255);
                for _ in 0..3 {
                    aux.copy_from_slice(pixels);
                    for (i, dst) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let x = (i % W) as f32 + 0.5 - 320.0;
                        let y = (i / W) as f32 + 0.5 - 224.0;
                        let u = cos * x + sin * y + 320.0;
                        let v = cos * y - sin * x + 224.0;
                        if !(0.0..640.0).contains(&u) || !(0.0..448.0).contains(&v) {
                            continue;
                        }
                        let color = sample(aux, u, v);
                        for (value, sample) in dst[..3].iter_mut().zip(color) {
                            *value = ((u32::from(*value) * (255 - alpha)
                                + u32::from(sample) * alpha)
                                / 255) as u8;
                        }
                    }
                }
            }
            22 => {
                // 6B99C schedules half-step passes. The triangle routine
                // 77BF0 returns immediately in this build, so only the
                // downsample into the auxiliary texture survives.
                let mut amount = remaining as f32 * 3.0 / 128.0;
                while amount > 0.0 {
                    let scale = (1.0 - amount).max(0.25);
                    let w = (W as f32 * scale) as usize;
                    let h = (H as f32 * scale) as usize;
                    stretch(pixels, aux, [0, 0, W, H], [0, 0, w * 16, h * 16]);
                    amount -= 0.5;
                }
            }
            _ => unreachable!(),
        }
    }
}
