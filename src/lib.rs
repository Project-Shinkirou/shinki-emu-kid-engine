use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
type Result<T> = io::Result<T>;
fn word(d: &[u8]) -> usize {
    u32::from_le_bytes(d[..4].try_into().unwrap()) as usize
}
const LIMIT: usize = 128 * 1024 * 1024;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Lnk,
    Afs,
}
#[derive(Debug)]
pub struct Entry {
    pub name: Vec<u8>,
    offset: u64,
    pub size: usize,
    pub packed: bool,
}
pub struct Archive<R = File> {
    reader: R,
    kind: Kind,
    entries: Vec<Entry>,
}
impl Archive<File> {
    pub fn open(p: impl AsRef<Path>) -> Result<Self> {
        Self::parse(File::open(p)?)
    }
}
impl<R: Read + Seek> Archive<R> {
    pub fn kind(&self) -> Kind {
        self.kind
    }
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }
    pub fn parse(mut reader: R) -> Result<Self> {
        let len = reader.seek(SeekFrom::End(0))?;
        reader.rewind()?;
        let mut h = [0; 8];
        reader.read_exact(&mut h)?;
        let (kind, header, stride) = match &h[..4] {
            b"LNK\0" => (Kind::Lnk, 16, 32),
            b"AFS\0" => (Kind::Afs, 8, 8),
            _ => return Err(invalid()),
        };
        let n = word(&h[4..]);
        if n > 262144 {
            return Err(invalid());
        }
        let end = (header + n * stride) as u64;
        if end > len {
            return Err(invalid());
        }
        reader.seek(SeekFrom::Start(header as u64))?;
        let mut entries = Vec::with_capacity(n);
        let name = |a: &[u8]| a.split(|&x| x == 0).next().unwrap_or_default().to_vec();
        for _ in 0..n {
            let mut row = [0; 32];
            reader.read_exact(&mut row[..stride])?;
            let mut offset = word(&row) as u64;
            let mut size = word(&row[4..]);
            let mut packed = false;
            if kind == Kind::Lnk {
                offset += end;
                packed = size & 1 != 0;
                size >>= 1;
            }
            if offset + size as u64 > len || (size > 0 && offset < end) {
                return Err(invalid());
            }
            entries.push(Entry {
                name: name(&row[8..]),
                offset,
                size,
                packed,
            });
        }
        if kind == Kind::Afs && n > 0 {
            let first = entries
                .iter()
                .filter(|e| e.size > 0)
                .map(|e| e.offset)
                .min()
                .unwrap_or(len);
            if first >= end + 8 {
                for pos in [end, first - 8] {
                    reader.seek(SeekFrom::Start(pos))?;
                    reader.read_exact(&mut h)?;
                    let table = word(&h) as u64;
                    if table == 0 {
                        continue;
                    }
                    if table < end || table + 48 * n as u64 > len {
                        return Err(invalid());
                    }
                    reader.seek(SeekFrom::Start(table))?;
                    for e in &mut entries {
                        let mut record = [0; 48];
                        reader.read_exact(&mut record)?;
                        e.name = name(&record[..32]);
                    }
                    break;
                }
            }
        }
        Ok(Self {
            reader,
            kind,
            entries,
        })
    }
    pub fn read(&mut self, index: usize) -> Result<Vec<u8>> {
        let e = self.entries.get(index).ok_or_else(invalid)?;
        if e.size > LIMIT {
            return Err(invalid());
        }
        self.reader.seek(SeekFrom::Start(e.offset))?;
        let mut data = vec![0; e.size];
        self.reader.read_exact(&mut data)?;
        if e.packed && data.starts_with(b"lnd\0") {
            if data.len() < 16 {
                return Err(invalid());
            }
            return unpack(&data[16..], word(&data[8..]));
        }
        Ok(data)
    }
}
pub fn unpack(mut src: &[u8], size: usize) -> Result<Vec<u8>> {
    if size > LIMIT {
        return Err(invalid());
    }
    fn byte(s: &mut &[u8]) -> Result<usize> {
        let (v, tail) = s.split_first().ok_or_else(invalid)?;
        *s = tail;
        Ok(*v as usize)
    }
    let mut out = Vec::with_capacity(size);
    while out.len() < size {
        let c = byte(&mut src)?;
        let left = size - out.len();
        match c >> 6 {
            0 | 3 => {
                let mut n = (c & 31) + if c < 64 { 1 } else { 2 };
                if c & 32 != 0 {
                    n += byte(&mut src)? << 5
                }
                if n > left {
                    return Err(invalid());
                }
                if c < 64 {
                    let (a, b) = src.split_at_checked(n).ok_or_else(invalid)?;
                    out.extend_from_slice(a);
                    src = b
                } else {
                    out.resize(out.len() + n, byte(&mut src)? as u8)
                }
            }
            1 => {
                let n = (c & 63) + 2;
                let count = byte(&mut src)? + 1;
                if count * n > left {
                    return Err(invalid());
                }
                let (a, b) = src.split_at_checked(n).ok_or_else(invalid)?;
                src = b;
                for _ in 0..count {
                    out.extend_from_slice(a)
                }
            }
            _ => {
                let n = ((c >> 2) & 15) + 2;
                let distance = ((c & 3) << 8) + byte(&mut src)? + 1;
                if distance > out.len() || n > left {
                    return Err(invalid());
                }
                for _ in 0..n {
                    out.push(out[out.len() - distance])
                }
            }
        }
    }
    Ok(out)
}

pub mod sc3;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Ord, PartialOrd)]
pub enum Payload {
    Sc3,
    JpegXr,
    Cps,
    Prt,
    Adts,
    Waf,
    Ogg,
    Other,
}
pub fn identify(d: &[u8]) -> Payload {
    match d {
        [b'S', b'C', b'3', 0, ..] => Payload::Sc3,
        [b'I', b'I', 188, 1, ..] => Payload::JpegXr,
        [b'C', b'P', b'S', 0, ..] => Payload::Cps,
        [b'P', b'R', b'T', 0, ..] => Payload::Prt,
        [b'O', b'g', b'g', b'S', ..] => Payload::Ogg,
        [a, b, c, 0, ..] if [*a, *b, *c].eq_ignore_ascii_case(b"WAF") => Payload::Waf,
        [255, x, _, a, b, c, _, ..]
            if x & 0xf6 == 0xf0
                && (7..=d.len()).contains(
                    &(((a & 3) as usize) << 11 | (*b as usize) << 3 | (*c as usize) >> 5),
                ) =>
        {
            Payload::Adts
        }
        _ => Payload::Other,
    }
}
pub mod bip;
#[cfg(windows)]
mod host;
pub mod psmf;
pub mod scene;
pub mod slot;
pub mod texture;
pub mod vm;
pub mod waf;
