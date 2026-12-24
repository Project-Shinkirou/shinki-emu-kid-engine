use crate::{Result, invalid, sc3::Script};
mod motion;
#[cfg(windows)]
pub(crate) use motion::trig;
use std::io::{Error, ErrorKind};
fn missing(op: u16) -> Error {
    Error::new(ErrorKind::Unsupported, format!("unsupported {op:04x}"))
}
struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (v, r) = self.0.split_at_checked(n).ok_or_else(invalid)?;
        self.0 = r;
        Ok(v)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn short(&mut self) -> Result<usize> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()) as usize)
    }
    fn string(&mut self) -> Result<&'a [u8]> {
        let n = self.0.iter().position(|v| *v == 0).ok_or_else(invalid)?;
        Ok(&self.take(n + 1)?[..n])
    }
    fn tokens(&mut self) -> Result<Vec<Token>> {
        let mut v = Vec::new();
        while v.len() < 256 {
            let tag = self.byte()?;
            if tag == 0 {
                return Ok(v);
            }
            if tag < 128 {
                v.push(Token::Op(tag, self.byte()?));
                continue;
            }
            let hi = (tag as i8).wrapping_shl(3) as i32 >> 3;
            let x = match tag >> 5 {
                4 => hi,
                5 => hi << 8 | self.byte()? as i32,
                6 => hi << 16 | self.short()? as i32,
                _ => i32::from_le_bytes(self.take(4)?.try_into().unwrap()),
            };
            self.byte()?;
            v.push(Token::Num(x))
        }
        Err(invalid())
    }
    #[cfg(windows)]
    fn literal(&mut self) -> Option<i32> {
        match self.tokens().ok()?.as_slice() {
            [Token::Num(n)] => Some(*n),
            _ => None,
        }
    }
    fn value(&mut self, state: &State) -> Result<i32> {
        eval(&self.tokens()?, state)
    }
}
#[derive(Debug, Copy, Clone)]
enum Token {
    Num(i32),
    Op(u8, u8),
}
pub(crate) fn binary(op: u8, a: i32, b: i32) -> Result<i32> {
    Ok(match op {
        1 => a.wrapping_mul(b),
        2 if b != 0 => a.wrapping_div(b),
        3 => a.wrapping_add(b),
        4 => a.wrapping_sub(b),
        5 if b != 0 => a.wrapping_rem(b),
        6 => a.wrapping_shl(b as u32),
        7 => a.wrapping_shr(b as u32),
        8 => a & b,
        9 => a ^ b,
        10 => a | b,
        12 => (a == b) as i32,
        13 => (a != b) as i32,
        14 => (a <= b) as i32,
        15 => (a >= b) as i32,
        16 => (a < b) as i32,
        17 => (a > b) as i32,
        2 | 5 => i32::MAX,
        _ => return Err(missing(op.into())),
    })
}
/// Detached loads skip startup. Accept an unambiguous, literal 0113
/// system-sheet declaration with a matching cell size; never evaluate code.
#[cfg(windows)]
pub(crate) fn declared_sheet<'a>(
    script: &Script<'a>,
    slot: i32,
    cell: [u16; 2],
) -> Option<&'a [u8]> {
    let code = script.code();
    let mut names = code.windows(2).enumerate().filter_map(|(offset, op)| {
        if !matches!(op, [1 | 0x81, 0x13]) {
            return None;
        }
        let mut r = Reader(&code[offset + 2..]);
        if r.literal()? != slot || r.literal()? != 3 {
            return None;
        }
        r.take(4).ok()?;
        let name = script.resource(r.short().ok()?)?;
        if r.literal()? != 1 {
            return None;
        }
        let layout = script.block(r.short().ok()?)?;
        let mut grid = Reader(layout);
        ([grid.short().ok()?, grid.short().ok()?] == cell.map(usize::from)).then_some(name)
    });
    let first = names.next()?;
    names
        .all(|n| n.eq_ignore_ascii_case(first))
        .then_some(first)
}

#[cfg(windows)]
#[derive(Default)]
pub(crate) struct SheetCycle {
    pub frames: Vec<(usize, u32)>,
    pub drives_pair: bool,
}

// Both cursor tasks first wait until their local flags become nonzero.
// Only count a motion call guarded by that task's own wait loop.
#[cfg(windows)]
fn cursor_driver(script: &Script<'_>, mut r: Reader<'_>) -> Option<bool> {
    let start = script.code().len().checked_sub(r.0.len())?;
    let duration = match r.take(2).ok()? {
        [0, 5] => r.literal()?,
        [0x80, 5] => r.short().ok()? as i32,
        _ => return None,
    };
    if duration != 1 || !matches!(r.take(3).ok()?, [0 | 0x80, 10, 1]) {
        return None;
    }
    let condition = r.tokens().ok()?;
    if !matches!(
        condition.as_slice(),
        [
            Token::Op(45, _),
            Token::Num(0),
            Token::Op(12, _),
            Token::Num(0)
        ]
    ) || script.label(r.short().ok()?)? != start
    {
        return None;
    }
    Some(matches!(r.take(2).ok()?, [0x10 | 0x90, 0x21]) && r.literal()? == 1)
}

/// Recover only a literal, closed frame cycle attached to a published
/// task handle. Computed frames remain the responsibility of the live VM.
#[cfg(windows)]
pub(crate) fn declared_cycle(script: &Script<'_>, handle: i32, sheet: u16) -> Option<SheetCycle> {
    let code = script.code();
    let mut labels = code.windows(3).enumerate().filter_map(|(at, bytes)| {
        if bytes != [0, 0x1a, 0xfe] {
            return None;
        }
        let mut r = Reader(&code[at + 3..]);
        let assignment = r.tokens().ok()?;
        let [
            Token::Op(40, _),
            Token::Num(id),
            Token::Op(20, _),
            Token::Op(45, _),
            Token::Num(7),
        ] = assignment.as_slice()
        else {
            return None;
        };
        if *id != handle || !matches!(r.take(2).ok()?, [1 | 0x81, 0]) {
            return None;
        }
        let label = r.short().ok()?;
        Some((label, cursor_driver(script, r).unwrap_or(false)))
    });
    let (label, drives_pair) = labels.next()?;
    if !labels.all(|entry| entry == (label, drives_pair)) {
        return None;
    }
    let mut r = Reader(script.code_from(label)?);
    let mut frames = Vec::new();
    loop {
        let (key, delay) = match r.take(2).ok()? {
            [1, 1] => (r.literal()? as u32, u32::try_from(r.literal()?).ok()?),
            [0x81, 1] => (
                u32::from_le_bytes(r.take(4).ok()?.try_into().ok()?),
                r.short().ok()? as u32,
            ),
            [0 | 0x80, 7] if r.short().ok()? == label && !frames.is_empty() => {
                return Some(SheetCycle {
                    frames,
                    drives_pair,
                });
            }
            _ => return None,
        };
        if key >> 16 != u32::from(sheet) || frames.len() >= 256 {
            return None;
        }
        frames.push(((key & 65535) as usize, delay));
    }
}

fn eval(v: &[Token], state: &State) -> Result<i32> {
    if let [Token::Op(token @ 0x2f..=0x32, _)] = v {
        return Ok(match *token {
            0x2f => state.input_masks[1],
            0x30 => state.input_masks[0],
            0x31 => (state.pointer.1 << 16) | (state.pointer.0 & 65535),
            _ => 0,
        });
    }
    if let [Token::Num(n)] = v {
        return Ok(*n);
    }
    let (i, op, _) = v
        .iter()
        .enumerate()
        .filter_map(|(i, t)| match t {
            Token::Op(0x2f..=0x32, _) => None,
            Token::Op(o, p) => Some((i, *o, *p)),
            _ => None,
        })
        .min_by_key(|&(i, _, p)| (p, std::cmp::Reverse(i)))
        .ok_or_else(invalid)?;
    // Pick the outermost operator before taking the task handle/key pair.
    // Otherwise "task[r] + x" incorrectly reads task[r + x].
    if i == 0 && op == 0x2e {
        let (id, key) = state.indirect(&v[1..])?;
        return state.register(id, key);
    }
    if i == 0 {
        let b = eval(&v[1..], state)?;
        return match op {
            11 => Ok(!b),
            0x28 => state.get(b),
            0x29 => Ok(state
                .flags
                .contains(&u16::try_from(b).map_err(|_| invalid())?) as i32),
            0x33 => state.random_below(b),
            45 => state.register(state.task, b),
            _ => Err(missing(op.into())),
        };
    }
    binary(op, eval(&v[..i], state)?, eval(&v[i + 1..], state)?)
}
#[derive(Debug, Default, Clone)]
struct Cursor {
    pc: usize,
    wait: i32,
    counted_loop: Option<(usize, i32)>,
    awaiting_input: bool,
}
// 1C430 / 227B0 take the head of the free list; 1C5A0 / 22920
// return a record at the head. Script handles are one-based pool indices.
// The creation serial is private to host queues and never a guest pointer.
#[derive(Debug, Default, Clone)]
struct TaskPool {
    free: Vec<i32>,
    live: std::collections::BTreeMap<i32, u64>,
    serial: u64,
}
impl TaskPool {
    const CAPACITY: usize = 1024;
    fn root() -> Self {
        Self {
            serial: 1,
            live: [(1, 1)].into(),
            free: Vec::new(),
        }
    }
    fn allocate(&mut self) -> Result<i32> {
        if self.live.len() >= Self::CAPACITY {
            return Err(invalid());
        }
        let serial = self.serial.checked_add(1).ok_or_else(invalid)?;
        let id = self.free.pop().unwrap_or(self.live.len() as i32 + 1);
        self.serial = serial;
        self.live.insert(id, serial);
        Ok(id)
    }
    fn release(&mut self, id: i32) -> bool {
        if self.live.remove(&id).is_none() {
            return false;
        }
        self.free.push(id);
        true
    }
}

/// SC3 keeps a script slot beside each return address. Store both
/// coordinates so a callee with another label directory cannot rebase it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ReturnFrame {
    pub script: usize,
    pub slot: i32,
    pub pc: usize,
    pub code_base: usize,
}
impl ReturnFrame {
    #[cfg(windows)]
    pub(crate) fn at_label(
        script: usize,
        slot: i32,
        data: &Script<'_>,
        label: usize,
    ) -> Result<Self> {
        Ok(Self {
            script,
            slot,
            pc: data.label(label).ok_or_else(invalid)?,
            code_base: data.code_base(),
        })
    }

    fn file_offset(self) -> i32 {
        self.code_base.wrapping_add(self.pc) as i32
    }
}

#[derive(Debug, Default, Clone)]
pub struct State {
    pub pc: usize,
    pub milliseconds: u32,
    pub repaired_coordinates: u32,
    timer_origin: u32,
    pub awaiting_input: bool,
    animation: Option<Cursor>,
    interrupted: Option<Cursor>,
    pub pointer: (i32, i32),
    task: i32,
    pool: TaskPool,
    registers: std::collections::BTreeMap<(i32, i32), i32>,
    pub input_masks: [i32; 3],
    flags: std::collections::BTreeSet<u16>,
    seed: std::cell::Cell<u32>,
    script: usize,
    pub(crate) script_slot: i32,
    // The saved auxiliary name is independent of slot 3's loaded bytes.
    pub(crate) auxiliary: Option<usize>,
    extended_surfaces: Option<bool>,
    pub(crate) pending_talk: Option<usize>,
    pub(crate) saved_text: Option<(usize, usize)>,
    code_base: usize,
    stack: Vec<ReturnFrame>,
    counted_loop: Option<(usize, i32)>,
    memory: std::collections::BTreeMap<u16, i32>,
}
impl State {
    const CALL_DEPTH: usize = 8;
    /// Local registers, return stack and wait counters switch with the task.
    /// Script variables, flags, input and random state stay session-wide.
    pub fn replace_task(&mut self, mut task: Self) -> Self {
        std::mem::swap(
            &mut self.repaired_coordinates,
            &mut task.repaired_coordinates,
        );
        std::mem::swap(&mut self.pool, &mut task.pool);
        std::mem::swap(&mut self.registers, &mut task.registers);
        std::mem::swap(&mut self.memory, &mut task.memory);
        std::mem::swap(&mut self.flags, &mut task.flags);
        std::mem::swap(&mut self.seed, &mut task.seed);
        std::mem::swap(&mut self.auxiliary, &mut task.auxiliary);
        std::mem::swap(&mut self.milliseconds, &mut task.milliseconds);
        std::mem::swap(&mut self.timer_origin, &mut task.timer_origin);
        std::mem::swap(&mut self.pointer, &mut task.pointer);
        std::mem::swap(&mut self.input_masks, &mut task.input_masks);
        std::mem::replace(self, task)
    }
    pub fn entry(script: usize) -> Self {
        Self {
            seed: std::cell::Cell::new(1),
            task: 1,
            pool: TaskPool::root(),
            script,
            ..Self::default()
        }
    }
    // The executable selects the operand layout. Standalone script tools
    // may have no renderer metadata, so only those retain shape detection.
    pub(crate) fn renderer_entry(script: usize, extended: bool) -> Self {
        let mut state = Self::entry(script);
        state.extended_surfaces = Some(extended);
        state.set_flag(100, extended);
        state
    }
    /// Guest task handles are session-local integers, never process addresses.
    pub fn child(&mut self, script: usize) -> Result<Self> {
        let id = self.pool.allocate()?;
        self.registers.insert((self.task, 7), id);
        self.registers.insert((id, 7), self.task);
        Ok(Self {
            task: id,
            extended_surfaces: self.extended_surfaces,
            script,
            ..Self::default()
        })
    }
    // 1C443 clears 66h dwords, 227C3 clears 67h.
    fn task_field(&self, key: i32) -> bool {
        (0..102 + i32::from(self.extended_surfaces == Some(true))).contains(&key)
    }
    fn register(&self, id: i32, key: i32) -> Result<i32> {
        if !self.pool.live.contains_key(&id) || !self.task_field(key) {
            return Err(invalid());
        }
        Ok(*self.registers.get(&(id, key)).unwrap_or(&0))
    }
    fn indirect(&self, args: &[Token]) -> Result<(i32, i32)> {
        let end = args
            .iter()
            .position(|v| matches!(v, Token::Num(_)))
            .ok_or_else(invalid)?
            + 1;
        let handle = eval(&args[..end], self)?;
        let key = eval(&args[end..], self)?;
        self.register(handle, key)?;
        Ok((handle, key))
    }
    /// Copy the drawing cursor to a persistent layer task (SC3 1020).
    pub(crate) fn publish_layer(&mut self, target: i32, flags: i32) -> Result<()> {
        if !self.pool.live.contains_key(&target) {
            return Ok(());
        }
        self.registers.insert((target, 0), flags);
        if flags != 0 {
            for (dst, src) in [(35, 35), (32, 32), (91, 32), (33, 33)] {
                let value = self.register(self.task, src)?;
                self.registers.insert((target, dst), value);
            }
        }
        Ok(())
    }
    pub(crate) fn layer_position(
        &mut self,
        target: i32,
        axis: i32,
        fallback: i32,
        update: impl FnOnce(i32) -> i32,
    ) -> i32 {
        if !self.pool.live.contains_key(&target) {
            return update(fallback);
        }
        let value = self
            .registers
            .entry((target, 32 + axis))
            .or_insert(fallback);
        *value = update(*value);
        *value
    }
    pub fn local(&mut self, key: i32, value: i32) -> Result<()> {
        self.set_task_fields(self.task, &[(key, value)])
    }
    pub(crate) fn set_task_fields(&mut self, task: i32, fields: &[(i32, i32)]) -> Result<()> {
        if !self.pool.live.contains_key(&task)
            || fields.iter().any(|(key, _)| !self.task_field(*key))
        {
            return Err(invalid());
        }
        for &(key, value) in fields {
            self.registers.insert((task, key), value);
        }
        Ok(())
    }
    fn countdown(&mut self, initial: i32) -> Result<bool> {
        let old = self.register(self.task, 6)?;
        let current = if old > 0 { old - 1 } else { initial };
        self.local(6, current)?;
        Ok(current > 0)
    }
    fn switch_cursor(&mut self, new: Cursor) -> Cursor {
        Cursor {
            pc: std::mem::replace(&mut self.pc, new.pc),
            wait: self
                .registers
                .insert((self.task, 6), new.wait)
                .unwrap_or_default(),
            counted_loop: std::mem::replace(&mut self.counted_loop, new.counted_loop),
            awaiting_input: std::mem::replace(&mut self.awaiting_input, new.awaiting_input),
        }
    }
    pub(crate) fn has_animation(&self) -> bool {
        self.interrupted.is_some()
            || (self.animation.is_some()
                && self.task_value(self.task, 0).unwrap_or_default() & 0x10000000 != 0)
    }
    pub(crate) fn in_animation(&self) -> bool {
        self.interrupted.is_some()
    }
    /// A drawing task shares its registers with a second program counter.
    /// It runs once after the main stream yields, retaining a separate loop.
    pub fn run_animation(&mut self) -> bool {
        if let Some(main) = self.interrupted.take() {
            let mut animation = self.switch_cursor(main);
            self.registers.insert((self.task, 29), animation.wait);
            animation.wait = 0;
            self.animation = Some(animation);
            return false;
        }
        if self.task_value(self.task, 0).unwrap_or(0) & 0x10000000 == 0 {
            return false;
        }
        // 1C4DC / 2285C: the independent countdown is the same
        // local word 29 used by direct and indirect assignments.
        if let Some(delay) = self.registers.get_mut(&(self.task, 29))
            && *delay != 0
        {
            *delay = delay.wrapping_sub(1);
            return false;
        }
        if let Some(anim) = self.animation.take() {
            self.interrupted = Some(self.switch_cursor(anim));
            return true;
        }
        false
    }
    pub fn release(&mut self, id: i32) {
        if self.pool.release(id) {
            // The map is ordered by (task, field). Remove only this task's
            // occupied range, without rescanning every other task's fields.
            while let Some((&key, _)) = self.registers.range((id, i32::MIN)..=(id, i32::MAX)).next()
            {
                self.registers.remove(&key);
            }
        }
    }
    pub(crate) fn task_serial(&self, id: i32) -> Option<u64> {
        self.pool.live.get(&id).copied()
    }
    pub fn task_id(&self) -> i32 {
        self.task
    }
    pub fn task_value(&self, id: i32, key: i32) -> Option<i32> {
        self.registers.get(&(id, key)).copied()
    }
    pub(crate) fn flag(&self, index: u16) -> bool {
        self.flags.contains(&index)
    }
    pub fn set_flag(&mut self, index: u16, on: bool) {
        if on {
            self.flags.insert(index);
        } else {
            self.flags.remove(&index);
        }
    }
    /// A title restart drops the scheduler but leaves the variable and
    /// bit banks in place until the startup program initializes them.
    pub fn inherit_banks(&mut self, previous: &mut Self) {
        self.memory = std::mem::take(&mut previous.memory);
        self.flags = std::mem::take(&mut previous.flags);
        self.inherit_random(previous);
        self.repaired_coordinates = previous.repaired_coordinates;
    }
    // F150 / 158D0 serve both EffectOff(8) and scene initialization.
    // Filter and flash are reset separately by the latter.
    pub(crate) fn clear_visual_flags(&mut self, extended: bool) {
        for bit in [40, 41, 43, 44, 47, 48, 49, 50, 52, 53, 54, 55] {
            self.set_flag(bit, false);
        }
        if extended {
            for bit in [42, 45, 46] {
                self.set_flag(bit, false);
            }
        }
    }
    pub(crate) fn reset_effects(&mut self, extended: bool) -> Result<()> {
        self.clear_visual_flags(extended);
        for key in 105..=107 {
            self.set(key, 0)?;
        }
        Ok(())
    }
    pub fn reset_scene(&mut self, extended: bool) -> Result<()> {
        self.reset_effects(extended)?;
        for key in 250..325 {
            self.set(key, 0)?;
        }
        for key in [
            2, 13, 52, 53, 54, 55, 56, 57, 58, 59, 62, 63, 64, 65, 66, 76, 77, 78, 86, 87, 89, 90,
            91, 92, 139, 140, 143,
        ] {
            self.set(key, 0)?;
        }
        self.set(14, if extended { 255 } else { 1 })?;
        self.set(15, if extended { 255 } else { 2 })?;
        self.set(315, 1)?;
        self.set(49, self.task)?;
        for bit in [6, 7, 51, 56] {
            self.set_flag(bit, false);
        }
        Ok(())
    }
    pub(crate) fn inherit_random(&self, previous: &Self) {
        self.seed.set(previous.seed.get());
    }
    pub fn reseed(&self, value: u32) {
        self.seed.set(value)
    }
    pub(crate) fn random_below(&self, n: i32) -> Result<i32> {
        // 22D5 / 2205 use an unsigned comparison. Negative guest
        // words still consume both draws and the low product word.
        let n = n as u32;
        if n <= 1 {
            return Ok(0);
        }
        let sample = || {
            let seed = self.seed.get().wrapping_mul(214013).wrapping_add(2531011);
            self.seed.set(seed);
            (seed >> 16) & 32767
        };
        loop {
            let draw = (sample() << 1) + (sample() | 1);
            let value = draw.wrapping_mul(n) >> 16;
            if value < n {
                return Ok(value as i32);
            }
        }
    }
    /// Replace only the story stream. Keep task identity, registers,
    /// animation stream and session-wide banks owned by the live scheduler.
    pub(crate) fn resume_story(
        &mut self,
        caller: Option<ReturnFrame>,
        active: ReturnFrame,
        page: (usize, usize),
    ) {
        if let Some(main) = self.interrupted.take() {
            self.animation = Some(self.switch_cursor(main));
        }
        self.stack.clear();
        self.stack.extend(caller);
        self.restore_frame(active);
        self.registers.remove(&(self.task, 6));
        self.awaiting_input = false;
        self.pending_talk = None;
        self.saved_text = Some(page);
        self.publish_stack(true);
    }
    fn frame_at(&self, pc: usize) -> ReturnFrame {
        ReturnFrame {
            script: self.script,
            slot: self.script_slot,
            code_base: self.code_base,
            pc,
        }
    }
    fn restore_frame(&mut self, frame: ReturnFrame) {
        self.script = frame.script;
        self.script_slot = frame.slot;
        self.code_base = frame.code_base;
        self.pc = frame.pc;
        self.counted_loop = None;
    }
    pub(crate) fn set_event_pc(&mut self, pc: usize) {
        self.pc = pc;
        if self.interrupted.is_none() && self.pool.live.contains_key(&self.task) {
            self.registers
                .insert((self.task, 8), self.frame_at(pc).file_offset());
        }
    }
    pub(crate) fn publish_stack(&mut self, dialogue: bool) {
        if self.pool.live.contains_key(&self.task) {
            let active = self.frame_at(self.pc);
            if !dialogue && self.interrupted.is_none() {
                self.registers.insert((self.task, 8), active.file_offset());
            }
            Self::write_stack(
                &mut self.registers,
                self.task,
                active,
                &self.stack,
                dialogue,
            );
        }
    }
    #[cfg(windows)]
    pub(crate) fn publish_parked_stack(&mut self, task: &Self) {
        Self::write_stack(
            &mut self.registers,
            task.task,
            task.frame_at(task.pc),
            &task.stack,
            task.saved_text.is_some(),
        );
    }
    // N BC2C / D 1214C: dialogue occupies the top frame. Expose offsets
    // from the expanded file start instead of guest process pointers.
    fn write_stack(
        registers: &mut std::collections::BTreeMap<(i32, i32), i32>,
        task: i32,
        active: ReturnFrame,
        stack: &[ReturnFrame],
        dialogue: bool,
    ) {
        registers.insert((task, 5), active.slot);
        registers.insert((task, 11), (stack.len() + usize::from(dialogue)) as i32);
        let frames = stack.iter().copied().chain(dialogue.then_some(active));
        for (index, frame) in frames.take(Self::CALL_DEPTH).enumerate() {
            registers.insert((task, 12 + index as i32), frame.file_offset());
            registers.insert((task, 20 + index as i32), frame.slot);
        }
    }
    pub(crate) fn caller(&self) -> Option<ReturnFrame> {
        self.stack.last().copied()
    }
    pub fn script(&self) -> usize {
        self.script
    }
    pub fn transfer(&mut self, script: usize, call: bool) {
        self.enter_at(script, 0, call);
    }
    pub fn enter_at(&mut self, script: usize, pc: usize, call: bool) {
        let base = if self.script == script {
            self.code_base
        } else {
            0
        };
        self.enter_slot(
            ReturnFrame {
                script,
                pc,
                slot: self.script_slot,
                code_base: base,
            },
            call,
        );
    }
    pub(crate) fn enter_slot(&mut self, target: ReturnFrame, call: bool) -> bool {
        if call {
            if self.stack.len() >= Self::CALL_DEPTH {
                return false;
            }
            self.stack.push(self.frame_at(self.pc));
        }
        self.restore_frame(target);
        self.publish_stack(false);
        true
    }
    pub fn get(&self, index: i32) -> Result<i32> {
        Ok(*self
            .memory
            .get(&u16::try_from(index).map_err(|_| invalid())?)
            .unwrap_or(&0))
    }
    pub fn set(&mut self, index: i32, value: i32) -> Result<()> {
        self.memory
            .insert(index.try_into().map_err(|_| invalid())?, value);
        Ok(())
    }
    fn assign(&mut self, t: &[Token]) -> Result<()> {
        let [Token::Op(bank @ (40 | 41 | 45 | 46), _), rest @ ..] = t else {
            return Err(invalid());
        };
        let i = rest
            .iter()
            .position(|t| matches!(t, Token::Op(20..=33, _)))
            .ok_or_else(invalid)?;
        let (owner, addr) = if *bank == 46 {
            self.indirect(&rest[..i])?
        } else {
            (self.task, eval(&rest[..i], self)?)
        };
        let old = if *bank == 41 {
            self.flags
                .contains(&u16::try_from(addr).map_err(|_| invalid())?) as i32
        } else if *bank >= 45 {
            self.register(owner, addr)?
        } else {
            self.get(addr)?
        };
        let Token::Op(op, _) = rest[i] else {
            unreachable!()
        };
        // Some paired scripts encode a positive X/Y literal without its
        // integer tag. Restrict recovery to the unambiguous 16.16 shape.
        // Never reinterpret a known opcode or a different store target.
        let rhs = match (*bank, addr, op, &rest[i + 1..]) {
            (
                45,
                32 | 33,
                20,
                [
                    Token::Op(byte @ 0x34..=0x7f, prec),
                    Token::Op(6, shift),
                    Token::Num(16),
                ],
            ) if prec > shift => {
                self.repaired_coordinates = self.repaired_coordinates.saturating_add(1);
                Some(i32::from(*byte) << 16)
            }
            (_, _, 20..=30, expr) => Some(eval(expr, self)?),
            (_, _, 32 | 33, []) => None,
            _ => return Err(invalid()),
        };
        let result = match op {
            32 => old.wrapping_add(1),
            33 => old.wrapping_sub(1),
            20 => rhs.ok_or_else(invalid)?,
            21..=30 => binary(
                [1, 2, 3, 4, 5, 6, 7, 8, 10, 9][(op - 21) as usize],
                old,
                rhs.ok_or_else(invalid)?,
            )?,
            _ => return Err(invalid()),
        };
        if *bank == 41 {
            let bit = u16::try_from(addr).map_err(|_| invalid())?;
            if result == 0 {
                self.flags.remove(&bit);
            } else {
                self.flags.insert(bit);
            }
        } else if *bank >= 45 {
            self.registers.insert((owner, addr), result);
        } else {
            #[cfg(test)]
            if matches!(addr,200..=210 | 263 | 274 | 277 | 279 | 280 | 295..=297 | 300 | 303 | 311)
                && std::env::var_os("KID_SC3_EVENTS").is_some()
            {
                eprintln!(
                    "script-write member={} pc={:x} word={addr} value={result}",
                    self.script(),
                    self.pc
                );
            }
            self.set(addr, result)?;
        }
        if let Some(value) = rhs {
            self.local(7, value)?;
        }
        Ok(())
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum Event<'a> {
    Continue,
    End,
    Talk(usize),
    Transfer {
        label: usize,
        slot: i32,
        call: bool,
        name: &'a [u8],
    },
    Return,
    Yield,
    Native {
        op: u16,
        args: Vec<i32>,
        names: Vec<&'a [u8]>,
    },
}
impl State {
    pub(crate) fn layer_busy_key(op: u16) -> Option<i32> {
        match op {
            0x100c | 0x100d | 0x100f | 0x1010 | 0x1028 => Some(55),
            0x1011..=0x1015 | 0x1029 => Some(76),
            _ => None,
        }
    }
    pub(crate) fn layer_busy(&self, key: i32) -> Result<bool> {
        // A standalone restored stream may have no persistent draw tasks.
        let targets = if key == 55 { 67..=67 } else { 68..=69 };
        Ok(self.get(key)? != 0
            && targets.into_iter().any(|field| {
                self.get(field)
                    .is_ok_and(|id| self.pool.live.contains_key(&id))
            }))
    }
    /// Recognize a resident wait followed by a global comparison branching
    /// back to that wait. Inspection must not evaluate random expressions.
    #[cfg(windows)]
    pub(crate) fn polls_word(&self, script: &Script<'_>, word: i32, value: i32) -> Result<bool> {
        let mut r = Reader(script.code().get(self.pc..).ok_or_else(invalid)?);
        let mut op = u16::from_be_bytes(r.take(2)?.try_into().unwrap());
        let at_wait = matches!(op, 5 | 0x8005);
        if at_wait {
            if op == 5 {
                r.tokens()?;
            } else {
                r.short()?;
            }
            op = u16::from_be_bytes(r.take(2)?.try_into().unwrap());
        }
        if !matches!(op, 10 | 0x800a) || r.byte()? != 1 {
            return Ok(false);
        }
        if !matches!(r.tokens()?.as_slice(),
            [Token::Op(40,_),Token::Num(id),Token::Op(cmp @ (12|13),_),Token::Num(v)]
                if *id==word && ((*v==value) == (*cmp==13)))
        {
            return Ok(false);
        }
        let Some(pc) = script.label(r.short()?) else {
            return Ok(false);
        };
        if at_wait {
            return Ok(pc == self.pc);
        }
        if pc >= self.pc {
            return Ok(false);
        }
        let mut wait = Reader(script.code().get(pc..self.pc).ok_or_else(invalid)?);
        match u16::from_be_bytes(wait.take(2)?.try_into().unwrap()) {
            5 => {
                wait.tokens()?;
            }
            0x8005 => {
                wait.short()?;
            }
            _ => return Ok(false),
        }
        Ok(wait.0.is_empty())
    }
    /// Inspect the current wait-and-branch loop without evaluating guest
    /// expressions or touching the live cursor. A matching branch must
    /// acknowledge the request by clearing that same flag at its target.
    #[cfg(windows)]
    pub(crate) fn polls_flag(&self, script: &Script<'_>, flag: u16) -> Result<bool> {
        let mut r = Reader(script.code().get(self.pc..).ok_or_else(invalid)?);
        let mut first = true;
        loop {
            let op = u16::from_be_bytes(r.take(2)?.try_into().unwrap());
            match op {
                5 if first => {
                    r.tokens()?;
                }
                0x8005 if first => {
                    r.short()?;
                }
                0x10 | 0x8010 | 0x11 | 0x8011 => {
                    let sense = r.byte()?;
                    let id = if op & 0x8000 != 0 {
                        r.short()? as i32
                    } else {
                        let tokens = r.tokens()?;
                        let [Token::Num(id)] = tokens.as_slice() else {
                            return Ok(false);
                        };
                        *id
                    };
                    if op & 1 != 0 {
                        return Ok(sense == 0 && id == i32::from(flag));
                    }
                    let dest = r.short()?;
                    if sense == 1 && id == i32::from(flag) {
                        let pc = script.label(dest).ok_or_else(invalid)?;
                        let mut target = Reader(script.code().get(pc..).ok_or_else(invalid)?);
                        return Ok(
                            match u16::from_be_bytes(target.take(2)?.try_into().unwrap()) {
                                0x8013 => target.short()? == usize::from(flag),
                                0x13 => {
                                    matches!(target.tokens()?.as_slice(),[Token::Num(v)] if *v==id)
                                }
                                _ => false,
                            },
                        );
                    }
                }
                _ => return Ok(false),
            }
            first = false;
        }
    }

    pub fn step<'a>(&mut self, s: &Script<'a>) -> Result<Event<'a>> {
        let now = self.milliseconds;
        self.step_with_clock(s, || now)
    }
    pub(crate) fn step_with_clock<'a>(
        &mut self,
        s: &Script<'a>,
        clock: impl FnOnce() -> u32,
    ) -> Result<Event<'a>> {
        self.code_base = s.code_base();
        let code = s.code();
        let mut r = Reader(code.get(self.pc..).ok_or_else(invalid)?);
        let first = r.byte()?;
        let op = if first >= 253 {
            first as u16
        } else {
            (first as u16) << 8 | r.byte()? as u16
        };
        let op = match op {
            0x9000..=0x902f
            | 0x8100
            | 0x8102..=0x8118
            | 0x8000
            | 0x8002..=0x8004
            | 0x8006..=0x800b
            | 0x800e
            | 0x801a..=0x801b
            | 0x801d..=0x8022 => op & 0x7fff,
            _ => op,
        };
        self.awaiting_input = false;
        // N 1140E / D 17FCE and N 110C1 / D 17C40 wait before
        // evaluating operands or resolving the calendar resource label.
        if (op == 0x1016 && self.get(91)? == 1) || (op == 0x101b && self.get(90)? == 1) {
            return Ok(Event::Yield);
        }
        // The layer handlers check their busy word before evaluating
        // arguments. In particular, retries must not consume random draws.
        if let Some(key) = Self::layer_busy_key(op)
            && self.layer_busy(key)?
        {
            return Ok(Event::Yield);
        }
        let mut jump = None;
        let event = match op {
            0xfe => {
                self.assign(&r.tokens()?)?;
                Event::Continue
            }
            0xfd | 0xff => {
                let n = r.short()?;
                s.conversation(n).ok_or_else(invalid)?;
                Event::Talk(n)
            }
            0 => {
                self.local(0, 0x0800_0000)?;
                jump = Some(self.pc);
                Event::End
            }
            6 => {
                // Park with the cursor still on the opcode. A sibling can
                // change the flags via its session-local task handle.
                let bits = self.register(self.task, 0)?;
                self.local(0, bits | 0x40000000)?;
                jump = Some(self.pc);
                Event::Yield
            }
            0x107 => {
                let mode = r.value(self)?;
                let axes = r.value(self)?;
                self.motion(mode, axes)?;
                Event::Continue
            }
            0x100 => {
                let pc = s.label(r.short()?).ok_or_else(invalid)?;
                // DC26 / 14186 replace only the animation PC.
                self.animation.get_or_insert_with(Cursor::default).pc = pc;
                Event::Continue
            }
            0x101 | 0x8101 => {
                let (frame, ticks) = if op == 0x8101 {
                    (
                        i32::from_le_bytes(r.take(4)?.try_into().unwrap()),
                        r.short()? as i32,
                    )
                } else {
                    (r.value(self)?, r.value(self)?)
                };
                self.local(35, frame)?;
                self.local(6, ticks)?;
                Event::Yield
            }
            9 => {
                // File-relative guest address, never a host pointer.
                let address = s.label_address(r.short()?).ok_or_else(invalid)?;
                self.local(7, address.try_into().map_err(|_| invalid())?)?;
                Event::Continue
            }
            // Bare RET in both native dispatchers leaves PC unchanged.
            // Report a stalled stream instead of looping on that byte pair.
            0x23 | 0x118 | 0x101f | 0x102f => {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    format!("non-advancing SC3 opcode {op:04x} at {:#x}", self.pc),
                ));
            }
            0x1b | 0x1d | 0x10d | 0x10e | 0x101c => Event::Continue,
            0x1c | 0x10f => {
                // Both expressions are evaluated even though the results
                // are discarded, including any random draws.
                r.value(self)?;
                r.value(self)?;
                Event::Continue
            }
            0x801c => {
                r.short()?;
                Event::Continue
            }
            0x21 => {
                self.timer_origin = clock();
                Event::Continue
            }
            0x22 => {
                let duration = r.value(self)? as u32;
                // 1B38D / 2221D read the clock after the expression, even
                // when this poll is cancelled by an input edge.
                let elapsed = clock().wrapping_sub(self.timer_origin);
                if self.input_masks[1] & 0x20 != 0 {
                    self.local(7, 0)?;
                    Event::Continue
                } else if elapsed < duration {
                    self.awaiting_input = true;
                    self.local(7, elapsed as i32)?;
                    jump = Some(self.pc);
                    Event::Yield
                } else {
                    Event::Continue
                }
            }
            0x14 | 0x8014 => {
                let mut read = || {
                    if op == 0x14 {
                        u16::try_from(r.value(self)?).map_err(|_| invalid())
                    } else {
                        Ok(r.short()? as u16)
                    }
                };
                let source = read()?;
                let dest = read()?;
                if self.flags.contains(&source) {
                    self.flags.insert(dest);
                } else {
                    self.flags.remove(&dest);
                }
                Event::Continue
            }
            0x16 | 0x17 | 0x8016 | 0x8017 => {
                let immediate = op & 0x8000 != 0;
                let limited = op & 1 != 0;
                let duration = if !limited {
                    0
                } else if immediate {
                    r.short()? as i32
                } else {
                    r.value(self)?
                };
                let mask = if immediate {
                    i32::from_le_bytes(r.take(4)?.try_into().unwrap())
                } else {
                    r.value(self)?
                };
                let bank = if immediate {
                    i32::from(r.byte()?)
                } else {
                    r.value(self)?
                };
                let pressed = self
                    .input_masks
                    .get(bank as usize)
                    // The immediate form retains the non-null task argument
                    // on an out-of-range selector (1AF49 / 1B0A6).
                    .map_or(immediate || mask != 0, |bits| *bits & mask != 0);
                let remaining = if limited {
                    if pressed {
                        self.local(6, 0)?;
                        false
                    } else {
                        self.countdown(duration)?
                    }
                } else {
                    !pressed
                };
                if remaining {
                    self.awaiting_input = true;
                    jump = Some(self.pc);
                    Event::Yield
                } else {
                    Event::Continue
                }
            }
            0x18 => {
                let reg = r.value(self)?;
                let value = r.value(self)?;
                self.local(reg, value)?;
                Event::Continue
            }
            0x0f | 0x800f => {
                let dest = s.label(r.short()?).ok_or_else(invalid)?;
                let initial = if op == 0x800f {
                    r.short()? as i32
                } else {
                    r.value(self)?
                };
                let mut count = match self.counted_loop {
                    Some((at, n)) if at == self.pc => n,
                    _ => initial,
                };
                if count != 0 {
                    count = count.wrapping_sub(1)
                }
                if count != 0 {
                    jump = Some(dest);
                    self.counted_loop = Some((self.pc, count))
                } else {
                    self.counted_loop = None
                }
                Event::Continue
            }
            0x10 | 0x8010 => {
                let sense = r.byte()?;
                let bit = if op == 0x8010 {
                    r.short()? as u16
                } else {
                    u16::try_from(r.value(self)?).map_err(|_| invalid())?
                };
                let label = r.short()?;
                if self.flags.contains(&bit) as u8 == sense {
                    jump = Some(s.label(label).ok_or_else(invalid)?)
                }
                Event::Continue
            }
            0x1a => {
                self.local(7, self.task)?;
                Event::Continue
            }
            0x8018 => {
                let reg = i32::from(r.byte()?);
                let value = i32::from_le_bytes(r.take(4)?.try_into().unwrap());
                self.local(reg, value)?;
                Event::Continue
            }
            0x11 | 0x8011 => {
                let expected = r.byte()?;
                let id = if op == 0x11 {
                    u16::try_from(r.value(self)?).map_err(|_| invalid())?
                } else {
                    r.short()? as u16
                };
                if u8::from(self.flags.contains(&id)) == expected {
                    jump = Some(self.pc);
                    Event::Yield
                } else {
                    Event::Continue
                }
            }
            0x12 | 0x13 | 0x8012 | 0x8013 => {
                let id = if op < 0x80 {
                    u16::try_from(r.value(self)?).map_err(|_| invalid())?
                } else {
                    r.short()? as u16
                };
                if op & 1 == 0 {
                    self.flags.insert(id);
                } else {
                    self.flags.remove(&id);
                }
                Event::Continue
            }
            8 => {
                let index = usize::try_from(r.value(self)?).map_err(|_| invalid())?;
                let table = s.block(r.short()?).ok_or_else(invalid)?;
                let offset = index.checked_mul(2).ok_or_else(invalid)?;
                let mut dest = Reader(table.get(offset..).ok_or_else(invalid)?);
                jump = Some(s.label(dest.short()?).ok_or_else(invalid)?);
                Event::Continue
            }
            0x15 | 0x8015 => {
                let expected = r.byte()? as i32;
                let (mask, source) = if op == 0x8015 {
                    (
                        i32::from_le_bytes(r.take(4)?.try_into().unwrap()),
                        i32::from(r.byte()?),
                    )
                } else {
                    (r.value(self)?, r.value(self)?)
                };
                let actual = if let Some(bits) = self.input_masks.get(source as usize) {
                    i32::from(bits & mask != 0)
                } else if op == 0x8015 {
                    // 1AE48 / 21CC8 compare the saved sense byte to itself.
                    expected
                } else {
                    mask
                };
                let id = r.short()?;
                if actual == expected {
                    jump = Some(s.label(id).ok_or_else(invalid)?);
                }
                Event::Continue
            }
            5 | 0x8005 => {
                let count = if op == 5 {
                    (r.value(self)? & 1023) as usize
                } else {
                    r.short()?
                };
                if self.countdown(count as i32)? {
                    jump = Some(self.pc);
                    Event::Yield
                } else {
                    Event::Continue
                }
            }
            7 | 11 | 10 => {
                let take = if op == 10 {
                    let yes = r.byte()? != 0;
                    (r.value(self)? != 0) == yes
                } else {
                    true
                };
                let dest = s.label(r.short()?).ok_or_else(invalid)?;
                if take && (op != 11 || self.stack.len() < Self::CALL_DEPTH) {
                    if op == 11 {
                        self.stack.push(self.frame_at(code.len() - r.0.len()));
                        self.publish_stack(false);
                    }
                    jump = Some(dest);
                }
                Event::Continue
            }
            14 => {
                if let Some(frame) = self.stack.pop() {
                    // 1A971 / 217F1 clear only the filename on a return
                    // from slot three. A later slot call can reuse its data.
                    if self.script_slot == 3 {
                        self.auxiliary = None;
                    }
                    let transfer = self.script != frame.script;
                    self.restore_frame(frame);
                    self.publish_stack(false);
                    jump = Some(frame.pc);
                    if transfer {
                        Event::Return
                    } else {
                        Event::Continue
                    }
                } else {
                    Event::End
                }
            }
            0x1e | 0x1004 | 0x1005 => {
                let slot = if op == 0x1005 {
                    r.value(self)?
                } else {
                    self.script_slot
                };
                let name = r.string()?;
                Event::Transfer {
                    label: if op == 0x1e { r.short()? } else { 0 },
                    slot,
                    call: op == 0x1005,
                    name,
                }
            }
            _ => {
                let schema = match op {
                    3
                    | 31
                    | 32
                    | 0x1000
                    | 0x1007
                    | 0x1009
                    | 0x100a
                    | 0x1017..=0x1019
                    | 0x101d..=0x101e
                    | 0x1023
                    | 0x1028
                    | 0x1029
                    | 0x102d => "",

                    0x8001 => "bbw",
                    2 => "v",
                    1 | 0x106 => "vvw",
                    4 => "bvw",
                    0x104
                    | 0x10b
                    | 0x10c
                    | 0x110
                    | 0x1001..=0x1003
                    | 0x1006
                    | 0x100d
                    | 0x1015
                    | 0x101a
                    | 0x1020
                    | 0x1021
                    | 0x1024..=0x1027
                    | 0x102a..=0x102c
                    | 0x102e => "v",
                    12 | 13 => "vw",
                    0x800c | 0x800d => "bw",
                    0x8019 => "bb",

                    25
                    | 0x105
                    | 0x10a
                    | 0x112
                    | 0x114..=0x117
                    | 0x100e
                    | 0x1012
                    | 0x1013
                    | 0x1016 => "vv",

                    // File references in these surface commands carry a
                    // single raw dword, not four empty expressions.
                    0x102 => "v?rvw",
                    0x113 => "vvrvw",
                    0x103 => "vvvvw",
                    0x108 => "vvvv",
                    0x109 | 0x111 => "",
                    0x1008 => "sv",
                    0x100b | 0x1022 => "s",
                    0x100c => "fvvv",
                    0x100f => "vvv",
                    0x1010 => "fvv",
                    0x1011 => "vfvv",
                    0x1014 => "fvfv",
                    0x101b => "f",
                    _ => return Err(missing(op)),
                };
                let mut args = Vec::new();
                let mut names = Vec::new();
                for k in schema.bytes() {
                    match k {
                        b'v' => args.push(r.value(self)?),
                        b'w' => args.push(r.short()? as i32),
                        b'b' => args.push(r.byte()? as i32),
                        b's' => names.push(r.string()?),
                        b'?' => {
                            // A second (archive) operand is present in the
                            // extended encoding. Plain form has a zero tag.
                            if !self
                                .extended_surfaces
                                .unwrap_or_else(|| !r.0.starts_with(&[0; 4]))
                            {
                                args.push(-1)
                            } else {
                                args.push(r.value(self)?)
                            }
                        }
                        b'r' => {
                            args.push(i32::from_le_bytes(r.take(4)?.try_into().unwrap()));
                            names.push(s.resource(r.short()?).ok_or_else(invalid)?);
                        }
                        b'f' => {
                            // Fixed-width resource metadata precedes the label.
                            // It is not an expression stream (N FC3A, 10B12).
                            r.take(4)?;
                            names.push(s.resource(r.short()?).ok_or_else(invalid)?);
                        }
                        _ => unreachable!(),
                    }
                }
                // Completion consumes both operands and clears the request.
                if op == 0x1016 && self.get(91)? == 2 {
                    self.set(91, 0)?;
                    Event::Continue
                } else {
                    Event::Native { op, args, names }
                }
            }
        };
        self.set_event_pc(jump.unwrap_or(code.len() - r.0.len()));
        if let Event::Talk(id) = &event
            && self.pool.live.contains_key(&self.task)
        {
            let text = s.text_address(*id).ok_or_else(invalid)?;
            self.registers.insert((self.task, 8), text as i32);
        }
        Ok(event)
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum Text<'a, T = i32> {
    Run(&'a [u8]),
    Break,
    Wait,
    Choice(u8),
    Control(u8, Vec<T>),
}
pub fn dialogue<'a>(bytes: &'a [u8], state: &State) -> Result<Vec<Text<'a>>> {
    Ok(located_dialogue(bytes, state)?
        .into_iter()
        .map(|(_, token)| token)
        .collect())
}
pub fn located_dialogue<'a>(bytes: &'a [u8], state: &State) -> Result<Vec<(usize, Text<'a>)>> {
    parse_dialogue(bytes, |r| r.value(state))
}

#[cfg(windows)]
pub(crate) struct Expression {
    tokens: Vec<Token>,
    end: usize,
}
#[cfg(windows)]
impl Expression {
    pub(crate) fn evaluate(&self, state: &mut State) -> Result<i32> {
        // N 1A63 / D 1993 advance past each terminator before evaluation.
        state.local(8, self.end as i32)?;
        eval(&self.tokens, state)
    }
}
#[cfg(windows)]
pub(crate) fn deferred_dialogue(
    bytes: &[u8],
    base: usize,
) -> Result<Vec<(usize, Text<'_, Expression>)>> {
    parse_dialogue(bytes, |r| {
        let tokens = r.tokens()?;
        let end = base
            .checked_add(bytes.len() - r.0.len())
            .ok_or_else(invalid)?;
        Ok(Expression { tokens, end })
    })
}

fn parse_dialogue<'a, T>(
    bytes: &'a [u8],
    mut operand: impl FnMut(&mut Reader<'a>) -> Result<T>,
) -> Result<Vec<(usize, Text<'a, T>)>> {
    let mut r = Reader(bytes);
    let mut out = Vec::new();
    while !r.0.is_empty() {
        let pos = bytes.len() - r.0.len();
        let Some(token) = r.dialogue_item(&mut operand)? else {
            break;
        };
        out.push((pos, token));
    }
    Ok(out)
}

impl<'a> Reader<'a> {
    fn dialogue_item<T>(
        &mut self,
        mut value: impl FnMut(&mut Self) -> Result<T>,
    ) -> Result<Option<Text<'a, T>>> {
        let k = *self.0.first().ok_or_else(invalid)?;
        if k >= 32 {
            // A high-bit lead consumes its trail even when it resembles
            // a control byte. Keep original byte offsets on bad input.
            let mut n = 0;
            while let Some(&b) = self.0.get(n) {
                if b < 32 {
                    break;
                }
                n += if b & 128 != 0 { 2 } else { 1 };
            }
            return Ok(Some(Text::Run(self.take(n)?)));
        }
        self.byte()?;
        Ok(Some(match k {
            0 => return Ok(None),
            1 => Text::Break,
            2 => Text::Wait,
            11 => Text::Choice(self.byte()?),
            3 | 12 => Text::Control(k, vec![]),
            4 | 9 | 10 => Text::Control(k, vec![value(self)?]),
            5..=7 => Text::Control(k, vec![value(self)?, value(self)?]),
            _ => return Err(missing(k.into())),
        }))
    }
}

// Inspect without evaluating expressions. A load must not consume a
// random draw or resolve task handles before restoring the variable bank.
#[cfg(windows)]
pub(crate) fn validate_dialogue_cursor(bytes: &[u8], cursor: usize) -> Result<()> {
    let mut r = Reader(bytes);
    let mut found = false;
    while !r.0.is_empty() {
        let start = bytes.len() - r.0.len();
        let Some(item) = r.dialogue_item(|r| r.tokens().map(|_| 0))? else {
            break;
        };
        if start == cursor {
            found = true;
        }
        if let Text::Run(run) = item
            && cursor > start
            && cursor - start < run.len()
        {
            let mut offset = 0;
            while offset < cursor - start {
                offset += 1 + usize::from(run[offset] & 128 != 0);
            }
            found = offset == cursor - start;
        }
    }
    if found { Ok(()) } else { Err(invalid()) }
}
