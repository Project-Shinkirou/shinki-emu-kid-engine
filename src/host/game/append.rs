//! SCRIP-400 is a second, line-oriented interpreter. The resident SC3
//! scripts keep running while they poll system word 139.
use super::{Game, LayerStep, Panel};
use crate::invalid;
use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

#[derive(Default)]
pub(super) struct Program {
    directory: PathBuf,
    lines: Vec<String>,
    source_lines: Vec<usize>,
    labels: BTreeMap<String, (usize, usize)>,
    vars: BTreeMap<String, i32>,
    pc: usize,
    byte_offset: usize,
    delay: u32,
    interval: Option<u32>,
    glyph_wait: u32,
    closing_for_mode: bool,
    column: i32,
    row: i32,
    pending: VecDeque<Text>,
    page: Option<bool>,
    selection: Option<String>,
    calendars: Vec<Vec<u8>>,
}
enum Text {
    Literal(String, usize),
    Newline,
    Style(i32, i32),
    Speed(u32),
    Flush,
    Voice,
    Confirm(bool),
}
// Both PC builds call IsDBCSLeadByte before consuming a selection cell.
fn lead(byte: u8, encoding: &'static encoding_rs::Encoding) -> bool {
    if encoding == encoding_rs::SHIFT_JIS {
        matches!(byte,0x81..=0x9f|0xe0..=0xfc)
    } else {
        matches!(byte, 0x81..=0xfe)
    }
}

// 17124 / 1DFC4 stop at the first non-cell or 44 bytes. Read the
// original byte stream before decoding so a trail byte cannot split a cell.
fn choice_prefix(raw: &[u8], encoding: &'static encoding_rs::Encoding) -> usize {
    raw.as_chunks::<2>()
        .0
        .iter()
        .take(22)
        .take_while(|p| lead(p[0], encoding))
        .count()
        * 2
}

// N 18E20 / D 1FCE1 consume a double-byte cell before checking the
// next control. A decoder may otherwise reprocess an unmapped trail as ASCII.
fn decode_line<'a>(
    raw: &'a [u8],
    encoding: &'static encoding_rs::Encoding,
) -> std::borrow::Cow<'a, str> {
    let (text, errors) = encoding.decode_without_bom_handling(raw);
    if !errors {
        return text;
    }
    let mut out = String::new();
    let mut at = 0;
    let mut start = 0;
    while at + 1 < raw.len() {
        if !lead(raw[at], encoding) || raw[at + 1] < 0x40 {
            at += 1;
            continue;
        }
        if encoding
            .decode_without_bom_handling_and_without_replacement(&raw[at..at + 2])
            .is_none()
        {
            out.push_str(&encoding.decode_without_bom_handling(&raw[start..at]).0);
            out.push('？');
            start = at + 2;
        }
        at += 2;
    }
    out.push_str(&encoding.decode_without_bom_handling(&raw[start..]).0);
    out.into()
}
mod expression;
use expression::argument;
fn split_args(line: &str) -> Vec<&str> {
    // 1553F / 1C12F stop at the closing quote. 1559E then
    // advances to the next comma without extending the resource key.
    line.split(',')
        .map(|field| {
            let value = field.trim_ascii();
            match value.strip_prefix('"') {
                Some(quoted) => quoted.split_once('"').map_or("", |(key, _)| key),
                None => value,
            }
        })
        .collect()
}
// 153C0 / 1BFB0 skip whitespace, line comments and non-nested
// block comments. Preserve byte positions and physical source lines.
// Slash cannot be a trail byte in any supported DBCS code page.
fn strip_comments(data: &mut [u8]) {
    let mut in_block = false;
    let mut at = 0;
    while at < data.len() {
        if !in_block && data[at..].starts_with(b"//") {
            while at < data.len() && !matches!(data[at], b'\r' | b'\n') {
                data[at] = b' ';
                at += 1;
            }
        } else if data[at..].starts_with(if in_block { b"*/" } else { b"/*" }) {
            in_block = !in_block;
            data[at..at + 2].fill(b' ');
            at += 2;
        } else {
            if in_block && !matches!(data[at], b'\r' | b'\n') {
                data[at] = b' ';
            }
            at += 1;
        }
    }
}

fn label_key(text: &str) -> io::Result<&str> {
    let len = text
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        .count();
    if len == 0 {
        return Err(invalid());
    }
    Ok(&text[..len])
}

impl Program {
    pub(super) fn open(path: &Path, encoding: &'static encoding_rs::Encoding) -> io::Result<Self> {
        let mut p = Self::default();
        p.load(path, encoding)?;
        Ok(p)
    }
    fn load(&mut self, path: &Path, encoding: &'static encoding_rs::Encoding) -> io::Result<()> {
        if !path.symlink_metadata()?.file_type().is_file() {
            return Err(invalid());
        }
        let mut data = Vec::new();
        std::fs::File::open(path)?
            .take(4 * 1024 * 1024 + 1)
            .read_to_end(&mut data)?;
        if data.len() > 4 * 1024 * 1024 {
            return Err(invalid());
        }
        let skip = if data
            .get(..9)
            .is_some_and(|v| v.eq_ignore_ascii_case(b"SCRIP-400"))
        {
            9
        } else {
            0
        };
        let mut code = Vec::new();
        let mut source_lines = Vec::new();
        let mut labels = BTreeMap::new();
        let mut declarations = false;
        let mut selecting = false;
        let mut declared = std::collections::BTreeSet::new();
        if let Some(end) = data.iter().position(|&b| b == 0) {
            data.truncate(end);
        }
        // Keep one line per CR, LF or CRLF. Header text is not script syntax.
        for i in 0..data.len() {
            if data[i] == b'\r' {
                data[i] = if data.get(i + 1) == Some(&b'\n') {
                    b' '
                } else {
                    b'\n'
                };
            }
        }
        let start = if skip == 0 {
            0
        } else {
            data.iter()
                .enumerate()
                .filter(|(_, b)| **b == b'\n')
                .nth(skip - 1)
                .map_or(data.len(), |(i, _)| i + 1)
        };
        strip_comments(&mut data[start..]);
        for (index, bytes) in data.split(|&b| b == 10).enumerate().skip(skip) {
            let bytes = bytes.trim_ascii();
            if selecting && !bytes.is_empty() && !bytes.starts_with(b"{") {
                if bytes.starts_with(b"}") {
                    selecting = false;
                } else {
                    let len = choice_prefix(bytes, encoding);
                    if len == 0 {
                        return Err(invalid());
                    }
                    code.push(decode_line(&bytes[..len], encoding).into_owned());
                    source_lines.push(index + 1);
                    continue;
                }
            }
            let raw = decode_line(bytes, encoding);
            let line = raw.trim_ascii();
            if line.is_empty() {
                continue;
            }
            if line.eq_ignore_ascii_case("Reg") {
                declarations = true;
                continue;
            }
            if declarations {
                if line == "}" {
                    declarations = false
                } else if line != "{" {
                    // 13EF0 looks up an existing name before allocating a
                    // new zero-initialized word. LOAD preserves previous values.
                    let key = line
                        .split_ascii_whitespace()
                        .next()
                        .ok_or_else(invalid)?
                        .to_ascii_lowercase();
                    if !self.vars.contains_key(&key) {
                        declared.insert(key);
                    }
                    if self.vars.len() + declared.len() >= 2000 {
                        return Err(invalid());
                    }
                }
            } else if let Some(label) = line.strip_prefix(':') {
                let label = label.trim_ascii_start();
                let key = label_key(label)?.to_ascii_lowercase();
                let tail = label[key.len()..].trim_ascii_start();
                let target = if tail.is_empty() {
                    (code.len(), 0)
                } else {
                    // 13CA3 skips a label line on fallthrough. IF/GOTO
                    // instead resume after its name (18523 / 1862D).
                    let target = (code.len(), line.len() - tail.len());
                    source_lines.push(index + 1);
                    code.push(line.to_owned());
                    target
                };
                if labels.len() >= 2000 || labels.insert(key, target).is_some() {
                    return Err(invalid());
                }
            } else {
                selecting |= line
                    .split_ascii_whitespace()
                    .next()
                    .is_some_and(|v| v.eq_ignore_ascii_case("select"));
                source_lines.push(index + 1);
                code.push(line.to_owned());
            }
        }
        if declarations || selecting {
            return Err(invalid());
        }
        self.vars.extend(declared.into_iter().map(|name| (name, 0)));
        self.directory = path.parent().ok_or_else(invalid)?.to_owned();
        self.source_lines = source_lines;
        self.lines = code;
        self.labels = labels;
        self.pc = 0;
        self.byte_offset = 0;
        Ok(())
    }
    fn goto(&mut self, label: &str) -> io::Result<()> {
        let key = label_key(label.trim_ascii_start())?.to_ascii_lowercase();
        (self.pc, self.byte_offset) = *self.labels.get(&key).ok_or_else(invalid)?;
        Ok(())
    }
    fn text(&mut self, mut s: &str) -> io::Result<()> {
        while let Some((before, after)) = s.split_once('\\') {
            if !before.is_empty() {
                self.pending.push_back(Text::Literal(before.into(), 0))
            }
            let Some((&cmd, _)) = after.as_bytes().split_first() else {
                return Err(invalid());
            };
            s = after.get(1..).ok_or_else(invalid)?;
            let cmd = cmd.to_ascii_lowercase();
            self.pending.push_back(match cmd {
                b'f' => Text::Flush,
                b'v' => Text::Voice,
                b'n' => Text::Newline,
                b'p' => Text::Confirm(true),
                b'k' => Text::Confirm(false),
                b'c' | b'w' => {
                    let (args, rest) = s.split_once(';').ok_or_else(invalid)?;
                    s = rest;
                    if cmd == b'w' {
                        Text::Speed(argument(&self.vars, args).unwrap_or(4).max(0) as u32)
                    } else {
                        let (a, b) = args.split_once(',').unwrap_or((args, ""));
                        let field = |arg: &str, max| {
                            argument(&self.vars, arg)
                                .filter(|v| (0..=max).contains(v))
                                .unwrap_or(0)
                        };
                        Text::Style(field(a, 1), field(b, 8))
                    }
                }
                _ => return Err(invalid()),
            })
        }
        if !s.is_empty() {
            self.pending.push_back(Text::Literal(s.into(), 0))
        }
        Ok(())
    }
    // 1738C commits the question before 17490 appends the decorated
    // answer. This is distinct from the main interpreter's S record.
    fn flush_text(&mut self, g: &mut Game) {
        if !g.message.is_empty() {
            g.history
                .append_styled(g.encoding, &g.message, g.style, &g.reveal.styles);
            g.controls.remember(&g.message);
        }
        self.reset_text(g);
        // The SCRIP-400 page, flush and selection tails clear surface 6.
        // D also publishes the cleared bitmap into the message texture.
        g.surfaces.zero_surface(6);
        g.audio.clear_voice();
    }
    fn reset_text(&mut self, g: &mut Game) {
        self.column = 0;
        self.row = 0;
        g.message.clear();
        g.reveal = Default::default();
    }
    fn line_break(&mut self, g: &mut Game) {
        self.column = 0;
        self.row += 1;
        g.reveal.append_char(&mut g.message, '\n');
    }
    fn wait_for_page(&mut self, g: &mut Game, clear: bool) -> io::Result<()> {
        g.publish_wait_cursor(clear, Some((self.column, self.row)))?;
        self.page = Some(clear);
        Ok(())
    }
    // N 1798B / D 1E84B: an already hidden window changes mode
    // immediately. A visible window keeps its old style throughout closing.
    fn change_window(&mut self, g: &mut Game, mode: i32) -> io::Result<bool> {
        if !self.closing_for_mode {
            if g.state.get(54)? == mode {
                return Ok(false);
            }
            if g.state.get(52)? == 0 {
                g.state.set(54, mode)?;
                return Ok(false);
            }
            self.closing_for_mode = true;
        }
        if g.window_request(false)? {
            return Ok(true);
        }
        g.state.set(54, mode)?;
        g.ensure_window_image()?;
        self.closing_for_mode = false;
        Ok(false)
    }
    // 13A5C / 1A63C call the window and text handlers in the same turn.
    // A busy window yields after the current glyph or fast run has been drawn.
    fn print_run(&mut self, g: &mut Game, text: String, mut at: usize) -> io::Result<bool> {
        let opening = g.state.get(52)? == 0;
        let busy = g.window_request(true)?;
        if opening && g.state.get(52)? != 0 {
            self.reset_text(g);
            self.interval = None;
            self.glyph_wait = 0;
            g.pad.begin_text();
        }
        if g.state.get(52)? == 0 {
            self.pending.push_front(Text::Literal(text, at));
            return Ok(true);
        }
        let rows = if g.state.get(54)? == 0 { 5 } else { 13 };
        let interval = self.interval.unwrap_or(4);
        let instant = g.skipping() || g.pad.fast_text();
        if g.message.is_empty() {
            g.reveal.style(0, g.style);
        }
        while at < text.len() {
            // N 18B55 / D 1FA55 test the countdown before line wrapping.
            if !super::dialogue::Reveal::countdown(&mut self.glyph_wait, instant) {
                self.pending.push_front(Text::Literal(text, at));
                return Ok(true);
            }
            let ch = text[at..].chars().next().ok_or_else(invalid)?;
            let width = super::system_text::columns(g.encoding, ch);
            if self.column + width > 48 {
                self.line_break(g);
            }
            if self.row >= rows {
                // Do not consume the first cell of the following page.
                self.pending.push_front(Text::Literal(text, at));
                self.wait_for_page(g, true)?;
                return Ok(true);
            }
            // N 18D63 reloads only when a cell is actually consumed.
            self.glyph_wait = if instant { 0 } else { interval };
            self.column += width;
            at += ch.len_utf8();
            g.reveal.append_char(&mut g.message, ch);
            if busy && ((!instant && interval != 0) || self.column >= 48) {
                if at < text.len() {
                    self.pending.push_front(Text::Literal(text, at));
                }
                return Ok(true);
            }
        }
        Ok(busy)
    }
    fn choice(&mut self) -> io::Result<Vec<String>> {
        if self.lines.get(self.pc).map(String::as_str) != Some("{") {
            return Err(invalid());
        }
        self.pc += 1;
        let mut options = Vec::new();
        loop {
            let row = self.lines.get(self.pc).ok_or_else(invalid)?;
            self.pc += 1;
            if row == "}" {
                break;
            }
            options.push(row.clone());
            if options.len() > 4 {
                return Err(invalid());
            }
        }
        if options.len() < 2 {
            return Err(invalid());
        }
        Ok(options)
    }
    fn calendar_files(data: &[u8], base: usize) -> Option<Vec<Vec<u8>>> {
        let name = |at| -> Option<&[u8]> {
            let off = super::companion::value(data, at)?.checked_sub(base)?;
            let tail = data.get(off..)?;
            Some(&tail[..tail.iter().take(32).position(|&b| b == 0)?])
        };
        // The resource pointer array ends immediately before the command
        // names. Walk back to its first non-resource, retaining index order.
        let commands: [&[u8]; 3] = [b"DispBG", b"ClrBG", b"MoveBG"];
        for at in (4..data.len().saturating_sub(11)).step_by(4) {
            if !commands.iter().enumerate().all(|(i, command)| {
                name(at + 4 * i).is_some_and(|n| n.eq_ignore_ascii_case(command))
            }) {
                continue;
            }
            let mut files = Vec::new();
            for address in (0..at).step_by(4).rev() {
                let Some(file) = name(address)
                    .filter(|f| f.len() > 4 && f[f.len() - 4..].eq_ignore_ascii_case(b".cps"))
                else {
                    break;
                };
                files.push(file.to_vec());
            }
            if !files.is_empty() {
                files.reverse();
                return Some(files);
            }
        }
        None
    }
    fn tick(
        &mut self,
        g: &mut Game,
        advance: bool,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<bool> {
        if let Some(key) = self.selection.as_ref() {
            // 16FB0 / 1DE50 clear word 2 even on a blocked turn.
            g.state.set(2, 0)?;
            let (selected, label) = if !g.story_choices.is_empty() {
                if g.state.get(86)? != 0 || g.state.get(140)? == 0 {
                    return Ok(true);
                }
                // The controller can change the highlighted row before the
                // completion latch. Read its final one-based result at commit.
                let index = usize::try_from(g.state.get(0)?)
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .ok_or_else(invalid)?;
                let label = g.story_choices.get(index).ok_or_else(invalid)?.clone();
                g.story_choices.clear();
                g.choice_committed = false;
                (index, label)
            } else {
                if !advance {
                    return Ok(true);
                }
                let label = g.options.get(g.choice).ok_or_else(invalid)?.clone();
                g.state.set(0, g.choice as i32 + 1)?;
                (g.choice, label)
            };
            // 1735F subtracts one from the SC3 result before storing it.
            *self.vars.get_mut(key).ok_or_else(invalid)? = selected as i32;
            g.state.set(140, 0)?;
            self.flush_text(g);
            let label = format!("★{label}★");
            g.history.append(g.encoding, &label, (0, 2));
            g.controls.remember(&label);
            self.selection = None;
            g.options.clear();
            g.dismiss_choices();
            g.choice = 0;
        } else if let Some(clear) = self.page {
            if !advance && !g.skipping() {
                return Ok(true);
            }
            self.page = None;
            g.pad.consumed_wait();
            g.state.set_flag(6, false);
            g.state.set_flag(7, false);
            if clear {
                self.flush_text(g);
            }
        }
        if self.delay != 0 {
            self.delay -= 1;
            return Ok(true);
        }
        let mut loads = 0;
        for _ in 0..4096 {
            if cancel.is_some_and(|c| c.load(AtomicOrdering::Acquire)) {
                return Ok(true);
            }
            if let Some(token) = self.pending.pop_front() {
                match token {
                    Text::Style(a, b) => {
                        g.style = (a, b);
                        g.reveal.style(g.message.len(), g.style);
                    }
                    Text::Literal(text, at) => {
                        if self.print_run(g, text, at)? {
                            return Ok(true);
                        }
                    }
                    Text::Newline => self.line_break(g),
                    // 192F6 stores the per-character reload used at 18D17.
                    Text::Speed(n) => self.interval = Some(n),
                    Text::Flush => self.flush_text(g),
                    Text::Voice => {
                        if g.audio.playing(2) {
                            self.pending.push_front(Text::Voice);
                            return Ok(true);
                        }
                    }
                    Text::Confirm(clear) => {
                        g.open_window()?;
                        self.wait_for_page(g, clear)?;
                        return Ok(true);
                    }
                }
                continue;
            }
            let Some(raw) = self.lines.get(self.pc) else {
                return Ok(false);
            };
            let instruction = (self.pc, std::mem::take(&mut self.byte_offset));
            self.pc += 1;
            let line = raw.get(instruction.1..).ok_or_else(invalid)?.to_owned();
            if line.starts_with(':') {
                continue;
            }
            if expression::assign(&mut self.vars, &line)? {
                continue;
            }
            if !line.as_bytes()[0].is_ascii_alphabetic() && !line.starts_with('_') {
                self.text(&line)?;
                continue;
            }
            let (name, rest) = line.split_at(expression::name_len(&line));
            let op = name.to_ascii_lowercase();
            let rest = rest.trim();
            let args = split_args(rest);
            // Numeric fields are read before quoted resource extraction.
            let num = |i: usize, default: i32| {
                rest.split(',')
                    .nth(i)
                    .and_then(|v| argument(&self.vars, v))
                    .unwrap_or(default)
            };
            match op.as_str() {
                "end" => return Ok(false),
                "load" => {
                    let name = args[0];
                    if name.contains(['/', '\\', ':'])
                        || !name.to_ascii_lowercase().ends_with(".snr")
                    {
                        return Err(invalid());
                    }
                    // 18414 returns to the dispatch loop without setting the
                    // yield flag. Bound repeated file I/O for cyclic scripts.
                    if loads >= 16 {
                        (self.pc, self.byte_offset) = instruction;
                        return Ok(true);
                    }
                    self.load(&self.directory.join(name), g.encoding)?;
                    loads += 1;
                }
                "goto" => self.goto(rest)?,
                "if" => {
                    // 184A4 / 1F3D4 skip the line on false before checking
                    // the separator or resolving the destination.
                    let mut parts = rest.splitn(2, ',');
                    if expression::evaluate(&self.vars, parts.next().ok_or_else(invalid)?)? != 0 {
                        self.goto(parts.next().ok_or_else(invalid)?)?;
                    }
                }
                "wait" => {
                    self.delay = num(0, 1).max(0) as u32;
                    if self.delay != 0 {
                        self.delay -= 1;
                        return Ok(true);
                    }
                }
                "select" => {
                    g.state.set(2, 0)?;
                    if g.state.get(86)? != 0 {
                        (self.pc, self.byte_offset) = instruction;
                        return Ok(true);
                    }
                    let destination = rest
                        .split_ascii_whitespace()
                        .next()
                        .ok_or_else(invalid)?
                        .to_ascii_lowercase();
                    if !self.vars.contains_key(&destination) {
                        return Err(invalid());
                    }
                    g.options = self.choice()?;
                    g.choice = 0;
                    g.stage_choices()?;
                    if g.story_choices.is_empty() {
                        g.prepare_choices()?;
                    } else {
                        g.state.set(140, 0)?;
                        g.start_story_choices()?;
                    }
                    self.selection = Some(destination);
                    return Ok(true);
                }
                "textmode" => {
                    let mode = i32::from(num(0, 0) == 1);
                    if self.change_window(g, mode)? {
                        (self.pc, self.byte_offset) = instruction;
                        return Ok(true);
                    }
                }
                "timedisp" => {
                    // N 17B48 / D 1EA08 reset each invalid component independently.
                    let hour = num(0, 0);
                    let minute = num(1, 0);
                    g.request_clock(
                        if (0..24).contains(&hour) { hour } else { 0 },
                        if (0..60).contains(&minute) { minute } else { 0 },
                    )?;
                }
                "calender" => {
                    // 17DF0 / 1ECF0 wait before reading the arguments. The
                    // closing phases use only the date and the layer state.
                    let phase = g.state.get(90)?;
                    if phase == 1 {
                        (self.pc, self.byte_offset) = instruction;
                        return Ok(true);
                    }
                    g.state.set(250, num(1, 1))?;
                    g.state.set(251, num(2, 1))?;
                    let file = if matches!(phase, 2 | 3) {
                        &[][..]
                    } else {
                        let id = usize::try_from(num(0, 0)).map_err(|_| invalid())?;
                        if self.calendars.is_empty() {
                            self.calendars =
                                super::companion::find(&g.source, Self::calendar_files)
                                    .ok_or_else(invalid)?;
                        }
                        self.calendars.get(id).ok_or_else(invalid)?.as_slice()
                    };
                    if g.calendar_step(file)? {
                        (self.pc, self.byte_offset) = instruction;
                    }
                    return Ok(true);
                }
                "effect" | "effectoff" => g.effect(op == "effect", num(0, 0))?,
                "playbgm" => {
                    // 16A58 / 1D8F8: accepted indices are already native.
                    let id = num(0, 0);
                    if (1..=22).contains(&id)
                        && let Some(cancel) = cancel
                        && let Err(e) = g.audio.play_music(id as u8, cancel)
                    {
                        g.audio_failure = Some(e.kind());
                    }
                }
                "stopbgm" | "playse" | "stopse" | "playvoice" => {
                    if let Some(cancel) = cancel {
                        let code = match op.as_str() {
                            "stopbgm" => 0x1007,
                            "playse" => 0x1008,
                            "stopse" => 0x1009,
                            _ => 0x100b,
                        };
                        let sound = if code == 0x1008 {
                            format!("SE{:03}", num(0, 0))
                        } else {
                            args[0].to_owned()
                        };
                        let param = num(1, 1);
                        if !(code == 0x100b && g.skipping())
                            && let Err(e) = g.audio.cue(code, &[param], &[sound.as_bytes()], cancel)
                        {
                            g.audio_failure = Some(e.kind())
                        }
                    }
                }
                "movebg" => {
                    let speed = match num(0, 2) {
                        0 => 8,
                        2 => 32,
                        _ => 16,
                    };
                    let target = match num(1, 0) {
                        n @ 0..=3 => n,
                        _ => 0,
                    };
                    // 15D7C / 1CA37 rewind only when an axis still
                    // needs another step. Re-read variable operands then.
                    if g.pan_background(target, speed)? {
                        (self.pc, self.byte_offset) = instruction;
                        return Ok(true);
                    }
                }
                "dispbg" | "clrbg" | "dispcha" | "dispcha2" | "clrcha" | "clrcha2" | "movecha" => {
                    let mut lighting = super::Lighting::Day;
                    let bounded = |n: i32, max: i32, fallback: i32| {
                        if (0..=max).contains(&n) { n } else { fallback }
                    };
                    let (code, values, names) = match op.as_str() {
                        "dispbg" => {
                            let transition = bounded(num(1, 0), 8, 0);
                            let speed = bounded(num(2, 2), 3, 2);
                            let target = bounded(num(3, 0), 3, 0);
                            (
                                0x100c,
                                vec![target, transition, speed],
                                vec![args[0].to_owned()],
                            )
                        }
                        "clrbg" => (
                            0x100f,
                            vec![
                                bounded(num(2, 0), 1, 0),
                                bounded(num(0, 0), 8, 0),
                                bounded(num(1, 2), 3, 2),
                            ],
                            vec![],
                        ),
                        "dispcha" | "dispcha2" => {
                            let paired = op == "dispcha2";
                            let mut names = vec![args.get(1).ok_or_else(invalid)?.to_string()];
                            if paired {
                                names.insert(0, args[0].to_owned())
                            }
                            lighting = match num(2, 0) {
                                1 => super::Lighting::Dusk,
                                2 => super::Lighting::Night,
                                _ => super::Lighting::Day,
                            };
                            let pos = bounded(num(3, 1), 2, if paired { 0 } else { 1 });
                            let effect = bounded(num(4, 3), 3, 3);
                            if paired {
                                (0x1014, vec![pos, effect], names)
                            } else {
                                (0x1011, vec![bounded(num(0, 0), 1, 0), pos, effect], names)
                            }
                        }
                        "clrcha" => (
                            0x1012,
                            vec![bounded(num(0, 0), 1, 0), bounded(num(1, 1), 2, 1)],
                            vec![],
                        ),
                        "clrcha2" => (0x1015, vec![bounded(num(0, 1), 3, 3)], vec![]),
                        _ => (
                            0x1013,
                            vec![bounded(num(0, 0), 1, 0), bounded(num(1, 0), 2, 1)],
                            vec![],
                        ),
                    };
                    let refs: Vec<_> = names.iter().map(String::as_bytes).collect();
                    match g.request_layers(code, &values, &refs, Some(lighting))? {
                        LayerStep::Retry => {
                            (self.pc, self.byte_offset) = instruction;
                            return Ok(true);
                        }
                        LayerStep::Yield => return Ok(true),
                        LayerStep::Continue => {}
                    }
                }
                _ => return Err(invalid()),
            }
        }
        Err(invalid())
    }
}
use std::sync::atomic::Ordering as AtomicOrdering;
impl Game {
    pub(super) fn tick_append(
        &mut self,
        advance: bool,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<()> {
        if self.controls.panel != Panel::Story || self.state.get(139)? != 1 {
            return Ok(());
        }
        let Some(mut program) = self.append.take() else {
            self.state.set(2, 0)?;
            return self.state.set(139, 255);
        };
        match program.tick(self, advance, cancel) {
            Ok(true) => {
                self.append = Some(program);
                self.waiting = true;
                return Ok(());
            }
            Ok(false) =>
            {
                #[cfg(debug_assertions)]
                if std::env::var_os("KID_APPEND_TRACE").is_some() {
                    eprintln!("SC3 append ended");
                }
            }
            Err(e) => {
                let line = program
                    .source_lines
                    .get(program.pc.saturating_sub(1))
                    .copied()
                    .unwrap_or_default();
                eprintln!("KID append stopped at source line {line}: {e}");
                self.state.set(2, 0)?
            }
        }
        self.state.set(139, 255)?;
        self.state.set_flag(6, false);
        self.state.set_flag(7, false);
        self.options.clear();
        self.story_choices.clear();
        self.choice_committed = false;
        self.panel = None;
        self.message.clear();
        self.reveal = Default::default();
        Ok(())
    }
}
