use super::State;
use crate::Result;
use std::sync::LazyLock;

/// One turn is 65536 units. Native lookup rounds the phase to the nearest
/// of 4096 steps, but truncates (not rounds) the magnitude in the quadrant.
pub(crate) fn trig(phase: i32, cosine: bool) -> i32 {
    static QUARTER: LazyLock<[i32; 1025]> = LazyLock::new(|| {
        std::array::from_fn(|i| (65536.0 * (i as f64 * std::f64::consts::PI / 2048.0).sin()) as i32)
    });
    let phase = phase.wrapping_add(if cosine { 16384 } else { 0 });
    let i = ((phase.wrapping_add(8) >> 4) & 4095) as usize;
    match i >> 10 {
        0 => QUARTER[i],
        1 => QUARTER[2048 - i],
        2 => -QUARTER[i - 2048],
        _ => -QUARTER[4096 - i],
    }
}

impl State {
    /// Local fields are indexed as guest dwords. Positions and velocities
    /// are 16.16. Each axis can be enabled independently.
    pub(super) fn motion(&mut self, mode: i32, axes: i32) -> Result<()> {
        if !(0..=6).contains(&mode) {
            return Ok(());
        }
        for axis in 0..2 {
            if axes & (1 << axis) == 0 {
                continue;
            }
            let pos = self.register(self.task, 32 + axis)?;
            let center = self.register(self.task, 85 + axis)?;
            let dest = if mode == 0 {
                let force = self.register(self.task, 93 + axis)?;
                let velocity = self
                    .register(self.task, 91 + axis)?
                    .wrapping_add(if pos < center {
                        force
                    } else {
                        force.wrapping_neg()
                    });
                self.local(91 + axis, velocity)?;
                pos.wrapping_add(velocity)
            } else {
                let cos = matches!(mode, 3 | 4) || (axis == 1 && matches!(mode, 5 | 6));
                let phase = self.register(self.task, 87 + axis)?;
                let radius = self.register(self.task, 89 + axis)?;
                let delta = trig(phase, cos).wrapping_mul(radius);
                let base = if mode & 1 != 0 { center } else { pos };
                if cos {
                    base.wrapping_sub(delta)
                } else {
                    base.wrapping_add(delta)
                }
            };
            self.local(32 + axis, dest)?;
        }
        Ok(())
    }
}
