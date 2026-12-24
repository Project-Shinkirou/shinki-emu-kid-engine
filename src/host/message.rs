use super::audio::Audio;
use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;

/// A message is resumed after its own wait command. The VM must not
/// dispatch the next instruction until the pending tail is consumed.
#[derive(Default)]
pub(super) struct Message {
    pub window: u8,
    pub speed: Option<u8>,
    sync_interval: usize,
    pub unvoiced: bool,
    retained_table_prompt: bool,
    pub input_wait: bool,
    pub animation: Option<u8>,
    reveal: Reveal,
    windows: std::collections::BTreeMap<u8, Window>,
    active: Window,
    tail: VecDeque<Part>,
    pub voice_wait: bool,
    pub ticks: usize,
}
pub(super) struct Window {
    pub visible: String,
    opacity: std::collections::BTreeMap<usize, u8>,
    pub centered: bool,
    pub size: u16,
    pub color: u8,
    pub mode: u8,
    pub hiding: bool,
    pub hidden: bool,
    pub message_id: Option<u16>,
    pub kind: u16,
    pub origin: [i32; 2],
    extent: [i32; 2],
    cursor: [i32; 2],
    wrap: i32,
}
impl Default for Window {
    fn default() -> Self {
        Self {
            visible: String::new(),
            opacity: Default::default(),
            centered: false,
            size: 100,
            color: 0,
            mode: 0,
            hiding: false,
            hidden: false,
            message_id: None,
            kind: 0,
            origin: [24, 210],
            extent: [432, 72],
            cursor: [-1, -1],
            wrap: 432,
        }
    }
}
impl std::ops::Deref for Message {
    type Target = Window;
    fn deref(&self) -> &Window {
        &self.active
    }
}
impl std::ops::DerefMut for Message {
    fn deref_mut(&mut self) -> &mut Window {
        &mut self.active
    }
}
impl Message {
    // 1AE90 and 1BC60 consult window zero even if another window
    // currently receives text (61D9 mode and 6200 color).
    pub(super) fn primary(&self) -> &Window {
        self.windows.get(&0).unwrap_or(&self.active)
    }
    pub fn select_window(&mut self, id: u8) {
        if id != self.window {
            let next = self.windows.remove(&id).unwrap_or_default();
            self.windows
                .insert(self.window, std::mem::replace(&mut self.active, next));
            self.window = id;
            if id != 0 {
                self.hidden = true;
            }
        }
    }
    pub fn set_mode(&mut self, mode: u8) {
        self.mode = mode;
        let (origin, extent, wrap) = match mode {
            4 => ([164, 210], [432, 72], 400),
            6..=8 => ([226, 308], [-1, -1], 300),
            _ => ([24, 210], [432, 72], 432),
        };
        self.origin = origin;
        self.extent = extent;
        self.wrap = wrap;
    }
    pub fn geometry(&mut self, op: u8, bytes: &[u8]) {
        let pair = std::array::from_fn(|i| {
            i32::from(i16::from_le_bytes([bytes[4 + i * 2], bytes[5 + i * 2]]))
        });
        match op {
            0x14 => self.origin = pair,
            0x15 => self.extent = pair,
            0x18 => self.cursor = pair,
            _ => unreachable!(),
        }
    }
    pub fn paint(
        &self,
        pixels: &mut [u8],
        font: &mut super::font::Face,
        window_alpha: u8,
        window_lift: i32,
        dialogue: Option<&[super::image::Image; 2]>,
        speaker_plate: Option<&[super::image::Image; 2]>,
    ) -> std::io::Result<()> {
        for window in self.windows.values().chain([&self.active]) {
            if window.hidden || window.visible.is_empty() {
                continue;
            }
            let size = (16 * i32::from(window.size) / 100).clamp(8, 64);
            let spacing = size + 2;
            let [mut x, mut y] = window.origin;
            let [mut width, mut height] = window.extent;
            if width == -1 {
                width = window
                    .visible
                    .lines()
                    .map(|l| l.chars().count())
                    .max()
                    .unwrap_or_default()
                    .min(480) as i32
                    * size;
                width = width.min(window.wrap);
                height = window.visible.lines().count().min(272) as i32 * spacing;
            }
            if x == -1 {
                x = (480 - width) / 2;
                y = (272 - height) / 2;
            }
            if width <= 0 || height <= 0 {
                continue;
            }
            // O11. The standard story surface moves with its text and name.
            // Custom script windows retain their authored coordinates.
            let lift = if window.origin == [24, 210] && window.extent == [432, 72] {
                window_lift.clamp(0, 200)
            } else {
                0
            };
            y -= lift;
            let right = (x + width).clamp(0, 480);
            let bottom = (y + height).clamp(0, 272);
            let left = x.clamp(0, 480);
            let top = y.clamp(0, 272);
            if left >= right || top >= bottom {
                continue;
            }
            // The standard PSP message uses a translucent skin plus opaque rules.
            if let Some([skin, rules]) =
                dialogue.filter(|_| window.origin == [24, 210] && window.extent == [432, 72])
            {
                let top = if skin.h == 88 { 192 } else { 202 } - lift;
                y = top + 8;
                skin.region(
                    pixels,
                    480,
                    (0, top),
                    [0, 0, 480, skin.h],
                    window_alpha.saturating_mul(2),
                );
                rules.draw(pixels, 480, 0, top);
                if size == 16 && !window.centered {
                    let (mut pen, mut line) = (x, y);
                    let mut buf = [0; 4];
                    // A mode-5 speaker label precedes the opening quotation.
                    // Keep the original string intact for history and save offsets.
                    let mut body = 0;
                    let mut narrow_quote = false;
                    if window.mode == 5
                        && let Some([fill, edge]) = speaker_plate
                        && let Some((name, _)) = window.visible.split_once('「')
                        && !name.is_empty()
                        && name.chars().all(|ch| ch.is_alphanumeric() || ch == '？')
                        && name.chars().count() <= 8
                    {
                        let run = super::handheld::StoryRun::new(font, name, 4096)?;
                        if run.width <= 136 {
                            let plate_top = top - 18;
                            fill.region(
                                pixels,
                                480,
                                (14, plate_top),
                                [0, 0, fill.w, 24],
                                window_alpha.saturating_mul(2),
                            );
                            edge.draw(pixels, 480, 14, plate_top);
                            run.draw(
                                pixels,
                                (85 - run.width / 2, plate_top + 4),
                                [255, 255, 32, 255],
                            );
                            // The Never7 English opening quote retains its
                            // origin but advances one pixel less before ASCII.
                            if skin.h == 88 && font.compact_ascii() {
                                // Account for it after drawing the quote.
                                narrow_quote = true;
                            }
                            body = name.len();
                        }
                    }
                    for (offset, ch) in window.visible[body..].char_indices() {
                        let at = offset + body;
                        if ch == '\n' {
                            pen = x;
                            line += spacing;
                            continue;
                        }
                        let glyph =
                            super::handheld::StoryRun::new(font, ch.encode_utf8(&mut buf), 4096)?;
                        if pen + glyph.width > right.min(x + window.wrap) && pen > x {
                            pen = x;
                            line += spacing;
                        }
                        if line >= bottom {
                            break;
                        }
                        let alpha = window
                            .opacity
                            .get(&at)
                            .copied()
                            .unwrap_or(128)
                            .saturating_mul(2);
                        glyph.draw(pixels, (pen, line), [255, alpha, 32, alpha]);
                        pen += glyph.width - i32::from(narrow_quote && offset == 0);
                    }
                    continue;
                }
            } else {
                for row in pixels
                    .as_chunks_mut::<1920>()
                    .0
                    .iter_mut()
                    .take(bottom as usize)
                    .skip(top as usize)
                {
                    for px in row[left as usize * 4..right as usize * 4]
                        .as_chunks_mut::<4>()
                        .0
                    {
                        for c in &mut px[..3] {
                            *c = ((u16::from(*c) * (128 - u16::from(window_alpha.min(128)))) >> 7)
                                as u8;
                        }
                    }
                }
            }
            let mut start = x;
            if window.centered {
                let widest = window
                    .visible
                    .lines()
                    .map(|l| l.chars().count())
                    .max()
                    .unwrap_or_default()
                    .min(480) as i32;
                start += ((width - size * widest) / 2).max(0);
            }
            let end = right.min(x + window.wrap);
            super::paint_lines_with_alpha(
                &mut pixels[..bottom as usize * 480 * 4],
                480,
                font,
                &window.visible,
                [start, y + size, spacing, 480 - end, size],
                |at| window.opacity.get(&at).copied().unwrap_or(128),
            )?;
        }
        Ok(())
    }
}
/// Native glyph delay is measured in sixteenths of a frame. The
/// destination indices are UTF-8 byte boundaries in Window::visible.
#[derive(Default)]
struct Reveal {
    pending: VecDeque<char>,
    index: usize,
    frame: usize,
}
impl Reveal {
    fn tick(
        &mut self,
        window: &mut Window,
        interval: usize,
        instant: bool,
        emit: &mut impl FnMut(Option<&str>),
    ) -> bool {
        if instant {
            window.opacity.clear()
        } else {
            window.opacity.retain(|_, alpha| {
                *alpha += 8;
                *alpha < 128
            });
        }
        let mut start = window.visible.len();
        while !self.pending.is_empty() {
            let due = self.index.saturating_mul(interval) >> 4;
            if !instant && due > self.frame {
                break;
            }
            let ch = self.pending.pop_front().unwrap();
            if ch == '\n' {
                if window.visible.len() > start {
                    emit(Some(&window.visible[start..]));
                }
                emit(None);
                window.visible.push(ch);
                start = window.visible.len();
                continue;
            }
            if !instant && interval != 0 {
                window.opacity.insert(window.visible.len(), 8);
            }
            window.visible.push(ch);
            self.index += 1;
        }
        if window.visible.len() > start {
            emit(Some(&window.visible[start..]));
        }
        self.frame += 1;
        !self.pending.is_empty() || !window.opacity.is_empty()
    }
}
enum Part {
    Literal(String),
    Newline,
    Clear,
    Input,
    Delay(usize),
    Voice,
    Align(bool),
    Size(u16),
}
fn digits(bytes: &[u8]) -> Option<u16> {
    let [a, b, c, ..] = bytes else { return None };
    if [a, b, c].iter().all(|x| x.is_ascii_digit()) {
        Some(u16::from(*a - b'0') * 100 + u16::from(*b - b'0') * 10 + u16::from(*c - b'0'))
    } else {
        None
    }
}
// ULJM05433 0x7739c / 0x77420. The font accepts a JIS cell
// absent from CP932. Use the ASCII alias of the same atlas index (812).
// Only match on character boundaries, never inside another pair.
pub(super) fn decode_literal(bytes: &[u8]) -> String {
    let decode = |part: &[u8]| {
        encoding_rs::SHIFT_JIS
            .decode_without_bom_handling(part)
            .0
            .into_owned()
    };
    let mut at = 0;
    let mut start = 0;
    let mut out = String::new();
    while at < bytes.len() {
        if bytes[at..].starts_with(&[0x85, 0x7c]) {
            out.push_str(&decode(&bytes[start..at]));
            out.push(']');
            at += 2;
            start = at;
        } else if matches!(bytes[at], 0x81..=0x9f | 0xe0..=0xfc) {
            at += 2;
        } else {
            at += 1;
        }
    }
    if start == 0 {
        return decode(bytes);
    }
    out.push_str(&decode(&bytes[start..]));
    out
}

fn parse(bytes: &[u8]) -> VecDeque<Part> {
    let mut out = VecDeque::new();
    let mut i = 0;
    let mut start = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if matches!(b,0x81..=0x9f|0xe0..=0xfc) {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if b != b'%' {
            i += 1;
            continue;
        }
        let rest = &bytes[i + 1..];
        let (token, len) = match rest {
            [b'N', ..] => (Part::Newline, 2),
            [b'K', ..] => (Part::Input, 2),
            [b'P' | b'p', ..] => (Part::Clear, 2),
            [b'V', ..] => (Part::Voice, 2),
            [b'O', ..] => (Part::Clear, 2),
            [b'L', mode, ..] => (Part::Align(*mode == b'C'), 3),
            [b'F', b'S' | b'E', ..] => (Part::Size(100), 3),
            [b'T', tail @ ..] if digits(tail).is_some() => {
                (Part::Delay(digits(tail).unwrap() as usize), 5)
            }
            [b'%', ..] => (Part::Literal("%".into()), 2),
            _ if digits(rest).is_some() => (Part::Size(digits(rest).unwrap()), 4),
            _ => {
                i += 1;
                continue;
            }
        };
        if start < i {
            out.push_back(Part::Literal(decode_literal(&bytes[start..i])))
        }
        out.push_back(token);
        i += len;
        start = i;
    }
    if start < bytes.len() {
        out.push_back(Part::Literal(decode_literal(&bytes[start..])))
    }
    out
}
impl Message {
    // 17EA0 obtains a voice duration in 48 kHz units, divided by
    // half the encoded length. FFFE requests a fixed six-frame interval.
    pub fn sync_voice(&mut self, length: usize, voice: u16, samples: Option<u64>, sync: bool) {
        self.unvoiced = voice == 0xffff;
        self.sync_interval = if !sync {
            0
        } else {
            match voice {
                0xffff => 0,
                0xfffe => 0x60,
                _ => {
                    (samples.unwrap_or_default().saturating_mul(960)
                        / (length / 2).max(1) as u64
                        / 44100) as usize
                }
            }
        };
    }
    pub fn queue(&mut self, bytes: &[u8], next: Option<u8>) {
        self.hidden = false;
        self.hiding = false;
        self.tail = parse(bytes);
        self.retained_table_prompt = false;
        // The lower-case page break immediately before a selection leaves
        // the prompt visible. finish_choice clears it after the transition.
        if bytes.ends_with(b"%K%p")
            && matches!(next, Some(0x25 | 0x62 | 0x72 | 0x73))
            && matches!(self.tail.back(), Some(Part::Clear))
        {
            self.tail.pop_back();
            self.retained_table_prompt = next == Some(0x73);
        }
    }
    pub fn take_choice_cue(&mut self, confirm: bool, count: usize) -> bool {
        std::mem::take(&mut self.retained_table_prompt) && confirm && count > 1 && !self.unvoiced
    }
    pub fn clear(&mut self) {
        self.visible.clear();
        self.opacity.clear();
        self.reveal = Default::default();
        self.size = 100;
        self.centered = false;
    }
    pub fn revealing(&self) -> bool {
        !self.reveal.pending.is_empty() || !self.active.opacity.is_empty()
    }
    pub fn resume(
        &mut self,
        audio: &Audio,
        fast: bool,
        default_speed: u8,
        cancel: Option<&AtomicBool>,
        mut emit: impl FnMut(Option<&str>),
    ) -> bool {
        self.input_wait = false;
        if self.voice_wait && audio.playing(2) {
            return true;
        }
        self.voice_wait = false;
        // E3A0..E3DC allow an unlocked confirm or skip to finish
        // an inline delay. The audio wait above remains independent.
        self.ticks = if fast {
            0
        } else {
            self.ticks.saturating_sub(1)
        };
        if self.ticks > 0 {
            return true;
        }
        let speed = self.speed.filter(|&n| n != 255).unwrap_or(default_speed);
        let interval = if self.sync_interval == 0 {
            usize::from(speed).saturating_sub(1) * 3
        } else {
            self.sync_interval
        };
        let instant = fast || self.animation == Some(0);
        loop {
            if cancel.is_some_and(|v| v.load(std::sync::atomic::Ordering::Acquire)) {
                return true;
            }
            if self.revealing()
                && self
                    .reveal
                    .tick(&mut self.active, interval, instant, &mut emit)
            {
                self.ticks = 1;
                return true;
            }
            let Some(p) = self.tail.pop_front() else {
                return false;
            };
            match p {
                Part::Literal(text) => {
                    self.reveal = Reveal::default();
                    self.reveal.pending.extend(text.chars());
                    while matches!(self.tail.front(), Some(Part::Newline | Part::Literal(_))) {
                        match self.tail.pop_front() {
                            Some(Part::Newline) => self.reveal.pending.push_back('\n'),
                            Some(Part::Literal(s)) => self.reveal.pending.extend(s.chars()),
                            _ => unreachable!(),
                        }
                    }
                }
                Part::Newline => {
                    emit(None);
                    self.visible.push('\n')
                }
                Part::Input => {
                    self.input_wait = true;
                    emit(None);
                    return true;
                }
                Part::Clear => {
                    emit(None);
                    self.clear()
                }
                Part::Align(center) => self.centered = center,
                Part::Size(size) => self.size = size,
                Part::Delay(n) if n != 0 => {
                    self.ticks = n;
                    return true;
                }
                Part::Voice if audio.playing(2) => {
                    self.voice_wait = true;
                    return true;
                }
                _ => {}
            }
        }
    }
}

pub(super) fn labels(bytes: &[u8]) -> Vec<String> {
    let mut lines = vec![String::new()];
    for part in parse(bytes) {
        match part {
            Part::Literal(text) => lines.last_mut().unwrap().push_str(&text),
            Part::Newline | Part::Clear | Part::Input => lines.push(String::new()),
            _ => {}
        }
    }
    lines
}

#[test]
fn retain_only_the_choice_prompt() {
    let mut message = Message::default();
    for (input, op, retained) in [
        (b"a%K%p", Some(0x73), true),
        (b"a%K%p", Some(0x62), true),
        (b"a%K%P", Some(0x73), false),
        (b"a%K%p", Some(0x19), false),
        (b"a%K%p", None, false),
        (b"a%K%O", Some(0x73), false),
    ] {
        message.queue(input, op);
        assert_eq!(matches!(message.tail.back(), Some(Part::Input)), retained);
        assert_eq!(
            message.take_choice_cue(true, 2),
            retained && op == Some(0x73)
        );
        assert!(!message.take_choice_cue(true, 2));
    }
}

#[test]
fn no_choice_cue_without_manual_voiced_choice() {
    for (unvoiced, confirm, n) in [
        (true, true, 2),
        (false, false, 2),
        (false, true, 1),
        (false, true, 0),
    ] {
        let mut m = Message::default();
        m.queue(b"a%K%p", Some(0x73));
        m.unvoiced = unvoiced;
        assert!(!m.take_choice_cue(confirm, n));
        assert!(!m.take_choice_cue(true, 2));
    }
}
