//! SC3 album layout. Read the companion's initialized data only. No guest
//! address is used as a host pointer, and no executable is loaded as code.
use super::companion::value;
use super::{Archive, Game, lookup, progress::GALLERY};
use crate::invalid;
use std::{io, path::Path};

const CELLS: usize = 20;
const PAGES: usize = 5;
#[derive(Clone, Copy, Default)]
struct Cell {
    first: usize,
    count: usize,
}
struct Catalog {
    pages: [[Cell; CELLS]; PAGES],
    // Each page has its own locked tile, not a full-size image.
    locked: [usize; PAGES],
    image_base: [usize; PAGES],
    entries: Vec<usize>,
    pan: Vec<i32>,
}
impl Catalog {
    fn find(root: &Path, bg: &Archive) -> Option<Self> {
        super::companion::find(root, |d, va| {
            // A 5 x 20 grid of (first,count) pairs is followed by six
            // cumulative tile offsets, six file offsets and a navigation map.
            for at in (PAGES * CELLS * 8..d.len().saturating_sub(48 + 4 * PAGES * CELLS)).step_by(4)
            {
                if value(d, at)? == 0
                    && (1..=81).contains(&value(d, at + 4)?)
                    && let Some(data) = Self::parse(d, at, va, bg)
                {
                    return Some(data);
                }
            }
            None
        })
    }
    fn parse(d: &[u8], at: usize, va: usize, bg: &Archive) -> Option<Self> {
        let mut pages = [[Cell::default(); CELLS]; PAGES];
        let mut locked = [0; PAGES];
        let mut image_base = [0; PAGES];
        let mut total = 0;
        for page in 0..PAGES {
            locked[page] = value(d, at + 4 * page)?;
            image_base[page] = value(d, at + 24 + 4 * page)?;
            let mut offset = 0;
            for (index, cell) in pages[page].iter_mut().enumerate() {
                let slot = page * CELLS + index;
                let pos = at - 8 * PAGES * CELLS + slot * 8;
                let first = value(d, pos)?;
                let count = value(d, pos + 4)?;
                if count > 4
                    || (count > 0 && first != offset)
                    || (value(d, at + 48 + slot * 4)? == 255) != (count == 0)
                {
                    return None;
                }
                *cell = Cell { first, count };
                offset += count;
            }
            if offset == 0
                || locked[page] >= 255
                || locked[page] + offset + 1 != value(d, at + 4 * page + 4)?
            {
                return None;
            }
            total += offset;
        }
        if total != value(d, at + 44)? || total + PAGES >= 255 {
            return None;
        }
        let count = total + PAGES;
        let pan_start = (at - 8 * PAGES * CELLS).checked_sub(count * 4)?;
        let pointers = pan_start.checked_sub((count - 1) * 4)?;
        if value(d, pointers)? != 0 {
            return None;
        }
        let mut pan = Vec::new();
        for i in 0..count {
            let axis = value(d, pan_start + i * 4)?;
            if axis > 2 {
                return None;
            }
            pan.push(axis as i32);
        }
        let mut entries = vec![0];
        for i in 1..count - 1 {
            let offset = value(d, pointers + i * 4)?.checked_sub(va)?;
            let name = d.get(offset..)?.split(|&b| b == 0).next()?;
            if name.is_empty() || name.len() > 24 {
                return None;
            }
            entries.push(lookup(bg, name).ok()?);
        }
        for page in 0..PAGES {
            if image_base[page]
                .checked_add(locked.get(page + 1).copied().unwrap_or(count) - locked[page] - 1)?
                > total
            {
                return None;
            }
        }
        Some(Self {
            pages,
            locked,
            image_base,
            entries,
            pan,
        })
    }
}

#[derive(Default)]
pub(super) struct Album {
    #[cfg(test)]
    viewed: Vec<(usize, usize, usize, usize)>,
    last_mode: Option<i32>,
    catalog: Option<Catalog>,
    tasks: Vec<(i32, u64)>,
    tiles: [[Option<usize>; 4]; CELLS],
}

impl Album {
    pub(super) fn image_count(&self) -> usize {
        self.catalog
            .as_ref()
            .map_or(0, |c| c.entries.len().saturating_sub(1))
    }
    pub(super) fn new(source: &Path, bg: &Archive) -> Self {
        Self {
            catalog: Catalog::find(source, bg),
            ..Default::default()
        }
    }
}
impl Game {
    // N 37A0 / D A0D0 use the first case-insensitive name match.
    // Entry zero is a sentinel, while the progress bank is zero-based.
    pub(super) fn observe_gallery(&mut self, name: &[u8]) -> io::Result<()> {
        let Some(catalog) = &self.album.catalog else {
            return Ok(());
        };
        let Ok(entry) = lookup(&self.bg, name) else {
            return Ok(());
        };
        let Some(index) = catalog.entries.iter().skip(1).position(|&id| id == entry) else {
            return Ok(());
        };
        let key = GALLERY + index as i32;
        if self.state.get(key)? == 0 {
            #[cfg(test)]
            if std::env::var_os("KID_SC3_EVENTS").is_some() {
                eprintln!(
                    "album gain={index} member={} pc={:x}",
                    self.state.script(),
                    self.state.pc
                );
            }
            self.state.set(key, 1)?;
            self.commit_progress(false)?;
        }
        Ok(())
    }
    fn arrange_album(&mut self, page: usize) -> io::Result<()> {
        let catalog = self.album.catalog.as_ref().ok_or_else(invalid)?;
        let mut tasks = self.album.tasks.iter();
        self.album.tiles = Default::default();
        for (index, cell) in catalog.pages[page].iter().enumerate() {
            let tiles = &mut self.album.tiles[index];
            let mut count = 0;
            for n in 0..cell.count {
                let offset = cell.first + n;
                if self
                    .state
                    .get(GALLERY + (catalog.image_base[page] + offset) as i32)?
                    != 0
                {
                    tiles[count] = Some(catalog.locked[page] + offset + 1);
                    count += 1;
                }
            }
            tiles[count..cell.count].fill(Some(catalog.locked[page]));
            let x = 150 * (index % 5) as i32;
            let y = 140 * (index / 5) as i32;
            for (layer, tile) in tiles.iter().flatten().enumerate() {
                let Some(&(task, serial)) = tasks.next() else {
                    break;
                };
                if self.state.task_serial(task) != Some(serial) {
                    continue;
                }
                let n = layer as i32;
                let [above, center, below] =
                    [[-20, 0, 20], [-28, -8, 12], [-24, -16, 4], [-16, -16, -4]][layer];
                let base = y + 90;
                self.state.set_task_fields(
                    task,
                    &[
                        (32, (40 + x + n * 8) << 16),
                        (33, (y - n * 8 - 550) << 16),
                        (35, (25 << 16) + *tile as i32),
                        (0, 0x20000000),
                        (34, 500 - 2 * n),
                        (94, n << 16),
                        (92, (50 + y + n * 8) << 16),
                        (88, (base + above) << 16),
                        (90, (base + center) << 16),
                        (89, (base + below) << 16),
                    ],
                )?;
            }
        }
        if std::env::var_os("KID_SC3_EVENTS").is_some() {
            eprintln!("SC3 album page={}", page + 1);
        }
        self.state.set(111, 255)
    }
    fn album_pointer(&mut self, page: usize) -> io::Result<()> {
        let catalog = self.album.catalog.as_ref().ok_or_else(invalid)?;
        let cells = &catalog.pages[page];
        let mut selected = self.state.get(111)?;
        let (x, y) = self.state.pointer;
        if y != 2000 {
            selected = cells
                .iter()
                .enumerate()
                .position(|(i, cell)| {
                    let dx = x.saturating_sub(40 + 150 * (i % 5) as i32);
                    let dy = y.saturating_sub(50 + 140 * (i / 5) as i32);
                    (0..cell.count).any(|n| {
                        let s = n as i32 * 8;
                        (s..s + if n == 3 { 124 } else { 120 }).contains(&dx)
                            && (s..s + 90).contains(&dy)
                    })
                })
                .map_or(255, |i| i as i32);
        } else {
            for (bit, initial, step) in [(4, 0, -5), (8, 15, 5), (1, 0, -1), (2, 5, 1)] {
                if self.state.input_masks[1] & bit == 0 {
                    continue;
                }
                let mut i = if (0..20).contains(&selected) {
                    selected
                } else {
                    initial
                };
                for _ in 0..if bit < 4 { 5 } else { 4 } {
                    i = if bit < 4 {
                        i / 5 * 5 + (i % 5 + step).rem_euclid(5)
                    } else {
                        (i + step).rem_euclid(20)
                    };
                    if cells[i as usize].count != 0 {
                        selected = i;
                        break;
                    }
                }
            }
        }
        self.state.set(111, selected)?;
        let task = self.state.get(112)?;
        let Some(cell) = cells.get(selected as usize).filter(|c| c.count != 0) else {
            return self.state.set_task_fields(task, &[(0, 0)]);
        };
        let x = 40 + 150 * (selected % 5) - if cell.count == 1 { 43 } else { 42 };
        let y = 50 + 140 * (selected / 5) - if cell.count <= 2 { 43 } else { 42 };
        let locked = self.album.tiles[selected as usize][0] == Some(catalog.locked[page]);
        self.state.set_task_fields(
            task,
            &[
                (0, 0x20008000),
                (32, x << 16),
                (33, y << 16),
                (
                    35,
                    (26 << 16) + cell.count as i32 - 1 + 4 * i32::from(locked),
                ),
            ],
        )
    }
}

impl Game {
    fn album_task(&self, which: i32) -> io::Result<i32> {
        let layer = self.state.get(which)?;
        if !(0..4).contains(&layer) {
            return Err(invalid());
        }
        self.state.get(115 + layer)
    }
    fn album_fade(&mut self, stage: i32) -> io::Result<()> {
        let task = self.album_task(7)?;
        let level = self.state.task_value(task, 36).unwrap_or(0);
        match stage {
            0 => self.state.set_task_fields(
                task,
                &[(32, 0), (33, 0), (0, 0x20010000), (34, 600), (36, 16)],
            )?,
            1 | 2 => {
                let next = level.wrapping_add(32);
                self.state.set_task_fields(task, &[(36, next)])?;
                if next as u32 > 255 {
                    self.state
                        .set_task_fields(task, &[(0, 0x20000000), (34, 550)])?;
                    if stage == 2 {
                        let old = self.album_task(8)?;
                        self.state.set_task_fields(old, &[(0, 0)])?;
                    }
                }
            }
            3 => self
                .state
                .set_task_fields(task, &[(0, 0x20010000), (34, 600), (36, 240)])?,
            4 if (level as u32) < 32 => self.state.set_task_fields(task, &[(0, 0)])?,
            4 => self
                .state
                .set_task_fields(task, &[(36, level.wrapping_sub(32))])?,
            _ => {}
        }
        Ok(())
    }
    fn album_pan(&mut self, auto: bool) -> io::Result<()> {
        let task = self.album_task(7)?;
        let (axis, limit, back, forward) = match self.state.get(119)? {
            1 => (33, -600 << 16, 4, 8),
            2 => (32, -480 << 16, 1, 2),
            _ => return if auto { self.state.local(7, 1) } else { Ok(()) },
        };
        let mut position = self.state.task_value(task, axis).unwrap_or(0);
        let step = 20 << 16;
        if auto {
            // Both PCs use JGE for the horizontal lower bound, which stops
            // at the initial origin. Use the manual scroll bounds on both axes.
            let stop = position <= limit || self.state.input_masks[1] & 0x120 != 0;
            if stop {
                if position > limit {
                    position = limit
                }
                self.state.set_flag(17, true);
            } else {
                position -= step
            }
            self.state.local(7, i32::from(!stop))?;
        } else {
            let held = self.state.input_masks[0];
            for (bit, fast, delta) in [(back, 0x10000000, -step), (forward, 0x20000000, step)] {
                if held & (bit | fast) != 0 {
                    self.state.set_flag(17, true);
                    for _ in 0..if held & fast != 0 { 2 } else { 1 } {
                        if (delta < 0 && position > limit) || (delta > 0 && position < 0) {
                            position += delta
                        }
                    }
                }
            }
        }
        self.state.set_task_fields(task, &[(axis, position)])
    }
    pub(super) fn album_command(&mut self, mode: i32) -> io::Result<()> {
        if self.album.last_mode.replace(mode) != Some(mode)
            && std::env::var_os("KID_ALBUM_TRACE").is_some()
        {
            eprintln!("mode={mode} masks={:?}", self.state.input_masks);
        }
        match mode {
            1 => {
                let i = self.state.get(109)? as usize;
                if i >= CELLS * 4 || i > self.album.tasks.len() {
                    return Err(invalid());
                }
                self.album.tasks.truncate(i);
                let id = self.state.task_id();
                self.album
                    .tasks
                    .push((id, self.state.task_serial(id).ok_or_else(invalid)?));
                self.state.set(109, i as i32 + 1)
            }
            6..=9 => self.album_fade(mode - 5),
            11 => {
                let axis = if self.state.flag(17) {
                    0
                } else {
                    self.state.get(119)?
                };
                self.state.local(7, axis)
            }
            12 | 13 => self.album_pan(mode == 13),
            2..=5 | 10 => {
                let page = self.state.get(108)?.wrapping_sub(1) as usize;
                if page >= PAGES {
                    return Err(invalid());
                }

                let Some(catalog) = self.album.catalog.as_ref() else {
                    self.missing
                        .record("SC3 album directory", 0x102a, Some(mode));
                    if mode == 2 {
                        self.state.set(111, 255)?
                    }
                    if matches!(mode, 4 | 10) {
                        self.state.local(7, i32::from(mode == 10))?
                    }
                    return Ok(());
                };
                if mode == 2 {
                    self.arrange_album(page)?;
                    return self.surfaces.set_layout(
                        self.state.get(13)?,
                        2,
                        &[0u32, 0, 800, 600].map(u32::to_le_bytes).concat(),
                    );
                }
                if mode == 3 {
                    return self.album_pointer(page);
                }
                let cell = self.state.get(111)? as usize;
                if mode == 10 {
                    self.state.set(113, self.state.get(113)?.wrapping_add(1))?
                }
                let layer = if mode == 4 {
                    0
                } else {
                    self.state.get(113)? as usize
                };
                let tile = self
                    .album
                    .tiles
                    .get(cell)
                    .and_then(|v| v.get(layer))
                    .copied()
                    .flatten()
                    .filter(|&id| id != catalog.locked[page]);
                match mode {
                    4 => self.state.local(7, i32::from(tile.is_some())),
                    10 => self.state.local(7, i32::from(tile.is_none())),
                    _ => {
                        let tile = tile.ok_or_else(invalid)?;
                        let index = tile.checked_sub(catalog.locked[page]).ok_or_else(invalid)?
                            + catalog.image_base[page];
                        let entry = *catalog.entries.get(index).ok_or_else(invalid)?;
                        let axis = *catalog
                            .pan
                            .get(tile.checked_sub(page).ok_or_else(invalid)?)
                            .ok_or_else(invalid)?;
                        let decoded = super::Image::decode_surface(&self.bg.read(entry)?)?;
                        self.surfaces
                            .install_decoded(28 + (layer & 1) as i32, decoded, 0, &[])?;
                        if std::env::var_os("KID_SC3_EVENTS").is_some() {
                            eprintln!(
                                "SC3 album opened page={} cell={cell} layer={layer} entry={entry}",
                                page + 1
                            );
                        }
                        #[cfg(test)]
                        self.album.viewed.push((page, cell, layer, entry));
                        self.state.set(8, self.state.get(7)?)?;
                        self.state.set(7, layer as i32)?;
                        self.state.set(119, axis)?;
                        self.album_fade(0)?;
                        self.state.set_flag(17, false);
                        Ok(())
                    }
                }
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
impl Album {
    pub(super) fn audit_unlocks(&self, state: &crate::vm::State) {
        let catalog = self.catalog.as_ref().expect("album catalog");
        let mut seen = std::collections::BTreeSet::new();
        for (page, cells) in catalog.pages.iter().enumerate() {
            let mut total = 0;
            let mut open = 0;
            let mut images = 0;
            let mut available = 0;
            for cell in cells.iter().filter(|c| c.count != 0) {
                total += 1;
                let mut unlocked = false;
                for offset in cell.first..cell.first + cell.count {
                    let id = catalog.image_base[page] + offset;
                    assert!(id < self.image_count());
                    seen.insert(id);
                    images += 1;
                    if state.get(GALLERY + id as i32).unwrap() != 0 {
                        available += 1;
                        unlocked = true;
                    }
                }
                open += usize::from(unlocked);
            }
            eprintln!("album page={page} cells={open}/{total} images={available}/{images}");
        }
        let missing = seen
            .iter()
            .filter(|&&id| state.get(GALLERY + id as i32).unwrap() == 0)
            .copied()
            .collect::<Vec<_>>();
        eprintln!(
            "album unique={} catalog={} missing={missing:?}",
            seen.len(),
            self.image_count()
        );
    }
}

#[test]
#[ignore = "requires isolated title and earned test bank"]
fn earned_album_menu() {
    use super::{Command, boot_title};
    let name = std::env::var("KID_PROFILE").unwrap();
    assert!(!name.is_empty() && name.bytes().all(|x| x.is_ascii_alphanumeric() || x == b'-'));
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/route-profiles")
        .join(name);
    assert!(root.is_dir());
    let running = std::sync::atomic::AtomicBool::new(false);
    let (mut game, _saves) = boot_title(Some(&root));
    let step = |g: &mut Game, command, idle| {
        g.render(Some(command), Some(&running)).unwrap();
        for _ in 0..idle {
            g.render(None, Some(&running)).unwrap();
        }
    };
    game.move_pointer(150, 480);
    step(&mut game, Command::Click(150, 480), 80);
    assert!(!game.menu_input);
    game.move_pointer(2000, 2000);
    let mut blocked = 0;
    for page in 0..PAGES {
        assert_eq!(game.state.get(108).unwrap(), page as i32 + 1);
        step(&mut game, Command::Advance, 100);
        let catalog = game.album.catalog.as_ref().unwrap();
        let cells = &catalog.pages[page];
        let count: usize = cells.iter().map(|c| c.count).sum();
        assert_eq!(game.album.tasks.len(), count);
        let locked = catalog.locked[page];
        let mut disabled = Vec::new();
        let mut enabled = Vec::new();
        for (i, cell) in cells.iter().enumerate().filter(|(_, c)| c.count > 0) {
            let available = (0..cell.count)
                .filter(|n| {
                    game.state
                        .get(GALLERY + (catalog.image_base[page] + cell.first + n) as i32)
                        .unwrap()
                        != 0
                })
                .count();
            let tiles = &game.album.tiles[i][..cell.count];
            assert!(tiles.iter().all(Option::is_some));
            assert_eq!(
                tiles.iter().filter(|&&v| v != Some(locked)).count(),
                available
            );
            if available == 0 {
                disabled.push(i);
            } else {
                enabled.push((i, available));
            }
        }
        eprintln!("page={} variants={count} disabled={disabled:?}", page + 1);
        for i in disabled {
            let x = 90 + (i % 5) as i32 * 150;
            let y = 90 + (i / 5) as i32 * 140;
            game.move_pointer(x, y);
            step(&mut game, Command::Click(x, y), 30);
            assert_eq!(game.state.get(111).unwrap(), i as i32);
            assert!(!game.menu_input);
            blocked += 1;
        }
        game.move_pointer(2000, 2000);
        if std::env::var_os("KID_FULL_ALBUM").is_some() {
            for (i, available) in enabled {
                let x = 90 + (i % 5) as i32 * 150;
                let y = 90 + (i / 5) as i32 * 140;
                game.move_pointer(x, y);
                game.album.viewed.clear();
                step(&mut game, Command::Click(x, y), 90);
                for _ in 1..available {
                    step(&mut game, Command::Advance, 90);
                }
                eprintln!(
                    "view page={} cell={i} count={available} loaded={:?}",
                    page + 1,
                    game.album.viewed
                );
                assert_eq!(game.album.viewed.len(), available);
                for (n, &(p, c, l, _)) in game.album.viewed.iter().enumerate() {
                    assert_eq!((p, c, l), (page, i, n));
                }
                step(&mut game, Command::Cancel, 90);
                assert_eq!(game.state.get(108).unwrap(), page as i32 + 1);
                assert!(!game.menu_input);
            }
        }
        game.move_pointer(2000, 2000);
        for _ in 0..30 {
            game.render(None, Some(&running)).unwrap();
        }
        step(&mut game, Command::Cancel, 85);
        assert!(!game.menu_input);
        step(&mut game, Command::Horizontal(1), 25);
    }
    if let Ok(expected) = std::env::var("KID_EXPECT_BLOCKED") {
        assert_eq!(blocked, expected.parse::<usize>().unwrap());
    } else {
        assert!(blocked > 0);
    }
    assert_eq!(game.state.get(108).unwrap(), 1);
    step(&mut game, Command::Cancel, 90);
    assert!(game.menu_input);
    eprintln!("blocked={blocked} wrapped and returned to title");
}

#[test]
#[ignore = "requires a staged Never7 sample and private earned profile"]
fn album_reference_sites() -> io::Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("KID_SAMPLE").unwrap());
    let name = std::env::var("KID_PROFILE").unwrap();
    assert!(!name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    let bank = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/route-profiles")
        .join(name);
    assert!(bank.is_dir());
    let (game, _) = super::boot_title(Some(&bank));
    let catalog = game.album.catalog.as_ref().unwrap();
    let mut a = Archive::open(root.join("script.dat"))?;
    let scripts = (0..a.entries().len())
        .map(|i| a.read(i))
        .collect::<io::Result<Vec<_>>>()?;
    for (page, cells) in catalog.pages.iter().enumerate() {
        for (index, cell) in cells.iter().enumerate() {
            for n in 0..cell.count {
                let id = catalog.image_base[page] + cell.first + n;
                if game.state.get(GALLERY + id as i32)? != 0 {
                    continue;
                }
                let bg = catalog.entries[id + 1];
                let first = catalog.entries[1..].iter().position(|&x| x == bg).unwrap();
                let name = super::stem(&game.bg.entries()[bg].name);
                assert!(!name.is_empty());
                let mut sites = vec![];
                for (member, bytes) in scripts.iter().enumerate() {
                    let script = crate::sc3::Script::parse(bytes)?;
                    // SC3 f operand: four metadata bytes, then a resource index.
                    for (pos, op) in script.code().windows(8).enumerate() {
                        if op[0] != 0x10 || !matches!(op[1], 0x0c | 0x10) {
                            continue;
                        }
                        let resource = usize::from(u16::from_le_bytes([op[6], op[7]]));
                        if script
                            .resource(resource)
                            .is_some_and(|n| super::stem(n).eq_ignore_ascii_case(name))
                        {
                            sites.push(format!("{member}:{pos:x}"));
                        }
                    }
                }
                eprintln!(
                    "id={id} page={} cell={index} layer={n} bg={bg} first={first} sites={}",
                    page + 1,
                    sites.join(",")
                );
            }
        }
    }
    Ok(())
}
