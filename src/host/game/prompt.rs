//! SC3 story choices and confirmation windows. The calling script owns the latch and the
//! controller task. Both cursor tasks use the same pair of target positions.
use super::{Game, Image, image};
use crate::{invalid, vm::State};
use std::io;

#[derive(Default)]
pub(super) struct Layout {
    // Left and right cursor origins, y of the corresponding text row.
    targets: [(i32, i32, i32); 4],
}

impl Layout {
    #[cfg(any(test, debug_assertions))]
    pub(super) fn row_center(&self, row: usize) -> Option<(i32, i32)> {
        let &(left, right, top) = self.targets.get(row)?;
        let point = ((left + 30 + right) / 2, top + 15);
        self.hit(row + 1, point.0, point.1)
            .filter(|i| *i == row)
            .map(|_| point)
    }

    // SC3 and SCRIP-400 both use full-width cells and a 30-pixel row pitch.
    pub(super) fn choices(
        options: &[String],
        codec: &'static encoding_rs::Encoding,
    ) -> io::Result<(Self, String, i32, i32)> {
        if !(2..=4).contains(&options.len()) {
            return Err(invalid());
        }
        let mut layout = Self::default();
        let top = 283 - 15 * options.len() as i32;
        let mut widest = 0;
        for (i, option) in options.iter().enumerate() {
            let units = codec.encode(option).0.len() / 2;
            widest = widest.max(units);
            let half = 15 * units as i32;
            layout.targets[i] = (400 - half - 30, 400 + half, top + 16 + i as i32 * 30);
        }
        let (class, x) = match widest {
            0..=6 => ("s", 264),
            7..=14 => ("m", 144),
            _ => ("l", 24),
        };
        Ok((layout, format!("sel{}{class}", options.len()), x, top))
    }
    pub(super) fn hit(&self, count: usize, x: i32, y: i32) -> Option<usize> {
        self.targets
            .iter()
            .take(count)
            .position(|&(l, r, top)| (l + 30..r).contains(&x) && (top..top + 30).contains(&y))
    }
}

// Direct restores may lack the script tasks that normally draw rows 9..12.
pub(super) struct Detached {
    layout: Layout,
    origin: (i32, i32),
    background: Image,
    rows: Vec<Image>,
    cursors: Cursors,
}

const EXIT: [(i32, i32); 2] = [(800 << 16, 570 << 16), (-30 << 16, 570 << 16)];

#[derive(Default)]
struct Cycle {
    declaration: crate::vm::SheetCycle,
    index: usize,
    delay: u32,
}
impl Cycle {
    fn advance(&mut self) {
        if self.declaration.frames.is_empty() {
            return;
        }
        if self.delay == 0 {
            self.index = (self.index + 1) % self.declaration.frames.len();
            self.delay = self.declaration.frames[self.index].1;
        } else {
            self.delay -= 1;
        }
    }
    fn cell(&self) -> usize {
        self.declaration
            .frames
            .get(self.index)
            .map_or(0, |entry| entry.0)
    }
}

pub(super) struct Cursors {
    sheet: Image,
    positions: [(i32, i32); 2],
    cycles: [Cycle; 2],
}
impl Cursors {
    fn advance(&mut self, targets: [(i32, i32); 2]) {
        // 1021/1 moves both handles on every invocation. Animation
        // countdowns belong to individual tasks, once per guest turn.
        let calls = self
            .cycles
            .iter()
            .enumerate()
            .filter(|(i, cycle)| {
                cycle.declaration.drives_pair && (targets != EXIT || self.positions[*i] != EXIT[*i])
            })
            .count();
        for _ in 0..calls.max(1) {
            for (pos, target) in self.positions.iter_mut().zip(targets) {
                *pos = cursor_step(*pos, target);
            }
        }
        for cycle in &mut self.cycles {
            cycle.advance();
        }
    }
    pub(super) fn draw(&self, pixels: &mut [u8]) {
        let cols = self.sheet.w / 30;
        let count = cols * (self.sheet.h / 30);
        for (pos, cycle) in self.positions.iter().zip(&self.cycles) {
            let frame = cycle.cell();
            let cell = if frame < count { frame } else { 0 };
            self.sheet.region(
                pixels,
                800,
                (pos.0 >> 16, pos.1 >> 16),
                [cell % cols * 30, cell / cols * 30, 30, 30],
                255,
            );
        }
    }
}
impl Detached {
    pub(super) fn hit(&self, x: i32, y: i32) -> Option<usize> {
        self.layout.hit(self.rows.len(), x, y)
    }
    fn destinations(&self, selected: usize) -> [(i32, i32); 2] {
        let (left, right, y) = self.layout.targets[selected];
        [(left << 16, y << 16), (right << 16, y << 16)]
    }
    pub(super) fn moving(&self, selected: usize) -> bool {
        selected < self.rows.len()
            && (self.cursors.positions != self.destinations(selected)
                || self
                    .cursors
                    .cycles
                    .iter()
                    .any(|cycle| cycle.declaration.frames.len() > 1))
    }
    pub(super) fn draw(&self, pixels: &mut [u8]) {
        self.background
            .draw(pixels, 800, self.origin.0, self.origin.1);
        for (index, row) in self.rows.iter().enumerate() {
            let (left, _, y) = self.layout.targets[index];
            row.draw(pixels, 800, left + 30, y);
        }
        self.cursors.draw(pixels);
    }
}

// Both layouts place aligned, NUL-terminated labels in reverse order
// immediately before the palette separator. The classic layout includes
// an extra extension string. Refuse partial tables and unrelated data.
pub(super) fn labels(data: &[u8], palette: usize) -> Option<Vec<Vec<u8>>> {
    let mut end = palette.checked_sub(4)?;
    if data.get(..end)?.ends_with(b"CPS\0") {
        end -= 4;
    }
    let mut labels = Vec::with_capacity(FALLBACK.len());
    for _ in 0..FALLBACK.len() {
        let raw = data.get(..end)?;
        let last = raw.iter().rev().take(5).position(|&v| v != 0)?;
        if last == 0 {
            return None;
        }
        let text_end = end - last;
        let length = data[..text_end]
            .iter()
            .rev()
            .take(49)
            .position(|&v| v == 0)?;
        let start = text_end - length;
        let text = &data[start..text_end];
        if !start.is_multiple_of(4) || text.iter().any(|&v| v < 32) || text.iter().all(u8::is_ascii)
        {
            return None;
        }
        labels.push(text.to_vec());
        end = start;
    }
    Some(labels)
}
const FALLBACK: [&str; 20] = [
    "是否保存？",
    "保存",
    "不保存",
    "存档文件已经存在。",
    "是否覆盖？",
    "覆盖进度",
    "不覆盖进度",
    "是否读取进度？",
    "读取进度",
    "不读取进度",
    "是否结束游戏？",
    "结束",
    "不结束",
    "是否返回标题界面？",
    "返回",
    "不返回",
    "是否从这里开始？",
    "开始",
    "是否使用这个脚本？",
    "使用",
];
// Index in the label table and cursor half-width in 15-pixel units.
// Zero denotes a heading, not a selectable row.
struct Row(usize, i32);
const ROWS: [&[Row]; 7] = [
    &[Row(0, 0), Row(1, 5), Row(2, 6)],
    &[Row(3, 0), Row(4, 0), Row(5, 5), Row(6, 6)],
    &[Row(7, 0), Row(8, 5), Row(9, 6)],
    &[Row(10, 0), Row(11, 4), Row(12, 5)],
    &[Row(13, 0), Row(14, 7), Row(15, 9)],
    &[Row(16, 0), Row(17, 3), Row(14, 3)],
    &[Row(18, 0), Row(19, 3), Row(14, 3)],
];

// Classic row bitmaps store coverage in their RGB channels and key black.
fn black_key(image: &mut Image) {
    for px in image.rgba.as_chunks_mut::<4>().0 {
        px[3] = if px[..3] == [0; 3] { 0 } else { 255 };
    }
}

fn write(state: &mut State, handle: i32, fields: &[(i32, i32)]) -> io::Result<()> {
    let id = state.get(handle)?;
    state.set_task_fields(id, fields)
}

impl Game {
    fn prompt_line(&mut self, row: &Row) -> io::Result<Image> {
        let mut im = Image {
            w: 720,
            h: 30,
            rgba: vec![0; 720 * 30 * 4],
        };
        let text = self
            .typography
            .prompt_labels
            .get(row.0)
            .and_then(|raw| {
                self.encoding
                    .decode_without_bom_handling_and_without_replacement(raw)
            })
            .unwrap_or_else(|| FALLBACK[row.0].into())
            .into_owned();
        let width = self.encoding.encode(&text).0.len() as i32 * 15;
        self.choice_text(&mut im, &text, (720 - width) / 2)?;
        Ok(im)
    }
    pub(super) fn start_prompt(&mut self, mode: i32) -> io::Result<()> {
        let rows = *ROWS.get(mode as usize).ok_or_else(invalid)?;
        let panel = image(&mut self.system, format!("sel{}l", rows.len()).as_bytes())?;
        self.surfaces.install(35, panel, 0, &[])?;
        let top = 283 - 15 * rows.len() as i32;
        write(
            &mut self.state,
            120,
            &[(32, 24 << 16), (33, top << 16), (0, 0x20008000)],
        )?;
        let mut index = 0;
        for i in 0..4 {
            self.surfaces.remove(31 + i);
            let Some(row) = rows.get(i as usize) else {
                continue;
            };
            let surface = self.prompt_line(row)?;
            self.surfaces.install(31 + i, surface, 0, &[])?;
            let y = top + 16 + i * 30;
            let flags = if self.extended {
                0x20008000
            } else {
                0x20020000
            };
            write(
                &mut self.state,
                121 + i,
                &[(32, 40 << 16), (33, y << 16), (0, flags)],
            )?;
            if row.1 != 0 {
                let half = row.1 * 15;
                self.prompt.targets[index] = (370 - half, 400 + half, y);
                index += 1;
            }
        }
        self.open_cursors(125)?;
        self.state.set(127, 1)?;
        self.state.set(128, index as i32)?;
        self.state.set(130, 0)
    }
    fn open_cursors(&mut self, first: i32) -> io::Result<()> {
        for (handle, x) in [(first, 800), (first + 1, -30)] {
            write(
                &mut self.state,
                handle,
                &[
                    (32, x << 16),
                    (33, 0),
                    (85, x << 16),
                    (86, 0),
                    (87, 1),
                    (35, 8 << 16),
                    (0, 0x30008000),
                ],
            )?;
        }
        Ok(())
    }
    fn story_row(&mut self, text: &str) -> io::Result<Image> {
        let mut surface = Image {
            w: 720,
            h: 30,
            rgba: vec![0; 720 * 30 * 4],
        };
        self.choice_text(&mut surface, text, 0)?;
        Ok(surface)
    }
    pub(super) fn dismiss_choices(&mut self) {
        if let Some(panel) = self.panel.take() {
            self.exiting_choices = Some(panel.cursors);
        }
    }
    pub(super) fn advance_detached_choices(&mut self) {
        if let Some(panel) = &mut self.panel
            && self.choice < panel.rows.len()
        {
            panel.cursors.advance(panel.destinations(self.choice));
        }
        if let Some(cursors) = &mut self.exiting_choices {
            cursors.advance(EXIT);
            if cursors.positions == EXIT {
                self.exiting_choices = None;
            }
        }
    }
    pub(super) fn detached_choices(&mut self) -> io::Result<Option<Detached>> {
        let (layout, key, x, y) = Layout::choices(&self.options, self.encoding)?;
        if super::lookup(&self.system, key.as_bytes()).is_err() {
            return Ok(None);
        }
        let background = image(&mut self.system, key.as_bytes())?;
        let mut rows = Vec::with_capacity(self.options.len());
        for i in 0..self.options.len() {
            let mut row = self.story_row(&self.options[i].clone())?;
            if !self.extended {
                black_key(&mut row);
            }
            rows.push(row);
        }
        let cursor = self
            .choice_sheet
            .as_deref()
            .and_then(|name| image(&mut self.system, name).ok())
            .filter(|im| im.w >= 30 && im.h >= 30);
        let cursor = if let Some(cursor) = cursor {
            cursor
        } else {
            let mut im = Image {
                w: 30,
                h: 30,
                rgba: vec![0; 30 * 30 * 4],
            };
            self.choice_text(&mut im, "★", 0)?;
            if !self.extended {
                black_key(&mut im);
            }
            im
        };
        let sub = self
            .slots
            .get(&1)
            .copied()
            .and_then(|id| self.script_data(id).ok());
        let script = sub
            .as_deref()
            .and_then(|data| crate::sc3::Script::parse(data).ok());
        let cycles = std::array::from_fn(|i| {
            let declaration = script
                .as_ref()
                .and_then(|s| crate::vm::declared_cycle(s, 84 + i as i32, 8))
                .unwrap_or_default();
            Cycle {
                index: declaration.frames.len().saturating_sub(1),
                declaration,
                delay: 0,
            }
        });
        Ok(Some(Detached {
            layout,
            origin: (x, y),
            background,
            rows,
            cursors: Cursors {
                sheet: cursor,
                cycles,
                positions: [(800 << 16, 0), (-30 << 16, 0)],
            },
        }))
    }
    pub(super) fn start_story_choices(&mut self) -> io::Result<()> {
        self.exiting_choices = None;
        let count = self.story_choices.len();
        let (layout, key, x, top) = Layout::choices(&self.story_choices, self.encoding)?;
        let panel = image(&mut self.system, key.as_bytes())?;
        self.story_layout = layout;
        #[cfg(debug_assertions)]
        if std::env::var_os("KID_SC3_EVENTS").is_some() {
            let points = (0..count)
                .map(|i| self.story_layout.row_center(i))
                .collect::<Vec<_>>();
            eprintln!("SC3 rows {points:?}");
        }
        self.surfaces.install(7, panel, 0, &[])?;
        write(
            &mut self.state,
            79,
            &[(32, x << 16), (33, top << 16), (0, 0x20008000)],
        )?;
        for i in 0..count {
            let (cursor, _, y) = self.story_layout.targets[i];
            let left = cursor + 30;
            let surface = self.story_row(&self.story_choices[i].clone())?;
            self.surfaces.install(9 + i as i32, surface, 0, &[])?;
            let flags = if self.extended {
                0x20008000
            } else {
                0x20020000
            };
            write(
                &mut self.state,
                80 + i as i32,
                &[(32, left << 16), (33, y << 16), (0, flags)],
            )?;
        }
        self.open_cursors(84)?;
        self.state.set(86, 1)?;
        self.state.set(87, count as i32)?;
        self.state.set(0, 0)?;
        self.state.set(23, 0)
    }
    pub(super) fn update_prompt(&mut self, mode: i32, story: bool) -> io::Result<()> {
        let (base, current_key, previous_key, layout, count) = if story {
            (
                79,
                0,
                23,
                &self.story_layout,
                self.state.get(87)?.clamp(0, 4),
            )
        } else {
            (
                120,
                129,
                130,
                &self.prompt,
                self.state.get(128)?.clamp(0, 2),
            )
        };
        if mode != 0 {
            for handle in [base + 5, base + 6] {
                move_cursor(&mut self.state, handle)?
            }
            return Ok(());
        }
        let keys = self.state.input_masks[1];
        let mut current = self.state.get(current_key)?;
        let (x, y) = self.state.pointer;
        if x == 2000 {
            if keys & 4 != 0 {
                current = if current <= 1 { count } else { current - 1 }
            }
            if keys & 8 != 0 {
                current = if current >= count { 1 } else { current + 1 }
            }
        } else if let Some(i) = layout.hit(count as usize, x, y) {
            current = i as i32 + 1;
        }
        self.state.set(current_key, current)?;
        if keys & 0x100 != 0 && (1..=count).contains(&current) {
            for (i, (x, y)) in EXIT.into_iter().enumerate() {
                write(
                    &mut self.state,
                    base + 5 + i as i32,
                    &[(85, x), (86, y), (87, 0)],
                )?;
            }
            for handle in base..=base + 4 {
                write(&mut self.state, handle, &[(0, 0)])?
            }
            if story && !self.choice_committed && !self.story_choices.is_empty() {
                let index = (current - 1) as usize;
                let line = self.story_choices.get(index).ok_or_else(invalid)?;
                // SCRIP-400 writes its own decorated history after task 140.
                if self.state.get(139)? == 0 {
                    self.history.append_choice(
                        self.encoding,
                        &self.story_choices,
                        index,
                        self.style,
                    );
                    self.controls.remember(line);
                }
                self.choice_committed = true;
            }
            return Ok(());
        }
        if current != self.state.get(previous_key)? && (1..=count).contains(&current) {
            let (l, r, y) = layout.targets[(current - 1) as usize];
            for (handle, x) in [(base + 5, l), (base + 6, r)] {
                write(&mut self.state, handle, &[(85, x << 16), (86, y << 16)])?;
            }
        }
        self.state.set(previous_key, current)
    }
}

fn move_cursor(state: &mut State, handle: i32) -> io::Result<()> {
    let id = state.get(handle)?;
    let value = |key| state.task_value(id, key).unwrap_or_default();
    let (x, y, tx, ty) = (value(32), value(33), value(85), value(86));
    if value(87) == 0 && (x, y) == (tx, ty) {
        return write(state, handle, &[(0, 0)]);
    }
    let (nx, ny) = cursor_step((x, y), (tx, ty));
    write(state, handle, &[(32, nx), (33, ny)])
}

// N 11E4F / D 18AAF use integer distances and keep the fractional
// component of each 16.16 position until the cursor reaches its target.
fn cursor_step((x, y): (i32, i32), (tx, ty): (i32, i32)) -> (i32, i32) {
    let dx = f64::from(tx.wrapping_sub(x) >> 16);
    let dy = f64::from(ty.wrapping_sub(y) >> 16);
    let distance = (dx * dx + dy * dy).sqrt();
    if distance < 16.0 {
        (tx, ty)
    } else {
        let speed = if distance > 180.0 {
            30.0
        } else if distance > 80.0 {
            20.0
        } else {
            10.0
        };
        let step = |delta: f64| (delta * speed / distance * 65536.0) as i32;
        (x.wrapping_add(step(dx)), y.wrapping_add(step(dy)))
    }
}
