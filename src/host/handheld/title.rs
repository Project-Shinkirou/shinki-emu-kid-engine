//! PSP menu layout and transitions. The background comes from the init
//! directory and the labels are regions of the archive's menu sheet.
use super::{Command, Directory, Image, Player, invalid};
use std::{io, path::Path, sync::atomic::AtomicBool};

// Descriptor lists 12D4D0 and UV rows 12D5BC. Each list starts after
// the non-selectable separator, so the first visible item has slot 1.
const PAGES: [&[usize]; 4] = [
    &[0, 1, 2, 3, 4],
    &[26, 9, 10, 11, 12],
    &[13, 14, 15],
    &[19, 16, 17, 18, 22],
];
const ROWS: [usize; 27] = [
    0, 1, 2, 3, 4, 23, 31, 32, 33, 6, 7, 16, 20, 8, 9, 10, 11, 18, 12, 13, 14, 28, 19, 22, 29, 32,
    5,
];

struct Layout {
    pages: [Vec<usize>; 4],
    rows: Vec<usize>,
}
impl Default for Layout {
    fn default() -> Self {
        Self {
            pages: PAGES.map(|page| page.to_vec()),
            rows: ROWS.to_vec(),
        }
    }
}
impl Layout {
    // 3FFF8 resolves page pointers relative to the data segment.
    // Locate the descriptor block by the shared separator and texture
    // member sequence, and reject ambiguous or out-of-sheet layouts.
    fn read(data: &[u8], height: usize) -> Option<Self> {
        use crate::word;
        let mut found = None;
        for seg in super::boot_segments(data)? {
            if word(seg) != 1 {
                continue;
            }
            let at = word(&seg[4..]);
            let bytes = data.get(at..at.checked_add(word(&seg[16..]))?)?;
            for (i, block) in bytes.as_chunks::<4>().0.windows(68).enumerate() {
                if !(1..=6).contains(&word(&block[0]))
                    || !(4 * i + 48..4 * i + 132).contains(&word(&block[1]))
                {
                    continue;
                }
                if !(0..13).all(|j| word(&block[34 + j * 2]) == j) {
                    continue;
                }
                let mut pages: [Vec<usize>; 4] = Default::default();
                let mut valid = true;
                for (page, pair) in pages.iter_mut().zip(block.as_chunks::<2>().0) {
                    let n = word(&pair[0]);
                    let pos = word(&pair[1]);
                    if !(1..=6).contains(&n)
                        || !(4 * i + 48..4 * i + 132).contains(&pos)
                        || pos >= bytes.len()
                        || n >= bytes.len() - pos
                        || bytes[pos] != 34
                    {
                        valid = false;
                        break;
                    }
                    page.extend(bytes[pos + 1..=pos + n].iter().map(|&id| usize::from(id)));
                }
                if !valid {
                    continue;
                }
                let rows: Vec<_> = bytes[i * 4 + 236..i * 4 + 271]
                    .iter()
                    .map(|&r| usize::from(r))
                    .collect();
                if pages
                    .iter()
                    .flatten()
                    .any(|&id| id >= rows.len() || rows[id] >= height / 16)
                    || rows[20] >= height / 16
                {
                    continue;
                }
                if found.replace(Self { pages, rows }).is_some() {
                    return None;
                }
            }
        }
        found
    }
}

enum Transition {
    Prompt(u16),
    Flash(u8),
    Opening,
    Ready,
    Closing(usize),
    Leaving(usize, u8),
    Returning(u8),
    FadeOut(u8),
    Attract,
    FadeIn(u8),
}

pub(super) struct Title {
    sheet: Image,
    layout: Layout,
    prompt: Image,
    copyright: std::sync::Arc<Image>,
    logo: std::sync::Arc<Image>,
    background: Option<std::sync::Arc<Image>>,
    pub(super) music_started: bool,
    page: Option<usize>,
    cursor: usize,
    phase: u8,
    transition: Transition,
    movie_fades: [u8; 2],
}
impl Title {
    pub(super) fn load(base: &Path, directory: &Directory) -> io::Result<Option<Self>> {
        // PC titles may store the initial background directly in the UI bank.
        // Never substitute an arbitrary graphics member for a missing init ID.
        let background = if directory.title_backgrounds.iter().all(|&id| id == 0) {
            if !base.join("bgmpc.afs").is_file() {
                return Ok(None);
            }
            let Some(bytes) = super::screens::bundle(base, b"TT_BG0.T2P")? else {
                return Ok(None);
            };
            let surface = crate::texture::tim2(&bytes)?;
            Some(std::sync::Arc::new(Image {
                w: surface.width,
                h: surface.height,
                rgba: surface.pixels,
            }))
        } else {
            None
        };
        let Some(bytes) = super::screens::bundle(base, b"TITLE.BIP")? else {
            return Ok(None);
        };
        let image = |n| super::screens::picture(&bytes, n);
        let sheet = image(0)?;
        if sheet.w < 256 || sheet.h < 21 * 16 {
            return Ok(None);
        }
        let layout = super::boot_data(base)
            .ok()
            .and_then(|data| Layout::read(&data, sheet.h))
            .unwrap_or_default();
        Ok(Some(Self {
            layout,
            sheet,
            prompt: image(1)?,
            copyright: image(2)?.into(),
            logo: image(3)?.into(),
            background,
            music_started: false,
            page: None,
            cursor: 0,
            phase: 0,
            transition: Transition::Prompt(0),
            movie_fades: directory
                .movies
                .first()
                .map_or([3, 2], |row| row.transition),
        }))
    }
    fn open(&mut self, page: usize, cursor: usize) {
        self.page = Some(page);
        self.transition = Transition::Opening;
        self.cursor = cursor.min(self.layout.pages[page].len() - 1);
        self.phase = 0;
    }
    fn input(&mut self, cmd: Option<Command>, unlocked: bool, resume: bool) -> Option<usize> {
        // States 3, 4 and 6 do not share the interactive state 5.
        match self.transition {
            Transition::Prompt(ticks) => {
                self.transition = if matches!(
                    cmd,
                    Some(Command::Advance | Command::Start | Command::Click(..))
                ) {
                    Transition::Flash(0)
                } else if ticks >= 901 {
                    Transition::FadeOut(0)
                } else {
                    Transition::Prompt(ticks + 1)
                };
                return None;
            }
            Transition::Flash(ticks) => {
                if ticks >= 61 {
                    self.open(0, 0);
                } else {
                    self.transition = Transition::Flash(ticks + 1);
                }
                return None;
            }
            Transition::Closing(next) => {
                if self.phase > 128 {
                    self.open(next, 0);
                }
                return None;
            }
            // 3F55C waits for blackout before dispatch. Leave the
            // return transition parked while the other task owns input.
            Transition::Leaving(item, 128) => {
                self.phase = 0;
                self.transition = Transition::Returning(0);
                return Some(item);
            }
            Transition::Leaving(..)
            | Transition::Returning(_)
            | Transition::Attract
            | Transition::FadeIn(_)
            | Transition::FadeOut(_) => return None,
            Transition::Ready | Transition::Opening => {}
        }
        let page = self.page?;
        let items = &self.layout.pages[page];
        match cmd {
            Some(Command::Move(step)) => {
                self.cursor = (self.cursor as i32 + step).rem_euclid(items.len() as i32) as usize
            }
            Some(Command::Cancel) => {
                if page == 0 {
                    self.page = None;
                    self.transition = Transition::Prompt(0);
                    self.phase = 0;
                } else {
                    let parent = if page == 3 { 4 } else { page };
                    let cursor = self.layout.pages[0]
                        .iter()
                        .position(|&id| id == parent)
                        .unwrap_or(0);
                    self.open(0, cursor);
                    self.phase = 128;
                    self.transition = Transition::Ready;
                }
            }
            Some(Command::Click(176..304, y)) if y >= 170 && y < 170 + items.len() as i32 * 16 => {
                self.cursor = ((y - 170) / 16) as usize;
                return self.activate(items[self.cursor], unlocked, resume);
            }
            Some(Command::Start | Command::Advance) => {
                return self.activate(items[self.cursor], unlocked, resume);
            }
            _ => {}
        }
        None
    }
    fn activate(&mut self, item: usize, unlocked: bool, resume: bool) -> Option<usize> {
        match item {
            1 | 2 | 4 if item != 4 || unlocked => {
                self.transition = Transition::Closing(if item == 4 { 3 } else { item });
                self.phase = 0;
            }
            4 => {}
            26 if !resume => {}
            _ => {
                self.transition = Transition::Leaving(item, 0);
                if self.page != Some(2) && item != 3 {
                    self.phase = 0;
                }
            }
        }
        None
    }
    fn draw(
        &mut self,
        unlocked: bool,
        display_frame: u32,
        gpu: Option<&mut crate::host::gpu::Layers>,
    ) -> io::Result<Vec<u8>> {
        let mut frame = vec![0; 480 * 272 * 4];
        let background = self.background.as_ref().ok_or_else(invalid)?;
        background.draw(&mut frame, 480, 0, 0);
        self.logo.draw(&mut frame, 480, 80, 0);
        self.copyright.draw(&mut frame, 480, 0, 248);
        if let Some(plan) = gpu
            && !matches!(
                self.transition,
                Transition::Leaving(_, _)
                    | Transition::Returning(_)
                    | Transition::FadeOut(_)
                    | Transition::FadeIn(_)
            )
        {
            plan.push(background, (0, 0), 255, true);
            plan.push(&self.logo, (80, 0), 255, true);
            plan.push(&self.copyright, (0, 248), 255, true);
            plan.seal(&frame);
        }
        if let Some(page) = self.page {
            let closing = matches!(self.transition, Transition::Closing(_))
                || (matches!(self.transition,Transition::Leaving(item,_) if item!=3) && page != 2);
            if closing {
                self.phase = self.phase.saturating_add(8);
            } else if matches!(self.transition, Transition::Returning(_)) {
                self.phase = self.phase.saturating_add(6).min(128);
            } else if matches!(self.transition, Transition::Opening) {
                self.phase = self.phase.saturating_add(6).min(128);
                if self.phase == 128 {
                    self.transition = Transition::Ready;
                }
            }
            for (i, &id) in self.layout.pages[page].iter().enumerate() {
                let row = if id == 4 && !unlocked {
                    self.layout.rows[20]
                } else {
                    self.layout.rows[id]
                };
                if closing {
                    // 3E940..3EA54 use Q12 scales and re-center each item.
                    let t = i32::from(self.phase.min(128));
                    let chosen = i == self.cursor;
                    let scale = if chosen { 4096 + 32 * t } else { 4096 - 16 * t };
                    let x = 176 + (128 - scale / 32) / 2;
                    let y = 154 + (i as i32 + 1) * 16 + (scale / 256 - 16) / 2;
                    super::sampling::sprite(
                        &self.sheet,
                        &mut frame,
                        [if chosen { 128 } else { 0 }, row as i32 * 16, 128, 16],
                        [x * 16, y * 16, scale / 2, scale / 16],
                        [255, 255, 255, ((128 - t) * 2).min(255) as u8],
                    );
                    continue;
                }
                let y = 154 + (i + 1) * usize::from(self.phase) / 8;
                self.sheet.region(
                    &mut frame,
                    480,
                    (176, y as i32),
                    [usize::from(i == self.cursor) * 128, row * 16, 128, 16],
                    self.phase.saturating_mul(2),
                );
            }
        } else {
            // 3E6AC uses the shared display clock across menu returns.
            let pulse = match self.transition {
                Transition::Flash(ticks) => {
                    if ticks & 2 != 0 {
                        128
                    } else {
                        0
                    }
                }
                _ => display_frame.wrapping_mul(4) as u8,
            };
            self.prompt.region(
                &mut frame,
                480,
                (132, 169),
                [0, 0, self.prompt.w, self.prompt.h],
                pulse.min(pulse.wrapping_neg()).saturating_mul(2),
            );
        }
        // 67234 stores a per-tick increment. 67374 and 67420
        // saturate before drawing the incoming or outgoing overlay.
        let fade = match self.transition {
            Transition::Leaving(_, value) => Some((value, 3, false)),
            Transition::Returning(value) => Some((value, 2, true)),
            Transition::FadeOut(value) => Some((value, self.movie_fades[0], false)),
            Transition::FadeIn(value) => Some((value, self.movie_fades[1], true)),
            _ => None,
        };
        if let Some((value, mode, incoming)) = fade {
            let next = super::fade::Fade::system_step(&mut frame, value, mode, incoming);
            self.transition = match self.transition {
                Transition::Leaving(item, _) => Transition::Leaving(item, next),
                Transition::Returning(_) if next == 128 => Transition::Opening,
                Transition::Returning(_) => Transition::Returning(next),
                Transition::FadeIn(_) if next == 128 => Transition::Prompt(0),
                Transition::FadeIn(_) => Transition::FadeIn(next),
                _ if next == 128 => Transition::Attract,
                _ => Transition::FadeOut(next),
            };
        }
        Ok(frame)
    }
}
impl Player {
    pub(super) fn invalidate_title_background(&mut self) {
        if self.directory.title_backgrounds.iter().any(|&id| id != 0)
            && let Some(title) = self.title.as_mut()
        {
            title.background = None;
        }
    }
    pub(crate) fn on_title(&self) -> bool {
        self.title.is_some()
    }
    pub(super) fn title_feedback(&self, cmd: Option<Command>) -> Option<usize> {
        let title = self.title.as_ref()?;
        match title.transition {
            Transition::Prompt(_) => matches!(
                cmd,
                Some(Command::Advance | Command::Start | Command::Click(..))
            )
            .then_some(0),
            Transition::Ready | Transition::Opening => match cmd {
                Some(Command::Move(d)) if d != 0 => Some(4),
                Some(Command::Cancel) => Some(2),
                Some(Command::Advance | Command::Start | Command::Click(..)) => {
                    let page = title.page?;
                    let index = if let Some(Command::Click(x, y)) = cmd {
                        if !(176..304).contains(&x) || y < 170 {
                            return None;
                        }
                        ((y - 170) / 16) as usize
                    } else {
                        title.cursor
                    };
                    let id = *title.layout.pages[page].get(index)?;
                    Some(
                        if (id == 4 && self.vm.registers.read(0x801d) == 0)
                            || (id == 26 && !self.can_resume())
                        {
                            11
                        } else {
                            5
                        },
                    )
                }
                _ => None,
            },
            _ => None,
        }
    }
    pub(crate) fn title_animating(&self) -> bool {
        self.title
            .as_ref()
            .is_some_and(|t| !matches!(t.transition, Transition::Ready))
    }
    pub(super) fn title_frame(
        &mut self,
        cmd: Option<Command>,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<Option<Vec<u8>>> {
        // 3F640 selects directory row zero after 901 idle ticks.
        // 3F064 resolves its playback index independently of unlock IDs.
        let cmd = if self
            .title
            .as_ref()
            .is_some_and(|title| matches!(title.transition, Transition::Attract))
        {
            let result = if self.movie.is_some() {
                self.movie_frame(cmd, true)
            } else {
                self.stop_menu_music();
                self.directory
                    .movies
                    .first()
                    .map(|entry| usize::from(entry.playback))
                    .ok_or_else(invalid)
                    .and_then(|index| self.open_movie(index))
                    .and_then(|movie| {
                        self.movie = Some(movie);
                        self.movie_frame(None, true)
                    })
            };
            match result {
                Ok(Some(frame)) => return Ok(Some(frame)),
                Ok(None) => self.unlock_movie(0)?,
                Err(err) => {
                    self.missing.record("title movie", 0x53, Some(0));
                    eprintln!("KID title movie unavailable: {}", err.kind());
                }
            }
            self.title.as_mut().ok_or_else(invalid)?.transition = Transition::FadeIn(0);
            None
        } else {
            cmd
        };
        if self.title.as_ref().is_some_and(|t| !t.music_started)
            && let Some(cancel) = cancel
        {
            self.title.as_mut().ok_or_else(invalid)?.music_started = true;
            self.start_title_music(cancel);
        }
        let unlocked = self.vm.registers.read(0x801d) != 0;
        let resume = self.can_resume();
        if self.tracing() {
            if self.trace_input(cmd, cancel)? {
                return Ok(None);
            }
            if !self.tracing() {
                return self
                    .title
                    .as_mut()
                    .ok_or_else(invalid)?
                    .draw(unlocked, self.display_frame, self.gpu_layers.as_mut())
                    .map(Some);
            }
            let mut pixels = [0, 0, 0, 255].repeat(480 * 272);
            self.draw_trace(&mut pixels)?;
            return Ok(Some(pixels));
        }
        let title = self.title.as_mut().ok_or_else(invalid)?;
        if title.background.is_none() {
            let variant = self.vm.registers.read(0x4001).clamp(0, 7) as usize;
            let asset = self.directory.title_backgrounds[variant];
            if !matches!(asset >> 12, 1 | 2) {
                return Err(invalid());
            }
            title.background = Some(
                super::GraphicsState::fetch(&mut self.graphics, asset)?
                    .0
                    .into(),
            );
        }
        match title.input(cmd, unlocked, resume) {
            Some(0) => {
                self.stop_menu_music();
                self.vm.registers.write(0x6007, 0)?;
                self.begin_story("▼ＮｅｗＧａｍｅ");
                self.play_time.restore_story(0);
                self.title = None;
                return Ok(None);
            }
            Some(3) => {
                self.begin_help()?;
                return self.screen_frame(None, cancel);
            }
            Some(id @ (11 | 24)) => {
                if id == 24 {
                    self.trace.open_promotion(&self.directory.promotion);
                } else {
                    self.trace.open_history();
                }
                let mut pixels = [0, 0, 0, 255].repeat(480 * 272);
                self.draw_trace(&mut pixels)?;
                return Ok(Some(pixels));
            }
            Some(12) => {
                self.begin_shortcuts(0)?;
                return self.screen_frame(None, cancel);
            }
            Some(id @ (13 | 14)) => {
                self.screen = Some(super::screens::Screen::System {
                    save: id == 13,
                    yes: false,
                    message: None,
                });
                self.pause_timing(true);
                return self.screen_frame(None, cancel);
            }
            Some(15) => {
                self.begin_settings();
                return self.screen_frame(None, cancel);
            }
            Some(id @ (16 | 17)) => {
                if self.begin_gallery(id == 17)? {
                    return self.screen_frame(None, cancel);
                }
            }
            Some(18) => {
                if self.begin_music()? {
                    return self.screen_frame(None, cancel);
                }
            }
            Some(19) => {
                self.begin_results()?;
                return self.screen_frame(None, cancel);
            }
            Some(22) => {
                self.begin_tips()?;
                if self.screen_open() {
                    return self.screen_frame(None, cancel);
                }
            }
            Some(id @ (9 | 10)) => {
                self.open_slots(false, id == 10);
                return self.slots_frame(None, cancel);
            }
            Some(26) => {
                self.restore_slot(None, cancel)?;
                self.title = None;
                return Ok(None);
            }
            Some(id) => self.missing.record("title menu action", id as u16, None),
            None => {}
        }
        Ok(Some(self.title.as_mut().ok_or_else(invalid)?.draw(
            unlocked,
            self.display_frame,
            self.gpu_layers.as_mut(),
        )?))
    }
    pub(super) fn return_to_title(&mut self) -> io::Result<bool> {
        if !self.has_title {
            return Ok(false);
        }
        let root = self.movie_root.parent().ok_or_else(invalid)?;
        let Some(mut next) = Self::load(root)? else {
            return Ok(false);
        };
        if next.title.is_none() {
            return Ok(false);
        }
        for (base, count) in [(0x4000, 32), (0x8000, 1024)] {
            for id in base..base + count {
                next.vm.registers.write(id, self.vm.registers.read(id))?;
            }
        }
        // 6AC988 is initialized by the application, not by task 3.
        next.display_frame = self.display_frame;
        next.encountered_voices = self.encountered_voices;
        next.settings = self.settings;
        next.positions = self.positions;
        next.native_options = self.native_options;
        next.audio.set_mono(next.settings.mono);
        next.play_time = std::mem::take(&mut self.play_time);
        next.checks = self.checks;
        next.read = std::mem::take(&mut self.read);
        next.progress = std::mem::take(&mut self.progress);
        next.progress_path = self.progress_path.take();
        next.slots = std::mem::take(&mut self.slots);
        next.quick = std::mem::take(&mut self.quick);
        next.quick.selected = None;
        next.trace = std::mem::take(&mut self.trace);
        next.trace.close();
        std::mem::swap(&mut next.audio, &mut self.audio);
        *self = next;
        Ok(true)
    }
}

#[test]
#[ignore = "requires an isolated PSP sample"]
fn clean_title_navigation() -> io::Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("KID_PSP_SAMPLE").unwrap());
    let mut p = Player::load(&root)?.ok_or_else(invalid)?;
    let storage = tempfile::tempdir()?;
    p.progress_path = Some(storage.path().join("progress.bin"));
    p.attach_slots()?;
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let capture = std::env::var_os("KID_TITLE_PAIR").map(std::path::PathBuf::from);
    if let Some(root) = &capture {
        std::fs::create_dir(root)?;
    }
    let mut count = 0;
    let mut step = |p: &mut Player, cmd: Command| -> io::Result<()> {
        p.render(Some(cmd), Some(&cancel))?;
        for _ in 0..64 {
            p.render(None, Some(&cancel))?;
        }
        let frame = p.render(None, Some(&cancel))?;
        if let Some(root) = &capture {
            std::fs::write(root.join(format!("{count}.rgba")), frame)?;
            count += 1;
        }
        Ok(())
    };
    let item = |p: &Player| {
        let t = p.title.as_ref().unwrap();
        t.layout.pages[t.page.unwrap()][t.cursor]
    };
    for _ in 0..30 {
        p.render(None, Some(&cancel))?;
    }
    step(&mut p, Command::Advance)?;
    assert_eq!(item(&p), 0);
    step(&mut p, Command::Move(-1))?;
    assert_eq!(item(&p), 4);
    assert_eq!(p.vm.registers.read(0x801d), 0);
    step(&mut p, Command::Advance)?;
    assert_eq!(item(&p), 4);
    assert!(!p.screen_open());
    step(&mut p, Command::Move(-1))?;
    assert_eq!(item(&p), 3);
    step(&mut p, Command::Advance)?;
    assert!(matches!(
        p.screen,
        Some(super::screens::Screen::Help { .. })
    ));
    step(&mut p, Command::Cancel)?;
    assert!(!p.screen_open());
    assert_eq!(item(&p), 3);
    step(&mut p, Command::Move(-1))?;
    assert_eq!(item(&p), 2);
    step(&mut p, Command::Advance)?;
    assert_eq!(item(&p), 13);
    step(&mut p, Command::Move(-1))?;
    assert_eq!(item(&p), 15);
    step(&mut p, Command::Advance)?;
    assert!(matches!(
        p.screen,
        Some(super::screens::Screen::Settings { .. })
    ));
    step(&mut p, Command::Cancel)?;
    assert!(!p.screen_open());
    let bank = storage.path().join("game.bin");
    assert!(!bank.exists());
    let original = p.settings.select_auto;
    assert_eq!(item(&p), 15);
    step(&mut p, Command::Advance)?;
    step(&mut p, Command::Hide)?;
    for _ in 0..27 {
        step(&mut p, Command::Move(1))?;
    }
    step(&mut p, Command::Horizontal(1))?;
    step(&mut p, Command::Cancel)?;
    let changed = (original + 1) % 4;
    assert_eq!(p.settings.select_auto, changed);
    assert!(!bank.exists());
    let save = [
        Command::Move(1),
        Command::Advance,
        Command::Horizontal(-1),
        Command::Advance,
        Command::Advance,
        Command::Move(-1),
    ];
    for cmd in save {
        step(&mut p, cmd)?;
    }
    assert_eq!(item(&p), 15);
    let saved = std::fs::read(&bank)?;
    step(&mut p, Command::Advance)?;
    step(&mut p, Command::Cancel)?;
    assert_eq!(std::fs::read(&bank)?, saved);
    let reload = || -> io::Result<u8> {
        let mut player = Player::load(&root)?.ok_or_else(invalid)?;
        player.progress_path = Some(storage.path().join("progress.bin"));
        player.attach_slots()?;
        Ok(player.settings.select_auto)
    };
    assert_eq!(reload()?, changed);
    step(&mut p, Command::Advance)?;
    step(&mut p, Command::Hide)?;
    step(&mut p, Command::Move(-1))?;
    step(&mut p, Command::Advance)?;
    step(&mut p, Command::Cancel)?;
    assert!(p.screen_open());
    assert_eq!(p.settings.select_auto, changed);
    step(&mut p, Command::Advance)?;
    step(&mut p, Command::Advance)?;
    assert_eq!(p.settings.select_auto, original);
    step(&mut p, Command::Cancel)?;
    assert_eq!(reload()?, changed);
    for cmd in save {
        step(&mut p, cmd)?;
    }
    assert_eq!(reload()?, original);
    assert_eq!(item(&p), 15);
    step(&mut p, Command::Cancel)?;
    assert_eq!(item(&p), 2);
    Ok(())
}

#[cfg(test)]
pub(super) fn check_earned_log(p: &mut Player) -> io::Result<()> {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let step = |p: &mut Player, cmd: Command| -> io::Result<()> {
        p.render(Some(cmd), Some(&cancel))?;
        for _ in 0..65 {
            p.render(None, Some(&cancel))?;
        }
        Ok(())
    };
    let item = |p: &Player| {
        let t = p.title.as_ref().unwrap();
        t.layout.pages[t.page.unwrap()][t.cursor]
    };
    for _ in 0..30 {
        p.render(None, Some(&cancel))?;
    }
    step(p, Command::Advance)?;
    assert_eq!(item(p), 0);
    step(p, Command::Move(-1))?;
    assert_eq!(item(p), 4);

    let flags = (0x8020..=0x802a)
        .filter(|&r| p.vm.registers.read(r) != 0)
        .collect::<Vec<_>>();
    eprintln!(
        "extras={} conditions={flags:x?}",
        p.vm.registers.read(0x801d)
    );
    step(p, Command::Advance)?;
    for _ in 0..8 {
        if item(p) == 19 {
            break;
        }
        step(p, Command::Move(1))?;
    }
    assert_eq!(item(p), 19);
    step(p, Command::Advance)?;
    assert!(matches!(p.screen, Some(super::screens::Screen::Results(_))));
    let ids = p
        .progress
        .iter()
        .filter_map(|&(op, id)| (op == crate::bip::save::ENDING).then_some(id))
        .collect::<Vec<_>>();
    eprintln!("playing log ending ids={ids:?}");
    assert!(!ids.is_empty());
    step(p, Command::Cancel)?;
    assert!(!p.screen_open());
    assert_eq!(item(p), 19);
    let unread = p
        .progress
        .iter()
        .filter(|&&(op, id)| op == 25 && !p.progress.contains(&(crate::bip::save::TIP_READ, id)))
        .count();
    let count = if std::env::var_os("KID_TIP_COPY").is_some() {
        unread
    } else {
        unread.min(1)
    };
    for _ in 0..count {
        for _ in 0..8 {
            if item(p) == 22 {
                break;
            }
            step(p, Command::Move(1))?;
        }
        assert_eq!(item(p), 22);
        step(p, Command::Advance)?;
        assert!(matches!(p.screen, Some(super::screens::Screen::Tips(_))));
        super::tips::check_first_unread(p)?;
        for _ in 0..65 {
            p.render(None, Some(&cancel))?;
        }
        assert!(!p.screen_open());
        assert_eq!(item(p), 22);
    }
    Ok(())
}
#[test]
#[ignore = "requires isolated PSP sample and a fresh writable test directory"]
fn options_restart() -> io::Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("KID_PSP_SAMPLE").unwrap());
    let storage = std::path::PathBuf::from(std::env::var_os("KID_OPTION_PROFILE").unwrap());
    let read = std::env::var_os("KID_OPTION_REOPEN").is_some();
    if !read {
        std::fs::create_dir(&storage)?;
    }
    let mut p = Player::load(&root)?.ok_or_else(invalid)?;
    p.progress_path = Some(storage.join("progress.bin"));
    p.attach_slots()?;
    let cancel = std::sync::atomic::AtomicBool::new(false);
    for _ in 0..30 {
        p.render(None, Some(&cancel))?;
    }
    let step = |p: &mut Player, key| -> io::Result<()> {
        let command = match key {
            4 => Command::Move(-1),
            5 => Command::Move(1),
            6 => Command::Horizontal(-1),
            7 => Command::Horizontal(1),
            8 => Command::Advance,
            0 => Command::Cancel,
            11 => Command::Page(1),
            3 => Command::Start,
            _ => unreachable!(),
        };
        p.render(Some(command), Some(&cancel))?;
        for _ in 0..if p.screen_open()
            && matches!(p.screen, Some(super::screens::Screen::Settings { .. }))
        {
            1
        } else {
            65
        } {
            p.render(None, Some(&cancel))?;
        }
        Ok(())
    };
    if std::env::var_os("KID_GALLERY_REOPEN").is_some() {
        assert!(read);
        println!("boot {:?}", p.audit_log()?);
        let item = |p: &Player| {
            let t = p.title.as_ref().unwrap();
            t.layout.pages[t.page.unwrap()][t.cursor]
        };
        step(&mut p, 8)?;
        step(&mut p, 4)?;
        assert_eq!(item(&p), 4);
        step(&mut p, 8)?;
        for target in [16, 17, 19] {
            for _ in 0..12 {
                if item(&p) == target {
                    break;
                }
                step(&mut p, 5)?;
            }
            assert_eq!(item(&p), target);
            println!("enter {target}");
            step(&mut p, 8)?;
            assert!(matches!(
                (&p.screen, target),
                (Some(super::screens::Screen::Gallery(_)), 16 | 17)
                    | (Some(super::screens::Screen::Results(_)), 19)
            ));
            if target != 19 && std::env::var_os("KID_GALLERY_CELLS").is_some() {
                super::gallery::audit_cells(&mut p, target == 17)?;
            }
            for key in [7, 6, 0] {
                step(&mut p, key)?;
            }
            assert!(!p.screen_open());
            assert_eq!(item(&p), target);
        }
        return Ok(());
    }
    if std::env::var_os("KID_OPTION_SLOT").is_some() {
        let wait = |p: &mut Player, label: &str| -> io::Result<()> {
            let start = std::time::Instant::now();
            for tick in 0..540 {
                std::thread::sleep(
                    std::time::Duration::from_secs_f64(tick as f64 / 60.)
                        .saturating_sub(start.elapsed()),
                );
                p.mixer_tick();
                if p.feedback_active() {
                    p.feedback_tick();
                }
                p.render(None, Some(&cancel))?;
            }
            let frame = p.render(None, Some(&cancel))?;
            println!(
                "{label} event {} {} {} slots={}",
                p.vm.member,
                p.vm.pc,
                p.message.visible.len(),
                p.slots_open()
            );
            std::fs::write(storage.join(format!("{label}.rgba")), frame)?;
            Ok(())
        };
        step(&mut p, 8)?;
        if read {
            for key in [5, 8, 5, 8, 8, 6, 8] {
                step(&mut p, key)?;
            }
            wait(&mut p, "restored")?;
            assert!(!p.slots_open());
            if std::env::var_os("KID_REOPEN_THIRD").is_some() {
                assert_eq!((p.vm.member, p.vm.pc), (5, 404));
                for (label, pc) in [("fourth", 416), ("fifth", 428)] {
                    step(&mut p, 8)?;
                    wait(&mut p, label)?;
                    assert_eq!((p.vm.member, p.vm.pc), (5, pc));
                }
                return Ok(());
            }
            if std::env::var_os("KID_N7_REOPEN_GROUP").is_some() {
                assert_eq!((p.vm.member, p.vm.pc), (3, 608));
                for (label, expected) in [("next", 620), ("third", 632)] {
                    step(&mut p, 8)?;
                    wait(&mut p, label)?;
                    assert_eq!((p.vm.member, p.vm.pc), (3, expected));
                }
                return Ok(());
            }
            if let Ok(rows) = std::env::var("KID_FOLLOW_SLOT") {
                let save_group = std::env::var_os("KID_N7_SAVE_GROUP").is_some();
                let follow_first = std::env::var_os("KID_FOLLOW_FIRST").is_some();
                let follow_second = std::env::var_os("KID_FOLLOW_SECOND").is_some();
                let panels = std::env::var_os("KID_MENUS_ONLY").is_none();
                assert!(!(follow_first && follow_second));
                let mut deferred_at = None;
                let save_member = std::env::var("KID_SAVE_AT_MEMBER")
                    .ok()
                    .map(|s| s.parse::<usize>().expect("member number"));
                let checkpoint = std::env::var_os("KID_N7_SAVE_LATE").is_some();
                assert!(rows.bytes().all(|b| b.is_ascii_digit()));
                // Local input plan: match only choices actually shown by the VM.
                // Never change registers or force a hidden/filtered entry.
                let mut plan = std::collections::BTreeMap::new();
                if let Some(path) = std::env::var_os("KID_CHOICE_PLAN") {
                    for line in std::fs::read_to_string(path)?.lines() {
                        let fields: Vec<_> = line.split_whitespace().collect();
                        assert_eq!(fields.len(), 3);
                        let at = (
                            fields[0].parse::<usize>().unwrap(),
                            fields[1].parse::<usize>().unwrap(),
                        );
                        assert!(plan.insert(at, fields[2].parse::<i16>().unwrap()).is_none());
                    }
                }
                let mut rows = rows.bytes();
                let mut choice = None;
                let mut sequence = 0;
                let mut last = None;
                for tick in 0..750000 {
                    if p.on_title() {
                        assert!(rows.next().is_none(), "unexpected early title return");
                        let log = p.audit_log()?;
                        println!("returned tick={tick} choices={sequence} log={log:?}");
                        assert!(log[0].0 > 0);
                        return Ok(());
                    }
                    p.mixer_tick();
                    if p.feedback_active() {
                        p.feedback_tick();
                    }
                    let input = if p.movie.is_some() {
                        std::thread::sleep(std::time::Duration::from_secs_f64(1. / 60.));
                        None
                    } else if !p.options.is_empty() && !p.choice_transition() {
                        if choice.is_none() {
                            sequence += 1;
                            let image = p.render(None, Some(&cancel))?;
                            std::fs::write(storage.join(format!("menu{sequence}.rgba")), image)?;
                            println!(
                                "menu {sequence} {} {} {}",
                                p.vm.member,
                                p.vm.pc,
                                p.options.len()
                            );
                            let planned = plan.get(&(p.vm.member, p.vm.pc)).map(|&id| {
                                p.results
                                    .iter()
                                    .position(|o| o.index == id)
                                    .expect("planned choice is not visible")
                            });
                            let row = if let Some(row) = planned {
                                println!("input {sequence} row={row}");
                                row
                            } else {
                                match rows.next() {
                                    Some(b) => usize::from(b - b'0'),
                                    None if follow_first => 0,
                                    None if follow_second => usize::from(p.options.len() > 1),
                                    None => return Ok(()),
                                }
                            };
                            assert!(row < p.options.len());
                            choice = Some(row);
                        }
                        if !p.selection.focused || choice != Some(p.choice) {
                            Some(Command::Move(1))
                        } else {
                            if std::env::var_os("KID_CAPTURE_FOCUS").is_some() {
                                for _ in 0..59 {
                                    p.render(None, Some(&cancel))?;
                                }
                                assert_eq!(choice, Some(p.choice));
                                assert!(p.selection.focused && !p.options.is_empty());
                                let image = p.render(None, Some(&cancel))?;
                                std::fs::write(
                                    storage.join(format!("focus{sequence}.rgba")),
                                    image,
                                )?;
                            }
                            Some(Command::Advance)
                        }
                    } else {
                        if p.options.is_empty() {
                            choice = None;
                        }
                        (tick % 15 == 0).then_some(Command::Advance)
                    };
                    let previous = (p.vm.member, p.vm.pc);
                    let frame = p.render(input, Some(&cancel)).inspect_err(|err| {
                        eprintln!("render failed tick={tick} menus={sequence} before={previous:?} after={}:{} {err}", p.vm.member, p.vm.pc);
                    })?;
                    let state = (p.vm.member, p.vm.pc, p.message.visible.len());
                    if std::env::var_os("KID_N7_PLATE").is_some()
                        && state.0 == 69
                        && (1328..=2300).contains(&state.1)
                        && state.2 > 0
                    {
                        std::fs::write(storage.join(format!("plate-{}.rgba", state.1)), &frame)?;
                        if state.1 == 2300 {
                            wait(&mut p, "unlabelled")?;
                            return Ok(());
                        }
                    }
                    if ((checkpoint && (state.0, state.1) == (65, 10824))
                        || save_member == Some(state.0 as usize))
                        && state.2 > 0
                        && p.options.is_empty()
                        && p.movie.is_none()
                    {
                        if save_member.is_some() && !p.ordinary_save_ready() {
                            if deferred_at != Some(state.1) {
                                eprintln!(
                                    "defer {}:{} panel={} wait={}",
                                    state.0,
                                    state.1,
                                    p.panel_trace(),
                                    p.waiting
                                );
                                deferred_at = Some(state.1);
                            }
                            continue;
                        }
                        eprintln!("ordinary checkpoint {}:{}", state.0, state.1);
                        wait(&mut p, "late")?;
                        eprintln!("save panel={} wait={}", p.panel_trace(), p.waiting);
                        if save_member.is_some() && !p.ordinary_save_ready() {
                            continue;
                        }
                        for key in [0, 8, 8, 6, 8] {
                            step(&mut p, key)?;
                        }
                        assert!(p.slots_open());
                        for file in ["game.bin", "progress.bin"] {
                            std::fs::copy(
                                storage.join(file),
                                storage.join(format!("late-{file}")),
                            )?;
                        }
                        return Ok(());
                    }
                    if save_group && (state.0, state.1) == (3, 608) && state.2 > 0 {
                        assert_eq!(sequence, 4);
                        wait(&mut p, "group")?;
                        step(&mut p, 8)?;
                        wait(&mut p, "before")?;
                        assert_eq!((p.vm.member, p.vm.pc), (3, 620));
                        for key in [0, 8, 8, 6, 8] {
                            step(&mut p, key)?;
                        }
                        assert!(p.slots_open());
                        return Ok(());
                    }
                    if panels
                        && tick % 3 == 0
                        && !p.message.visible.is_empty()
                        && last != Some(state)
                    {
                        std::fs::write(
                            storage.join(format!("m{}-{}.raw", state.0, state.1)),
                            &frame[202 * 480 * 4..],
                        )?;
                        last = Some(state);
                    }
                }
                panic!("no further menu at {}:{}", p.vm.member, p.vm.pc);
            }
            if std::env::var_os("KID_AFTER_FIFTH").is_some() {
                assert_eq!((p.vm.member, p.vm.pc), (5, 380));
                for (label, pc) in [("next", 392), ("third", 404)] {
                    step(&mut p, 8)?;
                    wait(&mut p, label)?;
                    assert_eq!((p.vm.member, p.vm.pc), (5, pc));
                }
                if std::env::var_os("KID_SAVE_THIRD").is_some() {
                    for key in [0, 8, 8, 6, 8] {
                        step(&mut p, key)?;
                    }
                    assert!(p.slots_open());
                }
                return Ok(());
            }
            if std::env::var_os("KID_TO_FIFTH").is_some() {
                assert_eq!((p.vm.member, p.vm.pc), (3, 4124));
                let mut picked = false;
                let start = std::time::Instant::now();
                for tick in 0..40000 {
                    p.mixer_tick();
                    if p.feedback_active() {
                        p.feedback_tick();
                    }
                    let input = if p.movie.is_some() {
                        std::thread::sleep(std::time::Duration::from_secs_f64(1. / 60.));
                        None
                    } else if !p.options.is_empty() && !p.choice_transition() {
                        assert_eq!((p.vm.member, p.vm.pc, p.options.len()), (5, 312, 3));
                        if !p.selection.focused {
                            Some(Command::Move(1))
                        } else {
                            picked = true;
                            Some(Command::Advance)
                        }
                    } else {
                        (tick % 15 == 0).then_some(Command::Advance)
                    };
                    let frame = p.render(input, Some(&cancel))?;
                    if tick % 15 == 0 && p.movie.is_some() {
                        let mut rgb = [0u32; 3];
                        for pixel in frame.chunks_exact(4) {
                            for i in 0..3 {
                                rgb[i] += u32::from(pixel[i]);
                            }
                        }
                        println!(
                            "movie {} {} {:?} {:?}",
                            p.vm.member,
                            start.elapsed().as_millis(),
                            rgb,
                            p.audio.position(3)
                        );
                    }
                    if picked && (p.vm.member, p.vm.pc) == (5, 380) {
                        wait(&mut p, "before")?;
                        for key in [0, 8, 8, 6, 8] {
                            step(&mut p, key)?;
                        }
                        assert!(p.slots_open());
                        return Ok(());
                    }
                }
                panic!("missed fifth branch at {}:{}", p.vm.member, p.vm.pc);
            }
            if std::env::var_os("KID_AFTER_FOURTH").is_some() {
                assert_eq!((p.vm.member, p.vm.pc), (3, 4124));
                for (label, pc) in [("next", 4136), ("third", 4148)] {
                    step(&mut p, 8)?;
                    wait(&mut p, label)?;
                    assert_eq!((p.vm.member, p.vm.pc), (3, pc));
                }
                return Ok(());
            }
            assert_eq!(
                (p.vm.member, p.vm.pc, p.message.visible.len()),
                (0, 308, 33)
            );
            step(&mut p, 8)?;
            wait(&mut p, "next")?;
            assert_ne!(p.vm.pc, 308);
        } else {
            step(&mut p, 8)?;
            wait(&mut p, "first")?;
            assert_eq!(p.vm.pc, 104);
            step(&mut p, 8)?;
            wait(&mut p, "second")?;
            assert_eq!(
                (p.vm.member, p.vm.pc, p.message.visible.len()),
                (0, 308, 33)
            );
            for key in [0, 8, 8] {
                step(&mut p, key)?;
            }
            assert!(p.slots_open());
            assert!(storage.join("game.bin").is_file());
        }
        return Ok(());
    }
    for key in [8, 4, 8, 4, 8, 0, 4, 8, 4, 8, 0, 8] {
        step(&mut p, key)?;
    }
    assert!(matches!(
        p.screen,
        Some(super::screens::Screen::Settings { .. })
    ));
    if std::env::var_os("KID_FONT_AUDIT").is_some() {
        assert_eq!(p.native_options.font_mode(), if read { 1 } else { 2 });
        if read {
            let before = std::fs::read(storage.join("game.bin"))?;
            for key in [3, 8] {
                step(&mut p, key)?;
            }
            assert_eq!(p.native_options.font_mode(), 1);
            for key in [3, 6, 8] {
                step(&mut p, key)?;
            }
            assert_eq!(p.native_options.font_mode(), 2);
            assert_eq!(std::fs::read(storage.join("game.bin"))?, before);
            return Ok(());
        }
        for key in [11, 11, 4, 8] {
            step(&mut p, key)?;
        }
        for (key, expected) in [(7, 0), (6, 2), (6, 1)] {
            step(&mut p, key)?;
            assert_eq!(p.native_options.font_mode(), expected);
            assert_eq!(p.font.handheld_style, expected);
        }
        for key in [0, 0, 5, 8, 6, 8, 8] {
            step(&mut p, key)?;
        }
        assert!(storage.join("game.bin").is_file());
        assert!(p.return_to_title()?);
        assert_eq!(p.native_options.font_mode(), 1);
        return Ok(());
    }
    if read && std::env::var_os("KID_EXIT_SETTINGS").is_some() {
        let before = std::fs::read(storage.join("game.bin"))?;
        let pos = std::fs::read(storage.join("kid-placement-v1.bin"))?;
        for key in [8, 7, 0, 5, 5, 8, 6, 0, 0] {
            step(&mut p, key)?;
        }
        assert_eq!(p.settings.window_alpha, 93);
        assert_eq!(p.positions, [-5, 0]);
        assert!(!p.screen_open());
        assert_eq!(std::fs::read(storage.join("game.bin"))?, before);
        assert_eq!(std::fs::read(storage.join("kid-placement-v1.bin"))?, pos);
        return Ok(());
    }
    if read {
        assert_eq!(p.settings.window_alpha, 94);
        assert_eq!(p.positions, [-4, 0]);
        println!(
            "reopened alpha={} positions={:?}",
            p.settings.window_alpha, p.positions
        );
        return Ok(());
    }
    assert_eq!(p.settings.window_alpha, 96);
    if std::env::var_os("KID_OPTION_RESET").is_some() {
        for key in [4, 8, 6, 0, 3, 8, 8] {
            step(&mut p, key)?;
        }
        assert_eq!(p.settings.window_alpha, 95);
        for key in [0, 3, 6, 8, 8] {
            step(&mut p, key)?;
        }
        assert_eq!(p.settings.window_alpha, 96);
        return Ok(());
    }
    if std::env::var_os("KID_OPTION_STORY").is_some() {
        if let Ok(value) = std::env::var("KID_OPTION_SCREEN") {
            let n = value.parse::<i32>().unwrap();
            assert!((-16..=72).contains(&n));
            step(&mut p, 8)?;
            for _ in 0..n.unsigned_abs() {
                step(&mut p, if n < 0 { 7 } else { 6 })?;
            }
            for key in [0, 0, 0, 4, 4, 8] {
                step(&mut p, key)?;
            }
            assert_eq!(p.positions, [n, 0]);
        } else {
            for key in [8, 7, 7, 7, 7, 0, 5, 8, 6, 6, 6, 6, 0, 0, 0, 4, 4, 8] {
                step(&mut p, key)?;
            }
            assert_eq!(p.positions, [-4, 4]);
        }
        for (index, pc) in [104, 308].into_iter().enumerate() {
            if index == 1 {
                step(&mut p, 8)?;
            }
            let start = std::time::Instant::now();
            for tick in 0..600 {
                std::thread::sleep(
                    std::time::Duration::from_secs_f64(tick as f64 / 60.)
                        .saturating_sub(start.elapsed()),
                );
                p.mixer_tick();
                if p.feedback_active() {
                    p.feedback_tick();
                }
                p.render(None, Some(&cancel))?;
            }
            let frame = p.render(None, Some(&cancel))?;
            println!(
                "event {} {} {}",
                p.vm.member,
                p.vm.pc,
                p.message.visible.len()
            );
            assert_eq!((p.vm.member, p.vm.pc), (0, pc));
            std::fs::write(storage.join(format!("{pc}.rgba")), frame)?;
        }
        return Ok(());
    }
    for page in 0..5 {
        for row in 0..5 {
            step(&mut p, 8)?;
            let Some(super::screens::Screen::Settings { options, .. }) = &p.screen else {
                panic!()
            };
            assert_eq!(
                options.test_state(),
                (page, row % [3, 4, 4, 4, 4][page], true)
            );
            step(&mut p, 0)?;
            step(&mut p, 5)?;
        }
        step(&mut p, 11)?;
    }
    for key in [
        8, 7, 5, 0, 8, 7, 5, 8, 8, 0, 5, 8, 7, 5, 0, 8, 7, 5, 8, 8, 0, 5, 8, 6, 0, 8, 6, 8, 8, 0, 0,
    ] {
        step(&mut p, key)?;
    }
    assert_eq!(p.positions, [-4, 0]);
    assert_eq!(p.settings.window_alpha, 94);
    assert!(!p.screen_open());
    assert!(!storage.join("game.bin").exists());
    assert!(!storage.join("kid-placement-v1.bin").exists());
    // System Save, decline first, then reopen and confirm.
    for key in [5, 8, 0] {
        step(&mut p, key)?;
    }
    assert!(!storage.join("game.bin").exists());
    for key in [8, 6, 8, 8] {
        step(&mut p, key)?;
    }
    assert!(storage.join("game.bin").is_file());
    println!(
        "25 editor returns, positions={:?}, alpha={}",
        p.positions, p.settings.window_alpha
    );
    Ok(())
}

#[test]
#[ignore = "requires a local PC BIP game directory"]
fn pc_startup_title_resources() -> io::Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("KID_BIP_ROOT").unwrap());
    let base = root.join("File");
    let bundle = super::screens::bundle(&base, b"TITLE.BIP")?.unwrap();
    for (n, (w, h)) in [(512, 1024), (512, 64), (476, 229), (168, 416), (168, 416), (32, 128)]
        .into_iter().enumerate()
    {
        let image = super::screens::picture(&bundle, n)?;
        assert_eq!((image.w, image.h), (w, h));
        assert!(image.rgba.chunks_exact(4).any(|p| p[3] != 0));
    }
    let title = Title::load(&base, &Directory::load(&base)?)?.unwrap();
    let bg = title.background.unwrap();
    assert_eq!((bg.w, bg.h), (640, 448));
    for bank in ["bg.afs", "ev.afs", "chr.afs"] {
        let mut bundle = super::Bundle::open(&base.join(bank))?;
        let (image, _) = bundle.decode(0)?;
        assert!(image.w >= 640 && image.h >= 448);
    }
    Ok(())
}
