use crate::invalid;
use encoding_rs::Encoding;
use std::{
    io::{self, Read, Write},
    path::Path,
};
const MAX: usize = 16 * 1024 * 1024;
fn bounded(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(invalid());
    }
    Ok(bytes)
}
/// Preserve the source streams including unrecognized attributes. New
/// offsets address the encoded buffer, never UTF-8 character indices.
#[derive(Clone, Default)]
pub(super) struct History {
    text: Vec<u8>,
    attributes: Vec<u8>,
    saturated: bool,
    pending: bool,
    replay_tail: bool,
    preview: Vec<u8>,
}
struct Row<'a> {
    offset: usize,
    bytes: &'a [u8],
    style: usize,
    color: usize,
    choice: bool,
}
pub(super) struct ReviewLine {
    pub encoded_len: usize,
    pub text: String,
    pub centered: bool,
    pub color: usize,
    pub style: usize,
}
impl History {
    // AA10 and 10F60 initialize two independent byte streams. The
    // attribute header may include an extra space before the closing stars.
    pub(super) fn headers(data: &[u8], _base: usize) -> Option<Self> {
        let mut headers = data.split(|&b| b == 0).filter(|s| {
            (14..=256).contains(&s.len())
                && s.starts_with(b"****** ")
                && s.ends_with(b"******")
                && !s.contains(&13)
                && !s.contains(&10)
        });
        let attributes = headers.next()?;
        let text = headers
            .find(|h| {
                h[..h.len() - 6].trim_ascii_end()
                    == attributes[..attributes.len() - 6].trim_ascii_end()
            })
            .unwrap_or(attributes);
        Some(Self::with_headers(text.to_vec(), attributes.to_vec()))
    }
    pub fn empty(root: &Path) -> Self {
        // A long existing history still supplies its first line. Never
        // import the previous playthrough as part of the initial state.
        let header = |name| {
            let mut bytes = Vec::new();
            if let Ok(file) = std::fs::File::open(root.join(name))
                && file.take(4096).read_to_end(&mut bytes).is_ok()
                && bytes.starts_with(b"******")
                && let Some(end) = bytes.iter().position(|&v| v == 13 || v == 10)
            {
                bytes.truncate(end);
                bytes
            } else {
                Vec::new()
            }
        };
        Self::with_headers(header("resum.dat"), header("resum.atr"))
    }
    fn with_headers(mut text: Vec<u8>, mut attributes: Vec<u8>) -> Self {
        text.extend_from_slice(b"\r\n\r\n");
        attributes.extend_from_slice(b"\r\n");
        Self {
            text,
            attributes,
            saturated: false,
            pending: false,
            replay_tail: false,
            preview: Vec::new(),
        }
    }
    pub fn load(path: &Path) -> io::Result<Option<Self>> {
        let text = path.with_extension("txt");
        let attributes = path.with_extension("atr");
        if !text.try_exists()? && !attributes.try_exists()? {
            return Ok(None);
        }
        Ok(Some(Self {
            text: bounded(&text, MAX)?,
            attributes: bounded(&attributes, MAX)?,
            saturated: false,
            pending: false,
            replay_tail: false,
            preview: Vec::new(),
        }))
    }
    // N 40C59D / D 412ADD stop at the first NUL, even when the
    // attribute file has trailing padding or complete stale lines.
    fn attribute_stream(&self) -> &[u8] {
        self.attributes.split(|&b| b == 0).next().unwrap_or_default()
    }
    fn attributes(&self) -> impl Iterator<Item = &[u8]> {
        self.attribute_stream()
            .split(|&v| v == 10 || v == 13)
            .skip(1)
            .filter(|s| !s.is_empty())
    }
    pub(super) fn line_count(&self) -> usize {
        self.attributes().count()
    }
    // 8B50 and C600 address the encoded text, including the original CRLFs.
    fn row<'a>(&'a self, raw: &[u8]) -> io::Result<Row<'a>> {
        let (entry, choice) = match raw {
            [b'S', n @ b'0'..=b'9', b',', rest @ ..] => (rest, *n - b'0'),
            [b'w', rest @ ..] => (rest, 0),
            _ => (raw, 0),
        };
        let mut fields = entry.split(|&v| v == b',');
        let mut read = || {
            std::str::from_utf8(fields.next().ok_or_else(invalid)?)
                .map_err(|_| invalid())?
                .trim()
                .parse::<usize>()
                .map_err(|_| invalid())
        };
        let offset = read()?;
        let style = read()?;
        let color = read()?;
        let mut tail = self.text.get(offset..).ok_or_else(invalid)?;
        for _ in 1..choice {
            let end = tail
                .iter()
                .take(8192)
                .position(|v| matches!(v, 13 | 10))
                .ok_or_else(invalid)?;
            tail = &tail[end..];
            while matches!(tail.first(), Some(13 | 10)) {
                tail = &tail[1..]
            }
        }
        if choice != 0 {
            tail = tail.get(4..).ok_or_else(invalid)?
        }
        let bytes = tail
            .split(|&v| matches!(v, 0 | 10 | 13))
            .next()
            .unwrap_or_default();
        if bytes.len() > 8192 {
            return Err(invalid());
        }
        Ok(Row {
            offset,
            bytes,
            style,
            color: if choice != 0 { 3 } else { color },
            choice: choice != 0,
        })
    }
    pub(super) fn review(
        &self,
        codec: &'static Encoding,
        first: usize,
        count: usize,
    ) -> io::Result<Vec<ReviewLine>> {
        self.attributes()
            .skip(first)
            .take(count)
            .map(|raw| {
                let row = self.row(raw)?;
                Ok(ReviewLine {
                    text: codec.decode_without_bom_handling(row.bytes).0.into_owned(),
                    encoded_len: row.bytes.len(),
                    centered: row.choice,
                    color: row.color,
                    style: row.style,
                })
            })
            .collect()
    }
    pub fn pages(&self, codec: &'static Encoding) -> io::Result<Vec<String>> {
        let mut log = std::collections::VecDeque::<String>::new();
        let mut previous = None;
        let mut consumed = 0;
        for raw in self.attributes() {
            let row = self.row(raw)?;
            consumed += row.bytes.len();
            if consumed > MAX * 2 {
                return Err(invalid());
            }
            let line = codec.decode_without_bom_handling(row.bytes).0;
            if raw.starts_with(b"w") && previous == Some(row.offset) {
                let page = log.back_mut().ok_or_else(invalid)?;
                page.push('\n');
                page.push_str(&line)
            } else {
                if log.len() == 1024 {
                    log.pop_front();
                }
                log.push_back(line.into_owned())
            }
            previous = (!row.choice).then_some(row.offset + row.bytes.len() + 2)
        }
        Ok(log.into())
    }
    /// SC3 A100 prefixes each selectable row with two full-width spaces.
    /// ABE6 writes one S record for the group, with a one-based selection.
    pub(super) fn append_choice(
        &mut self,
        codec: &'static Encoding,
        options: &[String],
        selected: usize,
        style: (i32, i32),
    ) {
        if self.saturated || selected >= options.len() {
            return;
        }
        if selected >= 9 || options.iter().any(|s| s.contains(['\r', '\n'])) {
            self.append(codec, &options[selected], style);
            return;
        }
        if self
            .write_choices(codec, options, Some((selected, style)))
            .is_err()
        {
            self.saturated = true;
        }
    }
    fn write_choices(
        &mut self,
        codec: &'static Encoding,
        options: &[String],
        selection: Option<(usize, (i32, i32))>,
    ) -> io::Result<()> {
        let (indent, _, loss) = codec.encode("　　");
        if loss || indent.len() != 4 {
            return Err(invalid());
        }
        let mut txt = Vec::new();
        let mut attrs = Vec::new();
        if let Some((index, (style, color))) = selection {
            attrs.extend_from_slice(
                format!("S{},{},{style},{color}\r\n", index + 1, self.text.len()).as_bytes(),
            );
        }
        for row in options {
            let (bytes, _, loss) = codec.encode(row);
            if loss
                || bytes.len() + 4 > 8192
                || row.contains(['\r', '\n'])
                || self.text.len() + txt.len() + bytes.len() + 6 > MAX
            {
                return Err(invalid());
            }
            if selection.is_none() {
                let offset = self.text.len() + txt.len();
                attrs.extend_from_slice(format!("S0,{offset},0,2\r\n").as_bytes());
                if self.attributes.len() + attrs.len() > MAX {
                    return Err(invalid());
                }
            }
            txt.extend_from_slice(&indent);
            txt.extend_from_slice(&bytes);
            // Each 0B row ends in 01, including the last option.
            txt.extend_from_slice(b"\r\n");
        }
        // AAC0 adds one terminator. B987 and B99E each add one.
        txt.extend_from_slice(b"\r\n");
        if selection.is_none() {
            txt.extend_from_slice(b"\r\n");
        }
        self.commit(txt, attrs);
        Ok(())
    }
    /// AD50 / 11270 emit one attribute and two text breaks. The common
    /// AAC0 / 11010 writer adds a third break without another attribute.
    pub(super) fn append_date(&mut self, codec: &'static Encoding, label: &str) {
        if self.saturated {
            return;
        }
        let (bytes, _, loss) = codec.encode(label);
        if loss {
            self.saturated = true;
            return;
        }
        let mut text = bytes.into_owned();
        text.extend_from_slice(b"\r\n\r\n\r\n");
        self.commit(text, format!("{},0,3\r\n", self.text.len()).into_bytes());
    }
    pub fn append(&mut self, codec: &'static Encoding, page: &str, style: (i32, i32)) {
        self.append_styled(codec, page, style, &[])
    }
    pub(super) fn append_styled(
        &mut self,
        codec: &'static Encoding,
        page: &str,
        mut style: (i32, i32),
        styles: &[(usize, (i32, i32))],
    ) {
        if self.saturated {
            return;
        }
        let mut txt = vec![];
        let mut attr = vec![];
        // 9FE0 initializes the header once. Subsequent 05 controls
        // only affect glyphs and future breaks.
        if let Some((0, first)) = styles.first() {
            style = *first;
        }
        let mut runs = styles.iter().peekable();
        let mut start = 0usize;
        // A2C7 / 1083A record w at the break, before the next
        // line's controls. A final 01 still creates an empty row.
        for (line_no, line) in page.split('\n').enumerate() {
            while runs.peek().is_some_and(|(at, _)| *at < start) {
                if let Some((_, next)) = runs.next() {
                    style = *next;
                }
            }
            start += line.len() + 1;
            let line = line.strip_suffix('\r').unwrap_or(line);
            let (encoded, _, loss) = codec.encode(line);
            if loss {
                self.saturated = true;
                return;
            }
            let offset = self.text.len() + txt.len();
            if line_no != 0 {
                attr.push(b'w')
            }
            attr.extend_from_slice(format!("{offset},{},{}\r\n", style.0, style.1).as_bytes());
            txt.extend_from_slice(&encoded);
            txt.extend_from_slice(b"\r\n");
        }
        txt.extend_from_slice(b"\r\n");
        self.commit(txt, attr)
    }
    fn commit(&mut self, txt: Vec<u8>, attr: Vec<u8>) {
        if self.text.len() + txt.len() > MAX || self.attributes.len() + attr.len() > MAX {
            self.saturated = true;
            return;
        }
        self.text.extend(txt);
        self.attributes.extend(attr);
        self.pending = true;
    }
    // B920 / 11E40 append unconfirmed text only to the numbered
    // snapshot. S0 records describe the preview, not a chosen option.
    pub(super) fn snapshot(
        &self,
        codec: &'static Encoding,
        page: &str,
        style: (i32, i32),
        styles: &[(usize, (i32, i32))],
        choices: &[String],
    ) -> io::Result<Self> {
        let mut copy = self.clone();
        if choices.is_empty() {
            let at = copy.attributes.len();
            if !page.is_empty() {
                copy.append_styled(codec, page, style, styles);
                if copy.attributes.len() > at {
                    copy.attributes.splice(at..at, b"S0,".iter().copied());
                    copy.attributes.extend_from_slice(b"\r\n");
                }
            }
        } else {
            copy.write_choices(codec, choices, None)?;
        }
        if copy.saturated || copy.attributes.len() > MAX {
            return Err(invalid());
        }
        Ok(copy)
    }
    // BE2A / 1234A stop before the first S0. At a choice, replay
    // the preceding question too, walking back over its w continuations.
    pub(super) fn prepare_resume(&mut self, choice: bool) -> io::Result<()> {
        let mut start = 0;
        let mut group = None;
        let mut preview = None;
        // BE2A / 1234A observe the same terminator. Trim only the
        // working copy so newly appended entries remain reachable.
        self.attributes.truncate(self.attribute_stream().len());
        for part in self.attributes.split_inclusive(|&c| matches!(c, 10 | 13)) {
            let raw = part.trim_ascii_end();
            let at = start;
            start += part.len();
            if at == 0 || raw.is_empty() {
                continue;
            }
            if raw.starts_with(b"S0,") {
                preview = Some((at, raw));
                break;
            }
            if !raw.starts_with(b"w") {
                group = Some((at, raw));
            }
        }
        // BE57 also reaches the flag check at EOF without an S0 row.
        let cutoff = if choice { group.or(preview) } else { preview };
        if let Some((at, record)) = cutoff {
            // BEED only needs the offset of the discarded group.
            let fields = match record {
                [b'S', b'0'..=b'9', b',', rest @ ..] => rest,
                _ => record,
            };
            let first = fields.split(|&b| b == b',').next().ok_or_else(invalid)?;
            let offset = std::str::from_utf8(first)
                .map_err(|_| invalid())?
                .trim()
                .parse::<usize>()
                .map_err(|_| invalid())?;
            if offset > self.text.len() {
                return Err(invalid());
            }
            if !choice && record.starts_with(b"S0,") {
                self.preview = self.text[offset..].to_vec();
            }
            self.attributes.truncate(at);
            self.text.truncate(offset);
            self.replay_tail = true;
        }
        Ok(())
    }
    pub(super) fn take_preview(&mut self, codec: &'static Encoding) -> Option<String> {
        let bytes = std::mem::take(&mut self.preview);
        let raw = bytes.strip_suffix(b"\r\n\r\n")?;
        let (text, loss) = codec.decode_without_bom_handling(raw);
        (!loss && !text.is_empty()).then(|| text.replace("\r\n", "\n"))
    }
    pub(super) fn take_replay_tail(&mut self) -> bool {
        std::mem::take(&mut self.replay_tail)
    }
    pub fn store(&self, dir: &Path, n: u8, record: &crate::slot::Slot) -> io::Result<()> {
        self.store_files(
            dir,
            &format!("save{n:02}"),
            &[
                ("txt", &self.text),
                ("atr", &self.attributes),
                ("dat", record.encoded()),
            ],
        )
    }
    pub(super) fn replace(&mut self, history: Self) {
        *self = history;
        self.pending = true;
    }
    pub(super) fn flush_pending(&mut self, dir: &Path) -> io::Result<()> {
        if !self.pending {
            return Ok(());
        }
        self.flush(dir)
    }
    pub fn flush(&mut self, dir: &Path) -> io::Result<()> {
        // A failed pair remains available in memory. Retry on the next
        // change or explicit flush, not on every idle rendering tick.
        self.pending = false;
        self.store_files(
            dir,
            "resum",
            &[("dat", &self.text), ("atr", &self.attributes)],
        )
    }
    fn store_files(&self, dir: &Path, base: &str, files: &[(&str, &[u8])]) -> io::Result<()> {
        if self.saturated {
            return Err(invalid());
        }
        std::fs::create_dir_all(dir)?;
        let stage = tempfile::tempdir_in(dir)?;
        let mut paths = vec![];
        for &(suffix, bytes) in files {
            let name = format!("{base}.{suffix}");
            let path = stage.path().join(&name);
            let mut file = std::fs::File::create_new(&path)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            let final_path = dir.join(&name);
            let previous = stage.path().join(format!("{name}.old"));
            if final_path.try_exists()? {
                std::fs::copy(&final_path, &previous)?;
            }
            paths.push((path, final_path, previous))
        }
        for (i, (src, dst, _)) in paths.iter().enumerate() {
            if let Err(e) = std::fs::rename(src, dst) {
                let mut failed = false;
                for (_, written, old) in paths[..i].iter().rev() {
                    failed |= if old.exists() {
                        std::fs::rename(old, written)
                    } else {
                        std::fs::remove_file(written)
                    }
                    .is_err();
                }
                if failed {
                    let _ = stage.keep();
                }
                return Err(e);
            }
        }
        Ok(())
    }
}
