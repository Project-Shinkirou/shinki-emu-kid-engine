/// Interpreter for the 129-slot, little-endian scene dialect. This module
/// consumes expanded members only. It has no dependency on a disc layout.
use crate::{Result, bip::Scene, invalid, word};
use std::io::{Error, ErrorKind};

pub(crate) fn choice_rows<'a>(code: &'a [u8], cmd: &[u8]) -> Result<&'a [[u8; 12]]> {
    let start = word(cmd.get(4..8).ok_or_else(invalid)?);
    let end = start
        .checked_add(usize::from(cmd[1]) * 12)
        .ok_or_else(invalid)?;
    Ok(code
        .get(start..end)
        .ok_or_else(invalid)?
        .as_chunks::<12>()
        .0)
}

fn unsupported(code: u8) -> Error {
    Error::new(
        ErrorKind::Unsupported,
        format!("scene operation {code:02x}"),
    )
}
fn half(d: &[u8]) -> u16 {
    u16::from_le_bytes([d[0], d[1]])
}
fn width(op: u8) -> Result<usize> {
    Ok(match op {
        0x52 => {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "BIP 52 has a zero-width native descriptor",
            ));
        }
        0x81..=255 => return Err(unsupported(op)),
        0x02 | 0x56 | 0x66 | 0x79 | 0x7b => 16,
        0x03
        | 0x04
        | 0x09
        | 0x14
        | 0x15
        | 0x18
        | 0x19
        | 0x20
        | 0x21
        | 0x25
        | 0x2b
        | 0x2c
        | 0x33
        | 0x49
        | 0x4b
        | 0x4d
        | 0x58..=0x5a
        | 0x5d
        | 0x5e
        | 0x65
        | 0x69
        | 0x6c
        | 0x6e
        | 0x78
        | 0x7a
        | 0x7f
        | 0x80 => 8,
        0x1f | 0x2d | 0x51 | 0x54 | 0x61..=0x63 | 0x72 | 0x73 | 0x76 | 0x7d => 12,
        0x6b => 40,
        _ => 4,
    })
}
#[derive(Debug, PartialEq, Eq)]
pub struct Choice<'a> {
    pub encoded: &'a [u8],
    pub outcome: ChoiceOutcome,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChoiceOutcome {
    pub index: i16,
    pub target: Option<usize>,
    pub marker: u16,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Action<'a> {
    Continue,
    End {
        mode: u8,
    },
    Text {
        speaker: Option<u16>,
        flags: u32,
        reference: u32,
        encoded: &'a [u8],
    },
    Select {
        check: Option<u16>,
        dest: u16,
        entries: Vec<Choice<'a>>,
    },
    Write {
        offset: usize,
        value: i16,
        width: usize,
    },
    EventMode(u8),
    ReadComplete(u16),
    Calendar {
        month: u16,
        day: u16,
    },
    Progress {
        operation: u8,
        index: u16,
    },
    Load {
        member: usize,
        call: bool,
    },
    Command {
        op: u8,
        bytes: &'a [u8],
    },
}
#[derive(Default, Clone)]
pub struct Registers {
    words: std::collections::BTreeMap<u16, i16>,
}
impl Registers {
    pub fn read(&self, operand: u16) -> i16 {
        match operand >> 14 {
            1 | 2 => self.words.get(&operand).copied().unwrap_or_default(),
            _ => operand as i16,
        }
    }
    pub fn write(&mut self, operand: u16, v: i16) -> Result<()> {
        match operand >> 14 {
            1 => {
                self.words.insert(operand, v);
            }
            2 => {
                self.words.insert(operand, v & 1);
            }
            _ => return Err(invalid()),
        }
        Ok(())
    }
}
pub struct Machine {
    pub registers: Registers,
    pub pc: usize,
    pub member: usize,
    pub(crate) returns: Vec<(usize, usize)>,
    pub random_seed: u64,
}
impl Default for Machine {
    fn default() -> Self {
        Self {
            registers: Registers::default(),
            pc: 0,
            member: 0,
            returns: Vec::new(),
            // Per-thread rand state, E17 BB838/BB848 and N7 BAD20/BAD30.
            random_seed: 1,
        }
    }
}
// BOOT 0xBBB5C: same arithmetic for scenario and graphical draws.
pub(crate) fn random_step(seed: &mut u64) -> i32 {
    *seed = seed.wrapping_mul(0x5851f42d4c957f2d).wrapping_add(1);
    ((*seed >> 32) & 0x7fff_ffff) as i32
}
impl Machine {
    pub(crate) fn next_random(&mut self) -> i32 {
        random_step(&mut self.random_seed)
    }

    fn predicate(&self, d: &[u8], code: &[u8]) -> Result<usize> {
        let mut pos = 8;
        let mut combine = 7;
        let mut acc = 0;
        loop {
            let pair = d.get(pos..pos + 8).ok_or_else(invalid)?;
            let a = self.registers.read(half(pair));
            let b = self.registers.read(half(&pair[2..]));
            let term = match pair[4] {
                0 => (a == b) as u8,
                1 => (a != b) as u8,
                2 => (a <= b) as u8,
                3 => (a >= b) as u8,
                4 => (a < b) as u8,
                5 => (a > b) as u8,
                6 => (a & b) as u8,
                7 => (a | b) as u8,
                k => return Err(unsupported(k)),
            };
            match combine {
                6 => acc &= term,
                7 => acc |= term,
                k => return Err(unsupported(k)),
            }
            pos += 8;
            combine = pair[5];
            if combine == 0 {
                break;
            }
        }
        let fallthrough = self.pc + pos;
        let target = word(&d[4..]);
        match d[1] {
            0 => Ok(if acc == 1 { target } else { fallthrough }),
            8 if acc == 1 => Ok(fallthrough),
            8 | 9 => {
                // Modes 8 and 9 walk eight-byte switch records. Do not
                // search outside the command region on a malformed table.
                let mut records = code
                    .get(target..)
                    .ok_or_else(invalid)?
                    .as_chunks::<8>()
                    .0
                    .iter();
                let first = records.next().ok_or_else(invalid)?;
                let key = if d[1] == 8 {
                    u16::from(first[1])
                } else {
                    half(&d[pos - 8..])
                };
                let row = if d[1] == 9 && u16::from(first[1]) == key {
                    first
                } else {
                    records
                        .find(|r| u16::from(r[1]) == key && (d[1] == 8 || r[0] == 3))
                        .ok_or_else(invalid)?
                };
                Ok(word(&row[4..]))
            }
            _ => Ok(if acc == 0 { target } else { fallthrough }),
        }
    }
    pub fn choose(&mut self, scene: &Scene<'_>, dest: u16, outcome: ChoiceOutcome) -> Result<()> {
        if let Some(target) = outcome.target
            && (!target.is_multiple_of(4) || target >= scene.commands().len())
        {
            return Err(invalid());
        }
        self.registers.write(dest, outcome.index)?;
        if let Some(target) = outcome.target {
            self.pc = target;
        }
        Ok(())
    }
    pub fn step<'a>(&mut self, scene: &Scene<'a>) -> Result<Action<'a>> {
        let code = scene.commands();
        let d = code.get(self.pc..).ok_or_else(invalid)?;
        let op = *d.first().ok_or_else(invalid)?;
        let n = width(op)?;
        let cmd = d.get(..n).ok_or_else(invalid)?;
        let mut next = self.pc + n;
        let mut call = false;
        let mut pop = false;
        let mut switch = None;
        let event = match op {
            0 => Action::Continue,
            0x0e => {
                let dest = half(&cmd[2..]);
                if matches!(dest >> 14, 1 | 2) {
                    self.registers.write(dest, 0)?;
                }
                Action::Continue
            }
            1 => Action::End { mode: cmd[1] },
            2 => {
                next = self.predicate(d, code)?;
                Action::Continue
            }
            3 | 4 => {
                next = word(&cmd[4..]);
                call = op == 4;
                Action::Continue
            }
            // CD58 takes the same system exit as end mode 2 without
            // consuming a frame or advancing the command pointer.
            8 if self.returns.is_empty() && self.registers.read(0x6003) != 0 => {
                return Ok(Action::End { mode: 2 });
            }
            5 | 8 => {
                let &(member, pc) = self.returns.last().ok_or_else(invalid)?;
                pop = true;
                next = pc;
                switch = Some(member);
                if op == 5 {
                    // CA50 uses the current base. Validate before committing.
                    if !pc.is_multiple_of(4) || pc >= code.len() {
                        return Err(invalid());
                    }
                    Action::Continue
                } else {
                    // CCEC requests a fresh load even on a same-member call.
                    Action::Load {
                        member,
                        call: false,
                    }
                }
            }
            6 | 7 | 0x77 => {
                let member = half(&cmd[2..]) as usize;
                call = op == 7;
                switch = Some(member);
                next = 0;
                Action::Load { member, call }
            }
            9 => {
                let target = half(&cmd[2..]);
                let source = half(&cmd[4..]);
                let a = self.registers.read(target);
                let b = self.registers.read(source);
                if matches!(cmd[1], 11 | 12) {
                    let offset = usize::from(a as u16);
                    let width = if cmd[1] == 11 { 1 } else { 2 };
                    scene
                        .bytes()
                        .get(offset..offset + width)
                        .ok_or_else(invalid)?;
                    self.pc = next;
                    return Ok(Action::Write {
                        offset,
                        value: b,
                        width,
                    });
                }
                if matches!(cmd[1], 10 | 13) {
                    self.pc = next;
                    return Ok(Action::Continue);
                }
                if matches!(cmd[1], 26 | 27) {
                    self.pc = next;
                    return Ok(if cmd[1] == 26 {
                        Action::ReadComplete(target)
                    } else {
                        Action::Calendar {
                            month: target,
                            day: source,
                        }
                    });
                }
                if cmd[1] == 28 {
                    self.pc = next;
                    return Ok(Action::EventMode(a as u8));
                }
                // E17 CEE8 / N7 CEF4 skip gallery writes for other asset
                // classes. Match the bank writer in live progress as well.
                if cmd[1] == 22 && target >> 12 != 2 {
                    self.pc = next;
                    return Ok(Action::Continue);
                }
                if matches!(cmd[1], 22..=25) {
                    self.pc = next;
                    return Ok(Action::Progress {
                        operation: cmd[1],
                        index: target,
                    });
                } else if cmd[1] == 16 {
                    next = word(&cmd[4..]);
                } else if cmd[1] == 17 {
                    let index = usize::try_from(a).map_err(|_| invalid())?;
                    let off = source as usize + 4 * index;
                    next = word(code.get(off..off + 4).ok_or_else(invalid)?);
                } else {
                    let val = match cmd[1] {
                        0 => b,
                        14 => source as i16,
                        1 | 15 => a.wrapping_add(b),
                        2 => a.wrapping_sub(b),
                        3 => a.wrapping_mul(b),
                        4 if b != 0 => a.wrapping_div(b),
                        5 if b != 0 => a.wrapping_rem(b),
                        6 => a & b,
                        7 => a | b,
                        8 => i16::from(
                            *scene
                                .bytes()
                                .get(usize::from(b as u16))
                                .ok_or_else(invalid)?,
                        ),
                        9 => {
                            let off = usize::from(b as u16);
                            half(scene.bytes().get(off..off + 2).ok_or_else(invalid)?) as i16
                        }
                        18 if b != 0 => {
                            let value = self.next_random();
                            (value % i32::from(b)) as i16
                        }
                        19 => (i32::from(a) + i32::from(b)).min(255) as i16,
                        20 => (i32::from(a) - i32::from(b)).max(0) as i16,
                        21 => a.wrapping_add(i16::from(b != 0)),
                        29 => 1,
                        4 | 5 | 18 => return Err(invalid()),
                        k => return Err(unsupported(k)),
                    };
                    self.registers.write(target, val)?;
                }
                Action::Continue
            }
            0x25 | 0x62 | 0x72 | 0x73 => {
                let rows = choice_rows(code, cmd)?;
                let count = rows.len();
                let dest = half(&cmd[2..]);
                self.registers.write(dest, -1)?;
                let mut order: Vec<_> = (0..count).collect();
                // F230 uses the whole table as the swap range each time.
                if op == 0x72 {
                    for i in 0..count {
                        let other = self.next_random() as usize % count;
                        order.swap(i, other);
                    }
                }
                let mut entries = Vec::with_capacity(count);
                for index in order {
                    let row = &rows[index];
                    if self.registers.read(half(&row[8..])) == 0 {
                        continue;
                    }
                    let target = word(&row[4..]);
                    entries.push(Choice {
                        encoded: scene.string(word(row))?,
                        outcome: ChoiceOutcome {
                            index: index as i16,
                            target: (target != u32::MAX as usize).then_some(target),
                            marker: half(&row[10..]),
                        },
                    });
                }
                if entries.is_empty() {
                    self.registers.write(dest, count as i16)?;
                }
                Action::Select {
                    check: (op == 0x73).then(|| half(&cmd[10..])),
                    dest,
                    entries,
                }
            }
            // E898 only advances by the fixed instruction length.
            0x65 => Action::Continue,
            // DB24 takes a text offset and a byte of flags but has
            // no read marker or voice reference in its eight-byte record.
            0x19 => Action::Text {
                speaker: None,
                flags: u32::from(cmd[1]),
                reference: u32::MAX,
                encoded: scene.string(word(&cmd[4..]))?,
            },
            0x1f | 0x61 => Action::Text {
                speaker: (op == 0x61).then(|| half(&cmd[2..])),
                flags: (word(cmd) >> 8) as u32,
                reference: word(&cmd[8..]) as u32,
                encoded: scene.string(word(&cmd[4..])).map_err(|_| {
                    Error::new(
                        ErrorKind::InvalidData,
                        format!(
                            "BIP dialogue member={} pc={} offset={} member_length={}",
                            self.member,
                            self.pc,
                            word(&cmd[4..]),
                            scene.bytes().len()
                        ),
                    )
                })?,
            },
            _ => Action::Command { op, bytes: cmd },
        };
        if switch.is_none() && (!next.is_multiple_of(4) || next > code.len()) {
            return Err(invalid());
        }
        if call {
            if self.returns.len() >= 1024 {
                return Err(invalid());
            }
            self.returns.push((self.member, self.pc + n));
        }
        if pop {
            self.returns.pop();
        }
        if let Some(id) = switch {
            self.member = id
        }
        self.pc = next;
        Ok(event)
    }
}
