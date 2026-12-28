use super::{Command, image::Image, paint};
use crate::{
    Archive, Kind,
    bip::decompress,
    invalid,
    scene::{Action, Machine},
    texture,
};
use chrono::Datelike;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

struct Bundle {
    archive: Archive,
    graphics: Vec<usize>,
}
impl Bundle {
    fn open(path: &Path) -> io::Result<Self> {
        let archive = Archive::open(path)?;
        if archive.kind() != Kind::Afs {
            return Err(invalid());
        }
        let graphics = archive
            .entries()
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                e.name
                    .rsplit(|&c| c == b'.')
                    .next()?
                    .eq_ignore_ascii_case(b"bip")
                    .then_some(i)
            })
            .collect();
        Ok(Self { archive, graphics })
    }
    fn decode(&mut self, id: usize) -> io::Result<(Image, Planes)> {
        let index = *self.graphics.get(id).ok_or_else(invalid)?;
        let raw = self.archive.read(index)?;
        let convert = |im: texture::Surface| Image {
            w: im.width,
            h: im.height,
            rgba: im.pixels,
        };
        if texture::pc_png::is_atlas(&raw) {
            return Ok((convert(texture::pc_png::atlas(&raw)?), Planes::default()));
        }
        let data = decompress(&raw)?;
        let base = convert(texture::tiles(&data, 0)?);
        let mut planes = Planes::default();
        if crate::word(&data) == 10 {
            for (i, out) in planes.iter_mut().enumerate() {
                *out = texture::tile_plane(&data, 0, i + 1)?
                    .map(convert)
                    .map(std::sync::Arc::new);
            }
        }
        Ok((base, planes))
    }
}
type Planes = [Option<std::sync::Arc<Image>>; 4];
mod animation;
pub(super) mod display;
pub(super) mod motion;
pub(super) mod sampling;
use animation::Animation;
mod vibration;
use vibration::Vibration;
// Read data tables only. Never execute the supplied program.
fn boot_segments(data: &[u8]) -> Option<&[[u8; 32]]> {
    use crate::word;
    let header = data.get(..52)?;
    if header[4..6] != [1, 1] || header[42..44] != [32, 0] {
        return None;
    }
    let table = word(&header[28..]);
    let count = u16::from_le_bytes([header[44], header[45]]) as usize;
    let segments = data
        .get(table..table.checked_add(count * 32)?)?
        .as_chunks::<32>()
        .0;
    Some(segments)
}

fn boot_data(root: &std::path::Path) -> io::Result<Vec<u8>> {
    if !root
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("USRDIR"))
    {
        return Err(invalid());
    }
    let path = root.parent().ok_or_else(invalid)?.join("SYSDIR/BOOT.BIN");
    if path.metadata()?.len() > 32 * 1024 * 1024 {
        return Err(invalid());
    }
    let data = std::fs::read(path)?;
    if !data.starts_with(b"\x7fELF") {
        return Err(invalid());
    }
    Ok(data)
}

// 620..625 are individual bytes. Only the animation modes and
// the separate 16-bit background lock are copied into a story record.
#[derive(Default)]
struct StoryLocks {
    menu: u8,
    save: u8,
    skip: u8,
    keys: u8,
    eyes: u8,
    breath: u8,
    background: u16,
}

#[derive(Clone)]
struct Layer {
    asset: u16,
    animation: Animation,
    motion: motion::Motion,
    effects: effects::Queue,
    effect_alpha: i32,
    tint: [u8; 4],
    view: motion::View,
    planes: Planes,
    palette: u8,
    gray: [std::sync::OnceLock<std::sync::Arc<Image>>; 5],
    original: std::sync::Arc<Image>,
    image: std::sync::Arc<Image>,
    x: i32,
    y: i32,
    priority: u16,
    layer_tag: u8,
    resume_tail: [u8; 2],
    transform: motion::Transform,
}

#[derive(Default)]
struct GraphicsState {
    transition: Option<display::Transition>,
    last: u8,
    loaded: Option<(u16, Image, Planes)>,
}
impl GraphicsState {
    fn fetch(banks: &mut [Bundle; 3], id: u16) -> io::Result<(Image, Planes)> {
        let bank = usize::from(id >> 12).checked_sub(1).ok_or_else(invalid)?;
        banks
            .get_mut(bank)
            .ok_or_else(invalid)?
            .decode(usize::from(id & 4095))
    }
    fn install(
        &mut self,
        layers: &mut BTreeMap<u8, Layer>,
        banks: &mut [Bundle; 3],
        progress: &mut BTreeSet<(u8, u16)>,
        slot: u8,
        id: u16,
        placement: Option<(i32, i32)>,
    ) -> io::Result<()> {
        self.last = slot;
        if slot >= 96 {
            return Err(invalid());
        }
        if id & 4095 == 4095 {
            layers.remove(&slot);
            return Ok(());
        }
        let (im, planes) = if self.loaded.as_ref().is_some_and(|v| v.0 == id) {
            let (_, im, planes) = self.loaded.take().ok_or_else(invalid)?;
            (im, planes)
        } else {
            Self::fetch(banks, id)?
        };
        let (x, y) = placement.map_or((0, 0), |(x, y)| {
            (if slot == 0 { x } else { x - im.w as i32 / 2 }, y)
        });
        let mut view = motion::View::default();
        if placement.is_none() {
            view.start(0, 1);
        }
        let im = std::sync::Arc::new(im);
        let transform = motion::Transform::new(im.w, im.h);
        layers.insert(
            slot,
            Layer {
                asset: id,
                planes,
                animation: Default::default(),
                motion: Default::default(),
                effects: Default::default(),
                effect_alpha: 128,
                tint: [128; 4],
                view,
                palette: 0,
                gray: Default::default(),
                original: im.clone(),
                transform,
                image: im,
                x,
                y,
                priority: slot.into(),
                layer_tag: 0,
                resume_tail: [0; 2],
            },
        );
        if id >> 12 == 2 {
            progress.insert((22, id));
        }
        Ok(())
    }
}
// 1CFC4 -> 64350 -> 64208. Allegrex MADD accumulates red on
// top of green. The low byte of the alpha lane remains unchanged.
pub(super) fn gray_texture(rgba: &mut [u8]) {
    for px in rgba.chunks_exact_mut(4) {
        let y = (1228 * u32::from(px[0]) + 2416 * u32::from(px[1]) + 450 * u32::from(px[2])) >> 12;
        px[..3].fill(y as u8);
    }
}
impl Layer {
    fn plane_enabled(&self) -> bool {
        // 1E638 / 1E754 draw the replacement into an intermediate target
        // with the unscaled tint. Its view opacity applies at composition.
        if self.view.replacement() {
            self.tint[3] == 128
        } else {
            self.view.opacity == 255 && (i32::from(self.tint[3]) * self.effect_alpha >> 7) == 128
        }
    }
    fn compose(
        layers: &BTreeMap<u8, Self>,
        pixels: &mut [u8],
        (dx, dy): (i32, i32),
        memory: bool,
        mut gpu: Option<&mut super::gpu::Layers>,
    ) {
        let mut layers: Vec<_> = layers.iter().collect();
        layers.sort_by_key(|(_, layer)| layer.priority);
        for (&slot, layer) in layers {
            let opacity = ((i32::from(layer.view.opacity) * layer.effect_alpha) >> 7) as u8;
            let (x, y) = layer.position();
            // ULJM05433: 2D pans from -360 to 0 after 5A. The viewport
            // still starts at source row 16 at rest. Do not shift VM coordinates.
            let y = if slot == 0
                && layer.asset >> 12 == 2
                && (layer.image.w, layer.image.h) == (480, 720)
            {
                y.wrapping_sub(16)
            } else {
                y
            };
            let overlay = layer
                .plane_enabled()
                .then(|| layer.animation.plane())
                .flatten()
                .and_then(|n| layer.planes[n].as_ref());
            let plane = layer.animation.plane().map(|i| i + 1).unwrap_or(0);
            for (index, image) in std::iter::once(&layer.image).chain(overlay).enumerate() {
                let image = if memory && slot < 32 {
                    let key = if index == 0 { 0 } else { plane };
                    layer.gray[key].get_or_init(|| {
                        let src = if index == 0 { &layer.original } else { image };
                        let mut rgba = src.rgba.clone();
                        gray_texture(&mut rgba);
                        if index == 0 {
                            Self::tint_pixels(&mut rgba, layer.tint)
                        }
                        std::sync::Arc::new(Image {
                            w: src.w,
                            h: src.h,
                            rgba,
                        })
                    })
                } else {
                    image
                };
                let rect = layer.transform.rect();
                if rect == [0, 0, image.w as i32 * 16, image.h as i32 * 16] {
                    if let Some(plan) = gpu.as_mut() {
                        plan.push(image, (x + dx, y + dy), opacity, true);
                    }
                    image.region(
                        pixels,
                        480,
                        (x + dx, y + dy),
                        [0, 0, image.w, image.h],
                        opacity,
                    );
                } else {
                    if let Some(plan) = gpu.as_mut() {
                        plan.seal(pixels);
                    }
                    image.viewport(pixels, 480, (x + dx, y + dy), rect, opacity)
                }
            }
        }
    }

    fn tint_pixels(rgba: &mut [u8], color: [u8; 4]) {
        for pixel in rgba.as_chunks_mut::<4>().0 {
            for (c, factor) in pixel.iter_mut().zip(color) {
                *c = (u16::from(*c) * u16::from(factor) / 128).min(255) as u8;
            }
        }
    }
    fn modulate(&mut self, color: [u8; 4]) {
        self.gray[0].take();
        self.tint = color;
        if color == [128; 4] {
            self.image = self.original.clone();
            return;
        }
        let mut rgba = self.original.rgba.clone();
        Self::tint_pixels(&mut rgba, color);
        self.image = std::sync::Arc::new(Image {
            w: self.original.w,
            h: self.original.h,
            rgba,
        });
    }
}
#[derive(Default)]
struct Directory {
    initial_member: usize,
    shortcut_members: [u16; 4],
    tips: tips::Catalog,
    results: results::Catalog,
    gallery: gallery::Catalog,
    tracks: music::Catalog,
    read_map: crate::bip::save::ReadMap,
    title_backgrounds: [u16; 8],
    promotion: Vec<(String, u8)>,
    actors: Vec<u16>,
    sound_classes: Vec<u8>,
    colors: Vec<[u8; 5]>,
    palettes: Vec<u8>,
    movies: Vec<crate::psmf::MovieEntry>,
}
impl Directory {
    fn persistent_sound(&self, id: usize) -> bool {
        self.sound_classes.get(id).is_some_and(|&v| v != 0)
    }
    fn load(base: &Path) -> io::Result<Self> {
        let path = base.join("init.bin");
        if !path.is_file() {
            return Ok(Self::default());
        }
        let size = path.metadata()?.len();
        if size == 0 {
            return Ok(Self::default());
        }
        if size > 16 * 1024 * 1024 {
            return Err(invalid());
        }
        let data = decompress(&std::fs::read(path)?)?;
        let pointer = |at| data.get(at..at + 4).map(crate::word).ok_or_else(invalid);
        let header = pointer(0)?;
        let initial_member = usize::from(u16::from_le_bytes(
            data.get(header..header + 2)
                .ok_or_else(invalid)?
                .try_into()
                .map_err(|_| invalid())?,
        ));
        let colors = data
            .get(pointer(0x48)?..pointer(0x4c)?)
            .ok_or_else(invalid)?
            .as_chunks::<5>()
            .0
            .iter()
            .take(256)
            .copied()
            .collect();
        // 28A4 maps every listed background to its tint group.
        let mut palettes = vec![0; 4096];
        let groups = pointer(0x44)?;
        if groups != 0 {
            for (index, ptr) in data
                .get(groups..)
                .ok_or_else(invalid)?
                .as_chunks::<4>()
                .0
                .iter()
                .take(256)
                .enumerate()
            {
                let start = crate::word(ptr);
                if start == 0 {
                    break;
                }
                for pair in data
                    .get(start..)
                    .ok_or_else(invalid)?
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .take(4096)
                {
                    let asset = u16::from_le_bytes(*pair);
                    if asset == u16::MAX {
                        break;
                    }
                    palettes[usize::from(asset & 4095)] = index as u8;
                }
            }
        }
        // 2924 builds a dense character lookup from half-open ranges.
        let mut actors = vec![0u16; 4096];
        for (id, row) in data
            .get(pointer(0x4c)?..)
            .ok_or_else(invalid)?
            .as_chunks::<4>()
            .0
            .iter()
            .take(4096)
            .enumerate()
        {
            let start = u16::from_le_bytes([row[0], row[1]]);
            if start == u16::MAX {
                break;
            }
            let end = u16::from_le_bytes([row[2], row[3]]);
            if let Some(span) = actors.get_mut(usize::from(start & 4095)..usize::from(end & 4095)) {
                span.fill(id as u16);
            }
        }
        let sound_classes = data
            .get(pointer(0x40)?..pointer(0x74)?)
            .ok_or_else(invalid)?
            .to_vec();
        Ok(Self {
            initial_member,
            shortcut_members: std::array::from_fn(|i| {
                let at = header + 4 + i * 2;
                data.get(at..at + 2)
                    .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
            }),
            tips: tips::Catalog::parse(&data)?,
            results: results::Catalog::parse(&data)?,
            gallery: gallery::Catalog::parse(&data)?,
            tracks: music::Catalog::parse(&data, header)?,
            read_map: crate::bip::save::ReadMap::from_init(&data)?,
            promotion: trace::promotion(&data).unwrap_or_default(),
            title_backgrounds: std::array::from_fn(|i| {
                let at = header + 0x16 + 4 * i;
                data.get(at..at + 2)
                    .map_or(0, |v| u16::from_le_bytes([v[0], v[1]]))
            }),
            actors,
            sound_classes,
            colors,
            palettes,
            movies: crate::psmf::directory(&data)?,
        })
    }
}
mod fade;
use fade::Fade;
mod credits;
mod effects;
mod notices;
mod quick;
mod selection;
mod system;
mod tasks;
mod timing;
mod trace;
const TRACE_VOICE: usize = usize::MAX;
mod focus;
mod gallery;
mod mixer;
mod music;
mod panel;
pub(super) use panel::TextRun as StoryRun;
mod results;
mod screens;
mod shortcuts;
mod slots;
mod tips;
mod title;
pub(super) struct Player {
    pub(super) gpu_layers: Option<super::gpu::Layers>,
    title: Option<title::Title>,
    has_title: bool,
    panel: panel::Panel,
    slots: slots::Slots,
    settings: crate::bip::save::Settings,
    positions: [i32; 2],
    screen: Option<screens::Screen>,
    scroll_art: screens::ScrollArt,
    display_frame: u32,
    pub(super) play_time: results::PlayTime,
    feedback: mixer::Feedback,
    quick: quick::Quick,
    progress_path: Option<std::path::PathBuf>,
    vibration: Vibration,
    trace: trace::Trace,
    already_read: bool,
    missing: super::Missing,
    map: super::map::Map,
    movie_root: std::path::PathBuf,
    directory: Directory,
    chapter: usize,
    chapter_seen: bool,
    notices: notices::Notices,
    credits: credits::Credits,
    movie_skip: bool,
    movie_background: Option<u16>,
    caption: Option<String>,
    pub movie: Option<super::media::Movie>,
    scripts: Archive,
    pub audio: super::audio::Audio,
    effects: Archive,
    voices: Archive,
    pending_asset: Option<(u8, u16)>,
    loaded_asset: Option<(bool, usize, Vec<u8>)>,
    bgm: mixer::SoundSlot<u8>,
    music: Option<Archive>,
    native_options: crate::bip::save::NativeOptions,
    encountered_voices: u32,
    voice_level: u8,
    attenuation: [u8; 5],
    duck_latched: bool,
    voice_asset: Option<usize>,
    sounds: [mixer::SoundSlot; 5],
    wait_channel: Option<mixer::AudioWait>,
    wait_motion: Option<motion::MotionWait>,
    wait_display: u128,
    disc_step: Option<tasks::DiscStep>,
    requested_disc: u8,
    audio_error: bool,
    graphics: [Bundle; 3],
    graphics_state: GraphicsState,
    pending_effects: effects::Queue,
    clear_color: [u8; 3],

    scene: crate::bip::SceneBuffer,
    vm: Machine,
    layers: BTreeMap<u8, Layer>,
    fade: Fade,
    tracks: super::tracks::Tracks,
    locks: StoryLocks,
    progress: BTreeSet<(u8, u16)>,
    font: super::font::Face,
    message: super::message::Message,
    clock: Option<String>,
    checks: [u8; 256],
    read: BTreeSet<(usize, u16)>,
    event_notice: Option<selection::EventNotice>,
    link_order: Option<Vec<u16>>,
    selection: selection::Selection,
    options: Vec<String>,
    results: Vec<crate::scene::ChoiceOutcome>,
    choice: usize,
    dest: u16,
    tasks: tasks::Tasks,
    timing: timing::Timing,
    pub waiting: usize,
    pub ended: bool,
}
impl Player {
    pub fn load(root: &Path) -> io::Result<Option<Self>> {
        let dirs = [
            root.to_owned(),
            root.join("USRDIR"),
            root.join("PSP_GAME/USRDIR"),
        ];
        let Some(base) = dirs
            .iter()
            .find(|d| d.join("mac.afs").is_file() && d.join("file.dir").is_file())
        else {
            return Ok(None);
        };
        let path = base.join("mac.afs");
        if path.metadata()?.len() == 0 {
            return Ok(None);
        }
        let mut scripts = Archive::open(path)?;
        if scripts.kind() != Kind::Afs || scripts.entries().is_empty() {
            return Ok(None);
        }
        let directory = Directory::load(base)?;
        let member = directory.initial_member;
        if member >= scripts.entries().len() {
            return Err(invalid());
        }
        let raw = scripts.read(member)?;
        let Ok(scene) = decompress(&raw) else {
            return Ok(None);
        };
        let Ok(scene) = crate::bip::SceneBuffer::new(scene) else {
            return Ok(None);
        };
        if !scene.view().commands().starts_with(&[9, 17]) {
            return Ok(None);
        }
        let title = title::Title::load(base, &directory)?;
        let game = screens::bundle(base, b"GAME.BIP")
            .ok()
            .flatten()
            .unwrap_or_default();
        let mut tracks = super::tracks::Tracks::with_vignette(screens::vignette(&game, false));
        tracks.set_preview_mask(screens::vignette(&game, true));
        // The two frontends share the first two movie entries. Identify the
        // N7 character movie group in the parsed init directory instead
        // of relying on an archive length changed by script patches.
        let n7 = [
            "IZUMI.PMF",
            "YUKA.PMF",
            "HARUKA.PMF",
            "KURUMI.PMF",
            "SAKI.PMF",
        ]
        .iter()
        .enumerate()
        .all(|(i, name)| {
            directory
                .movies
                .get(i + 2)
                .is_some_and(|entry| entry.name.eq_ignore_ascii_case(name))
        });
        tracks.install(n7, |i| screens::picture(&game, i).ok());
        Ok(Some(Self {
            gpu_layers: None,
            panel: Default::default(),
            slots: Default::default(),
            settings: Default::default(),
            positions: [0; 2],
            screen: None,
            display_frame: 0,
            scroll_art: screens::ScrollArt::load(base).unwrap_or_else(|err| {
                eprintln!("KID scroll textures: {err}");
                Default::default()
            }),
            play_time: Default::default(),
            feedback: Default::default(),
            has_title: title.is_some(),
            title,
            quick: Default::default(),
            progress_path: None,
            vibration: Default::default(),
            trace: Default::default(),
            already_read: false,
            missing: Default::default(),
            map: super::map::Map::new(base),
            movie_root: base.join("movie"),
            movie: None,
            directory,
            chapter: 0,
            chapter_seen: true,
            notices: Default::default(),
            credits: Default::default(),
            movie_skip: false,
            movie_background: None,
            caption: None,
            scripts,
            audio: super::audio::Audio::open(base)?,
            effects: Archive::open(base.join("se.afs"))?,
            voices: Archive::open(base.join("voice.afs"))?,
            pending_asset: None,
            loaded_asset: None,
            bgm: Default::default(),
            music: if base.join("bgm.afs").is_file() {
                Some(Archive::open(base.join("bgm.afs"))?)
            } else {
                None
            },
            native_options: Default::default(),
            encountered_voices: 0,
            voice_level: 128,
            attenuation: [0; 5],
            duck_latched: false,
            voice_asset: None,
            sounds: Default::default(),
            wait_channel: None,
            wait_motion: None,
            wait_display: 0,
            disc_step: None,
            requested_disc: 0,
            audio_error: false,
            scene,
            vm: Machine {
                member,
                ..Default::default()
            },

            graphics_state: Default::default(),
            pending_effects: Default::default(),
            clear_color: [0; 3],
            graphics: [
                Bundle::open(&base.join("bg.afs"))?,
                Bundle::open(&base.join("ev.afs"))?,
                Bundle::open(&base.join("chr.afs"))?,
            ],
            layers: BTreeMap::new(),
            fade: Fade::default(),
            tracks,
            locks: StoryLocks::default(),
            progress: BTreeSet::new(),
            font: super::font::Face::handheld(base)?,
            message: Default::default(),
            clock: None,
            checks: [0; 256],
            read: Default::default(),
            event_notice: None,
            link_order: None,
            selection: Default::default(),
            options: vec![],
            results: vec![],
            choice: 0,
            dest: 0,
            tasks: Default::default(),
            timing: Default::default(),
            waiting: 0,
            ended: false,
        }))
    }
    pub(super) fn feedback_active(&self) -> bool {
        !self.panel_open()
            && (self.graphics_state.transition.is_some()
                || self.fade.left > 0
                || self.credits.active()
                || self.notices.active()
                || self.vibration.active()
                || self.tracks.animating()
                || self.layers.values().any(|layer| {
                    layer.asset >> 12 == 3
                        || layer.moving()
                        || layer.view.busy()
                        || layer.effects_active()
                }))
            && !self.tracing()
            && self.quick.selected.is_none()
    }
    pub(super) fn feedback_tick(&mut self) -> bool {
        let mut changed = self.notices.tick() | self.fade.tick(&mut self.vm);
        if let Some(effect) = self.graphics_state.transition.as_mut() {
            changed = true;
            if effect.tick() {
                self.graphics_state.transition = None;
            }
        }
        if self.movie.is_none() {
            changed |= self.credits.tick();
        }
        self.vibration.tick();
        self.layers.retain(|_, layer| {
            if !layer.effects_active() {
                return true;
            }
            changed = true;
            !layer.step_effects(1)
        });
        let skip_motion = self.skip_active();
        self.layers.retain(|_, layer| {
            changed |= layer.motion_tick(skip_motion);
            changed |= layer.view.advance(skip_motion);
            !layer.view.expired()
        });
        changed |= self.tracks.animating() || self.layers.values().any(|l| l.asset >> 12 == 3);
        changed && self.movie.is_none() && self.waiting == 0
    }
    fn advance_characters(&mut self) {
        let mut shared = None;
        // 21234..212C8 submits character tasks in descending priority
        // and slot order, before the display list reverses submission.
        let mut characters: Vec<_> = self
            .layers
            .iter_mut()
            .filter(|(_, layer)| layer.asset >> 12 == 3)
            .collect();
        characters.sort_unstable_by_key(|(slot, layer)| (layer.priority, **slot));
        for (_, layer) in characters.into_iter().rev() {
            let enabled = layer.plane_enabled();
            layer.animation.tick(&mut self.vm, &mut shared, !enabled);
        }
    }
    pub(super) fn tracing(&self) -> bool {
        self.trace.open()
    }
    fn open_trace(&mut self) {
        self.trace.browse(0);
        if self.trace.open() {
            self.audio.pause_channel(2, true);
        }
    }
    fn close_trace(&mut self) {
        self.trace.close();
        self.audio.stop(TRACE_VOICE);
        self.audio.pause_channel(2, false);
    }
    // Release the worker and its audio channel even on an asynchronous decode error.
    fn movie_frame(
        &mut self,
        command: Option<Command>,
        allow_skip: bool,
    ) -> io::Result<Option<Vec<u8>>> {
        // 7AD70 checks only the playback argument and the Start edge.
        let skip = allow_skip && matches!(command, Some(Command::Start));
        let result = if skip {
            Ok(None)
        } else {
            self.movie
                .as_mut()
                .ok_or_else(invalid)?
                .update(&mut self.audio)
        };
        if !matches!(result, Ok(Some(_))) {
            self.movie = None;
            self.audio.stop(3);
        }
        result
    }
    fn unlock_movie(&mut self, index: usize) -> io::Result<()> {
        let entry = self.directory.movies.get(index).ok_or_else(invalid)?;
        if entry.gallery != 0 {
            self.progress.insert((22, entry.gallery));
        }
        if entry.music != 0 {
            self.unlock_music(entry.music);
        }
        Ok(())
    }
    fn open_movie(&self, index: usize) -> io::Result<super::media::Movie> {
        let entry = self.directory.movies.get(index).ok_or_else(invalid)?;
        let bank = entry.volume_bank;
        let mut movie = super::media::Movie::pmf(self.movie_root.join(&entry.name))?;
        // 6518 passes directory byte 14 through the 3790 volume table.
        movie.volume = match bank {
            0..=4 => self.settings.volume[usize::from(bank)],
            6 => 0,
            _ => 128,
        };
        Ok(movie)
    }
    fn play_bgm(&mut self, cancel: Option<&AtomicBool>) -> io::Result<()> {
        let pcm = self.decode_bgm(self.bgm.asset, cancel)?;
        self.output_bgm(pcm)
    }
    fn decode_bgm(
        &mut self,
        asset: Option<u8>,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<Option<kira::sound::static_sound::StaticSoundData>> {
        let (Some(index), Some(archive), Some(cancel)) = (asset, self.music.as_mut(), cancel)
        else {
            return Ok(None);
        };
        let data = archive.read(usize::from(index))?;
        if !data.starts_with(&[0x80, 0]) {
            // Some banks consist entirely of BIP placeholders.
            self.missing
                .record("BIP music format", 0x34, Some(index.into()));
            return Ok(None);
        }
        super::cri::decode(&data, cancel).map(Some)
    }
    fn output_bgm(
        &mut self,
        pcm: Option<kira::sound::static_sound::StaticSoundData>,
    ) -> io::Result<()> {
        let Some(pcm) = pcm else { return Ok(()) };
        let volume =
            kira::Decibels(20. * (f32::from(self.mixed_level(0)) / 128.).max(0.0001).log10());
        self.audio.play(0, pcm.volume(volume))
    }
    fn sound(&mut self, channel: usize, index: usize, cancel: Option<&AtomicBool>) -> Option<u64> {
        let cancel = cancel?;
        let is_voice = matches!(channel, 2 | TRACE_VOICE);
        let source = if is_voice {
            &mut self.voices
        } else {
            &mut self.effects
        };
        let packet = match &self.loaded_asset {
            Some((voice, id, bytes)) if *voice == is_voice && *id == index => {
                super::cri::decode(bytes, cancel)
            }
            _ => source
                .read(index)
                .and_then(|data| super::cri::decode(&data, cancel)),
        };
        let result = packet.and_then(|pcm| {
            if (4..9).contains(&channel) {
                self.attenuation[channel - 4] = 0;
            }
            let volume = self.mixed_level(channel);
            let db = kira::Decibels(20. * (f32::from(volume) / 128.).max(0.0001).log10());
            // 17EA0 uses a 44.1 kHz sample clock even if the decoder resamples.
            let samples = (pcm.frames.len() as u64).saturating_mul(44_100)
                / u64::from(pcm.sample_rate.max(1));
            #[cfg(debug_assertions)]
            if channel == TRACE_VOICE && std::env::var_os("KID_PSP_MENU_TRACE").is_some() {
                let peak = pcm.frames.iter().fold(0.0f32, |v, frame| {
                    v.max(frame.left.abs()).max(frame.right.abs())
                });
                eprintln!("history id={index} samples={samples} volume={volume} peak={peak}");
            }
            self.audio.play(channel, pcm.volume(db))?;
            Ok(samples)
        });
        match result {
            Ok(samples) => Some(samples),
            Err(e) => {
                if !self.audio_error {
                    self.audio_error = true;
                    eprintln!("KID media channel {channel}: {e}");
                }
                None
            }
        }
    }
    fn dispatch_task(&mut self, confirm: bool, cancel: Option<&AtomicBool>) -> io::Result<()> {
        if self.owns_ui() {
            if let Some(notice) = &mut self.event_notice {
                let accepted = confirm && !notice.closing();
                if notice.tick(confirm) {
                    self.waiting = usize::from(notice.animating());
                    if accepted && let Some(cancel) = cancel {
                        self.system_feedback(5, cancel);
                    }
                    return Ok(());
                }
                self.event_notice = None;
                self.waiting = 0;
            }
            self.caption = None;
        }
        if self.timer_pending(confirm)? {
            return Ok(());
        }
        // 10A24 waits only for the children of this display command.
        if self.wait_display != 0 {
            if (self.wait_display & display::BACKGROUND != 0
                && self.graphics_state.transition.is_some())
                || self.layers.iter().any(|(&slot, layer)| {
                    slot < 96 && self.wait_display & (1u128 << slot) != 0 && layer.view.busy()
                })
            {
                self.waiting = 1;
                return Ok(());
            }
            self.wait_display = 0;
        }
        if let Some(wait) = self.wait_motion {
            let (slot, mode) = match wait {
                motion::MotionWait::Move(slot) => (slot, 1),
                motion::MotionWait::Poll(slot, mode) => (slot, mode),
            };
            if self.layer_busy(slot, mode) {
                self.waiting = 1;
                return Ok(());
            }
            self.wait_motion = None;
            // N7 F598 changes state 1 to 2 and yields. Only the next
            // invocation at F5A4 dispatches the following instruction.
            if matches!(wait, motion::MotionWait::Move(_)) {
                self.waiting = 1;
                return Ok(());
            }
        }
        if let Some(wait) = self.wait_channel {
            if self.audio_waiting(wait, confirm) {
                self.waiting = 1;
                return Ok(());
            }
            self.wait_channel = None;
        }
        if self.tracks.waiting_for_removal() {
            self.waiting = 1;
            return Ok(());
        }
        if self.waiting > 0 {
            self.waiting -= 1;
            if self.waiting > 0 {
                return Ok(());
            }
        }
        if self.disc_step()? {
            return Ok(());
        }
        if self.owns_ui() {
            if !self.options.is_empty() {
                if !self.choice_ready(confirm, cancel) {
                    return Ok(());
                }
                let system = self.selection.system;
                self.finish_choice()?;
                if system {
                    self.waiting = 1;
                    return Ok(());
                }
            }
            if self.message.hiding {
                self.message.hidden = true;
                self.message.hiding = false;
            }
            let fast = self.fast_message(confirm);
            if self
                .message
                .resume(&self.audio, fast, self.settings.speed, cancel, |part| {
                    self.trace.emit(part)
                })
            {
                self.wait_for_message();
                return Ok(());
            }
        }
        for _ in 0..8192 {
            if cancel.is_some_and(|v| v.load(Ordering::Acquire)) {
                return Ok(());
            }
            let scene = self.scene.view();
            let command_pc = self.vm.pc;
            let member = self.vm.member;
            if !self.owns_ui()
                && matches!(
                    scene.commands().get(command_pc),
                    Some(
                        0x0d | 0x11
                            ..=0x25
                                | 0x49
                                | 0x50
                                | 0x53
                                | 0x5d
                                | 0x5e
                                | 0x61
                                | 0x62
                                | 0x72
                                | 0x73
                                | 0x7c
                                | 0x7d
                    )
                )
            {
                self.waiting = 1;
                return Ok(());
            }
            match self.vm.step(&scene)? {
                Action::Command { op: 0x4d, bytes } => {
                    let slot = bytes[1];
                    let pc = crate::word(&bytes[4..]);
                    self.spawn_task(slot, pc)?;
                }
                Action::Command { op: 0x4e, bytes } => {
                    let slot = bytes[1];
                    if self.delete_task(slot)? {
                        return Ok(());
                    }
                }
                Action::End { mode } => {
                    if matches!(mode, 1 | 2 | 4) {
                        if mode == 1 {
                            self.store_system_progress(command_pc, 1)?;
                        }
                        self.audio.stop_all();
                        self.ended = true;
                    } else {
                        self.delete_task(255)?;
                    }
                    return Ok(());
                }
                Action::Load { member: next, .. } => self.load_member(member, next)?,
                Action::Write {
                    offset,
                    value,
                    width,
                } => {
                    self.scene.write(offset, &value.to_le_bytes()[..width])?;
                }
                Action::EventMode(mode) => self.settings.event_skip = mode,
                Action::Command { op: 0x71, bytes } => {
                    let disc = bytes[1];
                    let asset = u16::from_le_bytes([bytes[2], bytes[3]]);
                    if matches!(disc, 0 | 2) {
                        self.disc_step = Some(tasks::DiscStep::Restore(disc));
                        self.waiting = 1;
                    } else {
                        self.fade.start(128, 10, 0);
                        self.disc_step = Some(tasks::DiscStep::Prompt(asset, disc));
                        self.waiting = 10;
                    }
                    return Ok(());
                }
                Action::Command { op: 0x7c, bytes } => {
                    let dest = u16::from_le_bytes([bytes[2], bytes[3]]);
                    if self.event_prompt(dest, command_pc)? {
                        self.duck_latched = false;
                        if let Some(cancel) = cancel {
                            self.system_feedback(3, cancel);
                        }
                        return Ok(());
                    }
                }
                Action::Command { op: 0x7d, bytes } => {
                    let dest = u16::from_le_bytes([bytes[2], bytes[3]]);
                    self.start_link(dest, command_pc)?;
                    return Ok(());
                }
                Action::ReadComplete(dest) => {
                    self.vm.registers.write(
                        dest,
                        i16::from(self.directory.read_map.all_read(&self.read)),
                    )?;
                }
                Action::Calendar { month, day } => {
                    // SAFETY: the API returns an owned SYSTEMTIME without input pointers.
                    let now = chrono::Local::now();
                    self.vm.registers.write(month, now.month() as i16)?;
                    self.vm.registers.write(day, now.day() as i16)?;
                }
                Action::Progress { operation, index } => {
                    if operation == 23 {
                        self.chapter = usize::from(index);
                        self.chapter_seen = self.progress.contains(&(23, index));
                        self.unlock_chapter(index)
                    } else if operation == 24 {
                        self.unlock_music(index);
                    } else {
                        self.progress.insert((operation, index));
                    }
                }
                Action::Text {
                    encoded,
                    reference,
                    speaker,
                    ..
                } => {
                    self.message.message_id =
                        (reference as u16 != u16::MAX).then_some(reference as u16);
                    let length = encoded.len();
                    let uninterrupted = !encoded.contains(&b'%');
                    let next = scene.commands().get(self.vm.pc).copied();
                    self.message.queue(encoded, next);
                    if let Some(id) = self.message.message_id {
                        self.visit_message(id, cancel);
                    }
                    let voice = reference >> 16;
                    self.trace_message(
                        (voice < 0xfffe).then_some(voice as usize),
                        command_pc,
                        uninterrupted,
                    )?;
                    // E184..E1E4 skips sentinels and fast-forward before
                    // recording the speaker. MIPS variable shifts use five bits.
                    let fast = self.skip_active();
                    let play = voice < 0xfffe
                        && !fast
                        && speaker.is_none_or(|id| {
                            let bit = 1u32.wrapping_shl(u32::from(id));
                            self.encountered_voices |= bit;
                            self.settings.voice_mask & bit != 0
                        });
                    let samples = if play {
                        self.sound(2, voice as usize, cancel)
                    } else {
                        None
                    };
                    #[cfg(debug_assertions)]
                    if voice < 0xfffe && std::env::var_os("KID_PSP_MENU_TRACE").is_some() {
                        eprintln!(
                            "line member={} at={command_pc} voice={voice} speaker={speaker:?} fast={fast} play={play} samples={samples:?}",
                            self.vm.member
                        );
                    }
                    self.message.sync_voice(
                        length,
                        voice as u16,
                        samples,
                        self.settings.message_sync,
                    );
                    let reveal_fast = self.fast_message(false);
                    if self.message.resume(
                        &self.audio,
                        reveal_fast,
                        self.settings.speed,
                        cancel,
                        |part| self.trace.emit(part),
                    ) {
                        self.wait_for_message();
                        return Ok(());
                    }
                }
                Action::Command { op: 0x11, bytes } => self.message.select_window(bytes[1]),
                Action::Command { op: 0x12, .. } => {
                    self.duck_latched = false;
                    self.message.hiding = !self.message.hidden;
                }
                Action::Command { op: 0x1a, .. } => {
                    if self.message.hiding {
                        self.waiting = 1;
                        return Ok(());
                    }
                }
                Action::Command { op: 0x59, .. } if self.settings.info_mask & 4 == 0 => {}
                Action::Command { op: 0x59, bytes } => {
                    let hour = self
                        .vm
                        .registers
                        .read(u16::from_le_bytes([bytes[4], bytes[5]]));
                    let minute = self
                        .vm
                        .registers
                        .read(u16::from_le_bytes([bytes[6], bytes[7]]));
                    self.clock = super::font::clock_label(hour.into(), minute.into());
                }
                Action::Command { op: 0x13, bytes } => self.message.set_mode(bytes[1]),
                Action::Command {
                    op: op @ (0x14 | 0x15 | 0x18),
                    bytes,
                } => self.message.geometry(op, bytes),
                Action::Command { op: 0x16, bytes } => {
                    let kind = u16::from_le_bytes([bytes[2], bytes[3]]);
                    if self.message.kind != kind {
                        self.message.kind = kind;
                        self.message.hidden = true;
                    }
                }
                Action::Command { op: 0x17, bytes } => self.message.color = bytes[1],
                Action::Command { op: 0x1d, bytes } => self.message.speed = Some(bytes[1]),
                Action::Command { op: 0x1e, bytes } => self.message.animation = Some(bytes[1]),
                Action::Command { op: 0x1b, .. } => self.message.clear(),
                Action::Command { op: 0x1c, .. } => self.message.visible.push('\n'),
                Action::Command { op: 0x20, bytes } => self
                    .selection
                    .label(scene.string(crate::word(&bytes[4..]))?)?,
                Action::Command { op: 0x21, bytes } => self.selection.entry(bytes)?,
                Action::Command { op: 0x22, bytes } => self.selection.view(bytes[1]),
                Action::Command { op: 0x23, bytes } => {
                    let dest = u16::from_le_bytes([bytes[2], bytes[3]]);
                    if self.staged_choice(dest)? {
                        return Ok(());
                    }
                }
                Action::Command { op: 0x24, .. } => self.selection = Default::default(),
                Action::Select {
                    check,
                    dest,
                    entries,
                } => {
                    self.dest = dest;
                    for item in entries {
                        self.options.push(selection::decode(item.encoded));
                        self.results.push(item.outcome);
                    }
                    // O14: advancing the retained, voiced table prompt
                    // replaces speech with the same cue even after natural playback.
                    if self.message.take_choice_cue(confirm, self.options.len()) {
                        self.audio.stop(2);
                        if let Some(cancel) = cancel {
                            self.system_feedback(3, cancel);
                        }
                    }
                    match self.options.len() {
                        0 => self.message.clear(),
                        1 => self.finish_choice()?,
                        _ => {
                            self.selection.check = check.and_then(|id| {
                                self.directory.read_map.check_slot(self.vm.member, id)
                            });
                            self.selection.view(2);
                            if self.locks.save == 0 {
                                self.mark_resume(command_pc)?;
                                if self.settings.quick_mask & 1 != 0 {
                                    self.checkpoint()?
                                }
                            }
                            return Ok(());
                        }
                    }
                }
                Action::Command { op: 0x2f, bytes } => {
                    if let Some(layer) = self.layers.get_mut(&bytes[1]) {
                        layer.animation.start(bytes[2]);
                        if bytes[2] == 2 || bytes[2] > 3 {
                            self.missing.record("BIP", 0x2f, Some(bytes[2].into()))
                        }
                    }
                }
                Action::Command { op: 0x48, bytes } => {
                    if self.locks.save == 0 {
                        let key = u16::from_le_bytes([bytes[2], bytes[3]]);
                        self.visit_message(key, cancel);
                        self.stage_record(command_pc)?;
                    }
                }
                Action::Command { op: 0x4a, .. } => self.mark_resume(self.vm.pc)?,
                Action::Command { op: 0x75, bytes } => {
                    self.locks.background = u16::from_le_bytes([bytes[2], bytes[3]]);
                }
                Action::Command { op: 0x49, .. } => {
                    // 13B60 enters system task 3, independent of quick slots.
                    if self.store_system_progress(command_pc, 0x49)? {
                        self.waiting = 1;
                    } else {
                        self.caption = Some("System data could not be saved".into());
                    }
                    return Ok(());
                }
                Action::Command { op: 0x58, bytes } => {
                    self.vibration.start(bytes[1..6].try_into().unwrap());
                }
                Action::Command { op: 0x5c, bytes } => {
                    self.trace_space(bytes[1])?;
                }
                Action::Command { op: 0x4f, bytes } => self.show_calendar(bytes[2..4] != [0, 0]),
                Action::Command { op: 0x63, bytes } => {
                    self.notices.show_date(std::array::from_fn(|i| {
                        let at = 4 + 2 * i;
                        i32::from(
                            self.vm
                                .registers
                                .read(u16::from_le_bytes([bytes[at], bytes[at + 1]])),
                        )
                    }));
                }
                Action::Command { op: 0x50, .. } => {
                    self.duck_latched = false;
                    if self.locks.save == 0 {
                        self.stage_record(command_pc)?;
                    }
                    self.message.hidden = true;
                    if self.settings.info_mask & 2 != 0
                        && let Some(title) = self
                            .directory
                            .results
                            .chapters
                            .get(self.chapter)
                            .map(|c| c.title.clone())
                    {
                        self.title_notice(title, true)?;
                    }
                    self.waiting = 1;
                    return Ok(());
                }
                Action::Command { op: 0x51, bytes } => {
                    let resume = crate::word(&bytes[8..]);
                    if resume != 0
                        && (!resume.is_multiple_of(4) || resume >= scene.commands().len())
                    {
                        return Err(invalid());
                    }
                    let text = scene.string(crate::word(&bytes[4..]))?;
                    if text.len() >= 72 {
                        return Err(invalid());
                    }
                    let changed = self.notices.saved_title != text;
                    self.notices.saved_title = text.to_vec();
                    self.chapter_seen = self
                        .progress
                        .contains(&(23, u16::from_le_bytes([bytes[2], bytes[3]]) & 0xfff));
                    self.locks.save = 1;
                    self.stage_record(if resume == 0 { command_pc } else { resume })?;
                    if changed {
                        let title = encoding_rs::SHIFT_JIS
                            .decode_without_bom_handling(&self.notices.saved_title)
                            .0
                            .into_owned();
                        self.title_notice(title, self.settings.title_overlay)?;
                        if self.settings.info_mask & 2 != 0 {
                            self.checkpoint()?;
                        }
                    }
                }
                Action::Command { op: 0x5d, bytes } => {
                    let start = crate::word(&bytes[4..]);
                    let text = scene.bytes().get(start..).ok_or_else(invalid)?;
                    let end = text
                        .iter()
                        .take(8192)
                        .position(|v| *v == 0)
                        .ok_or_else(invalid)?;
                    self.caption = Some(
                        encoding_rs::SHIFT_JIS
                            .decode_without_bom_handling(&text[..end])
                            .0
                            .into_owned(),
                    );
                    return Ok(());
                }
                Action::Command { op: 0x5b, bytes } => {
                    let mode = bytes[1];
                    if self.locks.save == 0 {
                        self.stage_record(command_pc)?;
                    }
                    if matches!(mode, 1 | 2) && self.settings.quick_mask & mode != 0 {
                        self.checkpoint()?
                    }
                }
                Action::Command { op: 0x6e, bytes } => {
                    self.credits = credits::Credits::load(&scene, bytes)?
                }
                Action::Command { op: 0x6f, .. } => self.credits = Default::default(),
                Action::Command {
                    op: 0x70 | 0x68, ..
                } => {}
                Action::Command {
                    op: op @ (0x53 | 0x67),
                    bytes,
                } => {
                    let index = usize::from(bytes[1]);
                    let skip = u16::from_le_bytes([bytes[2], bytes[3]]) != 0;
                    self.unlock_movie(index)?;
                    if op == 0x67 {
                        // The split-start backend in this build is a stub.
                        self.layers.clear();
                        self.missing.record("BIP split movie", u16::from(op), None);
                        continue;
                    }
                    let movie = self.open_movie(index)?;
                    self.duck_latched = false;
                    self.movie_skip = skip;
                    self.movie_background = self.layers.get(&0).map(|layer| layer.asset);
                    self.layers.clear();
                    self.message.hidden = true;
                    self.clock = None;
                    self.notices.dismiss();
                    self.audio.stop(2);
                    for id in 4..9 {
                        self.audio.stop(id);
                    }
                    self.movie = Some(movie);
                    self.waiting = 1;
                    return Ok(());
                }
                Action::Command { op: 0x7e, bytes } => self.map.enable(bytes[1] == 0)?,
                Action::Command { op: 0x7f, bytes } => {
                    self.map.point(
                        bytes[1],
                        bytes[2],
                        i16::from_le_bytes([bytes[4], bytes[5]]),
                        i16::from_le_bytes([bytes[6], bytes[7]]),
                    )?;
                }
                Action::Command { op: 0x80, bytes } => {
                    self.waiting =
                        self.map
                            .route(bytes[1], scene.commands(), crate::word(&bytes[4..]))?;
                    if self.waiting != 0 {
                        return Ok(());
                    }
                }
                Action::Command {
                    op: op @ (0x54 | 0x56 | 0x66),
                    bytes,
                } => {
                    let value = |at: usize| {
                        i32::from(
                            self.vm
                                .registers
                                .read(u16::from_le_bytes([bytes[at], bytes[at + 1]])),
                        )
                    };
                    let at = if op == 0x54 { 6 } else { 10 };
                    let ratio = motion::Ratio::new(value(at), value(at + 2), value(at + 4));
                    if let Some(layer) = self.layers.get_mut(&bytes[1]) {
                        if op == 0x54 {
                            layer.auto_position(value(2), value(4), &ratio)
                        } else {
                            layer.auto_transform(
                                op == 0x56,
                                [value(2), value(4), value(6), value(8)],
                                &ratio,
                            );
                        }
                    }
                }
                Action::Command { op: 0x57, bytes } => {
                    if let Some(layer) = self.layers.get_mut(&bytes[1]) {
                        layer.transform.commit();
                    }
                }
                Action::Command {
                    op: op @ 0x28..=0x2a,
                    bytes,
                } => self.transfer_layer(op, bytes[1], bytes[2]),
                Action::Command { op: 0x2b, bytes } => {
                    if let Some(layer) = self.layers.get_mut(&bytes[1]) {
                        if bytes[2] <= 7 || bytes[2] == 9 {
                            layer
                                .view
                                .start(bytes[2], u16::from_le_bytes([bytes[6], bytes[7]]));
                        } else {
                            self.missing
                                .record("BIP graph view", 0x2b, Some(bytes[2].into()));
                        }
                    }
                }
                Action::Command { op: 0x2d, bytes } => {
                    let slot = bytes[1];
                    let value = |at: usize| {
                        i32::from(
                            self.vm
                                .registers
                                .read(u16::from_le_bytes([bytes[at], bytes[at + 1]])),
                        )
                    };
                    if let Some(layer) = self.layers.get_mut(&slot) {
                        layer.move_to(value(2), value(4), value(6));
                    }
                    if u16::from_le_bytes([bytes[8], bytes[9]]) != 0 {
                        self.wait_motion = Some(motion::MotionWait::Move(slot));
                        self.waiting = 1;
                        return Ok(());
                    }
                }
                Action::Command { op: 0x31, bytes } => {
                    // F780 passes a halfword, 1D40C stores only its low byte.
                    if let Some(layer) = self.layers.get_mut(&bytes[1]) {
                        layer.layer_tag = bytes[2];
                    }
                }
                Action::Command { op: 0x32, bytes } => {
                    if self.layer_busy(bytes[1], bytes[2]) {
                        self.wait_motion = Some(motion::MotionWait::Poll(bytes[1], bytes[2]));
                        self.waiting = 1;
                        return Ok(());
                    }
                    if bytes[2] == 4 {
                        self.missing
                            .record("BIP graph wait", 0x32, Some(bytes[2].into()));
                    }
                }
                Action::Command { op: 0x55, bytes } => {
                    if let Some(layer) = self.layers.get_mut(&bytes[1]) {
                        layer.commit_position();
                    }
                }
                Action::Command { op: 0x30, bytes } => {
                    if let Some(layer) = self.layers.get_mut(&bytes[1]) {
                        let &[r, g, b, a, blend] = self
                            .directory
                            .colors
                            .get(bytes[2] as usize)
                            .ok_or_else(invalid)?;
                        layer.palette = bytes[2];
                        layer.modulate([r, g, b, a]);
                        if blend != 0 {
                            self.missing.record("BIP", 0x30, Some(blend.into()))
                        }
                    }
                }
                Action::Command { op: 0x2c, bytes } => {
                    let x = self
                        .vm
                        .registers
                        .read(u16::from_le_bytes([bytes[2], bytes[3]]));
                    let y = self
                        .vm
                        .registers
                        .read(u16::from_le_bytes([bytes[4], bytes[5]]));
                    if let Some(layer) = self.layers.get_mut(&bytes[1]) {
                        layer.x = if x == i16::MAX {
                            layer.image.w as i32 / 2
                        } else {
                            i32::from(x)
                        };
                        layer.y = if y == i16::MAX {
                            layer.image.h as i32 / 2
                        } else {
                            i32::from(y)
                        };
                    }
                }
                Action::Command { op: 0x2e, bytes } => {
                    self.graphics_state.last = bytes[1];
                    if let Some(layer) = self.layers.get_mut(&bytes[1]) {
                        layer.priority = u16::from_le_bytes([bytes[2], bytes[3]]).min(254);
                    }
                }
                Action::Command { op: 0x7a, bytes } => {
                    let cmd = bytes.try_into().map_err(|_| invalid())?;
                    self.layer_command(cmd)?;
                }
                Action::Command { op: 0x7b, bytes } => {
                    let cmd = bytes.try_into().map_err(|_| invalid())?;
                    self.stand_command(cmd)?;
                }
                Action::Command { op: 0x79, bytes } => {
                    let cmd = bytes.try_into().map_err(|_| invalid())?;
                    if self.effect_command(cmd)? {
                        self.vm.pc = command_pc;
                        self.waiting = 1;
                        return Ok(());
                    }
                }
                Action::Command { op: 0x78, bytes } => {
                    let cmd: [u8; 8] = bytes.try_into().map_err(|_| invalid())?;
                    self.position_window(cmd);
                }
                Action::Command { op: 0x5e, bytes } => {
                    let count = usize::from(bytes[1]);
                    let dest = u16::from_le_bytes([bytes[2], bytes[3]]);
                    let text = scene.string(crate::word(&bytes[4..]))?;
                    let labels = super::message::labels(text);
                    self.system_choice(count, dest, labels)?;
                    return Ok(());
                }
                Action::Command { op: 0x76, bytes } => {
                    let step = self
                        .vm
                        .registers
                        .read(u16::from_le_bytes([bytes[8], bytes[9]]));
                    if let Some(layer) = self.layers.get_mut(&bytes[1]) {
                        layer.bounce(bytes, i32::from(step))?;
                    }
                }
                Action::Command { op: 0x26, bytes } => {
                    self.graphics_state.install(
                        &mut self.layers,
                        &mut self.graphics,
                        &mut self.progress,
                        bytes[1],
                        u16::from_le_bytes([bytes[2], bytes[3]]),
                        None,
                    )?;
                }
                Action::Command { op: 0x27, bytes } => {
                    self.layers.remove(&bytes[1]);
                }
                Action::Command { op: 0x60, bytes } => self.locks.keys = bytes[1],
                Action::Command { op: 0x46, bytes } => self.locks.menu = bytes[1],
                Action::Command { op: 0x47, bytes } => {
                    // 12440 writes the lock before capturing the current PC,
                    // including the transition back to unlocked.
                    self.locks.save = bytes[1];
                    self.stage_record(command_pc)?;
                }
                Action::Command { op: 0x5f, bytes } => self.locks.skip = bytes[1],
                Action::Command { op: 0x64, bytes } => self.locks.eyes = bytes[1],
                Action::Command { op: 0x6d, bytes } => self.locks.breath = bytes[1],
                Action::Command { op: 0x6b, bytes } => {
                    #[cfg(debug_assertions)]
                    if std::env::var_os("KID_PSP_MENU_TRACE").is_some()
                        || std::env::var_os("KID_EFFECT_WINDOW").is_some()
                    {
                        eprintln!(
                            "effect mode={} member={} next_pc={} frame={}",
                            bytes[2], self.vm.member, self.vm.pc, self.display_frame
                        );
                    }
                    let entering = bytes[2] == 11;
                    if entering {
                        self.tracks.capture(self.compose_scene(), bytes);
                    }
                    if !self.tracks.set(bytes, &self.vm.registers)? {
                        self.missing
                            .record("BIP effect", 0x6b, Some(bytes[2].into()));
                    }
                    if entering {
                        self.waiting = usize::from(u16::from_le_bytes([bytes[4], bytes[5]]));
                        if self.waiting != 0 {
                            return Ok(());
                        }
                    }
                }
                Action::Command { op: 0x6c, bytes } => {
                    if bytes[2] == 252 && self.tracks.memory(bytes[1]) {
                        self.tracks.capture(self.compose_scene(), bytes);
                    }
                    self.waiting = self.tracks.command(bytes)?;
                    if self.waiting != 0 {
                        return Ok(());
                    }
                }
                Action::Command { op: 0x74, bytes } => {
                    let id = u16::from_le_bytes([bytes[2], bytes[3]]);
                    self.fade.load(&self.movie_root, id)?;
                }
                Action::Command { op: 0x69, bytes } => {
                    let duration = self
                        .vm
                        .registers
                        .read(u16::from_le_bytes([bytes[2], bytes[3]]))
                        .max(0) as usize;
                    self.fade
                        .start(bytes[1], duration, u16::from_le_bytes([bytes[4], bytes[5]]));
                }
                Action::Command { op: 0x6a, .. } if self.fade.left > 0 => {
                    // 13438 rechecks the active task, even if another cursor
                    // replaced it. Skip selects the terminal fade or hold.
                    if self.skip_active() {
                        self.fade.finish();
                    } else {
                        self.vm.pc = command_pc;
                    }
                    self.waiting = 1;
                    return Ok(());
                }
                Action::Command { op: 0x0f, bytes } => {
                    self.pending_asset = Some((bytes[1], u16::from_le_bytes([bytes[2], bytes[3]])));
                    self.loaded_asset = None;
                    self.graphics_state.loaded = None;
                }
                Action::Command { op: 0x10, .. } => {
                    // The issuing instruction distinguishes a resource handle
                    // from a voice index. Only the former packs a bank nibble.
                    if let Some((kind, raw)) = self.pending_asset {
                        if kind == 0 && (1..=3).contains(&(raw >> 12)) && raw & 4095 != 4095 {
                            let (image, planes) = GraphicsState::fetch(&mut self.graphics, raw)?;
                            self.graphics_state.loaded = Some((raw, image, planes));
                            continue;
                        }
                        if kind == 0 && raw >> 12 == 4 {
                            if let Some(source) = &self.music
                                && usize::from(raw & 4095) >= source.entries().len()
                            {
                                return Err(invalid());
                            }
                            continue;
                        }
                        let (voice, idx, source) = match kind {
                            0 if raw >> 12 == 5 => {
                                (false, usize::from(raw & 4095), &mut self.effects)
                            }
                            1 => (true, usize::from(raw), &mut self.voices),
                            _ => {
                                self.missing.record("BIP", 0x10, Some(kind.into()));
                                continue;
                            }
                        };
                        self.loaded_asset = Some((voice, idx, source.read(idx)?));
                    }
                }
                Action::Command {
                    op: 0x34..=0x39 | 0x44,
                    bytes,
                } => {
                    if self.music_command(bytes.try_into().map_err(|_| invalid())?, cancel)? {
                        self.waiting = 1;
                        return Ok(());
                    }
                }
                Action::Command {
                    op: 0x3a..=0x3f,
                    bytes,
                } => {
                    let packet = bytes.try_into().map_err(|_| invalid())?;
                    if self.sound_command(packet, cancel)? {
                        self.waiting = 1;
                        return Ok(());
                    }
                }
                Action::Command { op: 0x40, .. } => {
                    if let Some((1, asset)) = self.pending_asset {
                        self.voice_asset = Some(asset as usize);
                    }
                }
                Action::Command { op: 0x41, .. } => {
                    self.audio.stop(2);
                    self.voice_asset = None;
                }
                Action::Command { op: 0x42, bytes } => match bytes[1] {
                    0 | 3 => self.audio.stop(2),
                    2 if !self.skip_active() => {
                        if let Some(id) = self.voice_asset {
                            self.sound(2, id, cancel);
                        }
                    }
                    1 | 2 => {}
                    other => self
                        .missing
                        .record("BIP voice request", 0x42, Some(other.into())),
                },
                Action::Command { op: 0x43, bytes } => {
                    // Native mode 2 waits only while request state == 2.
                    // Our synchronous play call has already submitted it.
                    let mode = bytes[1];
                    if mode == 0 && self.skip_active() {
                        self.audio.stop(2)
                    } else if mode <= 1 && self.audio.playing(2) {
                        self.wait_channel = Some(mixer::AudioWait::Voice {
                            confirmable: mode == 1,
                        });
                        self.waiting = 1;
                        return Ok(());
                    }
                }
                Action::Command { op: 0x45, bytes } => self.voice_level = bytes[1],
                Action::Command {
                    op: op @ (0x0a..=0x0d | 0x4b | 0x4c),
                    bytes,
                } => {
                    self.timing.command(op, bytes, &self.vm.registers);
                    if self.timer_pending(false)? {
                        return Ok(());
                    }
                }
                Action::Command {
                    op: 0x33 | 0x5a,
                    bytes,
                } => {
                    if self.display_batch(bytes.try_into().map_err(|_| invalid())?, command_pc)? {
                        self.waiting = 1;
                        return Ok(());
                    }
                }
                Action::Continue => {}
                Action::Command { op: 0x6a, .. } => {}
                Action::Command { op, .. } => self.missing.record("BIP", u16::from(op), None),
            }
        }
        Err(invalid())
    }
    pub fn render(
        &mut self,
        action: Option<Command>,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<Vec<u8>> {
        let result = self.render_frame(action, cancel);
        #[cfg(debug_assertions)]
        if std::env::var_os("KID_PSP_MENU_TRACE").is_some() {
            let (row, reset) = match &self.screen {
                Some(screens::Screen::Settings { cursor, reset, .. }) => (*cursor as i32, *reset),
                Some(screens::Screen::Tips(_)) => (-2, false),
                Some(screens::Screen::Gallery(room)) => {
                    (room.trace_row(self.movie.is_some()), false)
                }
                Some(screens::Screen::Music(room)) => {
                    (if room.track_active(self) { -7 } else { -6 }, false)
                }
                Some(screens::Screen::Results(_)) => (-8, false),
                _ => (-1, false),
            };
            eprintln!(
                "PSP f={} input={} title={} moving={} row={row} reset={reset} mode={} panel={} menu={} log={} scene={}:{} wait={} text={} slot={} quick={} staged={} defaults={} clip={} replay={} auto={} skip={} read={} hist={} actors={} enabled={} cursor={}",
                self.display_frame,
                action.is_some(),
                self.on_title(),
                self.title_animating(),
                self.settings.select_auto,
                self.panel_open(),
                self.panel_trace(),
                self.trace.open(),
                self.vm.member,
                self.vm.pc,
                self.waiting,
                self.message.visible.len(),
                self.slot_trace(),
                self.quick_count(),
                self.has_save_point(),
                self.settings == crate::bip::save::Settings::default(),
                self.trace.replay_key().map_or(0, |(_, id)| id + 1),
                self.audio.playing(TRACE_VOICE),
                self.auto_active(),
                self.skip_active(),
                self.already_read,
                self.trace.history_position(),
                self.encountered_voices,
                self.settings.voice_mask,
                match &self.screen {
                    Some(screens::Screen::Settings { .. }) => {
                        let s = &self.settings;
                        match row {
                            0 => s.window_alpha,
                            1 => s.speed,
                            2 => s.auto_delay,
                            8..=12 => s.volume[row as usize - 8],
                            15 => s.voice_down,
                            _ => u8::MAX,
                        }
                        .to_string()
                    }
                    Some(screens::Screen::Gallery(room)) => room.trace_cursor(),
                    Some(screens::Screen::Music(room)) => room.trace_cursor(),
                    _ => "-".into(),
                }
            );
        }
        result
    }

    fn render_frame(
        &mut self,
        mut action: Option<Command>,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<Vec<u8>> {
        self.font.handheld_style = self.native_options.font_mode();
        // 895C and 633C advance the display counter across scenes and menus.
        self.display_frame = self.display_frame.wrapping_add(1);
        // E17 8980 / N7 8990 consume one shared draw before the frame
        // callback, including menus. Keep this outside scene-only tasks.
        let _ = self.vm.next_random();
        self.menu_feedback(action, cancel);
        if self.screen_open() {
            if let Some(frame) = self.screen_frame(action.take(), cancel)? {
                return Ok(frame);
            }
            if self.panel_open() {
                action = Some(Command::Move(0));
            }
        }
        if self.slots_open() {
            if let Some(frame) = self.slots_frame(action.take(), cancel)? {
                return Ok(frame);
            }
            if self.panel_open() {
                action = Some(Command::Move(0));
            }
        }
        if self.title.is_some()
            && let Some(frame) = self.title_frame(action.take(), cancel)?
        {
            return Ok(frame);
        }
        if self.movie.is_some() {
            let result = self.movie_frame(action.take(), self.movie_skip);
            if let Ok(Some(frame)) = result {
                return Ok(frame);
            }
            // 12A2C saves only the asset ID. 21CBC creates a fresh
            // layer, followed by 1D09C (visible) and 1D0CC (origin).
            if let Some(asset) = self.movie_background.take() {
                self.graphics_state.install(
                    &mut self.layers,
                    &mut self.graphics,
                    &mut self.progress,
                    0,
                    asset,
                    Some((0, 0)),
                )?;
            }
            self.waiting = 1;
            result?;
        }
        if self.choice_transition() {
            action = None;
        }
        let action = self.panel_input(action, cancel)?;
        if self.screen_open() {
            return self.screen_frame(None, cancel)?.ok_or_else(invalid);
        }
        if self.slots_open() {
            return self.slots_frame(None, cancel)?.ok_or_else(invalid);
        }
        if self.ended {
            if self.return_to_title()? {
                return self.title_frame(None, cancel)?.ok_or_else(invalid);
            }
            return Err(invalid());
        }
        let action = if self.tracing() {
            action
        } else {
            self.timing_input(action)
        };
        let action = match action {
            cmd if self.trace.open() => {
                if self.trace_input(cmd, cancel)? {
                    None
                } else {
                    Some(Command::Move(0))
                }
            }
            Some(Command::Hide)
                if !self.tracing()
                    && self.selection.check.is_some()
                    && !self.options.is_empty() =>
            {
                self.toggle_check();
                Some(Command::Move(0))
            }
            Some(Command::Hide)
                if self.quick.selected.is_none() && self.locks.menu != 2 && !self.keys_locked() =>
            {
                self.open_trace();
                Some(Command::Move(0))
            }
            Some(Command::Hide) => Some(Command::Move(0)),
            Some(Command::Page(d)) => {
                self.browse(d);
                Some(Command::Move(0))
            }
            Some(Command::Cancel) => {
                self.quick.selected = None;
                Some(Command::Move(0))
            }
            Some(Command::Move(d)) if self.quick.selected.is_some() => {
                self.browse(d);
                Some(Command::Move(0))
            }
            Some(Command::Advance | Command::Click(..)) if self.quick.selected.is_some() => {
                if let Err(e) = self.recall(cancel) {
                    self.quick.selected = None;
                    self.caption = Some("クイックデータをロードできません。".into());
                    eprintln!("KID quick recall failed: {}", e.kind());
                    Some(Command::Move(0))
                } else {
                    None
                }
            }
            _ => action,
        };
        self.pause_timing(false);
        let action = if let Some(Command::Click(x, y)) = action
            && !self.options.is_empty()
        {
            if let Some(i) = self.pick_choice(x, y) {
                self.choice = i;
                self.selection.focused = true;
                Some(Command::Advance)
            } else {
                Some(Command::Move(0))
            }
        } else {
            action
        };
        if let Some(Command::Move(v)) = action {
            if !self.options.is_empty() && v != 0 {
                if let Some(cancel) = cancel {
                    self.system_feedback(4, cancel);
                }
                self.selection.manual = true;
                self.choice = if self.selection.focused {
                    (self.choice as i32 + v).rem_euclid(self.options.len() as i32) as usize
                } else if v < 0 {
                    self.options.len() - 1
                } else {
                    0
                };
                self.selection.focused = true;
            }
        } else {
            self.advance(
                matches!(action, Some(Command::Advance | Command::Click(..))),
                cancel,
            )?
        }
        if self.ended && self.return_to_title()? {
            return self.title_frame(None, cancel)?.ok_or_else(invalid);
        }
        // Tasks 2 and 6 run in that order. GE compositing happens later.
        self.tracks.advance_particles(&mut self.vm.random_seed);
        if !self.tracing() && self.quick.selected.is_none() {
            self.advance_characters();
        }
        let mut layers = self.gpu_layers.take().filter(|_| {
            self.graphics_state.transition.is_none()
                && !self.fade.owns_frame()
                && !self.tracks.has_postprocess()
                && !self.tracing()
                && self.quick.selected.is_none()
        });
        let mut pixels = self.compose_layers(layers.as_mut());
        self.gpu_layers = layers;
        if let Some(effect) = &self.graphics_state.transition {
            effect.draw(&mut pixels);
        }
        if self.settings.info_mask & 4 != 0
            && let Some(text) = &self.clock
        {
            super::font::draw_clock(&mut self.font, &mut pixels, 480, text)?;
        }
        self.map.draw(&mut pixels);
        self.tracks.compose_at(&mut pixels, self.display_frame);
        self.fade.apply(
            &mut pixels,
            self.display_frame,
            !self.tracing() && self.quick.selected.is_none(),
        );
        if self.tracing() {
            self.draw_trace(&mut pixels)?;
            return Ok(pixels);
        }
        self.credits.draw(&mut pixels, &mut self.font)?;
        self.notices.draw(&mut pixels, &mut self.font)?;
        let quick_caption = self.quick_label();
        if let Some(caption) = quick_caption.as_ref().or(self.caption.as_ref()) {
            self.font.centered = true;
            self.font.scale = 100;
            paint(&mut pixels, 480, &mut self.font, caption, &[], 0)?;
            return Ok(pixels);
        }
        let art = &self.scroll_art;
        let (dialogue, plate) = if self.message.color == 2 {
            (
                art.green_dialogue.as_ref().or(art.dialogue.as_ref()),
                art.green_plate.as_ref().or(art.speaker_plate.as_ref()),
            )
        } else {
            (art.dialogue.as_ref(), art.speaker_plate.as_ref())
        };
        self.message.paint(
            &mut pixels,
            &mut self.font,
            self.settings.window_alpha,
            self.positions[1],
            dialogue,
            plate,
        )?;
        if !self.options.is_empty() {
            self.paint_choices(&mut pixels)?;
        }
        self.paint_panel(&mut pixels)?;
        Ok(pixels)
    }
}

#[test]
#[ignore = "requires local PSP USRDIR data"]
fn handheld_boot() -> io::Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("KID_PSP_SAMPLE").unwrap());
    let base = root.join("USRDIR");
    let init = decompress(&std::fs::read(base.join("init.bin"))?)?;
    let header = crate::word(init.get(..4).ok_or_else(invalid)?);
    for (name, valid) in [
        ("tips", tips::Catalog::parse(&init).is_ok()),
        ("results", results::Catalog::parse(&init).is_ok()),
        ("gallery", gallery::Catalog::parse(&init).is_ok()),
        ("music", music::Catalog::parse(&init, header).is_ok()),
        (
            "read map",
            crate::bip::save::ReadMap::from_init(&init).is_ok(),
        ),
    ] {
        eprintln!("directory {name} valid={valid}");
    }
    let dir = Directory::load(&base)?;
    let mut mac = Archive::open(base.join("mac.afs"))?;
    let raw = mac.read(dir.initial_member)?;
    let scene = crate::bip::SceneBuffer::new(decompress(&raw)?)?;
    eprintln!(
        "initial member={} commands={:?}",
        dir.initial_member,
        scene.view().commands().get(..2)
    );
    let mut player = Player::load(&root)?.expect("PSP data recognized");
    let running = AtomicBool::new(false);
    let mut initial = Vec::new();
    let mut varied = false;
    let mut changed = false;
    for frame in 0..240 {
        let pixels = player.render((frame == 180).then_some(Command::Advance), Some(&running))?;
        assert_eq!(pixels.len(), 480 * 272 * 4);
        if frame == 0 {
            initial.clone_from(&pixels);
        }
        varied |= pixels.chunks_exact(4).any(|px| px[..3] != pixels[..3]);
        changed |= pixels != initial;
    }
    eprintln!(
        "scene={} pc={} title={} varied={varied} changed={changed}",
        player.vm.member,
        player.vm.pc,
        player.on_title()
    );
    assert!(varied && changed);
    Ok(())
}

#[test]
#[ignore = "requires extracted PSP data"]
fn handheld_story() -> io::Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("KID_PSP_SAMPLE").unwrap());
    let storage = tempfile::tempdir()?;
    let open = || -> io::Result<Player> {
        let mut p = Player::load(&root)?.ok_or_else(invalid)?;
        p.progress_path = Some(storage.path().join("progress.bin"));
        p.attach_slots()?;
        Ok(p)
    };
    let mut player = open()?;
    let running = AtomicBool::new(false);
    let cancel = Some(&running);
    let mut cursors = std::collections::BTreeSet::new();
    let mut restored = false;
    let mut pages = std::collections::BTreeSet::new();
    let start = std::time::Instant::now();
    for frame in 0..3600 {
        let due = std::time::Duration::from_secs_f64(frame as f64 / 60.0);
        std::thread::sleep(due.saturating_sub(start.elapsed()));
        // Direct renders do not run the session's independent 60 Hz mixer.
        if frame > 0 {
            player.mixer_tick();
            if player.feedback_active() {
                player.feedback_tick();
            }
        }
        let press = if player.on_title() {
            frame % 120 == 30
        } else {
            frame % 30 == 0
        };
        let pixels = player.render(press.then_some(Command::Advance), cancel)?;
        assert_eq!(pixels.len(), 480 * 272 * 4);
        if frame % 180 == 0 {
            eprintln!(
                "timer={} wait={} audio={} ui={} text={} fade={}",
                player.timing.pending.is_some(),
                player.waiting,
                player.wait_channel.is_some(),
                player.owns_ui(),
                player.message.visible.len(),
                player.fade.left
            );
            eprintln!(
                "frame={frame} title={} member={} pc={} voices={} quick={}",
                player.on_title(),
                player.vm.member,
                player.vm.pc,
                player.encountered_voices,
                player.quick_count()
            );
        }
        if !player.on_title() {
            cursors.insert((player.vm.member, player.vm.pc));
            if restored && !player.message.visible.is_empty() {
                pages.insert((player.vm.member, player.vm.pc));
                if pages.len() >= 8 {
                    eprintln!("post-load dialogue cursors={pages:?}");
                    return Ok(());
                }
            }
            if !restored && cursors.len() >= 6 && player.quick_count() > 0 {
                player.persist_slots(Some(0))?;
                let bank =
                    crate::bip::save::Bank::parse(std::fs::read(storage.path().join("game.bin"))?)?;
                let rec = bank.record(0)?.unwrap();
                let want = (crate::word(&rec[0xd0..]), crate::word(&rec[0xd4..]));
                let mut reopened = open()?;
                assert!(reopened.load_normal(&bank, usize::MAX, cancel).is_err());
                assert!(reopened.on_title());
                reopened.open_slots(false, false);
                for tick in 0..240 {
                    let command = match tick {
                        80 => Some(Command::Advance),
                        90 => Some(Command::Click(175, 155)),
                        _ => None,
                    };
                    // Snapshot the load before render dispatches the next story opcode.
                    reopened.slots_frame(command, cancel)?;
                    if !reopened.slots_open() {
                        break;
                    }
                }
                assert!(!reopened.slots_open());
                assert!(!reopened.on_title());
                eprintln!(
                    "saved={want:?} restored={:?}",
                    (reopened.vm.member, reopened.vm.pc)
                );
                assert_eq!((reopened.vm.member, reopened.vm.pc), want);
                assert_eq!(reopened.render(None, cancel)?.len(), 480 * 272 * 4);
                player = reopened;
                restored = true;
            }
        }
    }
    panic!(
        "story progression incomplete, restored={restored} pages={pages:?} {} cursor states",
        cursors.len()
    );
}

#[test]
#[ignore = "requires extracted PSP data"]
fn handheld_restart() -> io::Result<()> {
    let storage = tempfile::tempdir()?;
    let Some(dir) = std::env::var_os("KID_TEST_BANK") else {
        for phase in [
            "save",
            "resume",
            "reboot",
            "continuous",
            "automatic",
            "repeat",
            "alternate",
            "verify",
        ] {
            let status = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--ignored",
                    "--exact",
                    "host::handheld::handheld_restart",
                    "--nocapture",
                ])
                .env("KID_TEST_BANK", storage.path())
                .env("KID_TEST_PHASE", phase)
                .status()?;
            assert!(status.success(), "{phase} failed");
        }
        let read = |name| std::fs::read(storage.path().join(name));
        assert!(
            read("resume")? == read("continuous")?,
            "choice event differs"
        );
        return Ok(());
    };
    let phase = std::env::var("KID_TEST_PHASE").unwrap();
    assert!(matches!(
        phase.as_str(),
        "save"
            | "resume"
            | "continuous"
            | "reboot"
            | "automatic"
            | "repeat"
            | "alternate"
            | "verify"
    ));
    let dir = std::path::PathBuf::from(dir);
    let root = std::path::PathBuf::from(std::env::var_os("KID_PSP_SAMPLE").unwrap());
    let mut p = Player::load(&root)?.ok_or_else(invalid)?;
    let base = if phase == "continuous" || phase == "automatic" {
        storage.path()
    } else {
        dir.as_path()
    };
    p.progress_path = Some(base.join("progress.bin"));
    p.attach_slots()?;
    let counts = p.audit_log()?;
    eprintln!("{phase} boot {counts:?}");
    assert_eq!(counts.len(), 7);
    if phase == "reboot" || phase == "verify" {
        assert_eq!(
            std::fs::read_to_string(dir.join("metrics"))?,
            format!("{counts:?}")
        );
        return Ok(());
    }
    let running = AtomicBool::new(false);
    let cancel = Some(&running);
    eprintln!("phase={phase} pid={}", std::process::id());
    if matches!(phase.as_str(), "resume" | "repeat" | "alternate") {
        p.open_slots(false, false);
        for tick in 0..240 {
            p.render(
                match tick {
                    80 => Some(Command::Advance),
                    90 => Some(Command::Click(175, 155)),
                    _ => None,
                },
                cancel,
            )?;
            if !p.slots_open() {
                break;
            }
        }
        assert!(!p.slots_open() && !p.on_title());
    }
    let automatic = phase == "automatic" || phase == "alternate";
    if automatic {
        p.begin_settings();
        // Select Auto is row 27 in the desktop list, not the grouped PSP menu.
        p.screen_frame(Some(Command::Hide), cancel)?;
        for _ in 0..27 {
            p.screen_frame(Some(Command::Move(1)), cancel)?;
        }
        for _ in 0..4 {
            if p.settings.select_auto == 3 {
                break;
            }
            p.screen_frame(Some(Command::Horizontal(1)), cancel)?;
        }
        assert_eq!(p.settings.select_auto, 3);
        assert!(p.screen_frame(Some(Command::Cancel), cancel)?.is_none());
        p.pause_timing(false);
    }
    let mut event = None;
    let mut markers = Vec::new();
    let mut previous = String::new();
    for tick in 0..24000 {
        p.mixer_tick();
        if p.feedback_active() {
            p.feedback_tick();
        }
        let choosing = !p.options.is_empty()
            && !p.selection.system
            && (if automatic {
                p.auto_choice_pending()
            } else {
                p.selection.focused
            })
            && !p.choice_transition();
        if choosing && event.is_none() {
            eprintln!(
                "choice tick={tick} size={} focus={}",
                p.options.len(),
                p.choice
            );
            eprintln!("{phase} before {:?}", p.audit_log()?);
            markers = p
                .results
                .iter()
                .map(|r| (p.vm.member, r.marker | 0x2000))
                .collect();
            eprintln!("markers={markers:?}");
            event = Some((p.options.clone(), p.choice));
            previous = p.message.visible.clone();
        }
        let press = if p.on_title() {
            tick % 120 == 30
        } else {
            tick % 12 == 0
        };
        let action = if automatic && (event.is_some() || !p.options.is_empty()) {
            None
        } else if automatic && p.vm.member == 0 && p.vm.pc >= 3300 && !p.on_title() {
            (!p.auto_active()).then_some(Command::Auto)
        } else if !p.options.is_empty() && !p.selection.focused && !p.choice_transition() {
            Some(Command::Move(1))
        } else {
            press.then_some(Command::Advance)
        };
        p.render(action, cancel)?;
        if tick % 600 == 0 {
            eprintln!(
                "{phase} tick={tick} member={} pc={} rows={} voices={}",
                p.vm.member,
                p.vm.pc,
                p.options.len(),
                p.encountered_voices
            );
        }
        if phase == "save" && !p.on_title() && p.quick_count() > 0 && !p.message.visible.is_empty()
        {
            p.open_slots(true, false);
            for i in 0..110 {
                p.render((i == 80).then_some(Command::Advance), cancel)?;
            }
            let bank = crate::bip::save::Bank::parse(std::fs::read(base.join("game.bin"))?)?;
            assert!(bank.record(0)?.is_some());
            return Ok(());
        }
        if let Some(ref rows) = event
            && p.options.is_empty()
            && !p.message.visible.is_empty()
        {
            if p.message.revealing() {
                continue;
            }
            let next = p.message.visible.clone();
            if next != previous {
                let counts = p.audit_log()?;
                eprintln!("{phase} after {counts:?}");
                let seen = markers
                    .iter()
                    .map(|key| p.read.contains(key))
                    .collect::<Vec<_>>();
                eprintln!("{phase} seen={seen:?}");
                let both = phase == "alternate";
                assert_eq!(counts[6].0, if both { 2 } else { 1 }, "first choice");
                if !automatic || both {
                    assert_eq!(seen, [true, both]);
                }
                if automatic {
                    assert!(p.auto_active());
                }
                if phase == "resume" || phase == "alternate" {
                    p.write_system(None)?;
                    std::fs::write(dir.join("metrics"), format!("{counts:?}"))?;
                }
                std::fs::write(dir.join(&phase), format!("{rows:?} {next}"))?;
                return Ok(());
            }
        }
        if tick % 3 == 0 {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
    panic!("no completed choice for {phase}");
}

#[test]
#[ignore = "requires isolated PSP sample with unprotected PMF and configured decoder"]
fn psp_movie_controls() -> io::Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("KID_PSP_SAMPLE").unwrap());
    let mut p = Player::load(&root)?.ok_or_else(invalid)?;
    assert!(p.open_movie(usize::MAX).is_err());
    for (name, skip) in [
        ("mov01a.pmf", false),
        ("mov02a.pmf", false),
        ("op00.pmf", true),
    ] {
        let index = p
            .directory
            .movies
            .iter()
            .position(|entry| entry.name.eq_ignore_ascii_case(name))
            .ok_or_else(invalid)?;
        eprintln!("file={name} directory index={index}");
        p.movie = Some(p.open_movie(index)?);
        let begin = std::time::Instant::now();
        let mut seen = false;
        let mut played = false;
        let mut requested = false;
        while begin.elapsed().as_secs() < 20 {
            let cmd = if seen && !requested && played {
                requested = true;
                Some(Command::Start)
            } else {
                None
            };
            let frame = p.movie_frame(cmd, skip)?;
            if cmd.is_some() {
                assert_eq!(frame.is_none(), skip);
            }
            let Some(pixels) = frame else { break };
            assert_eq!(pixels.len(), 480 * 272 * 4);
            seen |= pixels.chunks_exact(4).any(|v| v[..3] != [0, 0, 0]);
            played |= p.audio.playing(3);
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        eprintln!(
            "index={index} skip={skip} seen={seen} channel={played} start={requested} elapsed={:?}",
            begin.elapsed()
        );
        assert!(seen && played && requested && p.movie.is_none() && !p.audio.playing(3));
        if !skip {
            assert!(begin.elapsed().as_secs_f32() >= 4.9);
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires isolated PSP sample"]
fn psp_choice_order() -> io::Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("KID_PSP_SAMPLE").unwrap());
    let storage = tempfile::tempdir()?;
    let mut p = Player::load(&root)?.ok_or_else(invalid)?;
    p.progress_path = Some(storage.path().join("progress.bin"));
    p.attach_slots()?;
    let running = AtomicBool::new(false);
    let mut pending = false;
    let mut sites = std::collections::BTreeSet::new();
    for tick in 0..100000 {
        p.mixer_tick();
        if p.feedback_active() {
            p.feedback_tick();
        }
        let action = if !p.options.is_empty() && !p.selection.system && !p.choice_transition() {
            if !p.selection.focused {
                Some(Command::Move(1))
            } else {
                if !pending {
                    pending = true;
                    let site = (p.vm.member, p.vm.pc);
                    let rows = p
                        .results
                        .iter()
                        .map(|r| (r.index, r.marker))
                        .collect::<Vec<_>>();
                    eprintln!("site={site:?} order={rows:?} focus={}", p.choice);
                    assert_eq!(rows.len(), p.options.len());
                    sites.insert(site);
                }
                (tick % 12 == 0).then_some(Command::Advance)
            }
        } else {
            if pending && p.options.is_empty() {
                pending = false;
                let counts = p.audit_log()?;
                eprintln!(
                    "site count={} choice={:?} tips={}",
                    sites.len(),
                    counts[6],
                    p.progress.iter().filter(|x| x.0 == 25).count()
                );
                if sites.len() >= 4 {
                    return Ok(());
                }
            }
            (if p.on_title() {
                tick % 120 == 30
            } else {
                tick % 12 == 0
            })
            .then_some(Command::Advance)
        };
        p.render(action, Some(&running))?;
        if tick % 3000 == 0 {
            eprintln!("tick={tick} member={} pc={}", p.vm.member, p.vm.pc);
        }
        if tick % 3 == 0 {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
    panic!("incomplete traversal {sites:?}");
}

#[test]
#[ignore = "requires isolated PSP sample with playable PMF and configured decoder"]
fn story_opening_playback() -> io::Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("KID_PSP_SAMPLE").unwrap());
    let storage = tempfile::tempdir()?;
    let mut p = Player::load(&root)?.ok_or_else(invalid)?;
    p.progress_path = Some(storage.path().join("progress.bin"));
    p.attach_slots()?;
    let running = AtomicBool::new(false);
    let mut started = None;
    let mut finished = false;
    let mut sample = None;
    let mut changes = 0;
    let mut audio_seconds = 0.0_f64;
    for tick in 0..90000 {
        p.mixer_tick();
        if p.feedback_active() {
            p.feedback_tick();
        }
        let action = if p.movie.is_some() {
            std::thread::sleep(std::time::Duration::from_millis(16));
            None
        } else if p.on_title() {
            (tick % 120 == 30).then_some(Command::Advance)
        } else if !p.options.is_empty() && !p.selection.focused && !p.choice_transition() {
            Some(Command::Move(1))
        } else {
            (tick % 12 == 0).then_some(Command::Advance)
        };
        let pixels = p.render(action, Some(&running))?;
        if p.movie.is_some() {
            if started.is_none() {
                assert_eq!((p.vm.member, p.vm.pc), (3, 4204));
                assert!(p.directory.movies[0].name.eq_ignore_ascii_case("op00.pmf"));
                started = Some(std::time::Instant::now());
                eprintln!("opening at tick={tick} scene=3:4204");
            }
            assert_eq!(pixels.len(), 480 * 272 * 4);
            let rgb = &pixels[4 * (136 * 480 + 240)..][..3];
            if sample.as_deref() != Some(rgb) {
                changes += 1;
                sample = Some(rgb.to_vec());
            }
            audio_seconds = audio_seconds.max(p.audio.position(3));
        } else if let Some(start) = started {
            if !finished {
                eprintln!(
                    "finished tick={tick} elapsed={:?} changes={changes} audio={audio_seconds}",
                    start.elapsed()
                );
                assert!(changes > 10 && audio_seconds > 110.0 && !p.audio.playing(3));
                finished = true;
            }
            if p.vm.member == 4 && !p.message.visible.is_empty() && p.waiting == 0 {
                eprintln!(
                    "resumed scene=4:{} visible={}",
                    p.vm.pc,
                    p.message.visible.len()
                );
                return Ok(());
            }
        }
    }
    panic!("opening did not resume story");
}

#[test]
#[ignore = "requires isolated PSP data and a new private profile"]
fn story_terminal() -> io::Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("KID_PSP_SAMPLE").unwrap());
    let bank = std::env::var("KID_TERM").unwrap();
    assert!(!bank.is_empty() && bank.bytes().all(|b| b.is_ascii_alphanumeric()));
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(bank);
    let reopen = std::env::var_os("KID_REOPEN").is_some();
    if !reopen {
        std::fs::create_dir(&dir)?;
        if let Ok(seed) = std::env::var("KID_SEED") {
            assert!(!seed.is_empty() && seed.bytes().all(|b| b.is_ascii_alphanumeric()));
            for file in ["game.bin", "progress.bin"] {
                std::fs::copy(dir.with_file_name(&seed).join(file), dir.join(file))?;
            }
        }
    }
    let alternate = std::env::var_os("KID_ALTERNATE").is_some();
    let temp = tempfile::tempdir()?;
    let copy = if let Ok(name) = std::env::var("KID_TIP_COPY") {
        assert!(reopen && !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric()));
        let dest = dir.with_file_name(name);
        std::fs::create_dir(&dest)?;
        dest
    } else {
        temp.path().to_path_buf()
    };
    if reopen {
        for name in ["progress.bin", "game.bin"] {
            std::fs::copy(dir.join(name), copy.join(name))?;
        }
    }
    let dir = if reopen {
        copy.as_path()
    } else {
        dir.as_path()
    };
    let mut p = Player::load(&root)?.ok_or_else(invalid)?;
    p.progress_path = Some(dir.join("progress.bin"));
    p.attach_slots()?;
    if reopen {
        let log = p.audit_log()?;
        eprintln!(
            "pid={} reopened {:?} terms={}",
            std::process::id(),
            log,
            p.progress.iter().filter(|&&(op, _)| op == 25).count()
        );
        assert!(log[0].0 > 0);
        if let Ok(n) = std::env::var("KID_VERIFY_READ") {
            let earned = p
                .progress
                .iter()
                .filter_map(|&(op, id)| (op == 25).then_some(id))
                .collect::<Vec<_>>();
            assert_eq!(earned.len(), n.parse::<usize>().unwrap());
            assert!(
                earned
                    .iter()
                    .all(|&id| p.progress.contains(&(crate::bip::save::TIP_READ, id)))
            );
            eprintln!("reopened read ids={earned:?}");
        } else {
            title::check_earned_log(&mut p)?;
        }
        return Ok(());
    }
    let windows = std::env::var_os("KID_EFFECT_WINDOW").is_some();
    let mut previous = Vec::new();
    let mut visited = [false; 3];
    let mut picks = std::collections::BTreeMap::new();
    let fast = std::env::var_os("KID_REPLAY_FAST").is_some();
    let explore = std::env::var_os("KID_UNREAD_ROWS").is_some();
    let scripted = std::env::var("KID_PSP_ROWS").ok();
    for item in scripted
        .as_deref()
        .unwrap_or("")
        .split(',')
        .filter(|s| !s.is_empty())
    {
        let mut fields = item.split(':');
        let member = fields.next().unwrap().parse::<usize>().unwrap();
        let pc = fields.next().unwrap().parse::<usize>().unwrap();
        let row = fields.next().unwrap().parse::<usize>().unwrap();
        assert!(fields.next().is_none());
        picks
            .entry((member, pc))
            .or_insert_with(std::collections::VecDeque::new)
            .push_back(row);
    }
    let flags = |p: &Player| {
        (0x8020..=0x802d)
            .filter(|&k| p.vm.registers.read(k) != 0)
            .collect::<Vec<_>>()
    };
    eprintln!("initial conditions={:x?}", flags(&p));
    let running = AtomicBool::new(false);
    let mut last = None;
    let mut story = false;
    let mut movie = false;
    let mut choices = 0;
    let mut choice = None;
    let mut terms = 0;
    let mut retries = std::env::var("KID_REVISIT")
        .ok()
        .map(|v| v.parse::<u32>().unwrap())
        .unwrap_or(0);
    let start = if std::env::var_os("KID_REVISIT_EARLY").is_some() {
        51
    } else {
        55
    };
    // Continue from an existing first slot without replacing it.
    let mut saved = std::env::var_os("KID_REUSE_SLOT").is_some();
    if saved {
        assert!(retries > 0);
        let bank = crate::bip::save::Bank::parse(std::fs::read(dir.join("game.bin"))?)?;
        assert!(bank.record(0)?.is_some());
    }
    let mut loads = 0;
    let mut delayed = None;
    for tick in 0..2000000 {
        if last != Some(p.vm.member) || tick % 30000 == 0 {
            eprintln!(
                "tick={tick} member={} pc={} terms={terms} choices={choices} title={} screen={} wait={} options={}",
                p.vm.member,
                p.vm.pc,
                p.on_title(),
                p.screen_open(),
                p.waiting,
                p.options.len()
            );
            eprintln!(
                "scores {:?}",
                [
                    0x6027, 0x6028, 0xa020, 0xa021, 0x6029, 0x602a, 0x602b, 0x602c, 0x6026, 0xa038
                ]
                .map(|k| p.vm.registers.read(k))
            );
            last = Some(p.vm.member);
        }
        if !p.on_title() {
            story = true;
        }
        if story && p.on_title() {
            assert!(!windows, "returned before all effect windows");
            assert_eq!(loads, retries);
            eprintln!(
                "returned tick={tick} terms={terms} choices={choices} log={:?}",
                p.audit_log()?
            );
            eprintln!("final conditions={:x?} unused={picks:?}", flags(&p));
            assert!(p.audit_log()?[0].0 > 0);
            return Ok(());
        }
        if movie != p.movie.is_some() {
            movie = p.movie.is_some();
            eprintln!(
                "movie={movie} scene={}:{} skip={}",
                p.vm.member, p.vm.pc, p.movie_skip
            );
        }
        if movie {
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        p.mixer_tick();
        if p.feedback_active() {
            p.feedback_tick();
        }
        if retries > 0
            && p.vm.member == (if start == 51 { 52 } else { 56 })
            && p.waiting == 0
            && !p.message.visible.is_empty()
            && delayed != Some(loads)
        {
            delayed = Some(loads);
            p.render(Some(Command::Hold(false)), Some(&running))?;
            for _ in 0..(loads % 10) * 173 {
                p.render(None, Some(&running))?;
            }
            eprintln!("pause visit={loads} pc={}", p.vm.pc);
        }
        if retries > loads
            && p.vm.member == if saved { 57 } else { start }
            && p.waiting == 0
            && !p.message.visible.is_empty()
            && p.options.is_empty()
            && p.quick_count() > 0
        {
            if saved {
                let missing = (18..=24)
                    .chain(43..=49)
                    .filter(|&id| !p.read.contains(&(56, id)))
                    .collect::<Vec<_>>();
                eprintln!("revisit missing={missing:?}");
                if missing.is_empty() && p.read.contains(&(51, 0x2004)) {
                    retries = loads;
                    continue;
                }
            }
            let mut step = |cmd| p.render(cmd, Some(&running)).map(|_| ());
            step(Some(Command::Hold(false)))?;
            step(Some(Command::Cancel))?;
            for _ in 0..40 {
                step(None)?;
            }
            if saved {
                step(Some(Command::Move(1)))?;
            }
            step(Some(Command::Advance))?;
            assert!(p.slots_open());
            for n in 0..220 {
                let input = match n {
                    80 => Some(Command::Advance),
                    90 if saved => Some(Command::Click(175, 155)),
                    130 | 148 if !saved => Some(Command::Cancel),
                    _ => None,
                };
                p.render(input, Some(&running))?;
                if !p.slots_open() {
                    break;
                }
            }
            assert!(!p.slots_open());
            if saved {
                loads += 1;
                assert_eq!(p.vm.member, start);
                for _ in 0..(loads % 12) * 97 {
                    p.render(None, Some(&running))?;
                }
            } else {
                let bank = crate::bip::save::Bank::parse(std::fs::read(dir.join("game.bin"))?)?;
                assert!(bank.record(0)?.is_some());
                if p.panel_open() {
                    p.render(Some(Command::Cancel), Some(&running))?;
                }
                saved = true;
            }
            eprintln!("slot 0 loads={loads} member={} pc={}", p.vm.member, p.vm.pc);
            continue;
        }
        let at = (p.vm.member, p.vm.pc);
        let request = picks
            .get(&at)
            .and_then(|rows| rows.front())
            .copied()
            .or_else(|| {
                if !explore || p.options.len() < 2 || p.selection.system {
                    return None;
                }
                p.results.iter().position(|row| {
                    row.marker < 0x2000 && !p.read.contains(&(p.vm.member, row.marker | 0x2000))
                })
            });
        let action = if movie {
            ((fast || p.vm.member == 3) && p.movie_skip).then_some(Command::Start)
        } else if p.on_title() {
            (tick % 120 == 30).then_some(Command::Advance)
        } else if fast
            && p.options.is_empty()
            && tick % 30 == 1
            && !(saved && p.vm.member == 51 && loads > 0 && p.vm.pc < 700 * loads as usize)
        {
            Some(Command::Hold(true))
        } else if !p.options.is_empty()
            && !p.choice_transition()
            && (!p.selection.focused
                || (choice != Some(at)
                    && request.is_some_and(|row| {
                        assert!(row < p.options.len());
                        p.choice != row
                    }))
                || (alternate
                    && p.choice == 0
                    && matches!((p.vm.member, p.vm.pc), (2, 7056) | (41, 7080))))
        {
            Some(Command::Move(1))
        } else {
            (tick
                % (if alternate || scripted.is_some() {
                    3
                } else {
                    6
                })
                == 0)
                .then_some(Command::Advance)
        };
        if p.options.is_empty() {
            choice = None;
        }
        if !p.options.is_empty()
            && p.selection.focused
            && !p.choice_transition()
            && matches!(action, Some(Command::Advance))
            && choice != Some((p.vm.member, p.vm.pc))
        {
            choice = Some((p.vm.member, p.vm.pc));
            if let Some(rows) = picks.get_mut(&at) {
                assert_eq!(Some(p.choice), rows.pop_front());
                if rows.is_empty() {
                    picks.remove(&at);
                }
            }
            choices += 1;
            eprintln!(
                "choice={choices} scene={}:{} n={} row={} system={}",
                p.vm.member,
                p.vm.pc,
                p.options.len(),
                p.choice,
                p.selection.system
            );
        }
        let pressed = action.is_some();
        let frame = p.render(action, Some(&running)).inspect_err(|e| {
            eprintln!(
                "render error {e} at {at:?} after {}:{} tick={tick}",
                p.vm.member, p.vm.pc
            );
        })?;
        if windows {
            let now = (p.vm.member, p.vm.pc);
            let index = match now {
                (0, 104..=308) => Some(0),
                (0, 1240..=1540) | (1, 0..=200) if choices == 0 => Some(1),
                (3, 1136..=1240) => Some(2),
                _ => None,
            };
            if let Some(i) = index {
                let changed = frame
                    .chunks_exact(4)
                    .zip(previous.chunks_exact(4))
                    .filter(|(x, y)| x != y)
                    .count();
                let audio = [0, 1, 2, 3].map(|c| u8::from(p.audio.playing(c)));
                eprintln!(
                    "window={i} f={} tick={tick} input={pressed} from={at:?} at={now:?} bytes={} delta={changed} audio={audio:?}",
                    p.display_frame,
                    p.message.visible.len()
                );
                if matches!(now, (0, 308 | 1540) | (3, 1240))
                    && p.waiting == 0
                    && !p.message.visible.is_empty()
                {
                    visited[i] = true;
                }
            }
            previous = frame;
            if visited.iter().all(|x| *x) {
                return Ok(());
            }
            assert!(
                p.vm.member <= 3 || p.on_title() || !story,
                "missed anchor {visited:?}"
            );
        }
        let now = p.progress.iter().filter(|&&(op, _)| op == 25).count();
        if now != terms {
            terms = now;
            eprintln!(
                "terms={terms} scene={}:{} tick={tick}",
                p.vm.member, p.vm.pc
            );
        }
    }
    panic!("no terminal reached");
}

#[test]
#[ignore = "requires isolated PSP data"]
fn pause_clock_control() -> io::Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("KID_PSP_SAMPLE").unwrap());
    let mut player = Player::load(&root)?.expect("PSP data recognized");
    let running = AtomicBool::new(false);
    player.render(None, Some(&running))?;
    let mut game = super::Game::Handheld(Box::new(player));
    let snapshot = |game: &super::Game| match game {
        super::Game::Handheld(p) => (p.play_time.session_ticks(), p.vm.member, p.vm.pc),
        _ => unreachable!(),
    };
    game.pause(true);
    let at = snapshot(&game);
    game.pause(true);
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert_eq!(snapshot(&game), at);
    game.pause(false);
    game.pause(false);
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(snapshot(&game).0 > at.0);
    Ok(())
}

#[test]
#[ignore = "requires isolated Japanese PSP game data"]
fn original_pair() -> io::Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("KID_PSP_SAMPLE").unwrap());
    let out = std::path::PathBuf::from(std::env::var_os("KID_PAIR_OUT").unwrap());
    std::fs::create_dir(&out)?;
    let storage = tempfile::tempdir()?;
    let mut p = Player::load(&root)?.ok_or_else(invalid)?;
    let after_fourth = std::env::var_os("KID_AFTER_FOURTH").is_some();
    let profile = if after_fourth {
        out.as_path()
    } else {
        storage.path()
    };
    p.progress_path = Some(profile.join("progress.bin"));
    p.attach_slots()?;
    let running = AtomicBool::new(false);
    let mut prev = (0, 0, 0);
    let start = std::time::Instant::now();
    let long = std::env::var_os("KID_PAIR_ROUTE").is_some();
    let goal = if after_fourth || std::env::var_os("KID_PAIR_FIFTH").is_some() {
        5
    } else {
        4
    };
    let mut selections = 0;
    let mut paired = [false; 2];
    let mut chosen = None;
    let mut hold = None;
    let measure = std::env::var_os("KID_PAIR_HOLD").is_some();
    let effects = std::env::var_os("KID_EFFECT_PAIR").is_some();
    for tick in 0..if long {
        90000
    } else if effects {
        12900
    } else {
        1660
    } {
        if tick < 1660 {
            std::thread::sleep(
                std::time::Duration::from_secs_f64(tick as f64 / 60.0)
                    .saturating_sub(start.elapsed()),
            );
        }
        p.mixer_tick();
        if p.feedback_active() {
            p.feedback_tick();
        }
        let press =
            matches!(tick, 60 | 145 | 605 | 1325 | 1625) || (tick >= 1660 && tick % 15 == 0);
        if hold.is_none()
            && measure
            && !p.options.is_empty()
            && !p.choice_transition()
            && selections == 0
        {
            hold = Some((tick, std::time::Instant::now()));
        }
        let mut waiting = false;
        if let Some((begin, time)) = hold {
            let delta = tick - begin;
            waiting = delta < 180;
            if delta <= 180 {
                std::thread::sleep(
                    std::time::Duration::from_secs_f64(delta as f64 / 60.)
                        .saturating_sub(time.elapsed()),
                );
                #[cfg(debug_assertions)]
                if delta % 30 == 0 {
                    if std::env::var_os("KID_CHOICE_CUE").is_some() {
                        eprintln!(
                            "choice_cue delta={delta} speech={} feedback={}",
                            p.audio.playing(2),
                            p.audio.playing(usize::MAX - 1) || p.audio.playing(usize::MAX - 2)
                        );
                        assert!(!p.audio.playing(2));
                        if delta == 0 {
                            assert!(
                                p.audio.playing(usize::MAX - 1) || p.audio.playing(usize::MAX - 2)
                            );
                        }
                        if delta == 180 {
                            assert!(
                                !p.audio.playing(usize::MAX - 1)
                                    && !p.audio.playing(usize::MAX - 2)
                            );
                            return Ok(());
                        }
                    }
                    eprintln!("window_peak {tick} {delta} {:?}", p.audio.take_mix_peak());
                }
            }
        }
        let action = if p.movie.is_some() {
            // The movie decoder advances on wall time even in this input driver.
            std::thread::sleep(std::time::Duration::from_secs_f64(1. / 60.));
            None
        } else if waiting {
            None
        } else if !p.options.is_empty() && !p.choice_transition() && !p.selection.focused {
            Some(Command::Move(1))
        } else {
            press.then_some(Command::Advance)
        };
        if !p.options.is_empty() && !p.choice_transition() && chosen != Some((p.vm.member, p.vm.pc))
        {
            chosen = Some((p.vm.member, p.vm.pc));
            selections += 1;
            eprintln!("choice {selections} {chosen:?} {}", p.options.len());
            if selections == 1 {
                assert_eq!((p.vm.member, p.vm.pc, p.options.len()), (0, 3372, 2));
                assert!(!p.message.hidden && !p.message.visible.is_empty());
            }
            if selections == goal {
                assert!(!after_fourth, "missed post-choice save");
                assert_eq!(paired, [true, true]);
                return Ok(());
            }
        }
        let frame = p.render(action, Some(&running))?;
        let state = (p.vm.member, p.vm.pc, p.message.visible.len());
        if after_fourth && selections == 4 && (state.0, state.1) == (3, 4124) {
            // Let the entire line appear without forwarding another confirm.
            let idle = |p: &mut Player, n| -> io::Result<()> {
                for _ in 0..n {
                    p.mixer_tick();
                    if p.feedback_active() {
                        p.feedback_tick();
                    }
                    p.render(None, Some(&running))?;
                }
                Ok(())
            };
            idle(&mut p, 540)?;
            let frame = p.render(None, Some(&running))?;
            assert_eq!((p.vm.member, p.vm.pc), (3, 4124));
            assert!(!p.message.visible.is_empty());
            std::fs::write(out.join("before.rgba"), frame)?;
            for key in [Command::Cancel, Command::Advance, Command::Advance] {
                p.render(Some(key), Some(&running))?;
                idle(&mut p, 65)?;
            }
            assert!(p.slots_open() && profile.join("game.bin").is_file());
            return Ok(());
        }
        if state == (0, 104, 42) && !paired[0] {
            assert_eq!(&frame[(240 * 480 + 245) * 4..][..3], &[153; 3]);
            assert_eq!(&frame[(265 * 480 + 245) * 4..][..3], &[255; 3]);
            paired[0] = true;
        }
        if tick == 1320
            || !p.options.is_empty() && !p.choice_transition() && !p.selection.focused && !waiting
            || hold.is_some_and(|(at, _)| at == tick)
        {
            for (slot, l) in &p.layers {
                eprintln!(
                    "pair_layer {tick} {slot} {:04x} {} {} {:?} {:?}",
                    l.asset,
                    l.image.w,
                    l.image.h,
                    l.position(),
                    l.transform.rect()
                );
            }
        }
        paired[1] |= state == (0, 308, 33);
        if state != prev || tick % 10 == 0 {
            eprintln!(
                "pair {tick} {} {} {} {} {}",
                state.0,
                state.1,
                state.2,
                p.options.len(),
                press
            );
            let audio = [0, 1, 2, 3, 4, 5, 6, 7].map(|ch| u8::from(p.audio.playing(ch)));
            eprintln!("pair_audio {tick} {audio:?}");
            prev = state;
        }
        if tick >= 1660 && !p.message.visible.is_empty() && tick % 3 == 0 {
            std::fs::write(
                out.join(format!("m{}-{}.raw", state.0, state.1)),
                &frame[202 * 480 * 4..],
            )?;
        }
        if effects && tick % 3 == 0 && matches!(state, (1, 1396..=1516, _) | (0, 1340..=1564, _))
            || tick % 10 == 0 && tick < 1660
            || !p.options.is_empty() && !p.choice_transition()
            || tick % 3 == 0
                && matches!(
                    state,
                    (0, 3200..=3372, _)
                        | (3, 1136..=1500, _)
                        | (0, 1228..=1348, _)
                        | (1, 0..=84, _)
                )
        {
            std::fs::write(out.join(format!("{tick}.rgba")), frame)?;
        }
    }
    assert!(
        std::env::var_os("KID_CHOICE_CUE").is_none(),
        "did not measure choice"
    );
    assert!(!long, "did not reach choice {goal}");
    assert_eq!(paired, [true, true]);
    Ok(())
}

#[test]
#[ignore = "requires isolated Japanese PSP game data"]
fn psp_tile_continuity() -> io::Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("KID_PSP_SAMPLE").unwrap()).join("USRDIR");
    for name in ["bg.afs", "ev.afs", "chr.afs"] {
        let mut bank = Bundle::open(&root.join(name))?;
        let mut counts = [0; 3];
        let mut errors = 0;
        for id in 0..bank.graphics.len() {
            let Ok((image, planes)) = bank.decode(id) else {
                errors += 1;
                continue;
            };
            for surface in
                std::iter::once(&image).chain(planes.iter().flatten().map(|x| x.as_ref()))
            {
                let w = surface.w * 4;
                if surface.h <= 8 {
                    continue;
                }
                let mut delta = [0u64; 2];
                for (i, pixel) in surface.rgba[..w * (surface.h - 8)]
                    .iter()
                    .enumerate()
                    .step_by(7)
                {
                    for (j, stride) in [w, 8 * w].into_iter().enumerate() {
                        delta[j] += u64::from(pixel.abs_diff(surface.rgba[i + stride]));
                    }
                }
                counts[match delta[0].cmp(&delta[1]) {
                    std::cmp::Ordering::Less => 0,
                    std::cmp::Ordering::Equal => 1,
                    _ => 2,
                }] += 1;
            }
        }
        eprintln!(
            "continuity {name} {} assets {errors} failures, adjacent vs eight rows (less/equal/greater) {counts:?}",
            bank.graphics.len()
        );
        assert_eq!(errors, 0);
    }
    Ok(())
}

#[test]
#[ignore = "local, isolated PSP source-level audio measurement"]
fn voice_reference_levels() -> io::Result<()> {
    use std::io::Write;
    let root = std::path::PathBuf::from(std::env::var_os("KID_PSP_SAMPLE").unwrap());
    let out = std::path::PathBuf::from(std::env::var_os("KID_LEVEL_OUT").unwrap());
    std::fs::create_dir(&out)?;
    let mut voices = Archive::open(root.join("USRDIR/voice.afs"))?;
    let ui = screens::bundle(&root.join("USRDIR"), b"SSE.BIP")?.ok_or_else(invalid)?;
    for voice in [3913, 3914, 3915].into_iter().chain(0..13) {
        let packet = if voice < 13 {
            crate::texture::member(&ui, voice)?.to_vec()
        } else {
            voices.read(voice)?
        };
        let pcm = super::cri::decode(&packet, &AtomicBool::new(false))?;
        let block_size = pcm.sample_rate as usize / 100;
        assert!(block_size > 0);
        let mut f =
            std::io::BufWriter::new(std::fs::File::create(out.join(format!("{voice}.tsv")))?);
        for block in pcm.frames.chunks_exact(block_size) {
            let mut peak = 0f64;
            let mut sum = 0f64;
            for sample in block {
                let x = f64::from(sample.left + sample.right) / 2.;
                peak = peak.max(x.abs());
                sum += x * x;
            }
            writeln!(f, "{} {}", (sum / block_size as f64).sqrt(), peak)?;
        }
        println!("source {voice} samples={}", pcm.frames.len());
    }
    Ok(())
}

#[test]
#[ignore = "requires a staged PSP sample and independent capture directory"]
fn handheld_inputs() -> io::Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("KID_PSP_SAMPLE").unwrap());
    let out = std::path::PathBuf::from(std::env::var_os("KID_PSP_CAPTURE").unwrap());
    std::fs::create_dir(&out)?;
    if let Some(profile) = std::env::var_os("KID_PSP_FROM") {
        for file in ["game.bin", "progress.bin"] {
            std::fs::copy(Path::new(&profile).join(file), out.join(file))?;
        }
    }
    let mut p = Player::load(&root)?.ok_or_else(invalid)?;
    p.progress_path = Some(out.join("progress.bin"));
    p.attach_slots()?;
    let running = AtomicBool::new(false);
    let keys: std::collections::BTreeMap<usize, u8> = std::env::var("KID_PSP_INPUT")
        .unwrap()
        .split_whitespace()
        .map(|s| {
            let (t, k) = s.split_once(':').unwrap();
            (t.parse().unwrap(), k.parse().unwrap())
        })
        .collect();
    let ticks: usize = std::env::var("KID_PSP_TICKS").unwrap().parse().unwrap();
    let start = std::time::Instant::now();
    let mut prev = None;
    for tick in 0..ticks {
        std::thread::sleep(
            std::time::Duration::from_secs_f64(tick as f64 / 60.).saturating_sub(start.elapsed()),
        );
        p.mixer_tick();
        if p.feedback_active() {
            p.feedback_tick();
        }
        let key = keys.get(&tick).map(|k| match k {
            0 => Command::Cancel,
            3 => Command::Start,
            4 => Command::Move(-1),
            5 => Command::Move(1),
            6 => Command::Horizontal(-1),
            7 => Command::Horizontal(1),
            8 => Command::Advance,
            _ => panic!("unknown input"),
        });
        let frame = p.render(key, Some(&running))?;
        let state = (
            p.vm.member,
            p.vm.pc,
            p.on_title(),
            p.screen_open(),
            p.slots_open(),
            p.movie.is_some(),
            p.options.len(),
        );
        if prev != Some(state) || tick % 60 == 0 {
            let text = &p.message.visible;
            println!(
                "tick {tick} {state:?} bytes={} ascii={} replacement={}",
                text.len(),
                text.is_ascii(),
                text.contains(char::REPLACEMENT_CHARACTER)
            );
            prev = Some(state);
        }
        if tick % 30 == 0 {
            std::fs::write(out.join(format!("{tick}.rgba")), frame)?;
        }
    }
    Ok(())
}
