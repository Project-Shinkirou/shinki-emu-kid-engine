//! Playing Log, ending and scene-title lists. Directory indices are kept
//! separate from filtered row positions for both progress and read marks.
use super::{
    Command, Image, Player,
    screens::{self, Screen},
};
use crate::{
    bip::save::{CHAPTER_SEEN, ENDING, ENDING_SEEN},
    invalid, word,
};
use std::{
    io,
    time::{Duration, Instant},
};
const MAX: u32 = 0x0cdf_e5ff;
const VISIBLE: usize = 8;

pub(crate) struct PlayTime {
    start: Option<Instant>,
    elapsed: Duration,
    total_base: u32,
    story_base: u32,
    story_start: u32,
}
impl Default for PlayTime {
    fn default() -> Self {
        Self {
            start: Some(Instant::now()),
            elapsed: Duration::ZERO,
            total_base: 0,
            story_base: 0,
            story_start: 0,
        }
    }
}
impl PlayTime {
    pub(crate) fn pause(&mut self, paused: bool) {
        if paused {
            if let Some(t) = self.start.take() {
                self.elapsed += t.elapsed()
            }
        } else {
            self.start.get_or_insert_with(Instant::now);
        }
    }
    /// Uncapped session time independent of restored story and system totals.
    pub(super) fn session_ticks(&self) -> u64 {
        let d = self.elapsed + self.start.map_or(Duration::ZERO, |t| t.elapsed());
        (d.as_nanos() * 60 / 1_000_000_000) as u64
    }
    fn ticks(&self) -> u32 {
        self.session_ticks().min(u64::from(MAX)) as u32
    }
    pub(super) fn total(&self) -> u32 {
        self.total_base.saturating_add(self.ticks()).min(MAX)
    }
    pub(super) fn story(&self) -> u32 {
        self.story_base
            .saturating_add(self.ticks().saturating_sub(self.story_start))
            .min(MAX)
    }
    pub(super) fn restore_total(&mut self, n: u32) {
        self.total_base = self.total_base.max(n.min(MAX).saturating_sub(self.ticks()))
    }
    pub(super) fn restore_story(&mut self, n: u32) {
        self.story_start = self.ticks();
        self.story_base = n.min(MAX)
    }
}

pub(super) struct Row {
    condition: u16,
    pub(super) label: String,
    pub(super) title: String,
}
#[derive(Default)]
pub(super) struct Catalog {
    pub(super) chapters: Vec<Row>,
    endings: Vec<Row>,
}
impl Catalog {
    pub(super) fn parse(d: &[u8]) -> io::Result<Self> {
        let records = |pos: usize, limit: usize| -> io::Result<&[[u8; 12]]> {
            let start = word(d.get(pos..pos + 4).ok_or_else(invalid)?);
            if start == 0 {
                return Ok(&[]);
            }
            let rows = d.get(start..).ok_or_else(invalid)?.as_chunks::<12>().0;
            let count = rows
                .iter()
                .take(limit + 1)
                .position(|r| word(r) == 0)
                .ok_or_else(invalid)?;
            Ok(&rows[..count])
        };
        let text = |at: usize| -> io::Result<String> {
            let raw = d.get(at..).ok_or_else(invalid)?;
            let n = raw
                .iter()
                .take(2048)
                .position(|&b| b == 0)
                .ok_or_else(invalid)?;
            Ok(encoding_rs::SHIFT_JIS
                .decode_without_bom_handling(&raw[..n])
                .0
                .into_owned())
        };
        let table = |pos, limit| -> io::Result<Vec<Row>> {
            records(pos, limit)?
                .iter()
                .map(|row| {
                    Ok(Row {
                        condition: u16::from_le_bytes([row[8], row[9]]),
                        label: text(word(row))?,
                        title: text(word(&row[4..]))?,
                    })
                })
                .collect()
        };
        Ok(Self {
            chapters: table(8, 512)?,
            endings: table(0x38, 128)?,
        })
    }
}

struct Entry {
    id: u16,
    label: String,
    detail: String,
    fraction: Option<(usize, usize)>,
    fresh: bool,
    unlocked: bool,
}
pub(super) struct Log {
    background: Image,
    heading: Image,
    lists: [Vec<Entry>; 2],
    summary: Vec<(&'static str, usize, usize, bool)>,
    page: usize,
    first: [usize; 2],
    dirty: bool,
    slide: Option<(Vec<u8>, i32, screens::PageSlide)>,
}
impl Player {
    pub(super) fn unlock_chapter(&mut self, id: u16) {
        self.progress.insert((23, id));
        if (0..self.directory.results.chapters.len())
            .all(|i| self.progress.contains(&(23, i as u16)))
        {
            self.directory.tips.unlock_class(3, &mut self.progress);
        }
    }
    pub(super) fn explicit_title_save(&self) -> bool {
        let total = |choices| self.directory.read_map.totals(&self.read, None, choices).1;
        matches!(
            (
                self.directory.results.endings.len(),
                total(false),
                total(true)
            ),
            (11, 44458, 234) | (19, 59591, 414)
        )
    }
    pub(super) fn begin_results(&mut self) -> io::Result<()> {
        let root = self.movie_root.parent().ok_or_else(invalid)?;
        let bytes = screens::bundle(root, b"RESULT.BIP")?.ok_or_else(invalid)?;
        let background = screens::picture(&bytes, 0)?;
        let heading = screens::picture(&bytes, 1)?;
        let mut dirty = false;
        let mut endings = Vec::new();
        let mut chapters = Vec::new();
        let catalog = &self.directory.results;
        for (i, row) in catalog.endings.iter().enumerate() {
            let id = i as u16;
            if self.vm.registers.read(row.condition) != 0 {
                dirty |= self.progress.insert((ENDING, id));
            }
            let unlocked = self.progress.contains(&(ENDING, id));
            endings.push(Entry {
                id,
                unlocked,
                label: row.label.clone(),
                detail: row.title.clone(),
                fraction: None,
                fresh: unlocked && !self.progress.contains(&(ENDING_SEEN, id)),
            });
        }
        for (i, row) in catalog.chapters.iter().enumerate() {
            if self.vm.registers.read(row.condition) == 0 {
                continue;
            }
            let id = i as u16;
            let unlocked = self.progress.contains(&(23, id));
            chapters.push(Entry {
                id,
                unlocked,
                label: row.label.clone(),
                detail: row.title.clone(),
                fraction: Some(self.directory.read_map.totals(&self.read, Some(id), false)),
                fresh: unlocked && !self.progress.contains(&(CHAPTER_SEEN, id)),
            });
        }
        let mut summary = Vec::new();
        for (label, items) in [("エンディング", &endings), ("シーンタイトル", &chapters)]
        {
            summary.push((
                label,
                items.iter().filter(|v| v.unlocked).count(),
                items.len(),
                items.iter().any(|v| v.fresh),
            ));
        }
        for (label, (n, total, new)) in [
            ("ＣＧ", self.directory.gallery.totals(self, false)),
            ("Ｍｏｖｉｅ", self.directory.gallery.totals(self, true)),
            ("Ｍｕｓｉｃ", self.directory.tracks.totals(self)),
        ] {
            summary.push((label, n, total, new))
        }
        for (label, choice) in [("メッセージ", false), ("選択肢", true)] {
            let (n, total) = self.directory.read_map.totals(&self.read, None, choice);
            summary.push((label, n, total, false))
        }
        #[cfg(debug_assertions)]
        if std::env::var_os("KID_PSP_MENU_TRACE").is_some() {
            let counts = summary
                .iter()
                .map(|&(_, n, total, _)| format!("{n}/{total}"))
                .collect::<Vec<_>>();
            eprintln!("PSP Playing Log {}", counts.join(" "));
        }
        self.screen = Some(Screen::Results(Box::new(Log {
            background,
            heading,
            lists: [endings, chapters],
            summary,
            page: 0,
            first: [0; 2],
            dirty,
            slide: None,
        })));
        self.pause_timing(true);
        Ok(())
    }
}
fn retail_summary(endings: usize, messages: usize, choices: usize) -> bool {
    matches!(
        (endings, messages, choices),
        (11, 44458, 234) | (19, 59591, 414)
    )
}

#[test]
fn never7_summary_uses_the_observed_catalog_only() {
    assert!(retail_summary(19, 59591, 414));
    assert!(retail_summary(11, 44458, 234));
    assert!(!retail_summary(19, 44458, 234));
    assert!(!retail_summary(19, 59591, 413));
    assert_eq!(summary_value(0, 1, 19), "1/ 19");
    assert_eq!(summary_value(5, 8333, 59591), "8333");
    assert_eq!(summary_value(6, 54, 414), "54");
}

fn summary_value(row: usize, done: usize, total: usize) -> String {
    if row < 5 {
        format!("{done}/{total:>3}")
    } else {
        done.to_string()
    }
}
#[test]
fn playing_log_column_width_and_absolute_counts() {
    assert_eq!(summary_value(0, 1, 11), "1/ 11");
    assert_eq!(summary_value(2, 54, 249), "54/249");
    assert_eq!(summary_value(4, 3, 10), "3/ 10");
    assert_eq!(summary_value(5, 10938, 44458), "10938");
    assert_eq!(summary_value(6, 41, 234), "41");
}
fn percentage(done: usize, total: usize) -> String {
    (100 * done)
        .checked_div(total)
        .map_or_else(|| "---".into(), |value| format!("{value}%"))
}
impl Log {
    pub(super) fn animating(&self) -> bool {
        self.slide.is_some()
    }
    fn change_page(&mut self, player: &mut Player, direction: i32) -> io::Result<()> {
        let mut old = vec![0; 480 * 272 * 4];
        self.draw(player, &mut old)?;
        self.page = (self.page as i32 + direction).rem_euclid(3) as usize;
        self.slide = Some((old, direction, Default::default()));
        Ok(())
    }
    pub(super) fn frame(
        &mut self,
        player: &mut Player,
        cmd: Option<Command>,
        pixels: &mut [u8],
    ) -> io::Result<bool> {
        let cmd = if self.slide.is_some() && !matches!(cmd, Some(Command::Cancel)) {
            None
        } else {
            cmd
        };
        match cmd {
            Some(Command::Cancel) => {
                if self.dirty
                    && player.progress_path.is_some()
                    && let Err(e) = player.persist_slots(None)
                {
                    eprintln!("KID playing log: {e}")
                }
                return Ok(false);
            }
            Some(Command::Page(d)) if d != 0 => self.change_page(player, d.signum())?,
            Some(Command::Click(x, 0..44)) => {
                self.change_page(player, if x < 240 { -1 } else { 1 })?
            }
            Some(Command::Move(d) | Command::Horizontal(d)) if self.page != 0 => {
                let i = self.page - 1;
                let delta = if matches!(cmd, Some(Command::Horizontal(_))) {
                    d * VISIBLE as i32
                } else {
                    d
                };
                self.first[i] = self.first[i]
                    .saturating_add_signed(delta as isize)
                    .min(self.lists[i].len().saturating_sub(VISIBLE));
            }
            _ => {}
        }
        let step = self
            .slide
            .as_mut()
            .map_or(480, |(_, _, slide)| slide.advance() as usize);
        if step >= 480 {
            self.slide = None;
        }
        self.draw(player, pixels)?;
        if let Some((old, direction, _)) = &self.slide {
            let width = step * 4;
            for (line, prev) in pixels
                .as_chunks_mut::<1920>()
                .0
                .iter_mut()
                .zip(old.as_chunks::<1920>().0)
                .skip(40)
            {
                if *direction > 0 {
                    line.copy_within(..width, 1920 - width);
                    line[..1920 - width].copy_from_slice(&prev[width..]);
                } else {
                    line.copy_within(1920 - width.., 0);
                    line[width..].copy_from_slice(&prev[..1920 - width]);
                }
            }
        }
        Ok(true)
    }
    fn draw(&mut self, player: &mut Player, pixels: &mut [u8]) -> io::Result<()> {
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel[3] = 255
        }
        for y in (0..272).step_by(self.background.h) {
            for x in (0..480).step_by(self.background.w) {
                self.background.draw(pixels, 480, x, y)
            }
        }
        self.heading.draw(pixels, 480, 15, 8);
        let mut badges = Vec::new();
        let mut line = |text: &str, x, y, size| {
            super::super::paint_lines(pixels, 480, &mut player.font, text, [x, y, 18, 10, size])
        };
        // ULJM05437 and ULJM05433 English 1.01 use fixed-pitch cells and raw read counts.
        // Select by the static catalog, never by current unlock counts.
        let retail_log = self.page == 0
            && retail_summary(self.lists[0].len(), self.summary[5].2, self.summary[6].2);
        if !retail_log {
            line(&format!("◀  {} / 3  ▶", self.page + 1), 345, 26, 14)?;
        }
        if retail_log {
            let order = [0, 1, 2, 4, 3, 5, 6];
            for (row, index) in order.into_iter().enumerate() {
                let (label, done, total, fresh) = self.summary[index];
                let y = 45 + row as i32 * 28;
                line(label, 45, y + 5, 15)?;
                if fresh {
                    badges.push((173, y - 10));
                }
                for (i, ch) in summary_value(row, done, total).chars().rev().enumerate() {
                    line(&ch.to_string(), 396 - 21 * i as i32, y, 17)?;
                }
            }
            let seconds = player.play_time.total() / 60;
            line("総プレイ時間", 45, 246, 15)?;
            let time = format!(
                "{:02}:{:02}:{:02}",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60
            );
            for (i, ch) in time.chars().rev().enumerate() {
                line(&ch.to_string(), 396 - 21 * i as i32, 246, 17)?;
            }
        } else if self.page == 0 {
            for (i, &(label, n, total, new)) in self.summary.iter().enumerate() {
                let y = 62 + i as i32 * 26;
                line(label, 28, y, 15)?;
                if new {
                    badges.push((173, y - 10))
                }
                line(&format!("{n} / {total}"), 228, y, 14)?;
                line(&percentage(n, total), 392, y, 15)?;
            }
            let seconds = player.play_time.total() / 60;
            line("総プレイ時間", 28, 244, 15)?;
            line(
                &format!(
                    "{:03}:{:02}:{:02}",
                    seconds / 3600,
                    seconds / 60 % 60,
                    seconds % 60
                ),
                228,
                244,
                15,
            )?;
        } else {
            let i = self.page - 1;
            let mark = [ENDING_SEEN, CHAPTER_SEEN][i];
            let list = &self.lists[i];
            line(
                if i == 0 {
                    "エンディング"
                } else {
                    "シーンタイトル"
                },
                24,
                48,
                14,
            )?;
            for (index, item) in list.iter().enumerate().skip(self.first[i]).take(VISIBLE) {
                let y = 73 + (index - self.first[i]) as i32 * 25;
                line(&format!("{:03}", index + 1), 14, y, 13)?;
                if item.unlocked {
                    if self.slide.is_none() {
                        self.dirty |= player.progress.insert((mark, item.id));
                    }
                    let label = format!("{}　{}", item.label, item.detail);
                    let size = (320 / label.chars().count().max(1)).clamp(9, 14) as i32;
                    line(&label, 53, y, size)?;
                    if item.fresh {
                        badges.push((373, y - 10))
                    }
                    if let Some((n, total)) = item.fraction {
                        line(&percentage(n, total), 420, y, 12)?
                    }
                } else {
                    line(
                        &"－".repeat(item.label.chars().count().clamp(1, 21)),
                        53,
                        y,
                        14,
                    )?;
                }
            }
        }
        for (x, y) in badges {
            player.scroll_art.fresh(pixels, x, y);
        }
        Ok(())
    }
}

#[cfg(test)]
impl Player {
    // Inspect the actual filtered screen, discarding its ending discovery side effect.
    pub(super) fn audit_log(&mut self) -> io::Result<Vec<(usize, usize, bool)>> {
        let screen = self.screen.take();
        let progress = self.progress.clone();
        let result = self.begin_results();
        let log = self.screen.take();
        self.screen = screen;
        self.progress = progress;
        self.pause_timing(false);
        result?;
        let Some(Screen::Results(log)) = log else {
            return Err(invalid());
        };
        if std::env::var_os("KID_GALLERY_REOPEN").is_some() {
            let ids: Vec<_> = log.lists[0]
                .iter()
                .filter(|e| e.unlocked)
                .map(|e| e.id)
                .collect();
            println!("ending ids {ids:?}");
        }
        if std::env::var_os("KID_CHAPTER_AUDIT").is_some() {
            self.directory.read_map.audit_missing(&self.read);
            for entry in &log.lists[1] {
                let (seen, total) = entry.fraction.ok_or_else(invalid)?;
                let (chosen, options) =
                    self.directory
                        .read_map
                        .totals(&self.read, Some(entry.id), true);
                eprintln!(
                    "chapter={:#06x} open={} messages={seen}/{total} choices={chosen}/{options}",
                    entry.id, entry.unlocked
                );
            }
        }
        Ok(log
            .summary
            .iter()
            .map(|&(_, n, d, new)| (n, d, new))
            .collect())
    }
}
