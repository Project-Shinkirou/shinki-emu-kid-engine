use super::{Command, image::Image};
use super::{history::History, paint};
use crate::slot::{Field, Slot};
use crate::{
    Archive, invalid,
    sc3::Script,
    vm::{Event, State, Text, deferred_dialogue},
};
use chrono::{Datelike, Timelike};
use std::{collections::BTreeMap, io, path::Path, sync::Arc};

fn stem(n: &[u8]) -> &[u8] {
    n.split(|b| *b == b'.').next().unwrap_or_default()
}
pub(super) fn lookup(a: &Archive, name: &[u8]) -> io::Result<usize> {
    a.entries()
        .iter()
        .position(|e| stem(&e.name).eq_ignore_ascii_case(stem(name)))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing resource"))
}
pub(super) fn image(a: &mut Archive, name: &[u8]) -> io::Result<Image> {
    let i = lookup(a, name)?;
    Image::decode(&a.read(i)?)
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lighting {
    Day,
    Dusk,
    Night,
}

impl Lighting {
    // N 1E336 / 62A0 use a fixed 160:96 blend. D 48B0 uses the
    // high byte of ARGB as the tint weight, with integer division by 255.
    fn apply(self, im: &mut Image, extended: bool) {
        let (color, weight, scale): ([u32; 3], u32, u32) = match (self, extended) {
            (Self::Day, _) => return,
            (Self::Dusk, false) => ([0xcc, 0x88, 0x66], 96, 256),
            (Self::Dusk, true) => ([0xaa, 0x66, 0x44], 80, 255),
            (Self::Night, false) => ([0x22, 0x44, 0x99], 96, 256),
            (Self::Night, true) => ([0x22, 0x44, 0x99], 96, 255),
        };
        for pixel in im.rgba.as_chunks_mut::<4>().0 {
            if pixel[3] == 0 {
                continue;
            }
            for (v, c) in pixel[..3].iter_mut().zip(color) {
                *v = ((u32::from(*v) * (scale - weight) + c * weight) / scale) as u8;
            }
        }
    }
}

fn character(
    archive: &mut Archive,
    name: &[u8],
    lighting: Option<Lighting>,
    extended: bool,
) -> io::Result<Image> {
    // SCRIP-400 supplies a physical key and a separate lighting argument.
    // SC3 encodes lighting before the optional variant suffix.
    let key = stem(name);
    // N 129BA / D 19538 inspect positions 7 and 6 independently.
    // A marker in position 6 is part of the physical daytime name.
    // Tinted forms use the six-byte stem and only an optional A suffix.
    let marker = key.get(6).map(u8::to_ascii_lowercase);
    let (base, light) = match (lighting, marker) {
        (Some(light), _) => (key.to_vec(), light),
        (None, None | Some(b'a')) => (key.to_vec(), Lighting::Day),
        (None, Some(code)) => {
            let mut physical = key[..6].to_vec();
            if key.get(7).is_some_and(|v| v.eq_ignore_ascii_case(&b'a')) {
                physical.push(b'a');
            }
            let light = if code == b'd' {
                Lighting::Dusk
            } else {
                Lighting::Night
            };
            if lookup(archive, &physical).is_ok() {
                (physical, light)
            } else if lookup(archive, key).is_ok() {
                // A different resource dialect may supply the complete name.
                (key.to_vec(), Lighting::Day)
            } else if physical.len() == 7 {
                physical.pop();
                (physical, light)
            } else {
                return Err(io::ErrorKind::NotFound.into());
            }
        }
    };
    let mut im = image(archive, &base)?;
    light.apply(&mut im, extended);
    Ok(im)
}
// N 2250 / D 2180 use UTC fields and the multimedia clock, not
// the scene timer. The CRT generator is shared across all SC3 tasks.
fn startup_seed() -> u32 {
    let utc = chrono::Utc::now();
    #[cfg(windows)]
    let ticks = unsafe { windows::Win32::Media::timeGetTime() };
    #[cfg(not(windows))]
    let ticks = utc.timestamp_millis() as u32;
    ticks
        .wrapping_add(u32::from(utc.year() as u16))
        .wrapping_add(u32::from(utc.month()) * u32::from(utc.day()))
        .wrapping_add(u32::from(utc.weekday().num_days_from_sunday()) * u32::from(utc.hour()))
        .wrapping_sub(u32::from(utc.minute()) * u32::from(utc.second()))
}

fn anchor(position: i32) -> Option<i32> {
    match position {
        0 => Some(600),
        1 => Some(400),
        2 => Some(200),
        _ => None,
    }
}
struct Task {
    state: State,
    data: Arc<[u8]>,
    group: i32,
}
enum LayerStep {
    Continue,
    Yield,
    Retry,
}
struct SavedBackground {
    name: Vec<u8>,
    image: Option<Image>,
    kind: i32,
    direction: i32,
}
struct SavedActor {
    name: Vec<u8>,
    image: Image,
    position: i32,
}
type SavedActors = [Option<SavedActor>; 2];
struct PendingRestore {
    effects: super::effects::PreparedEffects,
    background: Option<SavedBackground>,
    actors: Option<SavedActors>,
    occupied: [bool; 2],
    music: Option<super::audio::PreparedMusic>,
    slot: Slot,
    history: History,
    point: StoryPoint,
    backlog: Vec<String>,
}
use crate::vm::ReturnFrame;
struct StoryPoint {
    primary: usize,
    auxiliary: Option<usize>,
    caller: Option<ReturnFrame>,
    active: ReturnFrame,
    text: usize,
    pos: usize,
    data: Arc<[u8]>,
}
impl StoryPoint {
    fn install(self, state: &mut State, data: &mut Arc<[u8]>) {
        state.resume_story(self.caller, self.active, (self.text, self.pos));
        *data = self.data;
    }
}
pub(super) struct Game {
    pub(super) gpu_layers: Option<super::gpu::Layers>,
    missing: super::Missing,
    controls: Controls,
    preferences: preferences::Preferences,
    display: display::Display,
    pub(super) pad: keys::Pad,
    prompt: prompt::Layout,
    story_layout: prompt::Layout,
    choice_sheet: Option<Vec<u8>>,
    story_choices: Vec<String>,
    album: album::Album,
    progress: progress::Progress,
    browser: slots::Browser,
    append: Option<append::Program>,
    root: std::path::PathBuf,
    source: std::path::PathBuf,
    pub audio: super::audio::Audio,
    pub audio_failure: Option<io::ErrorKind>,

    pages: std::collections::VecDeque<dialogue::Page>,
    pub save_dir: Option<std::path::PathBuf>,
    original_dir: std::path::PathBuf,
    bookmark: Option<Slot>,
    restore: Option<PendingRestore>,
    history: History,
    initial_history: History,
    date_format: Option<calendar::DateFormat>,
    review_history: Option<History>,
    style: (i32, i32),
    dialogue_owner: Option<i32>,
    boundary: dialogue::Boundary,
    reveal: dialogue::Reveal,
    restored_group: bool,
    #[cfg(test)]
    event_anchor: (usize, usize, usize),
    dialogue_id: usize,
    bg_name: Vec<u8>,
    sprite_names: BTreeMap<i32, Vec<u8>>,
    scripts: Archive,
    slots: BTreeMap<i32, usize>,
    group: i32,
    groups: BTreeMap<i32, u32>,
    pending_frame: Option<scheduler::Frame>,
    displayed: Option<Arc<Vec<u8>>>,
    parents: Vec<Task>,
    suspended: std::collections::VecDeque<Task>,
    cache: BTreeMap<usize, Arc<[u8]>>,
    extended: bool,
    light_regions: Option<[u8; 64]>,
    surfaces: super::surfaces::Surfaces,
    system: Archive,
    pointer: (i32, i32),
    menu_input: bool,
    title_color_key: bool,
    movie_root: std::path::PathBuf,
    pub movie: Option<super::media::Movie>,
    movie_visible: bool,
    bg: Archive,
    art: Archive,
    data: Arc<[u8]>,
    state: State,
    pub waiting: bool,
    clock: std::time::Instant,
    late_polls: u8,
    paused_at: Option<std::time::Instant>,
    pub ended: bool,
    background: Option<Arc<Image>>,
    fill: u8,
    origin: (i32, i32),
    clock_text: Option<String>,
    standalone_score: bool,
    transition: transition::Transition,
    sprite_transition: transition::Transition,
    sprites: BTreeMap<i32, actors::Actor>,
    actor_swaps: [Option<actors::Swap>; 2],
    font: super::font::Face,
    typography: typography::Typography,
    encoding: &'static encoding_rs::Encoding,
    panel: Option<prompt::Detached>,
    exiting_choices: Option<prompt::Cursors>,
    message: String,
    options: Vec<String>,
    choice: usize,
    choice_committed: bool,
}
impl Game {
    pub(super) fn load(path: &Path) -> io::Result<Option<Self>> {
        let explicit = path.is_file();
        let root = if explicit {
            if !path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
            {
                return Ok(None);
            }
            path.parent().ok_or_else(invalid)?
        } else {
            path
        };
        let mut scripts = Archive::open(root.join("script.dat"))?;
        if scripts.kind() != crate::Kind::Lnk {
            return Ok(None);
        }
        let system = Archive::open(root.join("system.dat"))?;
        let pairs: [(&[u8], &[u8]); 2] = [(b"Startup_", b"Sub_"), (b"Startup", b"Sub")];
        // Match the actual archive names in initialized PE data. A
        // directory without a companion still supports data-only imports.
        let mut fallback = None;
        let selected = pairs.into_iter().find_map(|(e, s)| {
            let entry = lookup(&scripts, e).ok()?;
            let sub = lookup(&scripts, s).ok()?;
            if !explicit {
                fallback.get_or_insert((entry, sub, path.to_owned()));
            }
            let source = companion::select(
                path,
                &scripts.entries()[entry].name,
                &scripts.entries()[sub].name,
            )?;
            Some((entry, sub, source))
        });
        let Some((entry, sub, source)) = selected.or(fallback) else {
            return Ok(None);
        };
        let data = scripts.read(entry)?;
        let Ok(startup) = Script::parse(&data) else {
            return Ok(None);
        };
        let choice_sheet = crate::vm::declared_sheet(&startup, 8, [30, 30]).map(<[u8]>::to_vec);
        let bg = Archive::open(root.join("bg.dat"))?;
        let art = Archive::open(root.join("chara.dat"))?;
        let encoding = script_encoding(root)?;
        let typography = typography::Typography::load(&source);
        let effects = companion::effect_tables(&source);
        let initial_history =
            companion::find(&source, History::headers).unwrap_or_else(|| History::empty(root));
        let extended = stem(&scripts.entries()[entry].name).ends_with(b"_");
        let mode = companion::pixel_mode(&source, extended);
        let mut initial = State::renderer_entry(entry, extended);
        initial.reseed(startup_seed());
        initial.set(102, 2)?;
        let mut font = super::font::Face::default();
        font.simsun = typography.simsun;
        font.japanese = encoding == encoding_rs::SHIFT_JIS;
        let mut game = Self {
            gpu_layers: None,
            date_format: companion::find(&source, |data, _| {
                calendar::DateFormat::find(data, encoding)
            }),
            preferences: preferences::Preferences::load(&source, extended),
            display: Default::default(),
            missing: Default::default(),
            controls: Default::default(),
            pad: keys::Pad::load(&source, extended),
            prompt: Default::default(),
            story_layout: Default::default(),
            choice_sheet,
            story_choices: Vec::new(),
            album: album::Album::new(&source, &bg),
            progress: Default::default(),
            browser: Default::default(),
            append: None,
            root: root.to_owned(),
            audio: super::audio::Audio::open_pc(root, effects.ranges)?,
            light_regions: effects.light,
            typography,
            source,
            audio_failure: None,

            save_dir: None,
            original_dir: root.join("save"),
            bookmark: None,
            restore: None,
            history: initial_history.clone(),
            review_history: None,
            initial_history,
            style: (0, 2),
            dialogue_owner: None,
            boundary: Default::default(),
            reveal: Default::default(),
            restored_group: false,
            #[cfg(test)]
            event_anchor: (0, 0, 0),
            dialogue_id: 0,
            bg_name: vec![],
            sprite_names: Default::default(),
            pages: Default::default(),
            slots: BTreeMap::from([(0, entry), (1, sub)]),
            group: 0,
            groups: Default::default(),
            pending_frame: None,
            displayed: None,
            parents: vec![],
            suspended: Default::default(),
            cache: BTreeMap::new(),
            extended,
            surfaces: super::surfaces::Surfaces::new(mode),
            system,
            pointer: (2000, 2000),
            menu_input: false,
            title_color_key: false,
            movie_root: root.join("movie"),
            movie: None,
            movie_visible: false,
            scripts,
            bg,
            art,
            data: data.into(),
            state: initial,
            waiting: false,
            clock: std::time::Instant::now(),
            late_polls: 0,
            paused_at: None,
            ended: false,
            background: None,
            fill: 0,
            origin: (0, 0),
            clock_text: None,
            standalone_score: false,
            transition: Default::default(),
            sprite_transition: Default::default(),
            sprites: BTreeMap::new(),
            actor_swaps: [None, None],
            font,
            encoding,
            panel: None,
            exiting_choices: None,
            message: String::new(),
            options: vec![],
            choice: 0,
            choice_committed: false,
        };
        game.apply_preferences()?;
        Ok(Some(game))
    }
    pub(in crate::host) fn frame_period(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.audio.pc_period_ms().into())
    }
    pub fn accepts_input(&self) -> bool {
        self.dialogue_owner.is_some()
            || self.skipping()
            || self.movie.is_some()
            || self.state.awaiting_input
            || self.waiting
    }
    pub fn pause(&mut self, paused: bool) {
        if paused {
            self.pad.reset();
            self.controls.held = false;
            self.controls.effective_skip = false;
            self.state.input_masks = [0; 3];
        }
        self.audio.pause(paused);
        if let Some(movie) = &mut self.movie {
            movie.pause(paused)
        }
        if paused {
            self.paused_at.get_or_insert_with(std::time::Instant::now);
        } else if let Some(at) = self.paused_at.take() {
            self.clock += at.elapsed()
        }
    }
    fn restart(&mut self) -> io::Result<()> {
        let mut fresh = Self::load(&self.source)?.ok_or_else(invalid)?;
        fresh.audio.inherit_playback(&self.audio);
        fresh.state.inherit_banks(&mut self.state);
        fresh.save_dir = self.save_dir.take();
        fresh.progress = std::mem::take(&mut self.progress);
        fresh.font = std::mem::take(&mut self.font);
        fresh.typography = std::mem::take(&mut self.typography);
        fresh.display = std::mem::take(&mut self.display);
        std::mem::swap(&mut fresh.preferences, &mut self.preferences);
        fresh.waiting = true;
        *self = fresh;
        Ok(())
    }
    fn activate(&mut self, t: Task) -> Task {
        Task {
            state: self.state.replace_task(t.state),
            data: std::mem::replace(&mut self.data, t.data),
            group: std::mem::replace(&mut self.group, t.group),
        }
    }
    fn script_data(&mut self, id: usize) -> io::Result<Arc<[u8]>> {
        if id == self.state.script() {
            return Ok(self.data.clone());
        }
        self.cached_member(id)
    }
    // The return event has already switched the VM member, so the active
    // byte buffer may still belong to the callee at this point.
    fn cached_member(&mut self, id: usize) -> io::Result<Arc<[u8]>> {
        if let Some(data) = self.cache.get(&id) {
            return Ok(data.clone());
        }
        let data: Arc<[u8]> = self.scripts.read(id)?.into();
        Script::parse(&data)?;
        if data.len() <= 4 * 1024 * 1024 {
            if self.cache.len() >= 8 {
                self.cache.clear()
            }
            self.cache.insert(id, data.clone());
        }
        Ok(data)
    }
    // Both initializers clear twenty 32-bit script handles. Slot rebinding
    // removes the old entry even on a failed load. Running tasks retain
    // their own immutable buffer until the next explicit transfer.
    fn bind_member(&mut self, slot: i32, name: &[u8]) -> io::Result<(usize, Arc<[u8]>)> {
        if !(0..20).contains(&slot) {
            return Err(invalid());
        }
        self.slots.remove(&slot);
        if slot == 3 {
            self.state.auxiliary = None;
        }
        let id = lookup(&self.scripts, name)?;
        let data = self.script_data(id)?;
        self.slots.insert(slot, id);
        if slot == 3 {
            self.state.auxiliary = Some(id);
        }
        Ok((id, data))
    }
    fn spawn(&mut self, group: i32, slot: i32, label: i32) -> io::Result<()> {
        if !(0..scheduler::GROUP_COUNT).contains(&group) {
            return Err(invalid());
        }
        let id = *self.slots.get(&slot).ok_or_else(invalid)?;
        let data = self.script_data(id)?;
        let entry = ReturnFrame::at_label(
            id,
            slot,
            &Script::parse(&data)?,
            label.try_into().map_err(|_| invalid())?,
        )?;
        let mut state = self.state.child(id)?;
        state.enter_slot(entry, false);
        let parent = self.activate(Task { state, data, group });
        self.state.publish_stack(false);
        self.parents.push(parent);
        Ok(())
    }
    fn switch_slot(&mut self, slot: i32, label: i32, call: bool) -> io::Result<()> {
        let id = *self.slots.get(&slot).ok_or_else(invalid)?;
        let data = self.script_data(id)?;
        let entry = ReturnFrame::at_label(
            id,
            slot,
            &Script::parse(&data)?,
            label.try_into().map_err(|_| invalid())?,
        )?;
        if self.state.enter_slot(entry, call) {
            self.data = data;
        }
        Ok(())
    }
    fn place_character(
        &mut self,
        slot: i32,
        position: i32,
        name: &[u8],
        lighting: Option<Lighting>,
    ) -> io::Result<()> {
        let index = if slot == 0 { 0 } else { 1 };
        let im = character(&mut self.art, name, lighting, self.extended)?;
        self.install_actor(
            index,
            SavedActor {
                name: stem(name).to_vec(),
                image: im,
                position,
            },
        )
    }
    fn install_actor(&mut self, index: i32, actor: SavedActor) -> io::Result<()> {
        self.state.set(65 + index, actor.position)?;
        self.sprite_names.insert(index, actor.name);
        self.sprites
            .insert(index, (Arc::new(actor.image), actor.position));
        Ok(())
    }
    fn effect(&mut self, start: bool, mode: i32) -> io::Result<()> {
        super::effects::effect(
            &mut self.state,
            &mut self.system,
            &mut self.surfaces,
            &mut self.missing,
            super::effects::Renderer {
                prepared: self.restore.as_mut().map(|record| &mut record.effects),
                extended: self.extended,
                light: self.light_regions.as_ref(),
            },
            start,
            mode,
        )
    }
    fn layer_command(&mut self, mode: i32) -> io::Result<()> {
        match mode {
            0 => {
                self.transition.layer_task = Some(self.state.task_id());
                self.state.local(35, self.state.get(7)? << 16)?;
                // 1191A / 18564 leave the coordinates alone for
                // out-of-range selectors, but still publish the priority.
                let direction = self.state.get(59)?;
                if (0..=3).contains(&direction) {
                    self.origin = self.edge(direction);
                    self.state.local(32, self.origin.0 << 16)?;
                    self.state.local(33, self.origin.1 << 16)?;
                }
                self.state.local(34, 200)?;
            }
            1 => {
                self.transition.commit_background();
                self.state.publish_layer(self.state.get(67)?, 0x20000000)?;
                for index in [68, 69] {
                    self.state.publish_layer(self.state.get(index)?, 0)?;
                }
                self.state.set(55, 0)?;
                self.state.set(77, 0)?;
                self.state.set(78, 0)?;
                self.state.local(0, 0)?;
            }
            2 | 3 => {
                let slot = mode - 2;
                // 11A1B / 18665 read the current position at handoff,
                // after the script has had a chance to modify it.
                let position = self.state.get(65 + slot)?;
                if position == 255 {
                    return Ok(());
                }
                self.start_actor(slot);
                self.state.local(35, self.state.get(14 + slot)? << 16)?;
                if let Some((im, pos)) = self.sprites.get_mut(&slot)
                    && let Some(x) = anchor(position)
                {
                    *pos = position;
                    self.state.local(32, (x - im.w as i32 / 2) << 16)?;
                    self.state.local(33, (600 - im.h as i32) << 16)?;
                }
                self.state.local(34, if slot == 0 { 122 } else { 102 })?;
            }
            4 | 5 => {
                let index = mode - 4;
                self.actor_swaps[index as usize] = None;
                if let Some(scene) = &mut self.transition.resident {
                    scene.actors[index as usize] = None;
                }
                let visible = self.state.get(65 + index)? != 255;
                self.state.publish_layer(
                    self.state.get(68 + index)?,
                    if visible { 0x20008000 } else { 0 },
                )?;
                self.state.set(77 + index, i32::from(visible))?;
                self.state.local(0, 0)?;
                self.state.set(76, 0)?;
            }
            _ => self.missing.record("SC3", 0x1020, Some(mode)),
        }
        Ok(())
    }
    fn clear_characters(&mut self) -> io::Result<()> {
        self.state.set(65, 255)?;
        self.state.set(66, 255)?;
        self.sprite_transition = Default::default();
        self.sprite_names.clear();
        self.sprites.clear();
        self.actor_swaps = [None, None];
        Ok(())
    }
    fn decode_background(&mut self, name: &[u8], op: u16) -> io::Result<(Image, bool)> {
        let source = if lookup(&self.bg, name).is_ok() {
            &mut self.bg
        } else {
            &mut self.system
        };
        let decoded = image(source, name);
        let loaded = decoded.is_ok();
        let background = match decoded {
            Ok(im) => im,
            // 100C, 1010, and 1028 (1289C / 1940F) allocate a fresh
            // viewport when loading fails, then complete the transition.
            // Calendar readers also continue after a diagnostic (1136A /
            // 17F28, 18148 / 1F052). Use black if surface 24 is unavailable.
            Err(e)
                if matches!(op, 0x100c | 0x1010 | 0x101b | 0x1028)
                    && matches!(
                        e.kind(),
                        io::ErrorKind::InvalidData
                            | io::ErrorKind::NotFound
                            | io::ErrorKind::Unsupported
                    ) =>
            {
                self.missing.record(
                    "SC3 background decode",
                    op,
                    lookup(source, name).ok().map(|i| i as i32),
                );
                Image {
                    w: 800,
                    h: 600,
                    rgba: [0, 0, 0, 255].repeat(800 * 600),
                }
            }
            Err(e) => return Err(e),
        };
        Ok((background, loaded))
    }
    fn load_background(&mut self, name: &[u8], mode: i32, op: u16) -> io::Result<bool> {
        let (background, loaded) = self.decode_background(name, op)?;
        self.bg_name = stem(name).to_vec();
        self.background = Some(Arc::new(background));
        self.clear_characters()?;

        self.origin = self.edge(mode);
        self.state.set(59, mode)?;
        Ok(loaded)
    }
    fn request_layers(
        &mut self,
        op: u16,
        args: &[i32],
        names: &[&[u8]],
        lighting: Option<Lighting>,
    ) -> io::Result<LayerStep> {
        let key = State::layer_busy_key(op).ok_or_else(invalid)?;
        if self.state.layer_busy(key)? {
            return Ok(LayerStep::Retry);
        }
        match op {
            0x1010 | 0x100c => {
                if self.bg_name.eq_ignore_ascii_case(stem(names[0])) {
                    return Ok(LayerStep::Continue);
                }
                self.state.set(56, if op == 0x100c { 3 } else { 0 })?;
                let i = usize::from(op == 0x100c);
                self.prepare_background(args[i], args[i + 1])?;
                if self.load_background(names[0], if op == 0x100c { args[0] } else { 0 }, op)? {
                    self.observe_gallery(names[0])?;
                }
                self.set_window(false)?;
            }
            0x100d | 0x100f => {
                let (fill, mode, speed) = if op == 0x100d {
                    (0, args[0], 2)
                } else {
                    (args[0], args[1], args[2])
                };
                if self.state.get(56)? == fill.wrapping_add(1) {
                    return Ok(LayerStep::Continue);
                }
                self.prepare_background(mode, speed)?;
                self.fill = if op == 0x100d || fill == 0 { 0 } else { 255 };
                self.state.set(56, fill.wrapping_add(1))?;
                self.set_window(false)?;
                self.state.set(59, 0)?;
                self.origin = (0, 0);
                self.bg_name.clear();
                self.background = None;
                self.clear_characters()?
            }
            0x1011..=0x1015 => self.change_characters(op, args, names, lighting)?,

            0x1028 => {
                if let Some(bg) = self.restore.as_mut().and_then(|r| r.background.take())
                    && !bg.name.is_empty()
                {
                    self.install_saved_background(bg)?;
                }
            }
            0x1029 => {
                if let Some((actors, occupied)) = self
                    .restore
                    .as_mut()
                    .and_then(|r| r.actors.take().map(|actors| (actors, r.occupied)))
                {
                    self.install_saved_actors(actors, occupied)?;
                }
            }
            _ => unreachable!(),
        }
        // A completed character request still ends this task's turn.
        // Only an outstanding handoff rewinds the instruction cursor.
        Ok(if self.state.layer_busy(key)? {
            LayerStep::Retry
        } else if matches!(op, 0x1011..=0x1015 | 0x1029) {
            LayerStep::Yield
        } else {
            LayerStep::Continue
        })
    }
    fn retry_instruction(&mut self, pc: usize, pending: bool) -> Event<'static> {
        if pending {
            self.state.set_event_pc(pc);
            Event::Yield
        } else {
            Event::Continue
        }
    }

    /// SC3 100E moves the persistent background task in 16.16 units.
    /// Keep the previous edge mask until both axes have arrived.
    fn pan_background(&mut self, mode: i32, speed: i32) -> io::Result<bool> {
        let previous = self.state.get(59)?;
        let layer = self.state.get(67)?;
        let target = self.edge(mode);
        let step = speed << 16;
        let mut pending = false;
        for (axis, origin, end) in [
            (0, &mut self.origin.0, target.0),
            (1, &mut self.origin.1, target.1),
        ] {
            let bit = 1 << axis;
            let current = self
                .state
                .layer_position(layer, axis, *origin << 16, |pos| {
                    if (previous ^ mode) & bit == 0 {
                        return pos;
                    }
                    let limit = end << 16;
                    if mode & bit == 0 && pos < 0 {
                        let next = pos.wrapping_add(step).min(0);
                        pending |= next < 0;
                        next
                    } else if mode & bit != 0 && pos > limit {
                        let next = pos.wrapping_sub(step).max(limit);
                        pending |= next > limit;
                        next
                    } else {
                        pos
                    }
                });
            *origin = current >> 16;
        }
        if !pending {
            self.state.set(59, mode)?;
        }
        Ok(pending)
    }
    fn edge(&self, bits: i32) -> (i32, i32) {
        self.background.as_ref().map_or((0, 0), |im| {
            (
                if bits & 1 != 0 { 800 - im.w as i32 } else { 0 },
                if bits & 2 != 0 { 600 - im.h as i32 } else { 0 },
            )
        })
    }
    fn advance(
        &mut self,
        confirm: bool,
        cancelled: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<()> {
        self.waiting = false;
        if self.pending_frame.is_none() {
            self.step_transition()?;
        }
        // Host-only waits suspend the snapshot. Dialogue instead yields
        // to the next scheduled task after each text update.
        if self.pending_frame.is_none() {
            self.pending_frame = self.frame();
            if self.pending_frame.is_none() {
                return Ok(());
            }
        }
        let confirmed_owner = self
            .dialogue_owner
            .filter(|_| confirm)
            .and_then(|id| self.state.task_serial(id));
        for _ in 0..8192 {
            if cancelled.is_some_and(|c| c.load(std::sync::atomic::Ordering::Acquire)) {
                return Ok(());
            }

            let data = self.data.clone();
            let s = Script::parse(&data)?;
            let instruction_pc = self.state.pc;
            let event = if !self.state.in_animation()
                && self.dialogue_turn(
                    &s,
                    confirmed_owner.is_some()
                        && confirmed_owner == self.state.task_serial(self.state.task_id()),
                )? {
                Event::Yield
            } else {
                self.state
                    .step_with_clock(&s, || self.clock.elapsed().as_millis() as u32)?
            };
            // Native wait handlers leave the instruction cursor unchanged
            // until completion, so expressions are re-read on each visit.
            let event = match event {
                // N DCC0 consumes a path and layout but does not install
                // a surface. D 14220 has an additional archive expression.
                Event::Native { op: 0x102, .. } if !self.extended => Event::Continue,
                Event::Native {
                    op: op @ (0x102 | 0x113),
                    args,
                    names,
                } => {
                    let [slot, archive, _, layout, label] = args[..] else {
                        return Err(invalid());
                    };
                    let source = match archive {
                        0 => Some(&mut self.art),
                        1 => Some(&mut self.bg),
                        3 => Some(&mut self.system),
                        _ => None,
                    };
                    let decoded = source
                        .ok_or(io::ErrorKind::Unsupported.into())
                        .and_then(|source| source.read(lookup(source, names[0])?))
                        .and_then(|data| Image::decode_surface(&data));
                    match decoded {
                        Ok(im) => {
                            let layout = match layout {
                                1 | 2 => layout,
                                _ => 0,
                            };
                            let table = if layout == 0 {
                                &[][..]
                            } else {
                                s.block(label as usize).ok_or_else(invalid)?
                            };
                            if op == 0x102 {
                                self.surfaces.install_bitmap(slot, im, layout, table)?;
                            } else {
                                self.surfaces.install_decoded(slot, im, layout, table)?;
                            }
                            Event::Continue
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                io::ErrorKind::NotFound
                                    | io::ErrorKind::Unsupported
                                    | io::ErrorKind::InvalidData
                            ) =>
                        {
                            #[cfg(debug_assertions)]
                            eprintln!("SC3 surface slot={slot} archive={archive} error={e}");
                            self.missing.record("SC3 surface load", op, Some(slot));
                            Event::Yield
                        }
                        Err(e) => return Err(e),
                    }
                }
                Event::Native {
                    op: op @ (0x1018 | 0x1019),
                    ..
                } => {
                    let pending = self.window_request(op == 0x1019)?;
                    self.retry_instruction(instruction_pc, pending)
                }
                Event::Native {
                    op: 0x101b, names, ..
                } => {
                    if self.calendar_step(names[0])? {
                        self.state.set_event_pc(instruction_pc);
                    }
                    Event::Yield
                }
                Event::Native { op, args, names } if State::layer_busy_key(op).is_some() => {
                    match self.request_layers(op, &args, &names, None)? {
                        LayerStep::Retry => self.retry_instruction(instruction_pc, true),
                        LayerStep::Yield => Event::Yield,
                        LayerStep::Continue => Event::Continue,
                    }
                }
                Event::Native {
                    op: 0x1003, args, ..
                } => {
                    self.state.set(2, 0)?;
                    if self.state.get(86)? != 0 {
                        self.retry_instruction(instruction_pc, true)
                    } else if !self.choice_committed && !self.story_choices.is_empty() {
                        self.start_story_choices()?;
                        self.retry_instruction(instruction_pc, true)
                    } else {
                        // F2D2 / 15A72 read the final value from global 0.
                        let result = self.state.get(0)?.wrapping_sub(1);
                        self.choice_committed = false;
                        self.state.set(args[0], result)?;
                        self.story_choices.clear();
                        // F2E5 calls AC50 after writing the zero-based result.
                        if let Some(key) = self.state.task_value(self.state.task_id(), 35) {
                            self.surfaces.clear_cell(key)?;
                        }
                        self.message.clear();
                        self.reveal = Default::default();
                        self.audio.clear_voice();
                        for field in [75, 78, 79, 80] {
                            self.state.local(field, 0)?;
                        }
                        Event::Continue
                    }
                }
                Event::Native {
                    op: 0x102b, args, ..
                } => {
                    if self.state.get(127)? != 0 {
                        self.retry_instruction(instruction_pc, true)
                    } else if self.state.get(129)? != 0 {
                        self.surfaces.remove(36);
                        Event::Yield
                    } else {
                        self.start_prompt(args[0])?;
                        self.retry_instruction(instruction_pc, true)
                    }
                }
                // F0E0 / 15860 finish the stop command before yielding.
                Event::Native {
                    op: 0x1002,
                    ref args,
                    ..
                } if args.first() == Some(&4) => {
                    self.effect(false, 4)?;
                    Event::Yield
                }
                Event::Native {
                    op: 0x1016, args, ..
                } => {
                    self.request_score(args[0], args[1])?;
                    self.retry_instruction(instruction_pc, true)
                }
                Event::Native { op: 0x100a, .. } => {
                    self.retry_instruction(instruction_pc, self.audio.playing(1))
                }
                Event::Native {
                    op: 0x100e, args, ..
                } => {
                    let pending = self.pan_background(args[0], args[1])?;
                    self.state.set(143, i32::from(pending))?;
                    self.retry_instruction(instruction_pc, pending)
                }
                other => other,
            };
            match event {
                Event::Continue => {}
                Event::Talk(n) => {
                    self.state.pending_talk = Some(n);
                    self.dialogue_mode(true)?;
                    if !self.yield_task() {
                        return Ok(());
                    }
                }
                Event::Transfer {
                    slot,
                    call,
                    name,
                    label,
                } => {
                    let (id, data) = self.bind_member(slot, name)?;
                    let entry = ReturnFrame::at_label(id, slot, &Script::parse(&data)?, label)?;
                    if self.state.enter_slot(entry, call) {
                        self.data = data;
                    } else {
                        self.missing
                            .record("SC3 file call stack full", 0x1005, Some(slot));
                    }
                }
                Event::Return => self.data = self.cached_member(self.state.script())?,
                Event::Yield => {
                    if !self.yield_task() {
                        return Ok(());
                    }
                }
                Event::End => {
                    // Keep dead handles valid through the remaining turns.
                    // Empty-stack returns also stop rather than spin forever.
                    self.state.local(0, 0x0800_0000)?;
                    if !self.yield_task() {
                        return Ok(());
                    }
                }
                Event::Native { op, args, names } => match op {
                    4 => {
                        let name = s
                            .code_from(args[2] as usize)
                            .ok_or_else(invalid)?
                            .split(|&b| b == 0)
                            .next()
                            .ok_or_else(invalid)?;
                        if let Err(e) = self.bind_member(args[1], name) {
                            if e.kind() != io::ErrorKind::NotFound {
                                return Err(e);
                            }
                            self.missing.record("SC3 slot load", 4, Some(args[1]));
                        }
                    }
                    12 | 13 | 0x800c | 0x800d => self.switch_slot(args[0], args[1], op & 1 == 1)?,
                    1 | 0x8001 => self.spawn(args[0], args[1], args[2])?,
                    2 => {
                        let id = args[0];
                        if id == self.state.task_id() {
                            if !self.dispatch_next(true) {
                                return Ok(());
                            }
                        } else {
                            self.suspended.retain(|t| t.state.task_id() != id);
                            self.parents.retain(|t| t.state.task_id() != id);
                            self.release_task(id);
                        }
                    }
                    3 => return self.restart(),
                    0x20 => {
                        self.ended = true;
                        return Ok(());
                    }
                    0x1f => {
                        if let Some(dir) = &self.save_dir {
                            self.history.flush(dir)?
                        } else {
                            self.missing.record("SC3 history", op, None)
                        }
                    }
                    0x19 | 0x8019 => self.group_command(args[0], args[1], op)?,
                    0x103 => self.surfaces.configure(&s, &args)?,
                    0x114..=0x117 => {
                        // Resolve the startup mask lazily so a data-only
                        // import without transitions need not contain it.
                        if !self.extended
                            && op != 0x117
                            && self.surfaces.image(23).is_none()
                            && let Ok(mask) = lookup(&self.system, b"mask")
                                .and_then(|i| self.system.read(i))
                                .and_then(|bytes| Image::decode_matte(&bytes))
                        {
                            self.surfaces.install(23, mask, 0, &[])?;
                        }
                        if self.extended
                            && op == 0x115
                            && !self.surfaces.strips.texture_ready()
                            && let Ok(mask) = image(&mut self.system, b"fadebg2")
                            && (mask.w, mask.h) == (256, 192)
                        {
                            self.surfaces.strips.texture(&mask);
                        }
                        if !self.surfaces.transition(
                            op,
                            args[0],
                            args[1],
                            &self.state,
                            self.extended,
                        )? {
                            self.missing.record("SC3", op, Some(args[0]))
                        }
                    }
                    0x104 => self.surfaces.remove(args[0]),
                    0x105 => self.surfaces.fill(args[0], args[1]),
                    0x106 => {
                        if matches!(args[1], 1 | 2) {
                            let table = s.block(args[2] as usize).ok_or_else(invalid)?;
                            self.surfaces.set_layout(args[0], args[1], table)?;
                        }
                    }
                    0x108 | 0x109 => {
                        for i in 0..4 {
                            self.state
                                .local(95 + i as i32, args.get(i).copied().unwrap_or(0))?;
                        }
                    }
                    0x10a..=0x10c => {
                        let mut result = 0;
                        if let Some(area) = self.surfaces.bounds(&self.state, self.state.task_id())
                        {
                            match op {
                                0x10a => result = i32::from(area.contains(args[0], args[1])),
                                0x10b => {
                                    result = i32::from(
                                        self.surfaces
                                            .bounds(&self.state, args[0])
                                            .is_some_and(|b| area.intersects(&b)),
                                    )
                                }
                                _ => {
                                    // E360 / 149A3 start at the group head, including
                                    // the caller when it belongs to the queried group.
                                    result = self
                                        .task_groups()
                                        .filter(|&(_, group)| group == args[0])
                                        .filter_map(|(id, _)| {
                                            let serial = self.state.task_serial(id)?;
                                            let other = self.surfaces.bounds(&self.state, id)?;
                                            area.intersects(&other).then_some((serial, id))
                                        })
                                        .min()
                                        .map_or(0, |(_, id)| id);
                                }
                            }
                        }
                        self.state.local(7, result)?;
                    }
                    0x110 | 0x111 => {
                        self.begin_transition(op == 0x111)?;
                        self.step_transition()?;
                    }
                    0x112 => self.surfaces.transfer(args[0], args[1])?,
                    0x1020 => self.layer_command(args[0])?,
                    0x1021 => self.update_prompt(args[0], true)?,
                    0x102a if args[0] == 0 => {
                        // N 12DE2 and D 199C2 have overlapping hit regions.
                        // Later opaque hits take priority over earlier ones.
                        let offsets = [0, 46, 248, 478, 595];
                        let pos = self.state.pointer;
                        let keys = self.state.input_masks[1];
                        let mut selected = self.state.get(108)?;
                        if pos.0 != 2000 {
                            selected = 0;
                            if (187..600).contains(&pos.1) {
                                for (index, end, delta) in [
                                    (2, 520, -248),
                                    (0, 278, 272),
                                    (3, 671, 72),
                                    (1, 276, 697),
                                    (4, 787, 378),
                                ] {
                                    if (offsets[index]..end).contains(&pos.0)
                                        && self.surfaces.alpha_at(
                                            24,
                                            (pos.0 + delta) as usize,
                                            (pos.1 - 187) as usize,
                                        ) > 100
                                    {
                                        selected = index as i32 + 1;
                                    }
                                }
                            }
                        } else {
                            if keys & 1 != 0 {
                                selected = if selected <= 1 { 5 } else { selected - 1 }
                            }
                            if keys & 2 != 0 {
                                selected = if selected >= 5 { 1 } else { selected + 1 }
                            }
                        }
                        self.state.set(108, selected)?;
                        if (1..=5).contains(&selected) {
                            self.state.local(0, 0x20000000)?;
                            self.state.local(35, (24 << 16) + selected - 1)?;
                            self.state.local(33, 187 << 16)?;
                            self.state.local(34, 200)?;
                            self.state.local(32, offsets[selected as usize - 1] << 16)?;
                        } else {
                            self.state.local(0, 0)?
                        }
                    }
                    0x102a => self.album_command(args[0])?,
                    0x102c => self.update_prompt(args[0], false)?,
                    0x1022 => {
                        self.movie = None;
                        self.audio.stop(3);
                        self.movie_visible = false;
                        match super::media::Movie::start(&self.movie_root, names[0]) {
                            Ok(movie) => self.movie = Some(movie),
                            Err(err) => self.movie_error(err),
                        }
                    }
                    0x1023 => {
                        self.movie = None;
                        self.movie_visible = false;
                        self.audio.stop(3);
                        self.state.set(144, 0)?;
                    }
                    0x1024 => {
                        self.movie_visible = args[0] != 0;
                        self.state.set(144, i32::from(self.movie_visible))?;
                    }
                    0x102d => self.state.local(
                        7,
                        i32::from(self.movie.as_ref().is_some_and(|m| m.playing())),
                    )?,
                    0x102e => {
                        // Do not strand the time-poll loop on a missing
                        // stream or on a shortened replacement clip.
                        let waiting = self
                            .movie
                            .as_ref()
                            .is_some_and(|movie| movie.before(args[0]));
                        self.state.local(7, i32::from(waiting))?;
                    }
                    0x1025 => self.review_command(args[0])?,
                    0x1027 => match args[0] {
                        mode @ (0..=3 | 11..=18) => self.slot_browser(mode, cancelled)?,
                        // Both dispatch entries target the plain return at 1274D / 19284.
                        7 | 8 => {}
                        9 => {
                            self.surfaces
                                .copy_within(24, (0, 1536), [0, 1776, 520, 48], 0xff00)?
                        }
                        10 => self.capture_slot_frame(0)?,
                        4 => {
                            let id = self.slot_number()?;
                            let mut record = match self.browser.candidate.take() {
                                Some((key, prepared)) if key == id => prepared,
                                _ => self.prepare_numbered(id, cancelled)?,
                            };
                            // 124DD clears bitmap 6. 190A0 and 190AF clear both
                            // bitmap and texture after the candidate has been validated.
                            self.surfaces.zero_surface(6);
                            // Native BD10 invokes B530 before the layer scripts.
                            self.apply_slot_variables(&mut record)?;
                            self.restore = Some(record);
                        }
                        5 => self.write_slot()?,
                        6 => {
                            if let Some(record) = self.restore.take() {
                                self.resume_story_task(record)?;
                                if !self.dispatch_next(false) {
                                    return Ok(());
                                }
                            }
                        }
                        _ => self.missing.record("SC3", op, args.first().copied()),
                    },
                    0x1026 => self.title_command(args[0])?,
                    0x1001 | 0x1002 => self.effect(op == 0x1001, args[0])?,
                    0x1000 => {
                        self.dialogue_owner = None;
                        self.boundary = Default::default();
                        self.state.reset_scene(self.extended)?;
                        self.transition = Default::default();
                        self.sprite_transition = Default::default();
                        self.audio.reset_scene();
                        self.history.replace(self.initial_history.clone());
                        self.controls.clear_history();
                        // Load scripts run 1000 after confirmation and before
                        // 1027/4. Keep the prepared selection across that reset.
                        self.restore = None;
                        self.restored_group = false;
                        self.message.clear();
                        self.pages.clear();
                        self.reveal = Default::default();
                        self.options.clear();
                        self.story_choices.clear();
                        self.choice = 0;
                        self.choice_committed = false;
                        self.panel = None;
                        self.exiting_choices = None;
                        self.surfaces.remove(5);
                        self.fill = 0;
                        self.origin = (0, 0);
                        self.menu_input = false;
                        self.clock_text = None;
                        self.standalone_score = false;

                        self.bg_name.clear();
                        self.background = None;
                        self.sprite_names.clear();
                        self.sprites.clear();
                        self.actor_swaps = [None, None];
                    }

                    0x100b if self.skipping() => {}
                    0x1006..=0x1009 | 0x100b => {
                        if let Some(cancel) = cancelled
                            && let Err(e) = self.audio.cue(op, &args, &names, cancel)
                        {
                            if self.audio_failure.is_none() {
                                eprintln!("KID audio {op:x}: {e}");
                            }
                            self.audio_failure = Some(e.kind());
                        }
                    }
                    0x1017 => self.request_clock(self.state.get(252)?, self.state.get(253)?)?,
                    0x101a => self.state.set(54, args[0])?,
                    0x101d => self.reload_progress()?,
                    0x101e => self.commit_progress(true)?,
                    _ => self.missing.record("SC3", op, None),
                },
            }
        }
        Err(invalid())
    }
    fn empty_frame(&self) -> Vec<u8> {
        Self::solid_frame(self.fill)
    }
    fn solid_frame(color: u8) -> Vec<u8> {
        let mut pixels = vec![color; 800 * 600 * 4];
        for p in pixels.as_chunks_mut::<4>().0 {
            p[3] = 255
        }
        pixels
    }
    fn draw_background(
        &self,
        task: i32,
        pixels: &mut [u8],
        old: Option<&transition::ResidentScene>,
        gpu: Option<&mut super::gpu::Layers>,
    ) {
        let (background, origin, color) = match old {
            Some(scene) => (scene.image.as_ref(), scene.origin, scene.fill),
            None => (self.background.as_ref(), self.origin, self.fill),
        };
        let coord = |key, default| {
            self.state
                .task_value(task, key)
                .map_or(default, |v| v >> 16)
        };
        let pos = (coord(32, origin.0), coord(33, origin.1));
        let reg = |key| {
            if task == 0 {
                0
            } else {
                self.state.task_value(task, key).unwrap_or_default()
            }
        };
        if let Some(plan) = gpu {
            if let Some(image) = background {
                // Exclude classic masks, color key, weighted blends and extended effects.
                if reg(0) as u32 & 0x1ff000 == 0 && !self.surfaces.mode.low_color() {
                    plan.push(image, pos, 255, false);
                } else {
                    plan.seal(pixels);
                }
            } else if task == 0 {
                plan.clear([color; 3]);
            } else {
                plan.seal(pixels);
            }
        }
        if background.is_none() && task == 0 {
            for p in pixels.as_chunks_mut::<4>().0 {
                *p = [color, color, color, 255];
            }
            return;
        }
        let fill;
        let image: &Image = if let Some(image) = background {
            image
        } else {
            fill = Image {
                w: 800,
                h: 600,
                rgba: Self::solid_frame(color),
            };
            &fill
        };
        if self.extended && self.surfaces.draw_special(image, false, pixels, pos, reg) {
            return;
        }
        let blit = self
            .surfaces
            .classic_mask(reg(0) as u32, reg(37))
            .unwrap_or_else(|| super::image::Blit::new(reg, self.surfaces.mode, Some(0), None));
        image.blit(pixels, pos, [0, 0, image.w, image.h], blit);
    }
    fn scene_pixels(&mut self) -> io::Result<Vec<u8>> {
        let mut pixels = self.empty_frame();
        self.draw_layers(&mut pixels, false)?;
        Ok(pixels)
    }
    pub(super) fn render(
        &mut self,
        action: Option<Command>,
        cancelled: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<Arc<Vec<u8>>> {
        let pixels = self.render_frame(action, cancelled)?;
        // AA10 / AAC0, 10F60 / 11010. Publish only a completed frame,
        // including staged slot restores and SCRIP-400 history groups.
        if let Some(dir) = &self.save_dir
            && let Err(e) = self.history.flush_pending(dir)
        {
            self.missing.record("SC3 history write", 0x1f, None);
            eprintln!("KID history change remains in memory: {}", e.kind());
        }
        let pixels = Arc::new(pixels);
        self.displayed = Some(Arc::clone(&pixels));
        Ok(pixels)
    }
    fn movie_error(&mut self, err: io::Error) {
        self.movie = None;
        self.audio.stop(3);
        self.missing.record("SC3 movie", 0x1022, None);
        eprintln!("KID movie unavailable: {err}");
    }
    // 5101..51A8 / BAA1..BB48 run before script dispatch even
    // when the dialogue task remains parked on a key.
    fn begin_poll(&mut self) -> io::Result<()> {
        // TrackPopupMenu runs its own message loop. Host menu navigation
        // must not consume guest random draws or audio-delay ticks.
        if matches!(
            self.controls.panel,
            Panel::Menu | Panel::Effects | Panel::Fonts(_) | Panel::Display
        ) {
            return Ok(());
        }
        // 1FEA3 / 24F40 pass a late-frame flag at most twice in a row.
        let now = self.clock.elapsed().as_millis() as u32;
        self.late_polls = if now.wrapping_sub(self.state.milliseconds) > self.audio.pc_period_ms()
            && self.late_polls < 2
        {
            self.late_polls + 1
        } else {
            0
        };
        self.state.milliseconds = now;
        if self.audio.sc3_pending()
            && let Err(err) = self.audio.sc3_tick()
        {
            if self.audio_failure.is_none() {
                eprintln!("KID effect replay: {err}");
            }
            self.audio_failure = Some(err.kind());
        }
        self.state.random_below(20)?;
        // 51AD / BB4D tick the script's menu inhibit counter before
        // checking the menu edge. Preserve the low-two-bit operation.
        let inhibit = self.state.get(104)?;
        if inhibit != 0 {
            self.state.set(104, (inhibit & 3) - 1)?;
        }
        Ok(())
    }

    pub(super) fn idle_poll(&mut self) -> io::Result<()> {
        self.begin_poll()?;
        self.sample_input(0, false)
    }

    fn sample_input(&mut self, pulse: i32, hidden: bool) -> io::Result<()> {
        self.state.input_masks = self.pad.sample(pulse);
        if hidden && self.state.get(141)? == 0 {
            self.state.input_masks[1] = 0;
        }
        self.poll_skip()?;
        if self.state.input_masks[0] & 15 != 0 {
            self.pointer = (2000, 2000);
            self.state.pointer = self.pointer;
        }
        self.pad.finish_poll(&mut self.state.input_masks);
        Ok(())
    }

    fn render_frame(
        &mut self,
        action: Option<Command>,
        cancelled: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<Vec<u8>> {
        self.begin_poll()?;
        let hidden = self.state.get(141)? != 0;
        let menu = matches!(
            self.controls.panel,
            Panel::Menu
                | Panel::Effects
                | Panel::Display
                | Panel::Fonts(_)
                | Panel::Save
                | Panel::Load
                | Panel::ConfirmSave
                | Panel::ConfirmTitle
                | Panel::ConfirmExit
        );
        let action = action.or_else(|| self.pad.take_edge());
        let action = if self.pad.guarded() && matches!(action, Some(Command::Page(_))) {
            None
        } else {
            self.control(action, cancelled)?
        };
        match action {
            Some(Command::Click(x, y)) => self.pointer = (x, y),
            // Keyboard confirmation in the resident browser must not hit-test
            // the mouse position retained from the title or a previous row.
            Some(Command::Advance) if matches!(self.state.get(101)?, 2 | 3) => {
                self.pointer = (2000, 2000)
            }
            Some(Command::Move(d) | Command::Horizontal(d)) if d != 0 => {
                self.pointer = (2000, 2000)
            }
            _ => {}
        }
        self.state.pointer = self.pointer;
        let pulse = match action {
            Some(Command::Advance | Command::Click(..)) => 0x110,
            Some(Command::Cancel | Command::Space) => 0x20,
            Some(Command::Icon(d)) if d != 0 => {
                if d < 0 {
                    0x4000
                } else {
                    0x8000
                }
            }
            Some(Command::Page(d)) if d != 0 => {
                if d < 0 {
                    0x10001000
                } else {
                    0x20002000
                }
            }
            Some(Command::Horizontal(d)) if d != 0 => {
                if d < 0 {
                    1
                } else {
                    2
                }
            }
            Some(Command::Move(d)) if d != 0 => {
                if d < 0 {
                    4
                } else {
                    8
                }
            }
            _ => 0,
        };
        if pulse != 0 && std::env::var_os("KID_ALBUM_TRACE").is_some() {
            eprintln!(
                "album input pulse={pulse:x} pointer={:?} title={} page={} cell={} script={} pc={:x}",
                self.pointer,
                self.menu_input,
                self.state.get(108)?,
                self.state.get(111)?,
                self.state.script(),
                self.state.pc
            );
        }
        self.sample_input(pulse, hidden)?;
        // 20AAB / 25990 arm the guard after TrackPopupMenu returns.
        if menu && self.controls.panel == Panel::Story {
            self.state.input_masks = [0; 3];
            self.pad.guard_input();
        }
        // 540D / BDAD sample the cancel edge before dispatch. Opening
        // a file hides the viewport but only 1023/1024 change word 144.
        if self.state.get(144)? != 0 {
            self.state
                .set(267, i32::from(self.state.input_masks[1] & 0x20 != 0))?;
        }
        // The VM continues while the movie plays. The scene script polls
        // time/EOF and decides whether a skip should actually end playback.
        if let Some(movie) = self.movie.as_mut()
            && let Err(err) = movie.poll(&mut self.audio)
        {
            self.movie_error(err);
        }
        let action = if let Some(Command::Click(x, y)) = action {
            if !self.options.is_empty() {
                let index = if let Some(panel) = &self.panel {
                    panel.hit(x, y)
                } else {
                    super::pick(800, 600, self.options.len(), x, y)
                };
                if let Some(index) = index {
                    self.choice = index;
                    Some(Command::Advance)
                } else {
                    Some(Command::Move(0))
                }
            } else {
                Some(Command::Advance)
            }
        } else {
            action
        };
        let confirmed =
            matches!(action, Some(Command::Advance)) && self.state.input_masks[1] & 0x10 != 0;
        if self.controls.panel == Panel::Story {
            if let Some(index) = self
                .panel
                .as_ref()
                .and_then(|p| p.hit(self.pointer.0, self.pointer.1))
            {
                self.choice = index;
            }
            if let Some(Command::Move(delta)) = action
                && !self.options.is_empty()
            {
                self.choice =
                    (self.choice as i32 + delta).rem_euclid(self.options.len() as i32) as usize;
            }
            if self.waiting
                || self.dialogue_owner.is_some()
                || !matches!(action, Some(Command::Move(_)))
            {
                self.advance(confirmed, cancelled)?;
            }
        }
        self.tick_append(confirmed, cancelled)?;
        if self.controls.panel == Panel::Story {
            self.advance_detached_choices();
        }
        let movie_frame = self
            .movie
            .as_ref()
            .filter(|_| self.movie_visible)
            .and_then(|movie| movie.frame());
        // BE17 / BE51 bypass the 3D scene while the video owns the
        // viewport. The software renderer still runs 547F through 549C.
        if self.extended && self.state.get(144)? != 0 {
            if let Some(frame) = movie_frame {
                return Ok(frame);
            }
            if self.movie.is_some()
                && let Some(previous) = &self.displayed
            {
                return Ok(previous.as_ref().clone());
            }
        }
        let mut pixels = self.empty_frame();
        self.font.japanese = self.encoding == encoding_rs::SHIFT_JIS;
        if self.transition.owns_frame() || movie_frame.is_some() {
            self.gpu_layers = None;
        }
        self.draw_layers(&mut pixels, true)?;
        self.transition.composite(&mut pixels);
        if let Some(clock) = &self.clock_text {
            super::font::draw_clock(&mut self.font, &mut pixels, 800, clock)?;
        }
        if std::mem::take(&mut self.standalone_score) {
            self.surfaces.draw_whole(25, &mut pixels, (210, 250));
            self.state.set(91, 2)?;
        }
        if let Some(frame) = movie_frame {
            return Ok(frame);
        }
        if self.controls.panel != Panel::Story {
            return self.overlay(pixels);
        }
        if let Some(cursors) = &self.exiting_choices
            && self.state.get(141)? == 0
        {
            cursors.draw(&mut pixels);
        }
        if self.state.get(141)? != 0
            || self.text_task().is_some()
            || self.draw_detached_window(&mut pixels)?
        {
            return Ok(pixels);
        }
        if let Some(panel) = &self.panel {
            panel.draw(&mut pixels);
        } else {
            paint(
                &mut pixels,
                800,
                &mut self.font,
                self.reveal.shown(&self.message),
                &self.options,
                self.choice,
            )?;
        }
        Ok(pixels)
    }
}
#[test]
#[ignore = "requires a local SC3 edition"]
fn playback() {
    exercise_story(None, false);
}

#[test]
#[ignore = "requires a local SC3 edition"]
fn story_slot_round_trip() {
    exercise_story(Some(0), false);
}

#[test]
#[ignore = "requires a local SC3 edition"]
fn appended_dialogue_round_trip() {
    exercise_story(Some(2), false);
}

#[test]
#[ignore = "requires local SC3 archives"]
fn image_inventory() {
    let root = std::env::var_os("KID_SAMPLE").unwrap();
    let mut game = Game::load(Path::new(&root)).unwrap().unwrap();
    for (kind, source) in [
        ("background", &mut game.bg),
        ("actor", &mut game.art),
        ("system", &mut game.system),
    ] {
        let mut decoded = 0;
        let mut unsupported = 0;
        for i in 0..source.entries().len() {
            let bytes = source.read(i).unwrap();
            if crate::identify(&bytes) == crate::Payload::Cps {
                unsupported += 1;
                continue;
            }
            let (im, reserved) = Image::decode_surface(&bytes).unwrap();
            assert_eq!(im.rgba.len(), im.w * im.h * 4);
            if stem(&source.entries()[i].name)
                .to_ascii_lowercase()
                .ends_with(b"_menu2")
            {
                let alpha = im.rgba.chunks_exact(4).filter(|p| p[3] < 255).count();
                eprintln!("menu alpha pixels={alpha}, reserved={reserved:?}");
            }
            decoded += 1;
        }
        eprintln!("{kind} decoded={decoded}, CPS excluded={unsupported}");
        assert!(decoded > 0);
    }
}

#[test]
#[ignore = "requires a local SC3 edition"]
fn alternate_story() {
    exercise_story(None, true);
}

#[test]
#[ignore = "requires isolated Never7 data"]
fn title_navigation() {
    let (mut game, _saves) = cold_title();
    let running = std::sync::atomic::AtomicBool::new(false);
    let cancel = Some(&running);
    let mut sample = |x, y, action| {
        game.move_pointer(x, y);
        game.render(action, cancel).unwrap();
        for _ in 0..3 {
            game.render(None, cancel).unwrap();
        }
        assert!(game.menu_input);
        let selected = game.state.get(0).unwrap();
        eprintln!("title x={x} y={y} selected={selected}");
        selected
    };
    for (x, y, expected) in [
        (75, 264, 0),
        (76, 263, 0),
        (326, 264, 0),
        (325, 552, 0),
        (76, 264, 1),
        (325, 551, 6),
    ] {
        assert_eq!(sample(x, y, None), expected);
    }
    for row in 0..6 {
        assert_eq!(sample(150, 288 + 48 * row, None), row + 1);
    }
    assert_eq!(sample(2000, 2000, Some(Command::Move(1))), 1);
    assert_eq!(sample(2000, 2000, Some(Command::Move(-1))), 6);
}

#[test]
#[ignore = "requires isolated Never7 data"]
fn story_menu_cancel() {
    let (mut game, _saves) = cold_title();
    let running = std::sync::atomic::AtomicBool::new(false);
    let cancel = Some(&running);
    game.render(Some(Command::Click(150, 280)), cancel).unwrap();
    for _ in 0..3600 {
        if game.dialogue_owner.is_some()
            && !game.message.is_empty()
            && !game.revealing()
            && game.boundary.wait == dialogue::WaitFor::Input
        {
            break;
        }
        game.render(None, cancel).unwrap();
    }
    assert!(game.dialogue_owner.is_some() && !game.message.is_empty());
    let before = game.message.clone();
    let owner = game.dialogue_owner;
    let mode = game.state.get(102).unwrap();
    game.render(Some(Command::Cancel), cancel).unwrap();
    assert_eq!(game.controls.panel, Panel::Menu);
    if !game.extended {
        for _ in 0..2 {
            game.render(Some(Command::Move(-1)), cancel).unwrap();
        }
        game.render(Some(Command::Advance), cancel).unwrap();
        assert_eq!(game.controls.panel, Panel::Effects);
        game.render(Some(Command::Move(1)), cancel).unwrap();
        game.render(Some(Command::Cancel), cancel).unwrap();
        assert_eq!(game.controls.panel, Panel::Menu);
        assert_eq!(game.state.get(102).unwrap(), mode);
    }
    game.render(Some(Command::Cancel), cancel).unwrap();
    assert_eq!(game.controls.panel, Panel::Story);
    assert_eq!(game.dialogue_owner, owner);
    assert!(game.message == before);
    eprintln!(
        "menu cancelled extended={} dialogue={} mode={mode}",
        game.extended, game.dialogue_id
    );
}

#[test]
#[ignore = "requires isolated Never7 data"]
fn choice_resume() -> io::Result<()> {
    let (mut game, saves) = cold_title();
    let running = std::sync::atomic::AtomicBool::new(false);
    let cancel = Some(&running);
    game.render(Some(Command::Click(150, 280)), cancel)?;
    for _ in 0..6000 {
        if game.state.get(86)? == 1 && !game.story_choices.is_empty() && !game.choice_committed {
            break;
        }
        let press = game.story_choices.is_empty() && game.accepts_input();
        game.render(press.then_some(Command::Advance), cancel)?;
    }
    assert_eq!(game.state.get(86)?, 1);
    let rows = game.story_choices.clone();
    assert_eq!(rows.len(), 2);
    let n = game.slot_number()?;
    let path = saves.path().join(format!("save{n:02}.dat"));
    assert!(!path.exists());
    std::fs::write(&path, [0u8; 187])?;
    assert!(game.read_record(n).is_err());
    assert!(game.story_choices == rows);
    game.write_slot()?;
    assert!(game.read_number(n)?.choice_pending());
    let mut loaded = Game::load(&game.source)?.ok_or_else(invalid)?;
    loaded.save_dir = game.save_dir.clone();
    loaded.resume_slot(loaded.read_record(n)?, cancel)?;
    // A fresh player has no resident row tasks. Compare the detached
    // panel with the scripted rows at the same visible prompt.
    // SC3 control 11 retains the preceding message bookmark. Resume
    // that message through ordinary input before comparing the prompt.
    eprintln!(
        "replayed dialogue={} options={}",
        loaded.dialogue_id,
        loaded.options.len()
    );
    for tick in 0..1800 {
        if loaded.panel.is_some()
            || (loaded.state.get(86)? == 1 && !loaded.story_choices.is_empty())
        {
            break;
        }
        let confirm = tick % 2 == 0 && loaded.accepts_input() && loaded.story_choices.is_empty();
        loaded.render(confirm.then_some(Command::Advance), cancel)?;
    }
    let restored = if loaded.panel.is_some() {
        &loaded.options
    } else {
        &loaded.story_choices
    };
    eprintln!(
        "slot={n} original={} restored={} detached={} committed={} dialogue={} owner={:?} text={} pc={:x}",
        rows.len(),
        restored.len(),
        loaded.panel.is_some(),
        loaded.choice_committed,
        loaded.dialogue_id,
        loaded.dialogue_owner,
        loaded.message.len(),
        loaded.state.pc
    );
    assert!(restored == &rows && !loaded.choice_committed);
    let (x, y) = game.story_layout.row_center(1).ok_or_else(invalid)?;
    let advance = |p: &mut Game| -> io::Result<_> {
        for tick in 0..1800 {
            let action =
                if (!p.story_choices.is_empty() || p.panel.is_some()) && !p.choice_committed {
                    Some(Command::Click(x, y))
                } else {
                    p.accepts_input().then_some(Command::Advance)
                };
            p.render(action, cancel)?;
            if p.story_choices.is_empty()
                && p.options.is_empty()
                && p.dialogue_owner.is_some()
                && !p.message.is_empty()
                && !p.revealing()
            {
                eprintln!("after row=1 tick={tick} dialogue={}", p.dialogue_id);
                return Ok((p.dialogue_id, p.message.clone(), p.audio.music_number()));
            }
        }
        Err(invalid())
    };
    assert!(
        advance(&mut game)? == advance(&mut loaded)?,
        "post-choice text or track differs"
    );
    Ok(())
}

#[cfg(test)]
fn cold_title() -> (Game, tempfile::TempDir) {
    boot_title(None)
}

#[cfg(test)]
fn boot_title(profile: Option<&Path>) -> (Game, tempfile::TempDir) {
    let root = std::env::var_os("KID_SAMPLE").unwrap();
    let mut game = Game::load(Path::new(&root)).unwrap().unwrap();
    let saves = tempfile::tempdir().unwrap();
    if let Some(profile) = profile {
        game.attach_progress(profile).unwrap();
    } else {
        game.save_dir = Some(saves.path().to_owned());
    }
    let running = std::sync::atomic::AtomicBool::new(false);
    let cancel = Some(&running);
    // Drive the boot scripts through their own waits and require the
    // program to reach interactive title input before starting the story.
    for _ in 0..1800 {
        let pixels = game.render(None, cancel).unwrap();
        assert_eq!(pixels.len(), 800 * 600 * 4);
        if game.menu_input {
            break;
        }
    }
    assert!(game.menu_input);
    let menu = game.surfaces.image(24).expect("title sheet");
    assert_eq!((menu.w, menu.h), (250, 288));
    if !game.title_color_key {
        for row in menu.rgba.chunks_exact(250 * 48 * 4) {
            assert!(row.chunks_exact(4).any(|p| p[3] > 0));
            assert!(row.chunks_exact(4).any(|p| p[3] < 255));
        }
    }
    (game, saves)
}

#[test]
#[ignore = "requires isolated Never7 data"]
fn cold_voice_path() {
    play_route(None);
}

#[test]
#[ignore = "requires staged Never7 and a named isolated test profile"]
fn earned_route() {
    let name = std::env::var("KID_PROFILE").unwrap();
    assert!(!name.is_empty() && name.bytes().all(|x| x.is_ascii_alphanumeric() || x == b'-'));
    let profile = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("route-profiles")
        .join(name);
    std::fs::create_dir_all(&profile).unwrap();
    play_route(Some(&profile));
}

#[test]
#[ignore = "requires a private copy of an earned profile and the matching PC sample"]
fn verify_route_bank() {
    let name = std::env::var("KID_PROFILE").unwrap();
    assert!(!name.is_empty() && name.bytes().all(|x| x.is_ascii_alphanumeric() || x == b'-'));
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("route-profiles")
        .join(name);
    assert!(root.is_dir());
    let expected = std::env::var("KID_EXPECT_MARKS")
        .unwrap()
        .split(',')
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<i32>().unwrap())
        .collect::<Vec<_>>();
    let (game, _storage) = boot_title(Some(&root));
    let actual = (200..=210)
        .filter(|&i| game.state.get(i).unwrap() != 0)
        .collect::<Vec<_>>();
    eprintln!("pid={} reopened={actual:?}", std::process::id());
    assert_eq!(actual, expected);
    if std::env::var_os("KID_AUDIT_ALBUM").is_some() {
        game.album.audit_unlocks(&game.state);
    }
}

#[cfg(test)]
fn play_route(profile: Option<&Path>) {
    let (mut game, _saves) = boot_title(profile);
    let flags = |g: &Game| {
        (200..=210)
            .filter(|&v| g.state.get(v).unwrap() != 0)
            .collect::<Vec<_>>()
    };
    let stop_member = std::env::var("KID_ALBUM_UNTIL")
        .ok()
        .map(|s| s.parse::<usize>().unwrap());
    let gallery = |g: &Game| {
        (0..g.album.image_count())
            .filter(|&i| g.state.get(progress::GALLERY + i as i32).unwrap() != 0)
            .collect::<std::collections::BTreeSet<_>>()
    };
    let original = stop_member.map(|_| gallery(&game));
    let prior = flags(&game);
    eprintln!("opening route bank={prior:?}");
    let running = std::sync::atomic::AtomicBool::new(false);
    let cancel = Some(&running);
    game.render(Some(Command::Click(150, 280)), cancel).unwrap();
    let rows = std::env::var("KID_ROWS").unwrap_or_default();
    let mut anchors = std::collections::BTreeMap::new();
    if let Ok(spec) = std::env::var("KID_EVENT_ROWS") {
        assert!(rows.is_empty(), "choose either event or ordinal input");
        for entry in spec.split(',') {
            let parts = entry.split(':').collect::<Vec<_>>();
            let [member, pc, line, row] = parts.as_slice() else {
                panic!("expected member:pc_hex:dialogue:row")
            };
            let key = (
                member.parse::<usize>().unwrap(),
                usize::from_str_radix(pc, 16).unwrap(),
                line.parse::<usize>().unwrap(),
            );
            assert!(
                anchors.insert(key, row.parse::<usize>().unwrap()).is_none(),
                "duplicate event"
            );
        }
    }
    let mut picks = rows
        .split(',')
        .filter(|v| !v.is_empty())
        .map(|v| v.parse::<usize>().unwrap());
    let mut last = None;
    let mut active = None;
    let mut changes = 0;
    let mut text = String::new();
    let mut stuck = 0;
    let mut movie_time = None;
    let fast = std::env::var_os("KID_FAST").is_some() && profile.is_some();
    let check_voice = std::env::var_os("KID_CHECK_VOICE").is_some();
    let mut checked_voice = false;
    let mut released = false;
    let mut previous_marks = None;
    let policy = std::env::var("KID_BEFORE_67").unwrap_or_default();
    assert!(matches!(policy.as_str(), "" | "second" | "last"));
    let mut common = true;
    for tick in 0..400000 {
        if let Some(stop) = stop_member
            && game.event_anchor.0 == stop
        {
            let now = gallery(&game);
            let (reloaded, _) = boot_title(profile);
            assert_eq!(now, gallery(&reloaded));
            let gained = now
                .difference(original.as_ref().unwrap())
                .copied()
                .collect::<Vec<_>>();
            eprintln!("album stop={stop} gained={gained:?} remaining_requests={anchors:?}");
            assert!(!gained.is_empty());
            assert!(anchors.is_empty());
            return;
        }
        let marks = [255, 256, 257, 258, 259, 263, 267, 277, 279, 311]
            .map(|id| game.state.get(id).unwrap());
        let bank = flags(&game);
        if previous_marks.as_ref() != Some(&(marks, bank.clone())) {
            eprintln!(
                "marks at={:?} values={marks:?} flags={bank:?}",
                game.event_anchor
            );
            previous_marks = Some((marks, bank));
        }
        if game.event_anchor.0 == 67 || marks[5] != 0 {
            common = false;
        }
        if profile.is_some() && changes > 200 && game.menu_input {
            let earned = flags(&game);
            eprintln!("returned to title flags={earned:?}");
            let (fresh, _storage) = boot_title(profile);
            assert_eq!(flags(&fresh), earned);
            assert!(
                !check_voice || checked_voice,
                "no live 88 voice confirmation observed"
            );
            assert!(anchors.is_empty(), "missed events {anchors:?}");
            assert!(
                earned.iter().any(|v| !prior.contains(v)),
                "no new clear flag"
            );
            return;
        }
        let owner = game
            .dialogue_owner
            .and_then(|id| game.suspended.iter().find(|t| t.state.task_id() == id))
            .map_or(&game.state, |t| &t.state);
        let loc = (owner.script(), game.dialogue_id);
        let pc = owner.pc;
        if last != Some(loc) || text != game.message {
            if last.map(|v: (usize, _)| v.0) != Some(loc.0) || changes % 250 == 0 {
                eprintln!(
                    "tick={tick} changes={changes} member={} pc={:x} line={}",
                    loc.0, pc, loc.1
                );
            }
            text.clone_from(&game.message);
            changes += 1;
            last = Some(loc);
            stuck = 0;
        }
        if game.dialogue_owner.is_some()
            && game.boundary.wait == dialogue::WaitFor::Voice
            && !game.revealing()
        {
            eprintln!(
                "voice={loc:?} active={} changes={changes}",
                game.audio.playing(2)
            );
            assert_eq!(loc.0, 88);
            if check_voice && !checked_voice && game.audio.playing(2) {
                let anchor = game.event_anchor;
                let before = game.message.clone();
                let owner = game.dialogue_owner;
                eprintln!(
                    "live voice attempt {anchor:?} seconds={}",
                    game.audio.position(2)
                );
                game.render(Some(Command::Advance), cancel).unwrap();
                if game.audio.playing(2) {
                    assert_eq!(game.dialogue_owner, owner);
                    assert_eq!(game.event_anchor, anchor);
                    assert_eq!(game.message, before);
                    assert!(game.boundary.wait == dialogue::WaitFor::Voice);
                    checked_voice = true;
                    let start = std::time::Instant::now();
                    while game.audio.playing(2) {
                        assert!(start.elapsed().as_secs() < 120);
                        game.render(None, cancel).unwrap();
                        std::thread::sleep(std::time::Duration::from_millis(16));
                    }
                    eprintln!(
                        "live voice stopped {anchor:?} seconds={}",
                        game.audio.position(2)
                    );
                    game.render(None, cancel).unwrap();
                    game.render(Some(Command::Advance), cancel).unwrap();
                    continue;
                }
            }
            // The mixer may finish between input polling and rendering.
            // Keep the live-channel assertion for the standalone probe.
            if (check_voice || profile.is_some()) && !game.audio.playing(2) {
                game.render(None, cancel).unwrap();
                continue;
            }
            if profile.is_none() {
                assert!(game.audio.playing(2));
                return;
            }
            game.render(Some(Command::Hold(false)), cancel).unwrap();
            while game.audio.playing(2) {
                std::thread::sleep(std::time::Duration::from_millis(16));
                game.render(None, cancel).unwrap();
            }
            continue;
        }
        // A full ending can hold the last dialogue for over four minutes.
        // Only presented frame progress renews the watchdog during a movie.
        let presented = game.movie.as_ref().map(|m| m.presented_time());
        if presented != movie_time {
            if presented.is_none() || movie_time.is_none() {
                eprintln!("movie position {movie_time:?} -> {presented:?}");
            }
            movie_time = presented;
            stuck = 0;
        }
        stuck += 1;
        // Kira advances on the device clock. Do not exhaust the watchdog
        // while a long one-shot is still playing on the effect channel.
        if stuck > 150 || movie_time.is_some() {
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        if stuck == 300 || stuck == 2399 {
            eprintln!(
                "effect active={} seconds={}",
                game.audio.playing(1),
                game.audio.position(1)
            );
            eprintln!(
                "idle owner={:?} tasks={:?} choices={} menu={} options={} state101={} flag8={} pending={} movie={}",
                game.dialogue_owner,
                game.suspended
                    .iter()
                    .filter(|t| !matches!(t.state.script(), 1 | 83 | 86))
                    .map(|t| (t.state.task_id(), t.state.script(), t.state.pc))
                    .collect::<Vec<_>>(),
                game.story_choices.len(),
                game.menu_input,
                game.options.len(),
                game.state.get(101).unwrap(),
                game.state.flag(8),
                game.pending_frame.is_some(),
                game.movie.is_some()
            );
        }
        assert!(
            stuck < 2400,
            "stalled at {loc:?} pc={:x} menu={} waiting={}",
            pc,
            game.menu_input,
            game.waiting
        );
        let key = if !game.story_choices.is_empty() && !game.choice_committed {
            let row = *active.get_or_insert_with(|| {
                eprintln!(
                    "state 263={} 311={} route={:?}",
                    game.state.get(263).unwrap(),
                    game.state.get(311).unwrap(),
                    flags(&game)
                );
                let row = if let Some(row) = anchors.remove(&game.event_anchor) {
                    eprintln!("matched {:?} row={row}", game.event_anchor);
                    row
                } else {
                    picks.next().unwrap_or_else(|| match policy.as_str() {
                        "second" if common => 1.min(game.story_choices.len() - 1),
                        "last" if common => game.story_choices.len() - 1,
                        _ => 0,
                    })
                };
                eprintln!(
                    "choice {loc:?} pc={:x} n={} row={row} changes={changes}",
                    pc,
                    game.story_choices.len()
                );
                assert!(row < game.story_choices.len());
                row
            });
            game.story_layout
                .row_center(row)
                .map(|(x, y)| Command::Click(x, y))
        } else {
            active = None;
            game.accepts_input().then_some(Command::Advance)
        };
        // Stop holding skip on the preceding scene. Compare playback without held skip.
        let key = if check_voice && !released && game.event_anchor.0 == 12 {
            released = true;
            eprintln!("release skip at {:?}", game.event_anchor);
            Some(Command::Hold(false))
        } else if fast && tick == 30 {
            Some(Command::Hold(true))
        } else if stuck > 150 && tick % 2 == 0 {
            None
        } else {
            key
        };
        game.render(key, cancel).unwrap();
    }
    panic!("voice not reached");
}

#[cfg(test)]
fn exercise_story(save_at: Option<usize>, alternate: bool) {
    let root = std::env::var_os("KID_SAMPLE").unwrap();
    let mut game = Game::load(Path::new(&root)).unwrap().unwrap();
    let saves = tempfile::tempdir().unwrap();
    game.save_dir = Some(saves.path().to_owned());
    let running = std::sync::atomic::AtomicBool::new(false);
    let cancel = Some(&running);
    // Drive the boot scripts through their own waits and require the
    // program to reach interactive title input before starting the story.
    for _ in 0..1800 {
        let pixels = game.render(None, cancel).unwrap();
        assert_eq!(pixels.len(), 800 * 600 * 4);
        if game.menu_input {
            break;
        }
    }
    assert!(game.menu_input);
    let menu = game.surfaces.image(24).expect("title sheet");
    assert_eq!((menu.w, menu.h), (250, 288));
    if !game.title_color_key {
        for row in menu.rgba.chunks_exact(250 * 48 * 4) {
            assert!(row.chunks_exact(4).any(|p| p[3] > 0));
            assert!(row.chunks_exact(4).any(|p| p[3] < 255));
        }
    }
    game.render(Some(Command::Click(150, 280)), cancel).unwrap();
    let mut pages = 0;
    let mut music = std::collections::BTreeSet::new();
    let mut previous = String::new();
    let mut positions = std::collections::HashSet::new();
    let mut selected = false;
    let mut waits = std::collections::BTreeSet::new();
    let mut voiced = 0;
    let mut groups = 0;
    let mut row = 0;
    let limit = if alternate { 450 } else { 200 };
    for step in 0..30000 {
        let key = if !game.story_choices.is_empty() && !game.choice_committed {
            if step % 2 == 0 {
                row = usize::from(alternate && !selected && game.story_choices.len() > 1);
                game.story_layout
                    .row_center(row)
                    .map(|(x, y)| Command::Click(x, y))
            } else {
                None
            }
        } else {
            game.accepts_input().then_some(Command::Advance)
        };
        let clicked = matches!(key, Some(Command::Click(..)));
        let before = game.bookmark.as_ref().map(|v| *v.encoded());
        game.render(key, cancel).unwrap();
        let anchored = game
            .bookmark
            .as_ref()
            .is_some_and(|v| Some(*v.encoded()) != before);
        if game.boundary.wait == dialogue::WaitFor::Voice {
            waits.insert((game.state.script(), game.dialogue_id, game.pages.len()));
            voiced += usize::from(game.audio.playing(2));
        }
        if alternate
            && anchored
            && !game.message.is_empty()
            && !game.waiting
            && [5, 45, 95, 205, 380]
                .get(groups)
                .is_some_and(|n| pages >= *n)
        {
            game.write_slot().unwrap();
            let entry = game.read_record(game.slot_number().unwrap()).unwrap();
            let mut check = Game::load(Path::new(&root)).unwrap().unwrap();
            check.save_dir = game.save_dir.clone();
            check.resume_slot(entry, cancel).unwrap();
            eprintln!(
                "group={groups} change={pages} member={} dialogue={} restored={} track={}",
                game.state.script(),
                game.dialogue_id,
                check.dialogue_id,
                check.audio.music_number()
            );
            assert!(check.message == game.message, "saved dialogue differs");
            assert_eq!(check.audio.music_number(), game.audio.music_number());
            assert_eq!(check.pages.len(), game.pages.len());
            groups += 1;
        }
        if save_at == Some(pages)
            && !game.waiting
            && !game.message.is_empty()
            && game.message != previous
        {
            assert_eq!(anchored, pages == 0);
            let remaining = game.pages.len();
            let saved = game.message.clone();
            let track = game.audio.music_number();
            eprintln!(
                "save at change {pages}, codec={}, track={track}",
                game.encoding.name()
            );
            let n = game.slot_number().unwrap();
            let path = saves.path().join(format!("save{n:02}.dat"));
            assert!(!path.exists());
            game.write_slot().unwrap();
            if pages == 0 {
                let old = std::fs::read(&path).unwrap();
                // Isolate host confirmation logic from the resident script browser.
                use controls::Panel;
                for (from, to) in [
                    (Panel::ConfirmSave, Panel::Save),
                    (Panel::ConfirmTitle, Panel::Menu),
                    (Panel::ConfirmExit, Panel::Menu),
                ] {
                    game.controls.panel = from;
                    game.control(Some(Command::Cancel), cancel).unwrap();
                    assert_eq!(game.controls.panel, to);
                    assert!(!game.ended);
                    assert_eq!(std::fs::read(&path).unwrap(), old);
                }
                game.controls.panel = Panel::Story;
                let icon = game.state.get(97).unwrap();
                game.state.set(97, (icon + 1).rem_euclid(5)).unwrap();
                game.write_slot().unwrap();
                let new = std::fs::read(&path).unwrap();
                assert_ne!(old, new);
                assert_eq!(new.len(), 188);
                let other = (n + 1) % 100;
                let broken = saves.path().join(format!("save{other:02}.dat"));
                let before = game.state.pc;
                let original = std::mem::replace(&mut game.original_dir, saves.path().to_owned());
                assert!(game.prepare_numbered(other, cancel).is_err());
                for size in [0, 1, 187, 189] {
                    std::fs::write(&broken, vec![0u8; size]).unwrap();
                    assert!(game.prepare_numbered(other, cancel).is_err());
                    assert_eq!(game.state.pc, before);
                    assert!(game.message == saved);
                    assert_eq!(std::fs::read(&path).unwrap(), new);
                }
                game.original_dir = original;
                let mut cold = Game::load(Path::new(&root)).unwrap().unwrap();
                cold.save_dir = game.save_dir.clone();
                let valid = cold.read_record(n).unwrap();
                cold.resume_slot(valid, cancel).unwrap();
                assert!(cold.message == saved);
                assert_eq!(cold.audio.music_number(), track);
                eprintln!(
                    "slot boundary: absent, 0/1/187/189 rejected, overwrite changed, cold dialogue and track matched"
                );
            }
            let record = game.read_record(n).unwrap();
            eprintln!("slot={n}, music={music:?}, before={}", game.state.pc);
            game.resume_slot(record, cancel).unwrap();
            eprintln!(
                "restored={}, track={}",
                game.state.pc,
                game.audio.music_number()
            );
            assert_eq!(game.pages.len(), remaining);
            assert!(game.message == saved, "restored dialogue mismatch");
            assert_eq!(game.audio.music_number(), track);
            assert_eq!(game.render(None, cancel).unwrap().len(), 800 * 600 * 4);
            return;
        }

        if clicked && (game.choice_committed || game.story_choices.is_empty()) && !selected {
            eprintln!("choice row={row} committed at change {pages}");
            selected = true;
        }
        let track = game.audio.music_number();
        if track != 255 {
            music.insert(track);
        }
        if !game.waiting && !game.message.is_empty() && game.message != previous {
            previous.clone_from(&game.message);
            positions.insert((game.state.pc, game.dialogue_id));
            pages += 1;
        }
        if pages >= limit && selected {
            break;
        }
    }
    eprintln!(
        "message changes={pages}, script positions={}",
        positions.len()
    );
    assert!(save_at.is_none(), "no saveable dialogue reached");
    assert!(positions.len() > 1);
    assert!(selected);
    eprintln!(
        "voice waits={} active frames={voiced} groups={groups} final member={} dialogue={}",
        waits.len(),
        game.state.script(),
        game.dialogue_id
    );
    if alternate {
        assert_eq!(groups, 5);
    }
    assert!(pages >= limit);
}

mod title;

impl Game {
    pub fn storage_id(&self) -> String {
        use std::hash::{Hash, Hasher};
        let mut hash = std::hash::DefaultHasher::new();
        self.original_dir.hash(&mut hash);
        for entry in self.scripts.entries() {
            entry.name.hash(&mut hash);
            entry.size.hash(&mut hash)
        }
        format!("{:016x}", hash.finish())
    }
    fn read_text(&mut self, s: &Script<'_>, id: usize, start: usize) -> io::Result<()> {
        let data = s
            .conversation(id)
            .and_then(|v| v.get(start..))
            .ok_or_else(invalid)?;
        #[cfg(debug_assertions)]
        if std::env::var_os("KID_SC3_EVENTS").is_some() {
            eprintln!(
                "SC3 text member={} pc={:x} dialogue={id}",
                self.state.script(),
                self.state.pc
            );
        }
        #[cfg(test)]
        {
            self.event_anchor = (self.state.script(), self.state.pc, id);
        }
        self.dialogue_id = id;
        self.panel = None;
        use dialogue::{Edit, WaitFor};
        let base = s
            .text_address(id)
            .ok_or_else(invalid)?
            .checked_add(start)
            .ok_or_else(invalid)?;
        let mut page = dialogue::Page::default();
        let mut anchored = false;
        self.restored_group = false;
        for (at, token) in deferred_dialogue(data, base)? {
            let address = base + at;
            if !matches!(token, Text::Run(_)) {
                page.mark(address, Edit::Cursor);
            }
            match token {
                Text::Choice(_) => self.options.push(String::new()),
                Text::Run(bytes) => {
                    if let Some(option) = self.options.last_mut() {
                        option.push_str(&self.encoding.decode_without_bom_handling(bytes).0);
                    } else {
                        page.mark(address, Edit::Cursor);
                        page.run(bytes, address, self.encoding);
                    }
                }
                Text::Control(code @ (4..=7 | 9 | 10), operands) => {
                    // Only the first style in a history group anchors a save.
                    let bookmark = if code == 5 && !anchored {
                        anchored = true;
                        Some(start + at)
                    } else {
                        None
                    };
                    page.mark(
                        address,
                        Edit::Control {
                            code,
                            operands,
                            bookmark,
                        },
                    );
                }
                Text::Wait => page.finish(&mut self.pages, WaitFor::Input),
                Text::Control(12, _) => page.finish(&mut self.pages, WaitFor::Voice),
                Text::Control(3, _) => {
                    if page.has_content()
                        || self.pages.back().is_none_or(|p| p.boundary.clear.is_some())
                    {
                        page.finish(&mut self.pages, WaitFor::Nothing);
                    }
                    if let Some(last) = self.pages.back_mut() {
                        last.boundary.clear = Some(address);
                    }
                    page = Default::default();
                    anchored = false;
                }
                Text::Break if !self.options.is_empty() => {}
                Text::Break => {
                    page.text.push('\n');
                    page.mark(address + 1, Edit::Newline);
                }
                _ => {}
            }
        }
        self.stage_choices()?;
        if page.has_content() {
            // Control-only choice blocks still set the style. A detached
            // choice has no script-owned prompt task and waits for input.
            let wait = if self.options.is_empty() {
                WaitFor::Nothing
            } else {
                WaitFor::Input
            };
            page.finish(&mut self.pages, wait);
        }
        if !self.pages.is_empty() || !self.options.is_empty() {
            self.dialogue_owner = Some(self.state.task_id());
            self.dialogue_mode(true)?;
        } else {
            self.dialogue_mode(false)?;
        }
        self.prepare_choices()
    }
    fn stage_choices(&mut self) -> io::Result<()> {
        // Bootstrapped scripts publish all seven window, row and cursor
        // handles. Detached restored streams still use direct choices.
        if (2..=4).contains(&self.options.len())
            && (79..=85).all(|var| {
                self.state
                    .get(var)
                    .is_ok_and(|id| self.state.task_value(id, 7).is_some())
            })
        {
            self.story_choices = std::mem::take(&mut self.options);
            self.state.set(2, 0)?;
            self.choice_committed = false;
        }
        Ok(())
    }
    fn prepare_choices(&mut self) -> io::Result<()> {
        if !self.options.is_empty() {
            self.state.set(87, self.options.len() as i32)?;
            self.state.set(0, 1)?;
            self.state.set(2, 0)?;
        }
        if !self.options.is_empty() {
            self.exiting_choices = None;
        }
        self.panel = if (2..=4).contains(&self.options.len()) {
            self.detached_choices()?
        } else {
            None
        };
        Ok(())
    }
    fn show_page(&mut self) -> io::Result<()> {
        let Some(mut page) = self.pages.pop_front() else {
            self.boundary = Default::default();
            self.message.clear();
            return Ok(());
        };
        self.boundary = page.boundary;
        if page.append {
            page.reveal.prefix(self.message.len(), &mut self.reveal);
            self.message.push_str(&page.text);
        } else {
            self.message = page.text;
        }
        self.reveal = page.reveal;
        self.reveal_text(self.skipping() || !self.options.is_empty())?;
        // A style followed only by choice labels has no additional dialogue
        // frame. The script's prompt tasks now own the interaction.
        if self.message.is_empty()
            && !self.story_choices.is_empty()
            && self.pages.is_empty()
            && !self.revealing()
            && self.boundary.clear.is_none()
            && self.boundary.wait == dialogue::WaitFor::Nothing
        {
            self.dialogue_owner = None;
            self.dialogue_mode(false)?;
        }
        Ok(())
    }
    pub(super) fn bookmark_text(&mut self, pos: usize) -> io::Result<()> {
        // N 9F04 / D 10464 exclude non-story UI. Control 11 restores
        // the previous message cursor when opening a choice.
        if self.state.get(101)? != 0 || !self.options.is_empty() || !self.story_choices.is_empty() {
            return Ok(());
        }
        let mut slot = self.bookmark.clone().unwrap_or_else(Slot::blank);
        let current = self.state.script();
        let mode = self.state.get(27)?;
        let (primary, cross) = match mode {
            0 => {
                slot.set_caller(None)?;
                (current, false)
            }
            1 | 2 => {
                let Some(ReturnFrame {
                    script: caller, pc, ..
                }) = self.state.caller()
                else {
                    self.missing
                        .record("SC3 missing save caller", 0x1027, Some(mode));
                    return Ok(());
                };
                if mode == 2 && caller != current {
                    self.missing
                        .record("SC3 local save caller", 0x1027, Some(mode));
                    return Ok(());
                }
                let data = self.script_data(caller)?;
                slot.set_caller(Some((&data, pc)))?;
                (caller, mode == 1)
            }
            _ => return Ok(()),
        };
        slot.set_cursors(&self.data, self.state.pc, self.dialogue_id, pos)?;
        slot.set_field(Field::Script, stem(&self.scripts.entries()[primary].name))?;
        let auxiliary = match mode {
            0 => self.state.auxiliary,
            _ if cross => Some(current),
            _ => None,
        };
        let aux = auxiliary.map_or(&[][..], |id| stem(&self.scripts.entries()[id].name));
        slot.set_field(Field::Auxiliary, aux)?;
        self.bookmark = Some(slot);
        Ok(())
    }
    fn slot_number(&self) -> io::Result<u8> {
        u8::try_from(self.state.get(98)?).map_err(|_| invalid())
    }
    fn prepare_numbered(
        &mut self,
        n: u8,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<PendingRestore> {
        let (slot, history) = self.read_record(n)?;
        self.prepare_restore(slot, history, cancel)
    }
    fn read_record(&self, n: u8) -> io::Result<(Slot, History)> {
        let path = self.slot_path(n)?;
        let mut slot = Slot::parse(&std::fs::read(&path)?)?;
        let mut history = History::load(&path)?.unwrap_or_else(|| self.initial_history.clone());
        history.prepare_resume(slot.choice_pending())?;
        slot.set_choice_pending(false);
        Ok((slot, history))
    }
    fn read_number(&self, n: u8) -> io::Result<Slot> {
        Slot::parse(&std::fs::read(self.slot_path(n)?)?)
    }
    fn slot_path(&self, n: u8) -> io::Result<std::path::PathBuf> {
        let file = format!("save{n:02}.dat");
        for dir in self.save_dir.iter().chain([&self.original_dir]) {
            let path = dir.join(&file);
            match path.metadata() {
                Ok(m) if m.len() == 188 => return Ok(path),
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
                _ => return Err(invalid()),
            }
        }
        Err(io::ErrorKind::NotFound.into())
    }
    fn write_slot(&mut self) -> io::Result<()> {
        let dir = self.save_dir.as_ref().ok_or(io::ErrorKind::Unsupported)?;
        let n = self.slot_number()?;
        let mut slot = self.bookmark.clone().ok_or_else(invalid)?;
        // B712 / 11C32 serialize the live scene at the time of saving.
        // Only the script identity and cursor triple come from text 05.
        slot.set_field(Field::Background, &self.bg_name)?;
        for (i, key) in [(0, Field::Left), (1, Field::Right)] {
            slot.set_field(
                key,
                self.sprite_names
                    .get(&i)
                    .map(Vec::as_slice)
                    .unwrap_or_default(),
            )?;
        }
        slot.store_variables(&self.state, self.audio.music_number())?;
        slot.set_number(self.state.get(97)? as u8);
        let choices = if self.choice_committed {
            &[][..]
        } else if self.state.get(86)? != 0 && !self.story_choices.is_empty() {
            self.story_choices.as_slice()
        } else {
            self.options.as_slice()
        };
        slot.set_choice_pending(!choices.is_empty());
        // B920 / 11E40 use the live text buffer even after the file
        // menu switched 101 to 3. Never include queued, unrevealed text.
        let page = if self.dialogue_owner.is_some() {
            self.reveal.shown(&self.message)
        } else {
            ""
        };
        let snapshot = self.history.snapshot(
            self.encoding,
            page,
            self.style,
            &self.reveal.styles,
            choices,
        )?;
        snapshot.store(dir, n, &slot)?;
        self.slot_written(n, slot, snapshot);
        Ok(())
    }
    fn resume_slot(
        &mut self,
        (slot, history): (Slot, History),
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<()> {
        // Restore into a fresh session first. Any invalid script cursor,
        // missing member or decoding failure must leave the old game usable.
        let mut staged = Self::load(&self.source)?.ok_or_else(invalid)?;
        staged.save_dir = self.save_dir.clone();
        staged.audio.inherit_playback(&self.audio);
        staged.typography.inherit_choices(&self.typography);
        for key in [88, 102] {
            staged.state.set(key, self.state.get(key)?)?;
        }
        staged.restore_record(slot, history, cancel, &self.state)?;
        staged.inherit_progress(self)?;
        staged.display = std::mem::take(&mut self.display);
        std::mem::swap(&mut staged.preferences, &mut self.preferences);
        *self = staged;
        Ok(())
    }
    fn apply_slot_variables(&mut self, record: &mut PendingRestore) -> io::Result<()> {
        // D 1964C / 197F4 read occupancy independently of the incoming
        // visibility bytes. Capture at commit, before 1028 clears the layers.
        record.occupied = std::array::from_fn(|i| self.sprites.contains_key(&(i as i32)));
        let slot = &record.slot;
        slot.restore_variables(&mut self.state)?;
        // BFAC / 124CC restore the icon, C041 / 12561 close the
        // message window while the layer tasks rebuild the scene.
        self.state.set(97, i32::from(slot.number()))?;
        self.state.set(52, 0)?;
        self.audio.clear_effect();
        Ok(())
    }
    fn install_saved_background(&mut self, bg: SavedBackground) -> io::Result<()> {
        self.prepare_background(0, 2)?;
        self.state.set(56, bg.kind)?;
        self.state.set(59, bg.direction)?;
        self.background = bg.image.map(Arc::new);
        self.bg_name = bg.name;
        self.fill = if bg.kind == 2 { 255 } else { 0 };
        self.origin = self.edge(self.state.get(59)?);
        self.sprite_names.clear();
        self.sprites.clear();
        self.actor_swaps = [None, None];
        self.sprite_transition = Default::default();
        Ok(())
    }
    fn install_saved_actors(&mut self, actors: SavedActors, occupied: [bool; 2]) -> io::Result<()> {
        // A missing background can bypass 1028. Do not carry absent
        // actors into the restored scene in that case.
        for (index, actor) in actors.iter().enumerate() {
            if actor.is_none() {
                self.sprites.remove(&(index as i32));
                self.sprite_names.remove(&(index as i32));
                self.actor_swaps[index] = None;
            }
        }
        let mut mask = 0;
        for (index, actor) in actors.into_iter().enumerate() {
            let Some(actor) = actor else {
                continue;
            };
            let effect =
                transition::actor_effect(if self.extended { 3 } else { 1 }, occupied[index], false);
            if mask == 0 {
                self.prepare_sprite_transition(effect);
            }
            let slot = index as i32;
            self.stage_actor(slot)?;
            self.install_actor(slot, actor)?;
            transition::restore_character(&mut self.state, slot, effect)?;

            mask |= 1 << index;
        }
        self.finish_actor_request(mask)
    }
    fn prepare_restore(
        &mut self,
        slot: Slot,
        history: History,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<PendingRestore> {
        let backlog = history.pages(self.encoding)?;
        let point = self.story_point(&slot)?;
        let script = Script::parse(&point.data)?;
        let block = script.conversation(point.text).ok_or_else(invalid)?;
        crate::vm::validate_dialogue_cursor(block, point.pos)?;
        let kind = i32::from(slot.encoded()[96]);
        // BFBB / 124DB stage a name even for a solid surface. 127F7 /
        // 19358 publish that name for later comparisons and the next save.
        let name: &[u8] = match kind {
            0 | 3 => slot.field(Field::Background),
            1 => b"black",
            2 => b"white",
            _ => &[],
        };
        let background = SavedBackground {
            image: if name.is_empty() || matches!(kind, 1 | 2) {
                None
            } else {
                Some(self.decode_background(name, 0x1028)?.0)
            },
            name: name.to_vec(),
            kind,
            direction: i32::from(slot.encoded()[97]),
        };
        let mut actors: SavedActors = [None, None];
        for (index, key) in [Field::Left, Field::Right].into_iter().enumerate() {
            // BFDC / 124FC ignore stale names in invisible slots.
            let name = slot.field(key);
            if slot.encoded()[100 + index] != 0 && !name.is_empty() {
                actors[index] = Some(SavedActor {
                    name: stem(name).to_vec(),
                    position: i32::from(slot.encoded()[98 + index]),
                    image: character(&mut self.art, name, None, self.extended)?,
                });
            }
        }
        let music = cancel
            .map(|token| self.audio.prepare_music(slot.music(), token))
            .transpose()?;
        let effects = super::effects::prepare_effects(
            &mut self.system,
            &slot,
            self.extended,
            self.state.get(88)? != 0,
        );
        Ok(PendingRestore {
            effects,
            background: Some(background),
            actors: Some(actors),
            occupied: [false; 2],
            music,
            slot,
            history,
            point,
            backlog,
        })
    }
    // BCD3 / 121F3 write the dialogue fields on the story owner. The
    // shared register bank remains in the active task during a menu load.
    fn prepare_dialogue_owner(&mut self, owner: i32, slot: &Slot) -> io::Result<()> {
        let flags = self.state.task_value(owner, 0).unwrap_or_default();
        self.state.set_task_fields(
            owner,
            &[
                (0, flags | i32::MIN),
                (6, 0),
                (8, slot.text_offset() as i32),
                (74, 3),
                (75, 0),
                (78, 0),
                (79, 0),
                (80, 0),
            ],
        )
    }
    fn restore_record(
        &mut self,
        slot: Slot,
        history: History,
        cancel: Option<&std::sync::atomic::AtomicBool>,
        previous: &State,
    ) -> io::Result<()> {
        let mut record = self.prepare_restore(slot, history, cancel)?;
        let [filter, flash, particles, fog] = super::effects::restore_modes(&record.slot);
        let effect_level = self.state.get(102)?;
        self.state = State::renderer_entry(record.point.primary, self.extended);
        self.state.inherit_random(previous);
        self.state.set(102, effect_level)?;
        self.sync_skip(false)?;
        self.state.reset_scene(self.extended)?;
        self.apply_slot_variables(&mut record)?;
        self.bind_story(&record.point)?;
        self.prepare_dialogue_owner(self.state.task_id(), &record.slot)?;
        self.surfaces.clear();
        self.restore = Some(record);
        if let Some(mode) = filter {
            self.effect(true, mode)?;
        }
        self.request_layers(0x1028, &[], &[], None)?;
        self.request_layers(0x1029, &[], &[], None)?;
        // Direct restoration commits both layers without the script's
        // intermediate 1020 handoff tasks.
        self.state.set(55, 0)?;
        self.state.set(76, 0)?;
        self.sprite_transition = Default::default();
        for mode in [flash, particles, fog].into_iter().flatten() {
            self.effect(true, mode)?;
        }
        let PendingRestore {
            slot,
            point,
            history,
            backlog,
            music,
            ..
        } = self.restore.take().ok_or_else(invalid)?;
        point.install(&mut self.state, &mut self.data);
        self.pending_frame = None;
        self.parents.clear();
        self.suspended.clear();
        self.pages.clear();
        self.reveal = Default::default();
        self.history.replace(history);
        self.controls.restore_history(slot.number(), backlog);
        self.options.clear();
        self.story_choices.clear();
        self.choice = 0;
        self.choice_committed = false;
        self.menu_input = false;

        self.origin = self.edge(self.state.get(59)?);
        self.bookmark = Some(slot);
        let (text, pos) = self.state.saved_text.take().ok_or_else(invalid)?;
        self.display_saved_page(text, pos)?;
        if let Some(music) = music {
            self.audio.start_music(music)?;
        }
        Ok(())
    }
    fn story_point(&mut self, slot: &Slot) -> io::Result<StoryPoint> {
        let primary = lookup(&self.scripts, slot.field(Field::Script))?;
        let main_data = self.script_data(primary)?;
        let caller = slot.caller_pc(&main_data)?.map(|pc| ReturnFrame {
            script: primary,
            slot: 2,
            pc,
            code_base: slot.caller_offset() - pc,
        });
        let aux = slot.field(Field::Auxiliary);
        // BB50 / 12070 load a named auxiliary even when the zero
        // caller offset selects the primary stream for resumption.
        let auxiliary = if aux.is_empty() {
            None
        } else {
            Some(lookup(&self.scripts, aux)?)
        };
        let aux_data = auxiliary.map(|id| self.script_data(id)).transpose()?;
        let (id, data, active_slot) = match (caller, auxiliary.zip(aux_data)) {
            (Some(_), Some((id, data))) => (id, data, 3),
            _ => (primary, main_data, 2),
        };
        let (pc, text, pos) = slot.resume(&data)?;
        Ok(StoryPoint {
            primary,
            auxiliary,
            caller,
            active: ReturnFrame {
                script: id,
                slot: active_slot,
                pc,
                code_base: slot.event_offset() - pc,
            },
            text,
            pos,
            data,
        })
    }
    fn bind_story(&mut self, point: &StoryPoint) -> io::Result<()> {
        self.slots.insert(2, point.primary);
        self.state.auxiliary = point.auxiliary;
        if let Some(id) = point.auxiliary {
            self.slots.insert(3, id);
        }
        let mode = if point.active.slot == 3 {
            1
        } else if point.caller.is_some() {
            2
        } else {
            0
        };
        self.state.set(27, mode)
    }
    fn resume_story_task(&mut self, record: PendingRestore) -> io::Result<()> {
        let PendingRestore {
            slot,
            history,
            point,
            backlog,
            music,
            ..
        } = record;
        let owner = self.state.get(49)?;
        let active = owner == self.state.task_id();
        let index = self
            .parents
            .iter()
            .chain(&self.suspended)
            .position(|task| task.state.task_id() == owner);
        if !active && index.is_none() {
            return Err(invalid());
        }
        // Once layer handoff has occurred, an unavailable audio device
        // must not terminate the frame loop or strand the owner task.
        if let Some(music) = music
            && let Err(err) = self.audio.start_music(music)
        {
            self.audio_failure = Some(err.kind());
            self.missing
                .record("SC3 restore music output", 0x1027, Some(6));
            eprintln!("KID restore audio output failed: {}", err.kind());
        }
        self.bind_story(&point)?;
        self.detach_dialogue(owner);
        self.prepare_dialogue_owner(owner, &slot)?;
        if active {
            point.install(&mut self.state, &mut self.data);
        } else {
            let task = self
                .parents
                .iter_mut()
                .chain(&mut self.suspended)
                .nth(index.ok_or_else(invalid)?)
                .ok_or_else(invalid)?;
            point.install(&mut task.state, &mut task.data);
            self.state.publish_parked_stack(&task.state);
        }
        self.history.replace(history);
        self.controls.restore_history(slot.number(), backlog);
        self.bookmark = Some(slot);
        Ok(())
    }
    fn display_saved_page(&mut self, text: usize, pos: usize) -> io::Result<()> {
        self.pages.clear();
        self.reveal = Default::default();
        self.options.clear();
        self.story_choices.clear();
        self.choice = 0;
        self.choice_committed = false;
        let data = self.data.clone();
        self.read_text(&Script::parse(&data)?, text, pos)?;
        if self.options.is_empty() {
            self.open_window()?;
        }
        self.restored_group = !self.history.take_replay_tail();
        let preview = self.history.take_preview(self.encoding);
        self.show_page()?;
        // A 05 bookmark locates the group, while S0 contains only revealed text.
        // Replay completed input waits only if the saved prefix proves them.
        if let Some(preview) = preview {
            let mut prefix = self.message.clone();
            let mut count = 0;
            let mut boundary = self.boundary;
            for next in &self.pages {
                if boundary.wait != dialogue::WaitFor::Input
                    || boundary.clear.is_some()
                    || prefix.len() >= preview.len()
                    || !next.append
                    || !preview.starts_with(&prefix)
                {
                    break;
                }
                prefix.push_str(&next.text);
                boundary = next.boundary;
                count += 1;
            }
            if prefix.starts_with(&preview) {
                for _ in 0..count {
                    self.reveal_text(true)?;
                    self.show_page()?;
                }
            }
        }
        Ok(())
    }
}

fn script_encoding(root: &Path) -> io::Result<&'static encoding_rs::Encoding> {
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if !path
            .extension()
            .is_some_and(|v| v.eq_ignore_ascii_case("ini"))
            || !entry.file_type()?.is_file()
            || entry.metadata()?.len() > 65536
        {
            continue;
        }
        let bytes = std::fs::read(path)?;
        for (marker, codec) in [
            (b"GB2312".as_slice(), encoding_rs::GBK),
            (b"GBK", encoding_rs::GBK),
            (b"BIG5", encoding_rs::BIG5),
        ] {
            if bytes
                .windows(marker.len())
                .any(|s| s.eq_ignore_ascii_case(marker))
            {
                return Ok(codec);
            }
        }
    }
    Ok(encoding_rs::SHIFT_JIS)
}

mod actors;
mod album;
mod append;
mod calendar;
pub(super) mod companion;
mod controls;
mod dialogue;
mod display;
mod indicators;
pub(super) mod keys;
mod preferences;
mod progress;
mod prompt;
pub(super) mod scheduler;
mod slots;
mod system_text;
mod transition;
mod typography;
mod window;
use controls::{Controls, Panel};

#[test]
#[ignore = "requires local SC3 conversations and an audio output"]
fn sc3_voice_boundary() -> io::Result<()> {
    use dialogue::WaitFor;
    let root = std::env::var_os("KID_SAMPLE").unwrap();
    let mut game = Game::load(Path::new(&root))?.ok_or_else(invalid)?;
    let mut sites = vec![];
    for member in 0..game.scripts.entries().len() {
        let bytes = game.scripts.read(member)?;
        let script = Script::parse(&bytes)?;
        for id in 0..script.text_count() {
            let tokens = deferred_dialogue(
                script.conversation(id).ok_or_else(invalid)?,
                script.text_address(id).ok_or_else(invalid)?,
            )?;
            if tokens
                .iter()
                .any(|(_, token)| matches!(token, Text::Control(12, _)))
            {
                sites.push((member, id));
            }
        }
    }
    assert!(!sites.is_empty());
    for (member, id) in sites {
        let bytes = game.scripts.read(member)?;
        let script = Script::parse(&bytes)?;
        game.state = State::entry(member);
        game.data = bytes.clone().into();
        game.pages.clear();
        game.options.clear();
        game.read_text(&script, id, 0)?;
        let boundary = game
            .pages
            .iter()
            .find(|p| p.boundary.wait == WaitFor::Voice)
            .unwrap()
            .boundary;
        // Isolate the real boundary from other controls. A synthetic silent
        // clip provides a deterministic live channel, not a voice quality test.
        game.boundary = boundary;
        game.boundary.clear = None;
        game.pages.clear();
        game.reveal = Default::default();
        game.message.clear();
        game.audio.play(
            2,
            kira::sound::static_sound::StaticSoundData {
                sample_rate: 8000,
                frames: vec![kira::Frame::ZERO; 16000].into(),
                settings: Default::default(),
                slice: None,
            },
        )?;
        assert!(game.audio.playing(2));
        assert!(game.dialogue_turn(&script, true)?);
        assert!(game.dialogue_owner.is_some());
        game.audio.stop(2);
        game.dialogue_turn(&script, false)?;
        assert!(game.dialogue_owner.is_none());
        eprintln!("voice boundary member={member} dialogue={id} held then released");
    }
    Ok(())
}

#[cfg(test)]
#[test]
#[ignore = "requires the staged Never7 M4A installation"]
fn staged_music_decode() -> io::Result<()> {
    use super::audio::PreparedMusic;
    let (g, _storage) = boot_title(None);
    let cancel = std::sync::atomic::AtomicBool::new(false);
    for id in 1..=25 {
        let PreparedMusic::Track(slot, pcm) = g.audio.prepare_music(id, &cancel)? else {
            panic!("missing slot {id}")
        };
        assert_eq!(slot, id);
        let peak = pcm
            .frames
            .iter()
            .map(|f| f.left.abs().max(f.right.abs()))
            .fold(0f32, f32::max);
        assert!(peak.is_finite() && peak > 0.0 && pcm.sample_rate > 0);
        eprintln!(
            "music slot={id} track={} rate={} frames={} peak={peak}",
            id + 1,
            pcm.sample_rate,
            pcm.frames.len()
        );
    }
    assert!(matches!(
        g.audio.prepare_music(255, &cancel)?,
        PreparedMusic::Stop
    ));
    assert!(matches!(g.audio.prepare_music(0,&cancel),Err(e) if e.kind()==io::ErrorKind::NotFound));
    Ok(())
}

#[test]
#[ignore = "requires isolated Never7 data"]
fn title_return_controls() {
    let running = std::sync::atomic::AtomicBool::new(false);
    let cancel = Some(&running);
    for (row, confirm) in [(2, false), (3, false), (6, false), (6, true)] {
        let (mut game, _dir) = cold_title();
        let pc = game.state.pc;
        for paused in [true, true, false, false] {
            game.pause(paused);
            assert_eq!(game.paused_at.is_some(), paused);
            assert_eq!(game.state.pc, pc);
        }
        for _ in 0..32 {
            if !game.pad.guarded() {
                break;
            }
            game.render(None, cancel).unwrap();
        }
        assert!(!game.pad.guarded());
        let y = 240 + 48 * row;
        game.move_pointer(150, y);
        game.render(Some(Command::Click(150, y)), cancel).unwrap();
        let mut left = false;
        for tick in 0..420 {
            if game.ended {
                break;
            }
            let cmd = match (row, tick, confirm) {
                (6, 120, false) => Some(Command::Move(-1)),
                (6, 120, true) => Some(Command::Move(1)),
                (6, 200, _) => Some(Command::Advance),
                (_, 120 | 200, _) => Some(Command::Space),
                _ => None,
            };
            if let Err(e) = game.render(cmd, cancel) {
                if game.ended {
                    break;
                }
                panic!("row {row} tick {tick}: {e}");
            }
            left |= !game.menu_input;
            if matches!(tick, 119 | 201 | 419) || (left && game.menu_input) {
                eprintln!(
                    "title row={row} tick={tick} member={} mode={} panel={:?} title={} left={left}",
                    game.state.script(),
                    game.state.get(101).unwrap(),
                    game.controls.panel,
                    game.menu_input
                );
            }
            if left && game.menu_input {
                break;
            }
        }
        if confirm {
            assert!(game.ended);
        } else {
            assert!(left && game.menu_input && !game.ended);
        }
        eprintln!(
            "title row={row} confirm={confirm} pc={} choices={} ended={} returned={}",
            game.state.pc,
            game.options.len(),
            game.ended,
            left && game.menu_input
        );
    }
}

#[test]
#[ignore = "requires isolated Never7 data"]
fn process_slot_control() {
    let Ok(phase) = std::env::var("KID_SLOT_TEST_PHASE") else {
        let dir = tempfile::tempdir().unwrap();
        for phase in ["writer", "reader"] {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "host::game::process_slot_control",
                    "--ignored",
                    "--nocapture",
                ])
                .env("KID_SLOT_TEST_PHASE", phase)
                .env("KID_SLOT_TEST_DIR", dir.path())
                .status()
                .unwrap();
            assert!(status.success());
        }
        return;
    };
    let root = std::path::PathBuf::from(std::env::var_os("KID_SLOT_TEST_DIR").unwrap());
    let dir = root.join("cold-profile");
    let (mut game, _saves) = cold_title();
    let running = std::sync::atomic::AtomicBool::new(false);
    let cancel = Some(&running);
    if phase == "writer" {
        std::fs::create_dir(&dir).unwrap();
        game.save_dir = Some(dir.clone());
        game.render(Some(Command::Click(150, 280)), cancel).unwrap();
        for _ in 0..2400 {
            let action = game.accepts_input().then_some(Command::Advance);
            game.render(action, cancel).unwrap();
            if game.bookmark.is_some() && !game.waiting && !game.message.is_empty() {
                assert_eq!(game.slot_number().unwrap(), 0);
                game.write_slot().unwrap();
                std::fs::write(dir.join("expected"), game.message.as_bytes()).unwrap();
                eprintln!(
                    "writer pid={} member={}",
                    std::process::id(),
                    game.state.script()
                );
                return;
            }
        }
        panic!("no first save point");
    }
    assert_eq!(phase, "reader");
    game.save_dir = Some(dir.clone());
    let expected = std::fs::read(dir.join("expected")).unwrap();
    for pass in 0..2 {
        if pass == 1 {
            game.restart().unwrap();
        }
        let entry = game.read_record(0).unwrap();
        game.resume_slot(entry, cancel).unwrap();
        assert!(!expected.is_empty() && expected == game.message.as_bytes());
        eprintln!(
            "reader pid={} pass={pass} member={} track={}",
            std::process::id(),
            game.state.script(),
            game.audio.music_number()
        );
    }
}

#[test]
#[ignore = "requires isolated Never7 data"]
fn resident_slot_inputs() {
    let Ok(phase) = std::env::var("KID_RESIDENT_PHASE") else {
        let dir = tempfile::tempdir().unwrap();
        for phase in ["write", "first", "last", "read"] {
            assert!(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "host::game::resident_slot_inputs",
                        "--ignored",
                        "--nocapture"
                    ])
                    .env("KID_RESIDENT_PHASE", phase)
                    .env("KID_RESIDENT_DIR", dir.path())
                    .status()
                    .unwrap()
                    .success()
            );
        }
        return;
    };
    let dir = std::path::PathBuf::from(std::env::var_os("KID_RESIDENT_DIR").unwrap());
    let (mut game, _temp) = cold_title();
    let running = std::sync::atomic::AtomicBool::new(false);
    let cancel = Some(&running);
    let profile = dir.join("profile");
    if phase == "write" {
        std::fs::create_dir(&profile).unwrap();
    }
    game.save_dir = Some(profile.clone());
    let drive = |game: &mut Game, seq: &str| {
        for key in seq.chars() {
            let cmd = match key {
                'P' => Some(Command::Horizontal(1)),
                'B' => Some(Command::Horizontal(-1)),
                'I' => Some(Command::Icon(-1)),
                'X' => Some(Command::Cancel),
                'S' => Some(Command::Space),
                'D' => Some(Command::Move(1)),
                'U' => Some(Command::Move(-1)),
                'E' => Some(Command::Advance),
                '.' => None,
                _ => panic!(),
            };
            game.render(cmd, cancel).unwrap();
            for _ in 0..if matches!(key, 'P' | 'B' | 'U' | 'D') {
                15
            } else {
                60
            } {
                if game.ended {
                    break;
                }
                game.render(None, cancel).unwrap();
            }
            eprintln!(
                "resident pid={} key={key} member={} pc={} panel={:?} mode={} row={} owner={} title={} bytes={} track={}",
                std::process::id(),
                game.state.script(),
                game.state.pc,
                game.controls.panel,
                game.state.get(101).unwrap(),
                game.state.get(98).unwrap(),
                game.dialogue_owner.is_some(),
                game.menu_input,
                game.message.len(),
                game.audio.music_number()
            );
        }
    };
    let snapshot = || {
        let mut files = std::collections::BTreeMap::new();
        for entry in profile.read_dir().unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_file() {
                files.insert(entry.file_name(), std::fs::read(entry.path()).unwrap());
            }
        }
        files
    };
    if phase == "write" {
        game.render(Some(Command::Click(150, 280)), cancel).unwrap();
        for _ in 0..3600 {
            if game.dialogue_owner.is_some()
                && !game.message.is_empty()
                && !game.revealing()
                && game.boundary.wait == dialogue::WaitFor::Input
            {
                break;
            }
            game.render(None, cancel).unwrap();
        }
        assert!(game.polls_flag(11) && !game.message.is_empty());
        std::fs::write(dir.join("expected"), game.message.as_bytes()).unwrap();
        drive(&mut game, "XDE..");
        assert_eq!(game.state.get(101).unwrap(), 3);
        for page in 0..20 {
            for row in 0..5 {
                assert_eq!(game.state.get(98).unwrap(), page * 5 + row);
                drive(&mut game, "D");
            }
            drive(&mut game, "P");
        }
        assert_eq!(game.state.get(98).unwrap(), 0);
        eprintln!("resident 100 slots wrapped");
        drive(&mut game, "DE..DE...");
        assert_eq!(profile.join("save01.dat").metadata().unwrap().len(), 188);
        let saved = snapshot();
        drive(&mut game, "E...");
        assert!(
            !game.message.is_empty()
                && game.message.as_bytes() != std::fs::read(dir.join("expected")).unwrap()
        );
        std::fs::write(dir.join("next"), game.message.as_bytes()).unwrap();
        let old = snapshot();
        for (name, data) in &old {
            if saved.get(name) != Some(data) {
                eprintln!("resident progression changed {name:?}");
            }
        }
        drive(&mut game, "XDE..");
        assert_eq!(game.state.get(101).unwrap(), 3);
        assert_eq!(game.state.get(98).unwrap(), 1);
        assert!(
            old.get(std::ffi::OsStr::new("save01.dat"))
                == saved.get(std::ffi::OsStr::new("save01.dat"))
        );
        let browser = game.state.pc;
        drive(&mut game, "E..");
        assert_ne!(game.state.pc, browser);
        drive(&mut game, "UE..");
        assert_eq!(game.state.pc, browser);
        assert_eq!(game.state.get(101).unwrap(), 3);
        drive(&mut game, "S..");

        assert!(snapshot() == old);
        assert_eq!(game.state.get(101).unwrap(), 0);
        eprintln!("resident cancelled, {} files unchanged", old.len());
        drive(&mut game, "XDE..U");
        assert_eq!(game.state.get(98).unwrap(), 0);
        drive(&mut game, "E..DE...");
        assert!(profile.join("save00.dat").exists());
        drive(&mut game, "XDE..BU");
        assert_eq!(game.state.get(98).unwrap(), 99);
        drive(&mut game, "E..DE...");
        assert!(profile.join("save99.dat").exists());
        let before = snapshot();
        drive(&mut game, "XDE..");
        let icon = game.state.get(97).unwrap();
        drive(&mut game, "I..");
        eprintln!(
            "resident Delete icon {} -> {}",
            icon,
            game.state.get(97).unwrap()
        );
        assert_ne!(icon, game.state.get(97).unwrap());
        drive(&mut game, "S..");
        assert!(before == snapshot());
    } else {
        game.render(Some(Command::Click(150, 336)), cancel).unwrap();
        if phase == "first" || phase == "last" {
            let first = phase == "first";
            drive(&mut game, if first { "..." } else { "...BU" });
            let id = if first { 0 } else { 99 };
            assert_eq!(game.state.get(98).unwrap(), id);
            let before = snapshot();
            drive(&mut game, "E..UE..");
            assert_eq!(game.state.get(101).unwrap(), 2);
            assert!(before == snapshot());
            drive(&mut game, "E..DE....");
            assert_eq!(game.state.get(101).unwrap(), 0);
            assert!(std::fs::read(dir.join("next")).unwrap() == game.message.as_bytes());
            eprintln!("resident cold slot {id} cancel and reload matched");
            return;
        }
        drive(&mut game, "...DDE..");
        assert_eq!(game.state.get(98).unwrap(), 2);
        assert_eq!(game.state.get(101).unwrap(), 2);
        drive(&mut game, "U");
        assert_eq!(game.state.get(101).unwrap(), 2);
        assert_eq!(game.state.get(98).unwrap(), 1);
        drive(&mut game, "E..DE....");
        assert_eq!(game.state.get(101).unwrap(), 0);
        assert!(game.dialogue_owner.is_some() && game.audio.music_number() == 15);
        assert!(std::fs::read(dir.join("expected")).unwrap() == game.message.as_bytes());
        drive(&mut game, "E...");
        assert!(std::fs::read(dir.join("next")).unwrap() == game.message.as_bytes());
        eprintln!("resident restart matched two events");
        drive(&mut game, "XDDDDDDDE..DE");
        assert!(game.ended);
        eprintln!("resident exit ended={}", game.ended);
    }
}
