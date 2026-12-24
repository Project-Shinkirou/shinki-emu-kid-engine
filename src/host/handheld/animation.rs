use crate::scene::Machine;

#[derive(Clone, Default)]
pub(super) struct Animation {
    mode: u8,
    left: u16,
    frame: u8,
    eye_phase: u8,
    eye_timer: u32,
    eye_plane: u8,
}
impl Animation {
    pub(super) fn start(&mut self, mode: u8) {
        // 1D214 resets only the graph animation, not automatic blinking.
        self.mode = mode;
        self.left = 0;
        self.frame = 0;
    }
    pub(super) fn plane(&self) -> Option<usize> {
        usize::from(self.eye_plane).checked_sub(1)
    }
    pub(super) fn tick(&mut self, vm: &mut Machine, shared: &mut Option<u8>, locked: bool) {
        match self.mode {
            0 => self.frame = 0,
            1 if self.left == 0 => {
                self.left = 60;
                self.frame = (self.frame + 1) % 3;
            }
            1 => self.left -= 1,
            3 if self.left == 0 => {
                self.left = 5 + (vm.next_random() % 10) as u16;
                self.frame = (vm.next_random() % 3) as u8;
                // E17 1DEC8 / N7 1DA84 join the same first-writer path
                // as countdown ticks, including the frame that rolls.
                shared.get_or_insert(self.frame);
            }
            3 => {
                self.left -= 1;
                shared.get_or_insert(self.frame);
            }
            // Voice envelope mode needs the native amplitude sampler.
            2 => self.frame = shared.unwrap_or_default(),
            _ => {}
        }
        if !locked {
            self.advance_plane(vm);
        }
    }

    pub(super) fn set_plane_mode(&mut self, phase: u8) {
        self.eye_phase = phase;
        self.eye_timer = 0;
        self.eye_plane = 0;
    }

    // Draw-time dispatch CF1C4 / CE674. The counters are unsigned
    // and modes 3..5 deliberately count down through zero.
    fn advance_plane(&mut self, vm: &mut Machine) {
        const SEQUENCE: [u8; 9] = [0, 1, 2, 3, 4, 3, 2, 1, 0];
        let t = self.eye_timer;
        match self.eye_phase {
            phase @ (0 | 1) => {
                let limit = if phase == 0 { 54 } else { 27 };
                if t < limit {
                    self.eye_plane = SEQUENCE[(t / 3 % 9) as usize];
                    self.eye_timer += 1;
                } else {
                    self.set_plane_mode(2);
                    self.eye_timer = 120 + 60 * (vm.next_random() as u32 % 4);
                }
            }
            2 if t == 0 => self.eye_phase = (vm.next_random() & 1) as u8,
            2 => self.eye_timer -= 1,
            phase @ 3..=5 => {
                self.eye_plane = match phase {
                    3 => 1 + ((t / 30) & 1) as u8,
                    4 => 1 + ((t / 5) & 1) as u8,
                    _ => 4,
                };
                self.eye_timer = t.wrapping_sub(1);
            }
            _ => {}
        }
    }
}
