pub mod save;
use crate::{LIMIT, Result, invalid, word};
/// Length-prefixed LZSS used in BIP and T2P members. The ring is local
/// to one member, including zero-filled history before the first output.
pub fn decompress(src: &[u8]) -> Result<Vec<u8>> {
    let size = word(src.get(..4).ok_or_else(invalid)?);
    if size > LIMIT {
        return Err(invalid());
    }
    let mut input = src[4..].iter().copied();
    let mut next = || input.next().ok_or_else(invalid);
    let mut ring = [0u8; 4096];
    let mut pos = 4096 - 18;
    let mut out = Vec::with_capacity(size);
    while out.len() < size {
        let flags = next()?;
        for bit in 0..8 {
            if out.len() == size {
                break;
            }
            let lo = next()?;
            let (mut offset, count) = if flags & (1 << bit) != 0 {
                (None, 1)
            } else {
                let hi = next()? as usize;
                (Some((hi & 240) << 4 | lo as usize), (hi & 15) + 3)
            };
            if count > size - out.len() {
                return Err(invalid());
            }
            for _ in 0..count {
                let byte = match offset.as_mut() {
                    None => lo,
                    Some(index) => {
                        let b = ring[*index];
                        *index = (*index + 1) & 4095;
                        b
                    }
                };
                out.push(byte);
                ring[pos] = byte;
                pos = (pos + 1) & 4095;
            }
        }
    }
    Ok(out)
}
/// Aligned command stream followed by a sentinel and byte-addressed strings.
/// Offsets are absolute within the decompressed member. References need not
/// occur in the same order as the strings.
pub struct Scene<'a> {
    data: &'a [u8],
    text: usize,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Message<'a> {
    pub pc: usize,
    pub flags: u32,
    pub id: u32,
    pub bytes: &'a [u8],
}
// A writable table may itself acquire an eight-byte FF run. Only inspect
// the separator in the original member, then keep the allocation fixed.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SceneBuffer {
    data: std::sync::Arc<Vec<u8>>,
    text: usize,
}
impl SceneBuffer {
    pub(crate) fn new(data: Vec<u8>) -> Result<Self> {
        let text = Scene::parse(&data)?.text;
        Ok(Self {
            data: data.into(),
            text,
        })
    }
    pub(crate) fn view(&self) -> Scene<'_> {
        Scene {
            data: &self.data,
            text: self.text,
        }
    }
    pub(crate) fn write(&mut self, offset: usize, bytes: &[u8]) -> Result<()> {
        let end = offset
            .checked_add(bytes.len())
            .filter(|&end| end <= self.data.len())
            .ok_or_else(invalid)?;
        std::sync::Arc::make_mut(&mut self.data)[offset..end].copy_from_slice(bytes);
        Ok(())
    }
}

impl<'a> Scene<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self> {
        let end = data
            .windows(8)
            .step_by(4)
            .position(|v| v == [255; 8])
            .ok_or_else(invalid)?
            * 4;
        if end < 4 {
            return Err(invalid());
        }
        Ok(Self {
            data,
            text: end + 8,
        })
    }
    pub(crate) fn bytes(&self) -> &'a [u8] {
        self.data
    }
    pub fn commands(&self) -> &'a [u8] {
        &self.data[..self.text - 8]
    }
    pub fn string(&self, pos: usize) -> Result<&'a [u8]> {
        if pos < self.text {
            return Err(invalid());
        }
        let bytes = self.data.get(pos..).ok_or_else(invalid)?;
        Ok(&bytes[..bytes.iter().position(|&v| v == 0).ok_or_else(invalid)?])
    }
    /// Diagnostic inventory only. Scanning aligned candidates does not prove
    /// reachability or replace command dispatch.
    pub fn messages(&self) -> impl Iterator<Item = Message<'a>> + '_ {
        self.commands()
            .windows(12)
            .step_by(4)
            .enumerate()
            .filter_map(|(i, w)| {
                if w[0] != 0x61 {
                    return None;
                }
                let bytes = self.string(word(&w[4..])).ok()?;
                Some(Message {
                    pc: i * 4,
                    flags: word(w) as u32 >> 8,
                    id: word(&w[8..]) as u32,
                    bytes,
                })
            })
    }
}
