//! Indexed PSP glossary. Tables and strings use offsets within init.bin.
use super::{
    Command, Image, Player,
    screens::{self, Screen},
};
use crate::{bip::save::TIP_READ, invalid, word};
use std::io;
const ROWS: usize = 10;
const TOP: usize = 48;
const STEP: usize = 21;

#[derive(Default)]
pub(super) struct Catalog {
    terms: Vec<Term>,
    groups: Vec<Group>,
}
struct Term {
    name: String,
    pages: Vec<String>,
    kind: u16,
}
struct Group {
    name: String,
    ids: Vec<usize>,
}

impl Catalog {
    pub(super) fn unlock_class(
        &self,
        kind: u16,
        progress: &mut std::collections::BTreeSet<(u8, u16)>,
    ) -> bool {
        let mut changed = false;
        for (i, term) in self.terms.iter().enumerate() {
            if term.kind == kind {
                changed |= progress.insert((25, i as u16));
            }
        }
        changed
    }
    pub(super) fn parse(data: &[u8]) -> io::Result<Self> {
        let mut catalog = Self::default();
        let ptr = |at: usize| data.get(at..at + 4).map(word).ok_or_else(invalid);
        let string = |at: usize| -> io::Result<String> {
            let bytes = data.get(at..).ok_or_else(invalid)?;
            let end = bytes
                .iter()
                .take(8192)
                .position(|&v| v == 0)
                .ok_or_else(invalid)?;
            Ok(encoding_rs::SHIFT_JIS
                .decode_without_bom_handling(&bytes[..end])
                .0
                .replace("%N", "\n"))
        };
        let mut at = ptr(0x64)?;
        if at == 0 || ptr(0x68)? == 0 {
            return Ok(catalog);
        }
        while ptr(at)? != 0 {
            if catalog.terms.len() >= 512 {
                return Err(invalid());
            }
            let mut list = ptr(at)?;
            let name = string(ptr(list)?)?;
            list += 4;
            let mut pages = Vec::new();
            while ptr(list)? != 0 {
                if pages.len() >= 127 {
                    return Err(invalid());
                }
                pages.push(string(ptr(list)?)?);
                list += 4;
            }
            let kind = ptr(at + 8)? as u16;
            catalog.terms.push(Term { name, pages, kind });
            at += 12;
        }
        at = ptr(0x68)?;
        while ptr(at)? != 0 {
            if catalog.groups.len() >= 128 {
                return Err(invalid());
            }
            let name = string(ptr(at)?)?;
            let mut list = ptr(at + 4)?;
            let mut ids = Vec::new();
            let mut entries = 0;
            loop {
                let pair = data.get(list..list + 2).ok_or_else(invalid)?;
                let id = u16::from_le_bytes([pair[0], pair[1]]);
                if id == u16::MAX {
                    break;
                }
                if entries >= 255 {
                    return Err(invalid());
                }
                // ULJM05433 EN contains a dangling group reference. Never
                // dereference it or guess a replacement. Count physical
                // entries so invalid IDs cannot evade the scan bound.
                if usize::from(id) < catalog.terms.len() {
                    ids.push(usize::from(id));
                }
                entries += 1;
                list += 2;
            }
            catalog.groups.push(Group { name, ids });
            at += 8;
        }
        Ok(catalog)
    }
}

pub(super) struct Reader {
    group: usize,
    cursors: Vec<screens::ListCursor>,
    page: Option<usize>,
    background: Image,
    dirty: bool,
}
impl Player {
    pub(super) fn begin_tips(&mut self) -> io::Result<()> {
        if self.directory.tips.groups.is_empty() {
            self.missing.record("BIP Tips directory", 25, None);
            return Ok(());
        }
        let root = self.movie_root.parent().ok_or_else(invalid)?;
        let Some(data) = screens::bundle(root, b"TIPS.BIP")? else {
            self.missing.record("BIP Tips assets", 25, None);
            return Ok(());
        };
        let background = screens::picture(&data, 0)?;
        self.screen = Some(Screen::Tips(Box::new(Reader {
            group: 0,
            cursors: vec![Default::default(); self.directory.tips.groups.len()],
            page: None,
            background,
            dirty: false,
        })));
        self.pause_timing(true);
        Ok(())
    }
}
fn line(
    player: &mut Player,
    pixels: &mut [u8],
    text: &str,
    x: i32,
    y: i32,
    size: i32,
) -> io::Result<()> {
    super::super::paint_lines(
        pixels,
        480,
        &mut player.font,
        text,
        [x, y, size + 3, 16, size],
    )
}
impl Reader {
    fn open(&mut self, player: &mut Player, id: usize) {
        let catalog = &player.directory.tips;
        if !player.progress.contains(&(25, id as u16)) || catalog.terms[id].pages.is_empty() {
            return;
        }
        self.page = Some(0);
        self.dirty |= player.progress.insert((TIP_READ, id as u16));
        // 3584 excludes class 1 from the all-read condition.
        if catalog
            .groups
            .iter()
            .flat_map(|g| &g.ids)
            .all(|&i| catalog.terms[i].kind == 1 || player.progress.contains(&(TIP_READ, i as u16)))
        {
            self.dirty |= catalog.unlock_class(1, &mut player.progress);
        }
    }
    pub(super) fn frame(
        &mut self,
        player: &mut Player,
        cmd: Option<Command>,
        pixels: &mut [u8],
    ) -> io::Result<bool> {
        let catalog = &player.directory.tips;
        let groups = catalog.groups.len();
        let visible = |group: usize| {
            catalog.groups[group]
                .ids
                .iter()
                .copied()
                .filter(|&i| {
                    catalog.terms[i].kind != 1 || player.progress.contains(&(25, i as u16))
                })
                .collect::<Vec<_>>()
        };
        let mut ids = visible(self.group);
        if let Some(page) = self.page {
            let count = catalog.terms[ids[self.cursors[self.group].index]]
                .pages
                .len();
            let delta = match cmd {
                Some(Command::Cancel) => {
                    self.page = None;
                    0
                }
                Some(Command::Advance) => 1,
                Some(Command::Move(d) | Command::Page(d) | Command::Horizontal(d)) => d,
                Some(Command::Click(x, _)) => {
                    if x < 240 {
                        -1
                    } else {
                        1
                    }
                }
                _ => 0,
            };
            if delta != 0 {
                self.page = Some(page.saturating_add_signed(delta as isize).min(count - 1))
            }
        } else {
            let mut enter = false;
            let mut group = self.group;
            match cmd {
                Some(Command::Cancel) => {
                    if self.dirty
                        && player.progress_path.is_some()
                        && let Err(e) = player.persist_slots(None)
                    {
                        eprintln!("KID Tips progress: {e}");
                    }
                    return Ok(false);
                }
                Some(Command::Horizontal(d) | Command::Page(d)) => {
                    group = (group as i32 + d).rem_euclid(groups as i32) as usize
                }
                Some(Command::Move(d)) if !ids.is_empty() => {
                    self.cursors[self.group].navigate(ids.len(), ROWS, d, 0)
                }
                Some(Command::Click(x, 0..48)) => {
                    group = (group + if x < 240 { groups - 1 } else { 1 }) % groups
                }
                Some(Command::Click(_, y)) if (TOP..TOP + STEP * ROWS).contains(&(y as usize)) => {
                    let index = self.cursors[self.group].first + (y as usize - TOP) / STEP;
                    if index < ids.len() {
                        self.cursors[self.group].select(index, ROWS);
                        enter = true
                    }
                }
                Some(Command::Advance) => enter = true,
                _ => {}
            }
            if group != self.group {
                self.group = group;
                ids = visible(group)
            }
            if enter && let Some(&id) = ids.get(self.cursors[self.group].index) {
                self.open(player, id)
            }
        }
        for y in (0..272).step_by(self.background.h) {
            for x in (0..480).step_by(self.background.w) {
                self.background.draw(pixels, 480, x, y)
            }
        }
        if let Some(page) = self.page {
            let term = &player.directory.tips.terms[ids[self.cursors[self.group].index]];
            let title = format!("{}   {}/{}", term.name, page + 1, term.pages.len());
            let body = term.pages[page].clone();
            line(player, pixels, &title, 22, 29, 16)?;
            let width = body
                .lines()
                .map(|l| l.chars().count())
                .max()
                .unwrap_or(1)
                .max(1);
            let size = (438 / width).clamp(10, 15) as i32;
            line(player, pixels, &body, 22, 59, size)?;
        } else {
            let heading = format!(
                "◀   TIPS   {}    {}/{}   ▶",
                player.directory.tips.groups[self.group].name,
                self.group + 1,
                groups
            );
            line(player, pixels, &heading, 20, 30, 16)?;
            let first = self.cursors[self.group].first;
            for (index, &id) in ids.iter().enumerate().skip(first).take(ROWS) {
                let y = TOP + STEP * (index - first);
                if index == self.cursors[self.group].index {
                    for pixel in pixels[y * 1920..(y + STEP - 1) * 1920]
                        .as_chunks_mut::<4>()
                        .0
                    {
                        *pixel = [32, 82, 122, 255];
                    }
                }
                let term = &player.directory.tips.terms[id];
                let label = if !player.progress.contains(&(25, id as u16)) {
                    "？".repeat(
                        (encoding_rs::SHIFT_JIS.encode(&term.name).0.len() / 2).clamp(1, 20),
                    )
                } else if !player.progress.contains(&(TIP_READ, id as u16)) {
                    format!("{}    NEW", term.name)
                } else {
                    term.name.clone()
                };
                line(
                    player,
                    pixels,
                    &format!("{:02}   {}", index + 1, label),
                    22,
                    y as i32 + 15,
                    14,
                )?;
            }
            player
                .scroll_art
                .draw(pixels, [452, 44, 168], first, ids.len(), ROWS);
        }
        Ok(true)
    }
}

#[test]
#[ignore = "requires an isolated PSP sample"]
fn tips_navigation() -> io::Result<()> {
    let root = std::path::PathBuf::from(std::env::var_os("KID_PSP_SAMPLE").unwrap());
    let mut p = Player::load(&root)?.ok_or_else(invalid)?;
    let storage = tempfile::tempdir()?;
    p.progress_path = Some(storage.path().join("progress.bin"));
    p.attach_slots()?;
    let start = (p.vm.member, p.vm.pc, p.on_title());
    let catalog = &p.directory.tips;
    let n = catalog.groups.len();
    let pages = catalog.terms.iter().map(|t| t.pages.len()).sum::<usize>();
    eprintln!("groups={n} terms={} pages={pages}", catalog.terms.len());
    assert_eq!((n, catalog.terms.len(), pages), (9, 119, 228));
    p.begin_tips()?;
    let mut locked = 0;
    let mut opened = 0;
    for group in 0..n {
        let ids = p.directory.tips.groups[group].ids.clone();
        for id in ids {
            let unlocked = p.progress.contains(&(25, id as u16));
            if !unlocked && p.directory.tips.terms[id].kind == 1 {
                continue;
            }
            p.screen_frame(Some(Command::Advance), None)?;
            let Some(Screen::Tips(reader)) = &p.screen else {
                return Err(invalid());
            };
            assert_eq!(reader.group, group);
            assert_eq!(reader.page, unlocked.then_some(0));
            if unlocked {
                opened += 1;
                p.screen_frame(Some(Command::Cancel), None)?;
            } else {
                locked += 1;
            }
            p.screen_frame(Some(Command::Move(1)), None)?;
        }
        p.screen_frame(Some(Command::Horizontal(1)), None)?;
    }
    eprintln!("locked={locked} opened={opened}");
    assert!(locked > 0);
    assert!(p.screen_frame(Some(Command::Cancel), None)?.is_none());
    assert!(p.screen.is_none());
    assert_eq!(start, (p.vm.member, p.vm.pc, p.on_title()));
    Ok(())
}

#[cfg(test)]
pub(super) fn check_first_unread(p: &mut Player) -> io::Result<()> {
    let catalog = &p.directory.tips;
    let (group, pos, id) = catalog
        .groups
        .iter()
        .enumerate()
        .find_map(|(g, group)| {
            group
                .ids
                .iter()
                .copied()
                .filter(|&i| catalog.terms[i].kind != 1 || p.progress.contains(&(25, i as u16)))
                .enumerate()
                .find(|&(_, i)| {
                    p.progress.contains(&(25, i as u16))
                        && !p.progress.contains(&(TIP_READ, i as u16))
                        && !catalog.terms[i].pages.is_empty()
                })
                .map(|(pos, i)| (g, pos, i))
        })
        .ok_or_else(invalid)?;
    let pages = catalog.terms[id].pages.len();
    eprintln!("earned glossary group={group} pos={pos} id={id} pages={pages}");
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let step = |p: &mut Player, cmd| -> io::Result<()> {
        p.render(Some(cmd), Some(&cancel))?;
        for _ in 0..8 {
            p.render(None, Some(&cancel))?;
        }
        Ok(())
    };
    for _ in 0..group {
        step(p, Command::Horizontal(1))?;
    }
    for _ in 0..pos {
        step(p, Command::Move(1))?;
    }
    for page in 0..pages {
        step(p, Command::Advance)?;
        if let Some(Screen::Tips(r)) = &p.screen {
            eprintln!(
                "visible group={} pos={} page={:?}",
                r.group, r.cursors[r.group].index, r.page
            );
        }
        assert!(
            matches!(&p.screen,Some(Screen::Tips(r)) if r.page==Some(page) && r.group==group && r.cursors[group].index==pos)
        );
    }
    assert!(p.progress.contains(&(TIP_READ, id as u16)));
    step(p, Command::Cancel)?;
    assert!(matches!(&p.screen,Some(Screen::Tips(r)) if r.page.is_none()));
    step(p, Command::Cancel)?;
    let root = std::path::PathBuf::from(std::env::var_os("KID_PSP_SAMPLE").unwrap());
    let mut other = Player::load(&root)?.ok_or_else(invalid)?;
    other.progress_path = p.progress_path.clone();
    other.attach_slots()?;
    assert!(other.progress.contains(&(TIP_READ, id as u16)));
    eprintln!("reloaded read id={id}");
    Ok(())
}

#[test]
fn dangling_glossary_reference_is_local_and_bounded() {
    let mut data = vec![0u8; 0x300];
    for (at, value) in [
        (0x64, 0x70u32),
        (0x68, 0x80),
        (0x70, 0x90),
        (0x80, 0xa0),
        (0x84, 0xb0),
        (0x90, 0xa0),
    ] {
        data[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    data[0xb0..0xb8].copy_from_slice(&[0, 0, 0x90, 0x20, 0, 0, 255, 255]);
    let catalog = Catalog::parse(&data).unwrap();
    assert_eq!(catalog.groups[0].ids, [0, 0]);
    for id in data[0xb0..0x2b0].chunks_exact_mut(2) {
        id.copy_from_slice(&8336u16.to_le_bytes());
    }
    data[0x2b0..0x2b2].fill(255);
    assert!(Catalog::parse(&data).is_err());
    assert!(Catalog::parse(&data[..0xb1]).is_err());
}
