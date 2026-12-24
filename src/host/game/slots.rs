//! SC3 slot browser. The script polls it, handles confirmation, and decides
//! whether to restore a story or write a record.
use super::{Game, History, Image, Slot, companion};
use std::{io, os::windows::fs::MetadataExt};
use windows::Win32::{
    Foundation::{FILETIME, SYSTEMTIME},
    System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime},
};

#[derive(Default)]
pub(super) struct Browser {
    pub(super) candidate: Option<(u8, super::PendingRestore)>,
    catalog: Option<Catalog>,
    entries: Vec<ListEntry>,
    append: Vec<ListEntry>,
    rows: Vec<Option<(Slot, String)>>,
    preview: Vec<String>,
    selected: Option<usize>,
    history: Option<History>,
}

#[derive(Default)]
struct Catalog {
    titles: Vec<Vec<u8>>,
    chapters: Vec<Chapter>,
    month_prefix: String,
}
struct Chapter {
    day: usize,
    icon: usize,
    lines: Vec<Vec<u8>>,
}
#[derive(Clone)]
struct ListEntry {
    label: String,
    icon: usize,
    detail: Vec<String>,
    summary: Option<String>,
    available: bool,
    source: Option<std::path::PathBuf>,
}

fn titles(data: &[u8], base: usize, codec: &'static encoding_rs::Encoding) -> Option<Catalog> {
    let entry = |at: usize| -> Option<&[u8]> {
        let off = companion::value(data, at)?.checked_sub(base)?;
        let tail = data.get(off..)?;
        Some(&tail[..tail.iter().take(256).position(|&b| b == 0)?])
    };
    // The title pointer array follows the ten full-width digit pointers.
    for at in (0..data.len().saturating_sub(44)).step_by(4) {
        let Some(first) = entry(at) else { continue };
        if !matches!(first, [0xa3, 0xb0] | [0x82, 0x4f]) {
            continue;
        }
        if !(1..10).all(|i| entry(at + 4 * i) == Some(&[first[0], first[1] + i as u8][..])) {
            continue;
        }
        let names: Vec<_> = (0..256)
            .map_while(|i| entry(at + 40 + i * 4).map(<[u8]>::to_vec))
            .collect();
        if !names.is_empty() {
            let mut chapters = Vec::new();
            let table = at + 40 + 4 * (names.len() + 1);
            for i in 0..69 {
                let row = table + 28 * i;
                let Some(day) = companion::value(data, row).filter(|&day| day <= 31) else {
                    break;
                };
                let Some(lines) = (0..5)
                    .map(|n| entry(row + 8 + n * 4).map(<[u8]>::to_vec))
                    .collect::<Option<Vec<_>>>()
                else {
                    break;
                };
                let icon = companion::value(data, row + 4)?;
                chapters.push(Chapter { day, icon, lines });
            }
            return Some(Catalog {
                month_prefix: shortcut_month(data, codec).unwrap_or_default(),
                titles: names,
                chapters,
            });
        }
    }
    None
}
// The shortcut list and preview share a localized month prefix. In
// both layouts it follows the number format, bracket and blank date.
fn shortcut_month(data: &[u8], codec: &'static encoding_rs::Encoding) -> Option<String> {
    let anchor = b".txt\0\0\0\0%d\0\0";
    data.windows(anchor.len())
        .enumerate()
        .filter(|(_, w)| *w == anchor)
        .find_map(|(at, _)| {
            let field = data.get(at + 32..at + 44)?;
            let bytes = &field[..field.iter().position(|&b| b == 0)?];
            let text = codec.decode_without_bom_handling_and_without_replacement(bytes)?;
            let mut chars = text.chars();
            (chars.next() == Some('　')
                && chars.next().is_some_and(|c| ('０'..='９').contains(&c))
                && text.ends_with('月'))
            .then(|| text.into_owned())
        })
}
fn wide(n: impl std::fmt::Display) -> String {
    n.to_string()
        .chars()
        .map(|c| match c {
            '0'..='9' => char::from_u32(c as u32 + 0xfee0).unwrap_or(c),
            _ => c,
        })
        .collect()
}
fn timestamp(time: u64) -> Option<String> {
    let stamp = FILETIME {
        dwLowDateTime: time as u32,
        dwHighDateTime: (time >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut t = SYSTEMTIME::default();
    // SAFETY: both conversions use distinct, initialized input and output buffers.
    unsafe {
        FileTimeToSystemTime(&stamp, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut t).ok()?;
    }
    let (period, hour) = match t.wHour {
        0..=11 => ("上午", t.wHour),
        12 => ("下午", 12),
        h => ("下午", h - 12),
    };
    Some(format!(
        "　　存储时间　　{}年{}月{}日　{}{}时{}分",
        wide(t.wYear),
        wide(t.wMonth),
        wide(t.wDay),
        period,
        wide(hour),
        wide(t.wMinute)
    ))
}

enum Target {
    Row(usize),
    Page(i32),
    Icon(i32),
    Outside,
}
fn hit((x, y): (i32, i32), save: bool) -> Target {
    if (107..693).contains(&x) && (91..405).contains(&y) && (y - 91) % 64 < 58 {
        Target::Row(((y - 91) / 64) as usize)
    } else if (48..96).contains(&x) && (96..144).contains(&y) {
        Target::Page(-1)
    } else if (48..96).contains(&x) && (160..208).contains(&y) {
        Target::Page(1)
    } else if save && (11..69).contains(&y) && (347..667).contains(&x) {
        Target::Icon((x - 347) / 64)
    } else {
        Target::Outside
    }
}

impl Game {
    pub(super) fn slot_written(&mut self, id: u8, slot: Slot, history: History) {
        // B7CE / 11CEE refresh the directory entry after a successful
        // write. A prepared load of the replaced file is no longer valid.
        let index = usize::from(id);
        if self
            .browser
            .candidate
            .as_ref()
            .is_some_and(|(n, _)| *n == id)
        {
            self.browser.candidate = None;
        }
        if index < self.browser.rows.len() {
            let date = self
                .slot_path(id)
                .ok()
                .and_then(|p| p.metadata().ok())
                .and_then(|m| timestamp(m.last_write_time()))
                .unwrap_or_default();
            self.browser.rows[index] = Some((slot, date));
            if self.browser.selected == Some(index) {
                self.browser.history = Some(history);
                self.browser.selected = None;
            }
        }
    }

    fn slot_row(&self, id: u8) -> Option<(Slot, String)> {
        let path = self.slot_path(id).ok()?;
        let slot = self.read_number(id).ok()?;
        let date = timestamp(path.metadata().ok()?.last_write_time()).unwrap_or_default();
        Some((slot, date))
    }
    fn select_preview(&mut self, id: usize) -> io::Result<()> {
        self.browser.history = self
            .slot_path(id as u8)
            .ok()
            .and_then(|path| History::load(&path).ok().flatten());
        self.browser.selected = Some(id);
        let n = self.browser.history.as_ref().map_or(0, History::line_count) as i32;
        self.state.set(94, n)?;
        self.state.set(95, (n - 5).max(0))
    }
    // C090 / 125B0 clear 576 x 48 per row. The preview is a
    // separate 720 x 150 region shared by all three browsers.
    fn draw_slot_rows(&mut self, id: usize, list: bool) -> io::Result<()> {
        let mut strip = Image {
            w: 576,
            h: 240,
            rgba: vec![0; 576 * 240 * 4],
        };
        let first = id / 5 * 5;
        for i in first..first + 5 {
            let top = (i - first) * 48;
            if list {
                if let Some(entry) = self.browser.entries.get(i).cloned() {
                    self.slot_text(&mut strip, &entry.label, top, None)?;
                    if let Some(summary) = &entry.summary {
                        self.slot_text(&mut strip, &entry.detail[0], top + 16, None)?;
                        self.slot_text(&mut strip, summary, top + 32, None)?;
                    } else {
                        for (n, text) in entry.detail.iter().skip(1).take(2).enumerate() {
                            self.slot_text(&mut strip, text, top + 16 * (n + 1), None)?;
                        }
                    }
                    let icon = match entry.icon {
                        1..=4 => Some([742, (entry.icon - 1) * 48, 54, 48]),
                        5 => Some([684, 160, 54, 48]),
                        _ => None,
                    };
                    if let Some(rect) = icon {
                        self.surfaces.copy_region(21, &mut strip, (502, top), rect);
                    }
                }
                continue;
            }
            let mut label = format!("　Ｆｉｌｅ　{}", wide(format_args!("{i:02}")));
            if let Some((slot, date)) = self.browser.rows.get(i).cloned().flatten() {
                let [icon, month, day, chapter] = slot.encoded()[..4] else {
                    unreachable!()
                };
                if (1..=12).contains(&month) && (1..=31).contains(&day) {
                    label.push_str(&format!("　　{}月{}日", wide(month), wide(day)))
                }
                if let Some(raw) = self
                    .browser
                    .catalog
                    .as_ref()
                    .and_then(|titles| titles.titles.get(chapter as usize))
                {
                    let name = self.encoding.decode_without_bom_handling(raw).0;
                    self.slot_text(&mut strip, &format!("　　【{name}】"), top + 16, None)?;
                }
                self.slot_text(&mut strip, &date, top + 32, None)?;
                let col = usize::from(icon) + if self.state.flag(10) { 0 } else { 5 };
                self.surfaces
                    .copy_region(21, &mut strip, (502, top), [col * 54, 58, 54, 48]);
            }
            self.slot_text(&mut strip, &label, top, None)?;
        }
        self.surfaces.write_region(22, (0, 0), &strip)
    }
    fn draw_slot_preview(&mut self, list: bool) -> io::Result<()> {
        let mut strip = Image {
            w: 720,
            h: 150,
            rgba: vec![0; 720 * 150 * 4],
        };
        if list {
            for (row, text) in self.browser.preview.clone().iter().take(5).enumerate() {
                self.slot_text(&mut strip, text, row * 30, Some(row))?;
            }
        } else if let Some(history) = &self.browser.history {
            let offset = self.state.get(95)?.max(0) as usize;
            if let Ok(lines) = history.review(self.encoding, offset, 5) {
                self.paint_review(&mut strip, &lines, 0, 30)?;
            }
        }
        self.surfaces.write_region(22, (0, 240), &strip)
    }
    /// 1027 captures the display surface, including any visible UI.
    /// Reuse the last published frame so capture never advances live tasks.
    pub(super) fn capture_slot_frame(&mut self, slot: i32) -> io::Result<()> {
        let mut rgba = match &self.displayed {
            Some(frame) => frame.as_ref().clone(),
            None => self.scene_pixels()?,
        };
        if rgba.len() != 800 * 600 * 4 {
            return Err(crate::invalid());
        }
        if slot == 19 {
            for pixel in rgba.as_chunks_mut::<4>().0 {
                if self.extended {
                    // D 69E0 copies RGB before uploading a constant alpha plane.
                    pixel[3] = 190;
                } else {
                    // N 1242B / 125E9 / 126B5 mix surface 101 with black.
                    super::super::image::blend_rgb(pixel, &[0; 4], 70);
                }
            }
        }
        self.surfaces.capture(
            slot,
            Image {
                w: 800,
                h: 600,
                rgba,
            },
        )
    }
    pub(super) fn slot_browser(
        &mut self,
        mode: i32,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<()> {
        // A new browser poll invalidates a cancelled or superseded selection.
        self.browser.candidate = None;
        if mode == 18 {
            let index = self.state.get(136)? as usize;
            self.append = self
                .browser
                .append
                .get(index)
                .and_then(|entry| entry.source.as_ref())
                .and_then(|source| super::append::Program::open(source, self.encoding).ok());
            return self.state.local(7, i32::from(self.append.is_some()));
        }
        if mode == 14 {
            let icons = companion::find(&self.source, append_icons).unwrap_or_default();
            self.browser.append = append_entries(&self.root, self.encoding, &icons)?;
            return self.state.set(135, self.browser.append.len() as i32);
        }
        if matches!(mode, 0 | 11 | 15) {
            self.browser.selected = None;
            self.capture_slot_frame(19)?;
            let catalog = self.browser.catalog.get_or_insert_with(|| {
                companion::find(&self.source, |data, base| titles(data, base, self.encoding))
                    .unwrap_or_default()
            });
            if mode == 0 {
                self.browser.rows = (0..100).map(|i| self.slot_row(i)).collect();
                return self.select_preview(self.state.get(98)?.rem_euclid(100) as usize);
            }
            if mode == 15 {
                self.browser.entries = self.browser.append.clone();
                #[cfg(debug_assertions)]
                if std::env::var_os("KID_APPEND_TRACE").is_some() {
                    eprintln!("SC3 append list={}", self.browser.entries.len());
                }
            } else {
                let mut unlocked = [false; 69];
                unlocked[0] = true;
                for (i, range) in [
                    12..22,
                    22..31,
                    31..41,
                    41..50,
                    50..57,
                    66..67,
                    67..68,
                    68..69,
                ]
                .into_iter()
                .enumerate()
                {
                    if self.state.get(203 + i as i32)? != 0 {
                        unlocked[range].fill(true);
                        match i {
                            0..=3 => unlocked[1..12].fill(true),
                            5 | 6 => unlocked[57..66].fill(true),
                            _ => {}
                        }
                    }
                }
                self.browser.entries = catalog
                    .chapters
                    .iter()
                    .enumerate()
                    .map(|(i, Chapter { day, icon, lines })| {
                        let available = unlocked[i];
                        let mut detail = Vec::new();
                        let prefix = format!("　Ｓ．Ｃｕｔ　{}", wide(format_args!("{i:02}")));
                        let label = if available {
                            let name = self.encoding.decode_without_bom_handling(&lines[0]).0;
                            let date = if *day == 0 {
                                String::new()
                            } else {
                                format!("{}{}日", catalog.month_prefix, wide(day))
                            };
                            let label = format!(
                                "{prefix}{}　【{name}】",
                                if *day == 0 { "　　　　　" } else { &date }
                            );
                            detail.push(format!(
                                "{}　　【{name}】",
                                if *day == 0 { "　　　" } else { &date }
                            ));
                            detail.extend(lines[1..].iter().map(|t| {
                                self.encoding.decode_without_bom_handling(t).0.into_owned()
                            }));
                            label
                        } else {
                            format!("{prefix}　　　　　　【？？？？？？？？】")
                        };
                        ListEntry {
                            label,
                            detail,
                            available,
                            icon: if available { *icon } else { 0 },
                            source: None,
                            summary: None,
                        }
                    })
                    .collect();
            }
            return Ok(());
        }
        let list = mode >= 12;
        let register = match mode {
            12 | 13 => 132,
            16 | 17 => 136,
            _ => 98,
        };
        let count = if list {
            self.browser.entries.len()
        } else {
            100
        };
        if count == 0 {
            self.state.input_masks[1] &= !0x100;
            return Ok(());
        }
        let mut id = (self.state.get(register)?.max(0) as usize).min(count - 1);
        if matches!(mode, 1 | 12 | 16) {
            if list {
                self.browser.preview = self.browser.entries[id].detail.clone();
                self.browser.selected = Some(id);
            }
            self.draw_slot_rows(id, list)?;
            return self.draw_slot_preview(list);
        }
        // CC5E, D10F, DA48 and 14977 compare the script's previous
        // selection, which can differ from the cached preview.
        let previous = self.state.get(register + 1)?;
        let previous_page = id / 5;
        let keys = self.state.input_masks[1];
        let mut icon = self.state.get(97)?.rem_euclid(5);
        let mut row = (id % 5) as i32;
        let mut page = (id / 5) as i32;
        let rows = (count - id / 5 * 5).min(5) as i32;
        if keys & 4 != 0 {
            row = if row == 0 { rows - 1 } else { row - 1 }
        }
        if keys & 8 != 0 {
            row = (row + 1) % rows
        }
        page += i32::from(keys & 2 != 0) - i32::from(keys & 1 != 0);
        if mode == 3 {
            icon =
                (icon - i32::from(keys & 0x4000 != 0) + i32::from(keys & 0x8000 != 0)).rem_euclid(5)
        }
        if keys & 0x100 != 0 && self.state.pointer.1 != 2000 {
            let mut accept = false;
            match hit(self.state.pointer, mode == 3) {
                Target::Row(i) if i < rows as usize => {
                    accept = row == i as i32;
                    row = i as i32
                }
                Target::Page(d) => page += d,
                Target::Icon(i) => icon = i,
                Target::Outside | Target::Row(_) => {}
            }
            if !accept {
                self.state.input_masks[1] &= !0x100
            }
        }
        id = ((page.rem_euclid(count.div_ceil(5) as i32) * 5 + row) as usize).min(count - 1);
        let changed = previous != id as i32;
        if changed {
            self.state.set(register + 2, (id % 5) as i32)?;
        }
        self.state.set(register, id as i32)?;
        self.state.set(register + 1, id as i32)?;
        if previous_page != id / 5 {
            self.draw_slot_rows(id, list)?;
        }
        if list {
            if !self.browser.entries[id].available {
                self.state.input_masks[1] &= !0x100
            }
            if changed || self.browser.selected != Some(id) {
                self.browser.selected = Some(id);
                self.browser.preview = self.browser.entries[id].detail.clone();
                self.draw_slot_preview(true)?;
            }
            return Ok(());
        }
        let exists = self.browser.rows.get(id).is_some_and(Option::is_some);
        if mode == 2 && self.state.input_masks[1] & 0x100 != 0 {
            if !exists {
                self.state.input_masks[1] &= !0x100;
            } else {
                // Keep the load browser active on an invalid selection.
                // The following mode 4 consumes this exact snapshot.
                match self.prepare_numbered(id as u8, cancel) {
                    Ok(record) => self.browser.candidate = Some((id as u8, record)),
                    Err(err) => {
                        self.state.input_masks[1] &= !0x100;
                        self.missing
                            .record("SC3 slot preflight", 0x1027, Some(id as i32));
                        eprintln!("KID slot {id} could not be restored: {}", err.kind());
                        let mut strip = Image {
                            w: 720,
                            h: 150,
                            rgba: vec![0; 720 * 150 * 4],
                        };
                        let notice = if self.encoding == encoding_rs::SHIFT_JIS {
                            "ロードできませんでした"
                        } else {
                            "读取存档失败"
                        };
                        self.slot_text(&mut strip, notice, 0, Some(0))?;
                        self.surfaces.write_region(22, (0, 240), &strip)?;
                        return Ok(());
                    }
                }
            }
        }
        if mode == 3 {
            self.state.set(97, icon)?;
            self.state.set(131, i32::from(exists))?;
        }
        if changed || self.browser.selected != Some(id) {
            self.select_preview(id)?;
            self.draw_slot_preview(false)?;
        } else {
            let repeat = self.state.input_masks[2];
            // CB21 / 130AA permit an exact two-line step to the end.
            // The next upward step must then return the last two rows.
            let old = self.state.get(95)?;
            let count = self.state.get(94)?.max(0);
            let mut offset = old.max(0);
            if repeat & 0x1000 != 0 {
                offset = (offset - 2).max(0);
            }
            if repeat & 0x2000 != 0 && offset < count {
                offset = if count - offset >= 2 {
                    offset + 2
                } else {
                    count - 1
                };
            }
            if offset != old {
                self.state.set(95, offset)?;
                self.draw_slot_preview(false)?;
            }
        }
        Ok(())
    }
}

// 14A7E / 1B66E use adjacent arrays of ASCII keys and atlas indices.
// Validate both arrays and the default (unmatched) entry in the data section.
fn append_icons(data: &[u8], base: usize) -> Option<Vec<(Vec<u8>, usize)>> {
    const KEYS: usize = 7;
    for at in (0..data.len().saturating_sub(KEYS * 8 + 3)).step_by(4) {
        let table = at + KEYS * 4;
        if companion::value(data, table + KEYS * 4) != Some(0) {
            continue;
        }
        let entries = (0..KEYS)
            .map(|i| {
                let icon = companion::value(data, table + 4 * i)?;
                let key = companion::value(data, at + 4 * i)?.checked_sub(base)?;
                let tail = data.get(key..)?;
                let len = tail.iter().take(32).position(|&c| c == 0)?;
                (len > 0
                    && (1..=5).contains(&icon)
                    && tail[..len].iter().all(u8::is_ascii_alphabetic))
                .then(|| (tail[..len].to_vec(), icon))
            })
            .collect::<Option<Vec<_>>>();
        if entries.is_some() {
            return entries;
        }
    }
    None
}

fn append_entries(
    root: &std::path::Path,
    encoding: &'static encoding_rs::Encoding,
    icons: &[(Vec<u8>, usize)],
) -> io::Result<Vec<ListEntry>> {
    use std::io::Read;
    let base = root.join("append");
    if !base.is_dir() || base.symlink_metadata()?.is_symlink() {
        return Ok(Vec::new());
    }
    let mut pending = vec![base];
    let mut paths = Vec::new();
    while let Some(dir) = pending.pop() {
        for item in std::fs::read_dir(dir)? {
            let item = item?;
            let kind = item.file_type()?;
            if kind.is_dir() && !item.file_name().to_string_lossy().starts_with('.') {
                pending.push(item.path())
            }
            if kind.is_file()
                && item
                    .path()
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("snr"))
            {
                paths.push(item.path())
            }
        }
    }
    paths.sort();
    let mut results = Vec::new();
    for path in paths {
        let mut header = Vec::new();
        std::fs::File::open(&path)?
            .take(4096)
            .read_to_end(&mut header)?;
        let mut lines = header.split(|&b| b == 10);
        let Some(magic) = lines
            .next()
            .and_then(|l| l.split(|c| c.is_ascii_whitespace()).next())
        else {
            continue;
        };
        if !magic.eq_ignore_ascii_case(b"SCRIP-400") {
            continue;
        }
        let fields: Vec<_> = lines
            .take(8)
            .map(|l| {
                let text = l
                    .split(|b| matches!(*b, 9 | 13))
                    .next()
                    .unwrap_or_default()
                    .trim_ascii();
                encoding.decode_without_bom_handling(text).0.into_owned()
            })
            .collect();
        if fields.len() < 4 || fields[1].is_empty() {
            continue;
        }
        let icon = icons
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(fields[0].as_bytes()))
            .map_or(0, |(_, id)| *id);
        let date = fields[3].replace('/', "／");
        let number = wide(format_args!("{:3}", results.len())).replace(' ', "　");
        let label = format!(
            "　Ａｐｐｅｎｄ　{number}　　　{}　　{}",
            wide(date),
            fields[2]
        );
        let mut detail = vec![format!("【{}】", fields[1])];
        detail.extend_from_slice(&fields[4..]);
        // 14421 caps the concatenated abstract in encoded bytes.
        let mut summary = String::new();
        let mut width = 0;
        for ch in fields.iter().skip(4).take(2).flat_map(|s| s.chars()) {
            width += super::system_text::columns(encoding, ch);
            if width > 62 {
                break;
            }
            summary.push(ch);
        }
        results.push(ListEntry {
            label,
            detail,
            summary: Some(summary),
            available: true,
            icon,
            source: Some(path),
        });
    }
    Ok(results)
}

#[test]
#[ignore = "requires staged Never7 title"]
fn append_fixture_browser() -> io::Result<()> {
    let (mut g, _storage) = super::boot_title(None);
    let temp = tempfile::tempdir()?;
    g.root = temp.path().to_owned();
    g.slot_browser(14, None)?;
    assert_eq!(g.state.get(135)?, 0);
    let dir = g.root.join("append").join("nested");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("invalid.snr"), b"invalid\n")?;
    std::fs::write(dir.join("part.snr"), b"end\n")?;
    std::fs::write(
        dir.join("entry.SNR"),
        b"SCRIP-400\r\nicon\r\nProbe\r\nTest\r\n2001/01/01\r\nline\r\nmore\r\n\r\n\r\nend\r\n",
    )?;
    g.slot_browser(14, None)?;
    assert_eq!(g.state.get(135)?, 1);
    g.state.set(136, 0)?;
    g.slot_browser(18, None)?;
    assert!(g.append.is_some());
    g.state.set(139, 1)?;
    g.tick_append(false, None)?;
    assert!(g.append.is_none());
    assert_eq!(g.state.get(139)?, 255);
    // End and interpreter errors share the exit code. Require an observable
    // delay in a second file before accepting a successful load.
    let header = b"SCRIP-400\r\nicon\r\nProbe\r\nTest\r\n2001/01/01\r\nline\r\nmore\r\n\r\n\r\n";
    let launch = b"Reg\n{\ntimeout\n}\ntimeout=2\nload \"part.snr\"\n";
    std::fs::write(dir.join("entry.SNR"), [header.as_slice(), launch].concat())?;
    std::fs::write(
        dir.join("part.snr"),
        b"Reg\n{\ntimeout\n}\nwait timeout\nend\n",
    )?;
    g.slot_browser(18, None)?;
    g.state.set(139, 1)?;
    for _ in 0..2 {
        g.tick_append(false, None)?;
        assert!(g.append.is_some());
        assert_eq!(g.state.get(139)?, 1);
    }
    g.tick_append(false, None)?;
    assert!(g.append.is_none());
    assert_eq!(g.state.get(139)?, 255);
    std::fs::write(
        dir.join("entry.SNR"),
        [header.as_slice(), b"load invalid.txt\n"].concat(),
    )?;
    std::fs::write(dir.join("invalid.txt"), b"wait 9\nend\n")?;
    g.slot_browser(18, None)?;
    assert!(g.append.is_some());
    g.state.set(139, 1)?;
    g.tick_append(false, None)?;
    assert!(g.append.is_none());
    assert_eq!(g.state.get(139)?, 255);
    eprintln!("append continuation delay=2 retained=true wrong-extension rejected");
    let select = b"Reg\n{\nanswer\n}\nselect answer\n{\n\x90\x91\n\x90\x92\n}\nwait answer\nend\n";
    std::fs::write(dir.join("entry.SNR"), [header.as_slice(), select].concat())?;
    g.slot_browser(18, None)?;
    g.state.set(139, 1)?;
    g.tick_append(false, None)?;
    let staged = !g.story_choices.is_empty();
    let rows = if staged { &g.story_choices } else { &g.options };
    assert_eq!(rows.len(), 2);
    let label = rows[1].clone();
    assert_ne!(rows[0], label);
    g.tick_append(false, None)?;
    assert!(g.append.is_some());
    // Fixture boundary: emulate the story controller's selection result.
    if staged {
        g.state.set(86, 0)?;
        g.state.set(0, 2)?;
        g.state.set(140, 1)?;
    } else {
        g.choice = 1;
    }
    g.tick_append(true, None)?;
    assert!(g.append.is_some());
    assert_eq!(g.state.get(0)?, 2);
    assert!(g.controls.last_page().unwrap().contains(&label));
    assert!(
        g.history
            .pages(g.encoding)?
            .last()
            .unwrap()
            .contains(&label)
    );
    g.tick_append(false, None)?;
    assert!(g.append.is_none());
    eprintln!("append staged={staged} row=2 wait=1 history=ok");
    g.state.set(136, 1)?;
    g.slot_browser(18, None)?;
    assert!(g.append.is_none());
    eprintln!("append empty=0 filtered=1 loaded=true end=255 invalid=false");
    Ok(())
}

#[test]
#[ignore = "requires authorized Never7 installation with Append data"]
fn append_installed_headers() -> io::Result<()> {
    let (mut g, _storage) = super::boot_title(None);
    // Only enumerate and parse the two launch headers. Never tick this program.
    g.root = std::path::PathBuf::from(std::env::var_os("KID_APPEND_ROOT").unwrap());
    g.slot_browser(14, None)?;
    assert_eq!(g.state.get(135)?, 2);
    for index in 0..2 {
        g.state.set(136, index)?;
        g.slot_browser(18, None)?;
        eprintln!("append entry={index} loaded={}", g.append.is_some());
        assert!(g.append.take().is_some());
    }
    Ok(())
}

#[test]
#[ignore = "requires staged Never7 title"]
fn append_title_return() -> io::Result<()> {
    check_append_ui(false)
}

#[test]
#[ignore = "requires staged Never7 title"]
fn append_title_play() -> io::Result<()> {
    check_append_ui(true)
}

#[cfg(test)]
fn check_append_ui(play: bool) -> io::Result<()> {
    use super::Command;
    let (mut g, _storage) = super::boot_title(None);
    let temp = tempfile::tempdir()?;
    g.root = temp.path().to_owned();
    std::fs::create_dir(g.root.join("append"))?;
    std::fs::write(
        g.root.join("append/entry.snr"),
        b"SCRIP-400\r\nicon\r\nProbe\r\nTest\r\n2001/01/01\r\nline\r\nmore\r\n\r\n\r\nwait 8\r\nend\r\n",
    )?;
    let running = std::sync::atomic::AtomicBool::new(false);
    let mut opened = false;
    let mut played = false;
    let mut active = 0;
    for frame in 0..680 {
        let cmd = match frame {
            0 => Some(Command::Click(150, 432)),
            150 | 210 if play => Some(Command::Move(1)),
            160 | 220 if play => Some(Command::Advance),
            160 | 220 if !play => Some(Command::Cancel),
            _ => None,
        };
        g.render(cmd, Some(&running))?;
        if g.state.get(139)? == 1 && g.append.is_some() {
            active += 1;
        }
        opened |= g.browser.entries.len() == 1 && g.state.get(135)? == 1;
        if g.append.is_some() {
            assert!(play);
            if !played {
                eprintln!("append launch={frame}");
            }
            played = true;
        }
        if frame > 160 && opened && g.menu_input && g.append.is_none() && played == play {
            eprintln!("append play={play} active={active} returned={frame}");
            assert_eq!(active, if play { 8 } else { 0 });
            return Ok(());
        }
    }
    panic!("append browser did not return");
}
