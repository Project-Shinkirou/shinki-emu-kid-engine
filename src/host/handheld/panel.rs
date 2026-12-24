//! In-game system task (24DE8). Keep its cursor independent of script choices.
use super::{Command, Player};
use std::io;

#[derive(Default)]
pub(super) struct Panel {
    open: bool,
    function: Option<usize>,
    art: Option<FunctionArt>,
    main: Option<MainArt>,
    phase: i32,
    cursor: usize,
    confirm: Option<bool>,
}
const LABELS: [&str; 11] = [
    "セーブ",
    "ロード",
    "クイックセーブ",
    "クイックロード",
    "テキストログ",
    "オプション",
    "ヘルプ",
    "Ｔｉｐｓ",
    "タイトル",
    "スキップ",
    "オートプレイ",
];
// 129784 uses the secondary menu numbering. Translate it once to
// the shared panel actions, in D-pad then face-button order.
const FUNCTIONS: [[usize; 8]; 2] = [[3, 2, 0, 1, 4, 10, 5, 9], [4, 10, 5, 9, 3, 2, 0, 1]];
const MAIN: usize = 9;
const TOP: i32 = 37;
const ROW: i32 = 22;
pub(in crate::host) struct TextRun {
    style: u8,
    pub(in crate::host) width: i32,
    glyphs: Vec<(i32, fontdue::Metrics, Vec<u8>)>,
}
impl TextRun {
    // The English patch uses a different pen advance for menu strips
    // than for prologue dialogue. Keep the glyph mask and origin intact.
    pub(super) fn choice(font: &mut super::super::font::Face, text: &str) -> io::Result<Self> {
        let mut run = Self::new(font, text, 0x1000)?;
        if font.compact_ascii() {
            let mut extra = 0;
            for ((pen, _, _), ch) in run.glyphs.iter_mut().zip(text.chars()) {
                *pen += extra;
                extra += i32::from(ch.is_ascii());
            }
            run.width += extra;
        }
        Ok(run)
    }

    pub(in crate::host) fn new(
        font: &mut super::super::font::Face,
        text: &str,
        scale: i32,
    ) -> io::Result<Self> {
        let mut width = 0;
        let mut glyphs = Vec::new();
        for ch in text.chars() {
            let (metrics, mask) = font.spaced_glyph(ch, scale, 2)?;
            glyphs.push((width, metrics, mask));
            width += metrics.advance_width.round() as i32;
        }
        Ok(Self {
            width,
            glyphs,
            style: font.handheld_style,
        })
    }
    pub(super) fn fit(&mut self, width: i32) {
        self.glyphs
            .retain(|(pen, metrics, _)| *pen + metrics.xmin + metrics.width as i32 <= width);
        self.width = self.width.min(width);
    }
    pub(in crate::host) fn draw(
        &self,
        pixels: &mut [u8],
        (left, top): (i32, i32),
        [gray, alpha, shadow, shadow_alpha]: [u8; 4],
    ) {
        self.draw_rgb(
            pixels,
            (left, top),
            [gray; 3],
            [shadow; 3],
            alpha,
            shadow_alpha,
        );
    }
    pub(super) fn draw_clipped(
        &self,
        pixels: &mut [u8],
        pos: (i32, i32),
        [gray, alpha, shadow, shadow_alpha]: [u8; 4],
        right: i32,
    ) {
        self.draw_run(
            pixels,
            pos,
            [[gray; 3], [shadow; 3]],
            [alpha, shadow_alpha],
            right,
        );
    }
    pub(super) fn draw_rgb(
        &self,
        pixels: &mut [u8],
        (left, top): (i32, i32),
        foreground: [u8; 3],
        shadow: [u8; 3],
        alpha: u8,
        shadow_alpha: u8,
    ) {
        self.draw_run(
            pixels,
            (left, top),
            [foreground, shadow],
            [alpha, shadow_alpha],
            480,
        );
    }
    fn draw_run(
        &self,
        pixels: &mut [u8],
        (left, top): (i32, i32),
        [foreground, shadow]: [[u8; 3]; 2],
        [alpha, shadow_alpha]: [u8; 2],
        right: i32,
    ) {
        // 604E8 draws scaled glyphs through 5AA2C. The eight
        // offsets at 134458 precede the foreground pass.
        for (pen, m, mask) in &self.glyphs {
            let gx = left + pen + m.xmin;
            if gx + (m.width as i32) < 0 || gx >= right {
                continue;
            }
            // 5AACC uses the top-left texture corner directly.
            let gy = top;
            for (ox, oy) in [
                (-1, -1),
                (0, -1),
                (1, -1),
                (1, 0),
                (1, 1),
                (0, 1),
                (-1, 1),
                (-1, 0),
                (0, 0),
            ] {
                // 5E2EC chooses foreground, +1/+1 shadow or full edge.
                if (ox, oy) != (0, 0)
                    && (self.style == 0 || (self.style == 1 && (ox, oy) != (1, 1)))
                {
                    continue;
                }
                let (color, weight) = if (ox, oy) == (0, 0) {
                    (foreground, alpha)
                } else {
                    (shadow, shadow_alpha)
                };
                for (i, &coverage) in mask.iter().enumerate() {
                    if coverage != 0 && gx + ox + ((i % m.width) as i32) < right {
                        let a = ((u16::from(coverage) * u16::from(weight) + 127) / 255) as u8;
                        shade(
                            pixels,
                            gx + ox + (i % m.width) as i32,
                            gy + oy + (i / m.width) as i32,
                            color,
                            a,
                        );
                    }
                }
            }
        }
    }
}

struct MainArt {
    plate: super::Image,
    labels: Vec<TextRun>,
    hints: Vec<TextRun>,
    hits: Vec<(usize, i32, i32, i32)>,
    slide: super::screens::PageSlide,
    scroll: i32,
    ticker: i32,
}
impl MainArt {
    fn load(root: &std::path::Path, font: &mut super::super::font::Face) -> io::Result<Self> {
        use crate::invalid;
        let data = super::boot_data(root)?;
        let (labels, hints) = menu_strings(&data).ok_or_else(invalid)?;
        let bundle = super::screens::bundle(root, b"GAME.BIP")?.ok_or_else(invalid)?;
        let plate = super::screens::picture(&bundle, 20)?;
        let runs = |font: &mut super::super::font::Face, texts: Vec<String>, scale| {
            texts
                .iter()
                .map(|text| TextRun::new(font, text, scale))
                .collect::<io::Result<Vec<_>>>()
        };
        Ok(Self {
            plate,
            labels: runs(font, labels, 0xd99)?,
            hints: runs(font, hints, 0x1000)?,
            hits: Vec::new(),
            slide: Default::default(),
            scroll: 0,
            ticker: 0,
        })
    }

    fn paint(&mut self, pixels: &mut [u8], cursor: usize, can_write: bool, frame: u32) {
        let y = self.slide.step_toward(0, 6);
        let shade_level = expand(((128 + y) / 2).clamp(0, 64) as u8);
        for px in pixels.as_chunks_mut::<4>().0 {
            for c in &mut px[..3] {
                *c = ((u16::from(*c) * u16::from(255 - shade_level) + 127) / 255) as u8;
            }
        }
        self.plate.region(
            pixels,
            480,
            (200, y),
            [0, 0, self.plate.w, self.plate.h],
            255,
        );
        // 24868 resets the focus before every 2487C call.
        let width = self.labels[cursor].width;
        super::focus::Focus::default().draw(
            pixels,
            [314 - width, y + 39, width + 8, 18],
            [0, 255, 255],
            frame,
        );
        self.hits.clear();
        // 248CC..24ACC wrap nine titles over an elliptical arc. Extra
        // rows enter and leave at the two ends during cursor motion.
        for n in 0..MAIN + 3 {
            let distance = n as i32 * 18 + self.scroll * 18 / 128;
            let fade = (distance - 18).min(198 - distance).clamp(0, 18);
            if fade == 0 {
                continue;
            }
            let id = (cursor + n + MAIN - 4) % MAIN;
            let label = &self.labels[id];
            let phase = 0x638d + n as i32 * 0x71c + self.scroll * 1820 / 128;
            let left = 452 + super::motion::wave(phase, true) * 134 / 65536 - label.width;
            let top = y + distance - 22 - 9;
            let alpha = expand((fade * 128 / 18) as u8);
            let gray = if !can_write && matches!(id, 0 | 2) {
                24
            } else {
                128
            };
            let color = expand(if id == cursor { gray } else { gray / 2 });
            self.hits.push((id, left, top, label.width));
            label.draw(pixels, (left, top), [color, alpha, 32, alpha]);
        }
        self.scroll -= self.scroll.signum() * 8;
        let hint = &self.hints[cursor];
        hint.draw(pixels, (480 - self.ticker, 252), [255, 255, 32, 255]);
        self.ticker = (self.ticker + 1) % (480 + hint.width);
    }
}

// Resolve data pointers inside file-backed ELF32 segments only. The nine
// save gates precede nine descriptions, a format string and the label list.
fn menu_strings(data: &[u8]) -> Option<(Vec<String>, Vec<String>)> {
    use crate::word;
    let segments = super::boot_segments(data)?;
    let text = |addr: usize| {
        let bytes = segments.iter().find_map(|seg| {
            if word(seg) != 1 {
                return None;
            }
            let delta = addr.checked_sub(word(&seg[8..]))?;
            let len = word(&seg[16..]).checked_sub(delta)?.min(1024);
            let at = word(&seg[4..]).checked_add(delta)?;
            data.get(at..at.checked_add(len)?)
        })?;
        let end = bytes.iter().position(|&v| v == 0)?;
        if end == 0 {
            return None;
        }
        encoding_rs::SHIFT_JIS
            .decode_without_bom_handling_and_without_replacement(&bytes[..end])
            .map(|s| s.into_owned())
    };
    let mut found = None;
    for row in data.as_chunks::<4>().0.windows(29) {
        if row[0] != [0; 4]
            || row[2] != 1u32.to_le_bytes()
            || !(0..MAIN).all(|i| word(&row[2 * i]) == usize::from(!matches!(i, 0 | 2)))
        {
            continue;
        }
        let Some(list) = text(word(&row[28])) else {
            continue;
        };
        let labels: Vec<_> = list.split("%N").map(str::to_owned).collect();
        if labels.len() != MAIN || labels.iter().any(String::is_empty) {
            continue;
        }
        let hints = row[18..27]
            .iter()
            .map(|v| text(word(v)))
            .collect::<Option<Vec<_>>>()?;
        if found.replace((labels, hints)).is_some() {
            return None;
        }
    }
    found
}

struct Button {
    icon: super::Image,
    x: i32,
    y: i32,
    direction: usize,
}
struct FunctionArt {
    buttons: Vec<Button>,
    actions: [[usize; 8]; 2],
}
impl FunctionArt {
    fn load(root: &std::path::Path) -> io::Result<Self> {
        use crate::invalid;
        let data = super::boot_data(root)?;
        // Two rows of eight action indices precede the eight 20-byte
        // button descriptors. Match controller masks, not a build RVA.
        let words = data.as_chunks::<4>().0;
        let masks = [16, 64, 128, 32, 4096, 16384, 32768, 8192];
        let mut candidates = words.windows(56).filter(|w| {
            w[17] == 16u32.to_le_bytes()
                && w[16..]
                    .as_chunks::<5>()
                    .0
                    .iter()
                    .zip(masks)
                    .all(|(b, mask)| {
                        u32::from_le_bytes(b[1]) == mask
                            && u32::from_le_bytes(b[2]) < 480
                            && u32::from_le_bytes(b[3]) < 272
                            && u32::from_le_bytes(b[4]) < 4
                    })
                && w[..16].iter().all(|v| u32::from_le_bytes(*v) < 11)
        });
        let table = candidates.next().ok_or_else(invalid)?;
        if candidates.next().is_some() {
            return Err(invalid());
        }
        let mut actions = [[0; 8]; 2];
        for (out, raw) in actions.iter_mut().flatten().zip(table) {
            *out = [0, 1, 2, 3, 5, 6, 7, 8, 9, 10, 4][u32::from_le_bytes(*raw) as usize];
        }
        let bundle = super::screens::bundle(root, b"GAME.BIP")?.ok_or_else(invalid)?;
        let mut buttons = Vec::with_capacity(8);
        for row in table[16..].as_chunks::<5>().0 {
            let icon = super::screens::picture(&bundle, u32::from_le_bytes(row[0]) as usize)?;
            if icon.w > 128 || icon.h > 128 {
                return Err(invalid());
            }
            buttons.push(Button {
                icon,
                x: i32::from_le_bytes(row[2]),
                y: i32::from_le_bytes(row[3]),
                direction: u32::from_le_bytes(row[4]) as usize,
            });
        }
        Ok(Self { buttons, actions })
    }
}
// 71960 and 73D98 expand the guest's 0..128 channels to 0..255.
fn expand(value: u8) -> u8 {
    value.saturating_mul(2)
}

fn shade(pixels: &mut [u8], x: i32, y: i32, rgb: [u8; 3], alpha: u8) {
    if !(0..480).contains(&x) || !(0..272).contains(&y) {
        return;
    }
    let pos = (y * 480 + x) as usize * 4;
    let a = u16::from(alpha);
    for (c, gray) in pixels[pos..pos + 3].iter_mut().zip(rgb) {
        *c = ((u16::from(*c) * (255 - a) + u16::from(gray) * a + 127) / 255) as u8;
    }
}

// 25780 and 25D10 connect the button center to the near end of a
// twelve-pixel gradient strip. The left label reverses the strip.
fn connector(
    pixels: &mut [u8],
    (x, y): (i32, i32),
    left: i32,
    bottom: i32,
    width: i32,
    reverse: bool,
    alpha: u8,
) {
    let dx = left + if reverse { width } else { 0 } - x;
    let dy = bottom - y;
    let steps = dx.abs().max(dy.abs()).max(1);
    for i in 0..=steps {
        shade(
            pixels,
            x + (dx * i).div_euclid(steps),
            y + (dy * i).div_euclid(steps),
            [255; 3],
            alpha,
        );
    }
    for row in 0..12 {
        let a = ((2 * row + 1) * i32::from(alpha) / 24) as u8;
        for col in 0..width {
            shade(pixels, left + col, bottom - 12 + row, [255; 3], a);
        }
    }
}

impl Panel {
    fn actions(&self, side: usize) -> &[usize; 8] {
        self.art
            .as_ref()
            .map_or(&FUNCTIONS[side], |art| &art.actions[side])
    }
}

impl Player {
    #[cfg(any(test, debug_assertions))]
    pub(super) fn panel_trace(&self) -> String {
        format!(
            "{}-{}-{}-{}-{}-{}-{}",
            self.panel.cursor,
            self.panel
                .main
                .as_ref()
                .map_or(0, |main| main.slide.position()),
            self.panel.confirm.is_some(),
            self.locks.menu,
            self.keys_locked(),
            self.caption.is_some(),
            self.panel_enabled(0)
        )
    }
    pub(crate) fn panel_open(&self) -> bool {
        self.panel.open
    }
    pub(crate) fn panel_animating(&self) -> bool {
        if self.panel.open && !self.function_open() {
            return self.panel.main.is_some() && self.panel.confirm.is_none();
        }
        self.function_open() && self.panel.art.is_some() && self.panel.phase <= 60
    }
    pub(crate) fn function_open(&self) -> bool {
        self.panel.function.is_some()
    }
    // The prologue can open the panel before the first resumable command.
    // A previous session's quick slots cannot supply a new story checkpoint.
    fn can_write_slot(&self) -> bool {
        self.vm.registers.read(0x6003) == 0 && self.has_save_point()
    }

    #[cfg(test)]
    pub(super) fn ordinary_save_ready(&self) -> bool {
        !self.panel_open()
            && !self.tracing()
            && self.quick.selected.is_none()
            && !self.keys_locked()
            && self.caption.is_none()
            && self.waiting == 0
            && self.locks.menu != 2
            && self.panel_enabled(0)
    }

    fn panel_enabled(&self, id: usize) -> bool {
        match id {
            // 24FB0 gates both writes. CF2D4 and CF334 dispatch
            // only ordinary save through the extra mode-1 check.
            0 | 2 => self.can_write_slot() && (id != 0 || self.locks.menu != 1),
            8 => self.has_title,
            _ => true,
        }
    }
    pub(super) fn panel_input(
        &mut self,
        cmd: Option<Command>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<Option<Command>> {
        let idle = Some(Command::Move(0));
        let feedback = |player: &mut Self, id| {
            if let Some(cancel) = cancel {
                player.system_feedback(id, cancel);
            }
        };
        if !self.panel.open {
            let cmd = self.story_button(cmd);
            if matches!(cmd, Some(Command::Icon(0))) {
                return Ok(idle);
            }
            if !matches!(cmd, Some(Command::Cancel | Command::Icon(_)))
                || self.tracing()
                || self.quick.selected.is_some()
                || self.keys_locked()
                || self.caption.is_some()
                || self.waiting != 0
            {
                return Ok(cmd);
            }
            if self.locks.menu == 2 {
                feedback(self, 11);
                return Ok(idle);
            }
            feedback(self, 6);
            if let Some(Command::Icon(side)) = cmd {
                if self.panel.art.is_none()
                    && let Some(root) = self.movie_root.parent()
                {
                    self.panel.art = FunctionArt::load(root).ok();
                }
                self.panel.phase = 0;
                self.panel.function = Some(usize::from(side < 0));
            } else {
                self.cancel_skip();
                if self.panel.main.is_none()
                    && let Some(root) = self.movie_root.parent()
                {
                    self.panel.main = MainArt::load(root, &mut self.font).ok();
                }
                if let Some(main) = &mut self.panel.main {
                    main.slide = super::screens::PageSlide::at(-128);
                    main.scroll = 0;
                    main.ticker = 352;
                }
            }
            self.panel.open = true;
            return Ok(idle);
        }
        // 24EE4 only enters the interactive state when the opening
        // offset reaches zero. Function overlays use a separate timer.
        if self.panel.function.is_none()
            && self
                .panel
                .main
                .as_ref()
                .is_some_and(|art| art.slide.position() != 0)
        {
            return Ok(idle);
        }
        if let Some(yes) = self.panel.confirm {
            let answer = match cmd {
                Some(Command::Move(d)) if d != 0 => {
                    feedback(self, 4);
                    self.panel.confirm = Some(!yes);
                    return Ok(idle);
                }
                Some(Command::Advance) => yes,
                Some(Command::Click(x, 144..172)) if (144..336).contains(&x) => x < 240,
                Some(Command::Cancel) => false,
                _ => return Ok(idle),
            };
            feedback(self, if answer { 5 } else { 2 });
            self.panel.confirm = None;
            if answer {
                if self.settings.quick_mask & 4 != 0 {
                    self.checkpoint()?
                }
                self.suspend_to_title();
                if self.progress_path.is_some()
                    && let Err(e) = self.persist_slots(None)
                {
                    eprintln!("KID resume save failed: {e}");
                }
                self.audio.stop_all();
                self.ended = true;
            }
            return Ok(idle);
        }
        let function = self.panel.function;
        let id = if let Some(side) = function {
            let index = match cmd {
                Some(Command::Icon(0)) => {
                    self.panel.function = None;
                    self.panel.open = false;
                    feedback(self, 2);
                    return Ok(idle);
                }
                Some(Command::Move(d)) if d != 0 => usize::from(d > 0),
                Some(Command::Horizontal(d)) if d != 0 => 2 + usize::from(d > 0),
                Some(Command::Hide) => 4,
                Some(Command::Cancel) => 5,
                Some(Command::ToggleSkip) => 6,
                Some(Command::Advance) => 7,
                _ => return Ok(idle),
            };
            self.panel.actions(side)[index]
        } else {
            match cmd {
                Some(Command::Start) if self.settings.start_skips => return Ok(idle),
                Some(Command::Cancel | Command::Start) => {
                    feedback(self, 2);
                    self.panel.open = false;
                    return Ok(idle);
                }
                Some(Command::Move(d)) => {
                    if d != 0 {
                        feedback(self, 4);
                        if let Some(main) = &mut self.panel.main {
                            main.scroll = d.signum() * 128;
                            main.ticker = 352;
                        }
                    }
                    self.panel.cursor =
                        (self.panel.cursor as i32 + d).rem_euclid(MAIN as i32) as usize;
                    return Ok(idle);
                }
                Some(Command::Click(x, y)) if self.panel.main.is_some() => {
                    let Some(&(id, _, _, _)) = self.panel.main.as_ref().and_then(|main| {
                        main.hits.iter().find(|&&(_, left, top, width)| {
                            (left - 6..left + width + 6).contains(&x)
                                && (top..top + 18).contains(&y)
                        })
                    }) else {
                        return Ok(idle);
                    };
                    self.panel.cursor = id;
                }
                Some(Command::Click(138..342, y))
                    if (TOP..TOP + ROW * MAIN as i32).contains(&y) =>
                {
                    self.panel.cursor = ((y - TOP) / ROW) as usize
                }
                Some(Command::Advance) => {}
                _ => return Ok(idle),
            }
            self.panel.cursor
        };
        if !self.panel_enabled(id) {
            feedback(self, 11);
            return Ok(idle);
        }
        if matches!(id, 9 | 10) {
            let toggle = if id == 9 {
                Command::ToggleSkip
            } else {
                Command::Auto
            };
            if !self.options.is_empty()
                || self.locks.skip != 0
                || (id == 9 && !self.can_toggle_skip())
            {
                feedback(self, 11);
                return Ok(idle);
            }
            self.panel.function = None;
            self.panel.open = false;
            let active = if id == 9 {
                self.skip_toggled()
            } else {
                self.auto_active()
            };
            feedback(self, if active { 2 } else { 10 });
            return Ok(Some(toggle));
        }
        if function.is_some() {
            self.panel.function = None;
            self.panel.open = false;
        }
        feedback(self, if id == 2 { 7 } else { 5 });
        match id {
            0 | 1 => self.open_slots(id == 0, false),
            2 => {
                self.checkpoint()?;
                self.panel.open = false;
            }
            3 if self.locks.menu != 2 => self.open_slots(false, true),
            4 => {
                self.panel.open = false;
                self.open_trace();
            }
            5 => self.begin_settings(),
            6 => self.begin_help()?,
            7 => self.begin_tips()?,
            8 => self.panel.confirm = Some(false),
            _ => self.missing.record("system menu action", id as u16, None),
        }
        Ok(idle)
    }
    fn paint_functions(&mut self, pixels: &mut [u8], side: usize) -> io::Result<()> {
        let phase = self.panel.phase.min(60);
        self.panel.phase = if phase == 60 { 61 } else { (phase + 8).min(60) };
        let art = self.panel.art.as_ref().ok_or_else(crate::invalid)?;
        // 25E5C / 26080 move the two layouts in opposite directions.
        let offset = super::motion::wave(phase * 16384 / 60, true) * 10 / 65536
            * if side == 0 { 1 } else { -1 };
        let opacity = (phase * 128 / 60) as u8;
        for (button, &action) in art.buttons.iter().zip(&art.actions[side]) {
            let (dx, dy) = [(0, offset), (0, -offset), (offset, 0), (-offset, 0)][button.direction];
            let (x, y) = (button.x + 12 + dx, button.y - 32 + dy);
            let icon = &button.icon;
            // Keep both write indicators consistent with the available checkpoint.
            let gray = if matches!(action, 0 | 2) && !self.can_write_slot() {
                expand(32)
            } else {
                expand(128)
            };
            let alpha = expand(opacity);
            icon.modulated_region(
                pixels,
                480,
                (x, y),
                [0, 0, icon.w, icon.h],
                [gray, gray, gray, alpha],
            );
            let run = TextRun::new(&mut self.font, LABELS[action], 0xe66)?;
            let width = run.width;
            let (w, h) = (icon.w as i32, icon.h as i32);
            let (left, top) = match button.direction {
                0 => (x - (width - w) / 2, y - 28),
                1 => (x - (width - w) / 2, y + h + 4),
                2 => (x - width - 4, y + (h - 24) / 2),
                _ => (x + w + 4, y + (h - 24) / 2),
            };
            run.draw(pixels, (left, top), [gray, alpha, 0, expand(opacity / 2)]);
            connector(
                pixels,
                (x + w / 2, y + h / 2),
                left,
                top + 26,
                width,
                button.direction == 2,
                alpha,
            );
        }
        Ok(())
    }
    pub(super) fn paint_panel(&mut self, pixels: &mut [u8]) -> io::Result<()> {
        if !self.panel.open {
            return Ok(());
        }
        if let Some(side) = self.panel.function
            && self.panel.art.is_some()
        {
            return self.paint_functions(pixels, side);
        }
        let writable = self.can_write_slot();
        if self.panel.confirm.is_none()
            && self.panel.function.is_none()
            && let Some(main) = &mut self.panel.main
        {
            for run in main.labels.iter_mut().chain(&mut main.hints) {
                run.style = self.font.handheld_style;
            }
            main.paint(pixels, self.panel.cursor, writable, self.display_frame);
            return Ok(());
        }
        for (y, row) in pixels.as_chunks_mut::<1920>().0.iter_mut().enumerate() {
            for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let focus = if self.function_open() {
                    false
                } else if let Some(yes) = self.panel.confirm {
                    (144..172).contains(&y) && (144..336).contains(&x) && (x < 240) == yes
                } else {
                    let top = TOP as usize + self.panel.cursor * ROW as usize;
                    (top..top + ROW as usize).contains(&y) && (138..342).contains(&x)
                };
                for (v, tint) in
                    px[..3]
                        .iter_mut()
                        .zip(if focus { [28, 86, 134] } else { [6, 16, 32] })
                {
                    *v = *v / 4 + tint;
                }
            }
        }
        let mut line = |text: &str, x: i32, y: i32| {
            super::super::paint_lines(pixels, 480, &mut self.font, text, [x, y, ROW, 24, 15])
        };
        if let Some(side) = self.panel.function {
            for (index, key) in ["↑", "↓", "←", "→", "F2", "Esc", "F3", "Enter"]
                .iter()
                .enumerate()
            {
                let action = FUNCTIONS[side][index];
                let text = format!("{key}  {}", LABELS[action]);
                line(
                    &text,
                    20 + (index / 4) as i32 * 228,
                    88 + (index % 4) as i32 * 32,
                )?;
            }
        } else if self.panel.confirm.is_some() {
            line("タイトルに戻ります。よろしいですか？", 98, 124)?;
            line("はい", 176, 164)?;
            line("いいえ", 268, 164)?;
        } else {
            for (i, label) in LABELS[..MAIN].iter().enumerate() {
                line(label, 155, TOP + 17 + i as i32 * ROW)?;
            }
        }
        Ok(())
    }
}
