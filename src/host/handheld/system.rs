//! Engine-owned system progress only. No Memory Stick container is opened.
use super::Player;
use crate::invalid;
use std::{
    hash::{Hash, Hasher},
    io::{self, Read, Write},
    path::Path,
};

const MAGIC: &[u8; 8] = b"KIDPSP\0\x01";
const LIMIT: usize = 8 * 1024 * 1024;
impl Player {
    pub(crate) fn attach_progress(&mut self, root: &Path) -> io::Result<()> {
        let mut hash = std::hash::DefaultHasher::new();
        // Keep the existing progress namespace independent of the configured
        // entry point. Older builds hashed the unpacked first member.
        if self.vm.member == 0 {
            self.scene.view().bytes().hash(&mut hash);
        } else {
            crate::bip::decompress(&self.scripts.read(0)?)?.hash(&mut hash);
        }
        for entry in self.scripts.entries() {
            entry.name.hash(&mut hash);
            entry.size.hash(&mut hash);
        }
        let path = root
            .join(format!("psp-{:016x}", hash.finish()))
            .join("system.bin");
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.progress_path = Some(path);
                return self.attach_slots();
            }
            Err(e) => return Err(e),
        };
        let mut data = Vec::new();
        file.take((LIMIT + 1) as u64).read_to_end(&mut data)?;
        if data.len() > LIMIT || data.len() < 208 || !data.starts_with(MAGIC) {
            return Err(invalid());
        }
        let count = crate::word(&data[8..]);
        let reads = crate::word(&data[12..]);
        if count > LIMIT / 3 || reads > LIMIT / 6 || data.len() != 208 + count * 3 + reads * 6 {
            return Err(invalid());
        }
        let mut records = std::collections::BTreeSet::new();
        for row in data[208 + count * 3..].as_chunks::<6>().0 {
            let member = crate::word(row);
            if member >= self.scripts.entries().len() {
                return Err(invalid());
            }
            records.insert((member, u16::from_le_bytes([row[4], row[5]])));
        }
        for (i, b) in data[16..80].as_chunks::<2>().0.iter().enumerate() {
            self.quick.system_words[i] = i16::from_le_bytes(*b);
            self.vm
                .registers
                .write(0x4000 + i as u16, i16::from_le_bytes(*b))?;
        }
        for (i, b) in data[80..208].as_chunks::<8>().0.iter().enumerate() {
            let bits = u64::from_le_bytes(*b);
            self.quick.system_flags[i] = bits;
            for j in 0..64 {
                self.vm
                    .registers
                    .write(0x8000 + (64 * i + j) as u16, ((bits >> j) & 1) as i16)?;
            }
        }
        for row in data[208..208 + count * 3].as_chunks::<3>().0 {
            self.progress
                .insert((row[0], u16::from_le_bytes([row[1], row[2]])));
        }
        self.read = records;
        self.progress_path = Some(path);
        self.attach_slots()
    }
    pub(super) fn store_system_progress(&mut self, pc: usize, op: u16) -> io::Result<bool> {
        self.stage_record(pc)?;
        if let Err(e) = self.write_system(None) {
            self.missing.record("BIP system progress", op, None);
            eprintln!("KID system progress unavailable: {:?}", e.kind());
            return Ok(false);
        }
        Ok(true)
    }
    pub(super) fn prepare_progress(&self) -> io::Result<tempfile::NamedTempFile> {
        let Some(path) = self.progress_path.as_ref() else {
            return Err(io::ErrorKind::NotConnected.into());
        };
        let dir = path.parent().ok_or_else(invalid)?;
        if 208 + self.progress.len() * 3 + self.read.len() * 6 > LIMIT {
            return Err(invalid());
        }
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(MAGIC)?;
        for n in [self.progress.len(), self.read.len()] {
            file.write_all(&(n as u32).to_le_bytes())?;
        }
        for v in self.quick.system_words {
            file.write_all(&v.to_le_bytes())?;
        }
        for bits in self.quick.system_flags {
            file.write_all(&bits.to_le_bytes())?;
        }
        for &(op, id) in &self.progress {
            file.write_all(&[op])?;
            file.write_all(&id.to_le_bytes())?;
        }
        for &(member, key) in &self.read {
            file.write_all(&u32::try_from(member).map_err(|_| invalid())?.to_le_bytes())?;
            file.write_all(&key.to_le_bytes())?;
        }
        file.as_file().sync_all()?;
        Ok(file)
    }
}
