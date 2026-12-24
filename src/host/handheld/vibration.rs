use super::motion::wave;

/// Controller state at PSP context + 0x4c604. The device endpoint in
/// this build (3AC8) returns immediately, so the result stays internal.
#[derive(Default)]
pub(super) struct Vibration {
    params: [u8; 5],
    phase: [u32; 2],
    age: u32,
    output: i32,
}

impl Vibration {
    pub(super) fn start(&mut self, params: [u8; 5]) {
        *self = Self {
            params,
            ..Default::default()
        };
    }
    pub(super) fn active(&self) -> bool {
        self.params[0] != 0
    }
    pub(super) fn tick(&mut self) {
        if !self.active() {
            return;
        }
        let [mode, strength, rate_a, rate_b, duration] = self.params;
        let amplitude = i32::from(strength) * 20;
        self.output = 64
            + match mode & 15 {
                1 | 2 => {
                    amplitude * (wave(((self.phase[1] & 65535) >> 2) as i32, mode & 15 == 2) / 256)
                        / 256
                }
                _ => amplitude,
            };
        // 337DC tests the previous accumulator before either multiply-add.
        let stop = if duration == 0 {
            let expired = self.age >= 0x259;
            self.age = self.age.wrapping_add(1);
            expired
        } else {
            self.phase[1] >> 16 >= u32::from(duration)
        };
        if stop {
            self.params[0] = 0;
            self.output = 0;
        }
        for (phase, rate) in self.phase.iter_mut().zip([rate_a, rate_b]) {
            *phase = phase.wrapping_add(0x666 * u32::from(rate));
        }
    }
}
