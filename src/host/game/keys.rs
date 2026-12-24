//! SC3 polls both 16-bit banks once per guest frame. Hardware key-up
//! changes the sampled level without dispatching another VM turn.
use super::{Command, companion};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub(in crate::host) fn scan(key: &str) -> Option<u16> {
    if let Some(digit) = key.strip_prefix("Digit")
        && let [n @ b'0'..=b'9'] = digit.as_bytes()
    {
        return Some(if *n == b'0' {
            11
        } else {
            u16::from(n - b'0') + 1
        });
    }
    Some(match key {
        "ShiftLeft" => 0x2a,
        "ShiftRight" => 0x36,
        "Backspace" => 0x0e,
        "ArrowLeft" => 0xcb,
        "ArrowRight" => 0xcd,
        "ArrowUp" => 0xc8,
        "ArrowDown" => 0xd0,
        "Numpad4" => 0x4b,
        "Numpad6" => 0x4d,
        "Numpad8" => 0x48,
        "Numpad2" => 0x50,
        "AltLeft" => 0x38,
        "AltRight" => 0xb8,
        "Enter" => 0x1c,
        "NumpadEnter" => 0x9c,
        "Space" => 0x39,
        "Escape" => 1,
        "ControlLeft" => 0x1d,
        "ControlRight" => 0x9d,
        "NumpadAdd" => 0x4e,
        "PageUp" => 0xc9,
        "PageDown" => 0xd1,
        "Insert" => 0xd2,
        "Delete" => 0xd3,
        "Numpad0" => 0x52,
        "KeyZ" => 0x2c,
        "KeyX" => 0x2d,
        "KeyC" => 0x2e,
        "KeyM" => 0x32,
        "F2" => 0x3c,
        "F3" => 0x3d,
        "ContextMenu" => 0xdd,
        _ => return None,
    })
}

type Mapping = BTreeMap<u16, u32>;
fn mapping(d: &[u8], _: usize) -> Option<Mapping> {
    let marker = b"WGLloadSurfaceAlpha : File load error  '\0\0\0\0";
    let at = d.windows(marker.len()).position(|b| b == marker)? + marker.len();
    let mut keys = Mapping::new();
    for (bit, row) in d.get(at..at + 512)?.as_chunks::<16>().0.iter().enumerate() {
        for pair in row.as_chunks::<2>().0 {
            let code = u16::from_le_bytes(*pair);
            if code == 0 {
                break;
            }
            if code > 0x1ff {
                return None;
            }
            *keys.entry(code).or_default() |= 1 << bit;
        }
    }
    if !keys.contains_key(&0x1c) || !keys.contains_key(&0x101) {
        return None;
    }
    Some(keys)
}

#[derive(Default)]
pub(in crate::host) struct Pad {
    mapping: Mapping,
    down: BTreeSet<u16>,
    level: u32,
    prior: u32,
    repeating: u32,
    initial: u8,
    interval: u8,
    physical: bool,
    text_held: bool,
    text_guard: u8,
    input_guard: u8,
    pending: BTreeMap<u16, Command>,
    taps: u32,
}

impl Pad {
    pub fn load(source: &Path, extended: bool) -> Self {
        let mut mapping = companion::find(source, mapping).unwrap_or_else(|| {
            // Data-only installations retain keyboard and mouse controls.
            let mut keys = Mapping::new();
            for (bit, codes) in [
                &[0xcb, 0x4b, 0x110][..],
                &[0xcd, 0x4d, 0x111],
                &[0xc8, 0x48, 0x112],
                &[0xd0, 0x50, 0x113],
                &[0x1c, 0x101, 0x114, 0x2c],
                &[0x39, 0x102, 0x115, 0x2d, 0x52],
                &[0x1d, 0x9d, 0x117, 0x4e],
                &[0x101],
                &[0x101, 0x1c, 0x114],
                &[0x2d, 0x115, 0x39, 0x52],
                &[0x116, 0x3c],
                &[0x3d, 0x117],
                &[0x118, 0xc9],
                &[0x119, 0xd1],
                &[0x11a, 0xd2],
                &[0x11b, 0xd3],
                &[0x104, 0xc9, 0xd1],
                &[0x104],
                &[0xdd, 0x102, 0x32, 0x39],
                if extended {
                    &[0xd0, 0x50, 0x123]
                } else {
                    &[0xd0, 0x50, 0x123, 1]
                },
                &[0x1c, 0x9c, 0x39, 0x124, 0x126],
                &[1, 0x52, 0x125],
                &[0x1c, 0x9c, 0x39, 0x12c, 0x2c],
                &[1, 0x12c],
                &[0x39, 0x124, 0x2c],
                &[0x2d, 0x125],
                &[0x2e, 0x126],
            ]
            .iter()
            .enumerate()
            {
                for code in *codes {
                    *keys.entry(*code).or_default() |= 1 << bit;
                }
            }
            keys
        });
        // Both Enter keys reach VK_RETURN in the native keyboard poll.
        // Keep distinct physical IDs for releases, but publish the same bits.
        let enter = mapping.get(&0x1c).copied().unwrap_or(0x110);
        mapping.insert(0x9c, enter);
        Self {
            mapping,
            ..Self::default()
        }
    }

    // 188B1 / 1F7E1 clear the fast-text latch on a fresh append window.
    pub(super) fn begin_text(&mut self) {
        self.text_guard = 0;
        self.text_held = false;
    }
    pub(super) fn fast_text(&self) -> bool {
        self.text_held
    }
    /// N 9EBE / D 1041E clear the latch immediately and ignore level
    /// bit 8 on the next five input polls. Edges remain available to UI.
    pub(super) fn consumed_wait(&mut self) {
        self.text_guard = 5;
        self.text_held = false;
    }

    pub(super) fn shift_down(&self) -> bool {
        self.down.contains(&0x2a) || self.down.contains(&0x36)
    }
    pub(super) fn alt_down(&self) -> bool {
        self.down.contains(&0x38) || self.down.contains(&0xb8)
    }
    pub fn edge(&self) -> u32 {
        (self.level | self.taps) & !self.prior
    }
    // N 1FCA1 / 20377 and D 24D71 / 2543D. Startup and
    // deactivation set the same counter. It only runs on guest polls.
    pub(in crate::host) fn guard_input(&mut self) {
        self.input_guard = 12;
        self.pending.clear();
        self.taps = 0;
    }
    pub(in crate::host) fn guarded(&self) -> bool {
        self.input_guard != 0
    }
    pub(in crate::host) fn pending_edge(&self) -> bool {
        !self.guarded() && !self.pending.is_empty()
    }
    pub(super) fn take_edge(&mut self) -> Option<Command> {
        if !self.pending_edge() {
            return None;
        }
        // VM consumers always see the entire chord. Only the host overlay
        // needs a single action, with review and menu edges before confirm.
        let command = self.pending.values().copied().min_by_key(|cmd| match cmd {
            Command::Page(_) => 0,
            Command::Cancel | Command::Space => 1,
            Command::Hide => 2,
            Command::Click(..) => 3,
            Command::Advance => 4,
            Command::Move(0) => 6,
            _ => 5,
        });
        self.physical = true;
        command
    }
    pub(super) fn finish_poll(&mut self, masks: &mut [i32; 3]) {
        // 57BF / C1C3 run after repeat and skip publication. Clearing
        // the previous level lets a still-held button form a new edge.
        if self.guarded() {
            self.input_guard -= 1;
            masks[0] = 0;
            masks[1] = 0;
            self.prior = 0;
        }
    }
    pub fn reset(&mut self) {
        *self = Self {
            mapping: std::mem::take(&mut self.mapping),
            // Focus loss releases physical keys without advancing guest time.
            text_guard: self.text_guard,
            ..Self::default()
        };
        self.guard_input();
    }

    // 1F600 / 244D0 collect the whole keyboard before either bank
    // is inspected. A key-up never dispatches a separate script turn.
    pub fn update(&mut self, code: u16, pressed: bool, x: i32, y: i32) {
        if !pressed {
            if code == 0 {
                self.down.retain(|k| *k < 0x100);
                self.pending.retain(|k, _| *k < 0x100);
            } else {
                self.down.remove(&code);
                if self.guarded() {
                    self.pending.remove(&code);
                }
            }
            self.level = self
                .down
                .iter()
                .filter_map(|k| self.mapping.get(k))
                .fold(0, |a, b| a | b);
            // Short host taps remain observable for one poll. A pointer
            // cancellation or release during the guard discards them.
            self.taps = self
                .pending
                .keys()
                .filter_map(|k| self.mapping.get(k))
                .fold(0, |a, b| a | b);
            return;
        }
        if !self.down.insert(code) {
            return;
        }
        if matches!(code, 0x38 | 0xb8)
            || (matches!(code, 2..=11 | 14 | 0x2a | 0x36) && !self.mapping.contains_key(&code))
        {
            return;
        }
        let bits = self.mapping.get(&code).copied().unwrap_or_default();
        self.level |= bits;
        if bits != 0 && bits & !self.prior == 0 {
            return;
        }
        self.taps |= bits;
        let cmd = match code {
            0x101 => Command::Click(x, y),
            0x102 | 1 | 0x2d | 0x52 | 0x32 | 0xdd => Command::Cancel,
            0x104 | 0xc9 => Command::Page(-1),
            0xd1 => Command::Page(1),
            0xcb | 0x4b => Command::Horizontal(-1),
            0xcd | 0x4d => Command::Horizontal(1),
            0xc8 | 0x48 => Command::Move(-1),
            0xd0 | 0x50 => Command::Move(1),
            0x1c | 0x9c | 0x2c => Command::Advance,
            0x39 => Command::Space,
            0xd2 => Command::Icon(1),
            0xd3 => Command::Icon(-1),
            0x3c => Command::Hide,
            _ => Command::Move(0),
        };
        self.pending.insert(code, cmd);
    }

    // N 55A0 / D BFC0. A new edge replaces the repeat candidates.
    // Four initial ticks, then four quiet ticks before every repeat.
    pub fn sample(&mut self, pulse: i32) -> [i32; 3] {
        let pulse = if std::mem::take(&mut self.physical) {
            0
        } else {
            pulse as u32
        };
        let level = self.level | self.taps | pulse;
        let edge = self.edge() | pulse;
        self.taps = 0;
        if !self.guarded() {
            self.pending.clear();
        }
        // 571D / C11C: a held confirm accelerates glyphs, not input waits.
        self.text_held = self.text_guard == 0 && level & 0x100 != 0;
        self.text_guard = self.text_guard.saturating_sub(1);
        self.prior = self.level;
        self.repeating &= level;
        let repeat = if edge != 0 {
            self.repeating = edge;
            self.initial = 4;
            self.interval = 4;
            edge
        } else if self.repeating == 0 {
            0
        } else if self.initial > 0 {
            self.initial -= 1;
            0
        } else if self.interval > 0 {
            self.interval -= 1;
            0
        } else {
            self.interval = 4;
            self.repeating
        };
        [level as i32, edge as i32, repeat as i32]
    }
}

#[test]
#[ignore = "requires isolated Never7 data"]
fn manual_input() {
    let root = std::path::PathBuf::from(std::env::var_os("KID_SAMPLE").unwrap());
    let game = super::Game::load(&root).unwrap().unwrap();
    let mut pad = game.pad;
    assert!(scan("NotAKey").is_none());
    for (key, mask) in [
        ("ArrowUp", 4),
        ("ArrowDown", 8),
        ("Enter", 0x110),
        ("Space", 0x40020),
        ("ControlLeft", 64),
        ("ControlRight", 64),
        ("F2", 0x400),
        ("F3", 0x800),
        ("PageUp", 0x11000),
        ("PageDown", 0x12000),
        ("Insert", 0x4000),
        ("Delete", 0x8000),
        ("primary", 0x110),
        ("secondary", 0x40020),
        ("middle", 0x10000),
    ] {
        let code = match key {
            "primary" => 0x101,
            "secondary" => 0x102,
            "middle" => 0x104,
            _ => scan(key).unwrap(),
        };
        pad.update(code, true, 150, 280);
        let first = pad.sample(0);
        eprintln!("key={key} level={:x} edge={:x}", first[0], first[1]);
        assert_eq!(first[1] & mask, mask, "{key}");
        let held = pad.sample(0);
        assert_eq!(held[0] & mask, mask);
        assert_eq!(held[1] & mask, 0);
        pad.update(code, false, 150, 280);
        assert_eq!(pad.sample(0), [0; 3]);
    }
    pad.update(0x1c, true, 0, 0);
    pad.reset();
    assert!(!pad.pending_edge());
    assert_eq!(pad.sample(0), [0; 3]);
}
