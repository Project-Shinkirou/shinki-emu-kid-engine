use super::{Result, invalid, word};
/// Borrow the three offset-delimited regions without assuming a text encoding.
pub struct Script<'a> {
    labels: &'a [u8],
    code: &'a [u8],
    text_index: &'a [u8],
    tail: &'a [u8],
}
fn offsets(d: &[u8]) -> impl ExactSizeIterator<Item = usize> + '_ {
    d.as_chunks::<4>().0.iter().map(|v| word(v))
}
impl<'a> Script<'a> {
    pub fn parse(d: &'a [u8]) -> Result<Self> {
        if d.len() < 16 || !d.starts_with(b"SC3\0") {
            return Err(invalid());
        }
        let start = word(&d[12..]);
        let end = word(&d[4..]);
        let tail = word(&d[8..]);
        if start < 16
            || start > end
            || end > tail
            || tail > d.len()
            || !start.is_multiple_of(4)
            || !(tail - end).is_multiple_of(4)
        {
            return Err(invalid());
        }
        let labels = &d[12..start];
        let text_index = &d[end..tail];
        if offsets(labels).any(|v| !(start..=end).contains(&v))
            || offsets(text_index).any(|v| !(tail..d.len()).contains(&v))
        {
            return Err(invalid());
        }
        Ok(Self {
            labels,
            code: &d[start..end],
            text_index,
            tail: &d[tail..],
        })
    }
    /// The label directory mixes executable blocks, filenames, jump tables
    /// and sprite geometry. Duplicate labels share one bounded span.
    pub fn block(&self, id: usize) -> Option<&'a [u8]> {
        let start = self.label(id)?;
        let base = self.code_base();
        let end = offsets(self.labels)
            .filter(|&p| p > start + base)
            .min()
            .map_or(self.code.len(), |p| p - base);
        self.code.get(start..end)
    }
    pub fn label_count(&self) -> usize {
        self.labels.len() / 4
    }
    pub fn text_count(&self) -> usize {
        self.text_index.len() / 4
    }
    pub(crate) fn code_base(&self) -> usize {
        12 + self.labels.len()
    }
    pub(crate) fn text_address(&self, id: usize) -> Option<usize> {
        offsets(self.text_index).nth(id)
    }
    pub(crate) fn label_address(&self, id: usize) -> Option<usize> {
        offsets(self.labels).nth(id)
    }
    /// End labels yield an empty slice. The index table is never executable.
    pub fn code_from(&self, label: usize) -> Option<&'a [u8]> {
        let pos = self.label_address(label)?;
        self.code.get(pos - self.code_base()..)
    }
    /// Bytes from a text reference onward, not a length-delimited string.
    pub fn text_from(&self, id: usize) -> Option<&'a [u8]> {
        let pos = self.text_address(id)?;
        self.tail.get(pos - self.tail_base()..)
    }
}
impl<'a> Script<'a> {
    pub fn code(&self) -> &'a [u8] {
        self.code
    }
    pub fn label(&self, id: usize) -> Option<usize> {
        self.code_from(id).map(|r| self.code.len() - r.len())
    }
    fn tail_base(&self) -> usize {
        self.code_base() + self.code.len() + self.text_index.len()
    }
    fn names(&self) -> Option<&'a [u8]> {
        let end = offsets(self.text_index)
            .next()
            .or_else(|| self.tail.get(..4).map(word))?
            .checked_sub(self.tail_base())?;
        if !end.is_multiple_of(4) {
            return None;
        }
        self.tail.get(..end)
    }
    pub fn resource(&self, id: usize) -> Option<&'a [u8]> {
        let names = self.names()?;
        let p = offsets(names).nth(id)?.checked_sub(self.tail_base())?;
        if p < names.len() {
            return None;
        }
        let bytes = self.tail.get(p..)?;
        let end = bytes.iter().position(|&v| v == 0)?;
        Some(&bytes[..end])
    }
    pub fn conversation(&self, id: usize) -> Option<&'a [u8]> {
        let mut it = offsets(self.text_index);
        let p = it.nth(id)?.checked_sub(self.tail_base())?;
        let q = it
            .next()
            .or_else(|| offsets(self.names()?).next())
            .map_or(Some(self.tail.len()), |x| x.checked_sub(self.tail_base()))?;
        self.tail.get(p..q)
    }
}
