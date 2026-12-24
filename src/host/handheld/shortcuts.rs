//! Native 45928 directory. The two strings precede the command stream,
//! outside the normal BIP message pool.
use super::{Command, Player, decompress, invalid, screens::Screen};
use crate::{bip::SceneBuffer, word};
use std::io;

struct Entry {
    title: String,
    detail: String,
    target: usize,
    fresh: bool,
    enabled: bool,
    preview: Option<super::quick::Record>,
}

pub(super) struct Menu {
    member: usize,
    rows: Vec<Entry>,
    cursor: usize,
    scene: SceneBuffer,
    preview: Option<(usize, Option<super::Image>)>,
}

impl Player {
    pub(super) fn begin_shortcuts(&mut self, index: usize) -> io::Result<()> {
        let member = usize::from(
            *self
                .directory
                .shortcut_members
                .get(index)
                .ok_or_else(invalid)?,
        );
        if member == 0 || member >= self.scripts.entries().len() {
            return Err(invalid());
        }
        let scene = SceneBuffer::new(decompress(&self.scripts.read(member)?)?)?;
        let data = scene.view().commands();
        let mut pos = word(data.get(12..16).ok_or_else(invalid)?);
        let mut rows = Vec::new();
        let string = |offset: usize| -> io::Result<String> {
            let b = data.get(offset..).ok_or_else(invalid)?;
            let end = b
                .iter()
                .take(2048)
                .position(|&c| c == 0)
                .ok_or_else(invalid)?;
            Ok(encoding_rs::SHIFT_JIS
                .decode_without_bom_handling(&b[..end])
                .0
                .into_owned())
        };
        while word(data.get(pos..pos + 4).ok_or_else(invalid)?) != 0 {
            let row = data.get(pos..pos + 52).ok_or_else(invalid)?;
            let reg = |at: usize| {
                self.vm
                    .registers
                    .read(u16::from_le_bytes([row[at], row[at + 1]]))
            };
            let enabled = reg(42) == 1;
            let target = word(&row[8..]);
            if rows.len() >= 128 || data.get(target..target + 4).is_none() {
                return Err(invalid());
            }
            let (title, detail) = if enabled {
                (string(word(row))?, string(word(&row[4..]))?)
            } else {
                ("－－－－".into(), String::new())
            };
            rows.push(Entry {
                title,
                detail,
                target,
                fresh: enabled && reg(44) < reg(46),
                enabled,
                preview: if enabled {
                    Some(super::quick::Record::shortcut(
                        row.try_into().map_err(|_| invalid())?,
                        &self.directory.palettes,
                    ))
                } else {
                    None
                },
            });
            pos += 52;
        }
        if rows.is_empty() {
            return Err(invalid());
        }
        self.screen = Some(Screen::Shortcuts(Menu {
            member,
            scene,
            rows,
            cursor: 0,
            preview: None,
        }));
        self.pause_timing(true);
        Ok(())
    }
}

impl Menu {
    pub(super) fn frame(
        &mut self,
        player: &mut Player,
        cmd: Option<Command>,
        pixels: &mut [u8],
    ) -> io::Result<bool> {
        const PAGE: usize = 12;
        let count = self.rows.len();
        let mut select = false;
        match cmd {
            Some(Command::Cancel) => return Ok(false),
            Some(Command::Move(d)) => {
                self.cursor = (self.cursor as i32 + d.signum()).rem_euclid(count as i32) as usize
            }
            Some(Command::Horizontal(d) | Command::Page(d)) => {
                let pages = count.div_ceil(PAGE);
                let page = (self.cursor as i32 / PAGE as i32 + d.signum()).rem_euclid(pages as i32);
                self.cursor = (page as usize * PAGE + self.cursor % PAGE).min(count - 1);
            }
            Some(Command::Click(_, y @ 24..=239)) => {
                let i = self.cursor / PAGE * PAGE + (y as usize - 24) / 18;
                if i < count {
                    self.cursor = i;
                    select = true
                }
            }
            Some(Command::Advance | Command::Start) => select = true,
            _ => {}
        }
        let current = &self.rows[self.cursor];
        if select && current.enabled {
            player.stop_menu_music();
            player.scene = self.scene.clone();
            player.vm.member = self.member;
            player.vm.pc = current.target;
            player.vm.returns.clear();
            player.begin_story("▼ショートカット");
            player.play_time.restore_story(0);
            player.title = None;
            player.pause_timing(false);
            return Ok(false);
        }
        if self.preview.as_ref().map(|p| p.0) != Some(self.cursor) {
            let image = current
                .preview
                .as_ref()
                .and_then(|r| player.preview_image(r, true).ok());
            self.preview = Some((self.cursor, image));
        }
        if let Some((_, Some(image))) = &self.preview {
            image.draw(pixels, 480, 350, 80);
        }
        let mut line = |s: &str, y| {
            super::super::paint_lines(pixels, 480, &mut player.font, s, [12, y, 17, 10, 14])
        };
        line(&format!("SHORTCUT   {} / {}", self.cursor + 1, count), 4)?;
        for (i, row) in self
            .rows
            .iter()
            .enumerate()
            .skip(self.cursor / PAGE * PAGE)
            .take(PAGE)
        {
            let mark = if i == self.cursor { "▶" } else { "　" };
            let new = if row.fresh { " NEW" } else { "" };
            line(
                &format!("{mark} {}{new}", row.title),
                24 + (i % PAGE) as i32 * 18,
            )?;
        }
        line(&current.detail.replace("%N", " "), 246)?;
        Ok(true)
    }
}
