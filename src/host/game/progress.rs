//! SC3 progress in Manager user storage. This is a separate format from
//! the original system file. Only positive, script-visible unlocks merge.
use super::Game;
use crate::{invalid, vm::State};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
};

const MAGIC: &[u8; 8] = b"KIDSC3\0\x01";
const FILE: &str = "sc3-progress.bin";
const ROUTES: std::ops::RangeInclusive<i32> = 200..=210;
pub(super) const GALLERY: i32 = 600;
const SYSTEM: std::ops::Range<i32> = 500..700;
const FLAGS: usize = 11 + 255;

fn keys(images: usize) -> impl Iterator<Item = i32> {
    ROUTES.chain(GALLERY..GALLERY + images.min(255) as i32)
}

#[derive(Clone, PartialEq)]
pub(super) struct Progress([u8; FLAGS.div_ceil(8)]);

impl Default for Progress {
    fn default() -> Self {
        Self([0; FLAGS.div_ceil(8)])
    }
}
impl Progress {
    fn read(dir: &Path) -> io::Result<Option<Self>> {
        let mut file = match File::open(dir.join(FILE)) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut magic = [0; 8];
        let mut record = Self::default();
        file.read_exact(&mut magic)?;
        file.read_exact(&mut record.0)?;
        if &magic != MAGIC || file.read(&mut [0])? != 0 || record.0[FLAGS / 8] >> (FLAGS % 8) != 0 {
            return Err(invalid());
        }
        Ok(Some(record))
    }
    fn collect(&mut self, state: &State, include_routes: bool, images: usize) -> io::Result<()> {
        for (i, key) in keys(images).enumerate() {
            if (include_routes || key >= GALLERY) && state.get(key)? != 0 {
                self.0[i / 8] |= 1 << (i % 8);
            }
        }
        Ok(())
    }
    fn apply(&self, state: &mut State, images: usize) -> io::Result<()> {
        self.apply_range(state, images, 0..i32::MAX)
    }
    fn apply_range(
        &self,
        state: &mut State,
        images: usize,
        range: std::ops::Range<i32>,
    ) -> io::Result<()> {
        for (i, key) in keys(images).enumerate() {
            if range.contains(&key) && self.0[i / 8] & (1 << (i % 8)) != 0 {
                state.set(key, 1)?;
            }
        }
        Ok(())
    }
    fn merge(&mut self, other: &Self) {
        for (dst, src) in self.0.iter_mut().zip(other.0) {
            *dst |= src;
        }
    }
    fn store(&mut self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("sc3-progress.lock"))?;
        lock.try_lock()?;
        let old = Self::read(dir)?;
        if let Some(record) = &old {
            self.merge(record);
            if self == record {
                return Ok(());
            }
        }
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(MAGIC)?;
        temp.write_all(&self.0)?;
        temp.as_file().sync_all()?;
        if old.is_some() {
            temp.persist(dir.join(FILE))
        } else {
            temp.persist_noclobber(dir.join(FILE))
        }
        .map_err(|e| e.error)?;
        Ok(())
    }
}
impl Game {
    pub(in crate::host) fn attach_progress(&mut self, root: &Path) -> io::Result<()> {
        let dir = root.join(self.storage_id());
        self.save_dir = Some(dir.clone());
        self.attach_preferences(&dir)?;
        self.progress = Progress::read(&dir)?.unwrap_or_default();
        self.progress
            .apply(&mut self.state, self.album.image_count())
    }
    pub(super) fn reload_progress(&mut self) -> io::Result<()> {
        // 118A0 / 184C0 advance the task PC before loading the system bank.
        // Only consult our own Manager file. A malformed record must not
        // clear the live bank or replace the last usable in-memory progress.
        let record = match &self.save_dir {
            Some(dir) => match Progress::read(dir) {
                Ok(record) => record,
                Err(e) => {
                    self.missing.record("SC3 progress read", 0x101d, None);
                    eprintln!("KID SC3 progress remains in memory: {}", e.kind());
                    return Ok(());
                }
            },
            None => Some(self.progress.clone()),
        };
        // B208 / 11728 clear 200 dwords at VM base + 0x7D0 on absence.
        // A private record only represents known unlocks. Preserve unmodelled
        // variables on that path and never reset the independent route bank.
        if let Some(record) = record {
            self.progress.merge(&record);
            self.progress
                .apply_range(&mut self.state, self.album.image_count(), SYSTEM)
        } else {
            for key in SYSTEM {
                self.state.set(key, 0)?;
            }
            Ok(())
        }
    }
    pub(super) fn commit_progress(&mut self, routes: bool) -> io::Result<()> {
        self.progress
            .collect(&self.state, routes, self.album.image_count())?;
        if let Some(dir) = &self.save_dir
            && let Err(e) = self.progress.store(dir)
        {
            self.missing.record("SC3 progress write", 0x101e, None);
            eprintln!("KID SC3 progress remains in memory: {}", e.kind());
        }
        self.progress
            .apply(&mut self.state, self.album.image_count())
    }
    pub(super) fn inherit_progress(&mut self, previous: &Game) -> io::Result<()> {
        self.progress = previous.progress.clone();
        self.progress
            .collect(&previous.state, true, previous.album.image_count())?;
        self.progress
            .apply(&mut self.state, self.album.image_count())
    }
}
