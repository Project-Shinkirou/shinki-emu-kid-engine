//! N 1FB47 / 1FF40 and D 24A16 / 24FE0. Keep the original record
//! read-only. User changes belong in the core's storage directory.
use super::Game;
use crate::invalid;
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
};

pub(super) struct Preferences {
    header: [u8; 2],
    names: [Vec<u8>; 2],
    tail: [u8; 2],
    effect: Option<u8>,
}

impl Preferences {
    pub(super) fn display_mode(&mut self, fullscreen: bool) {
        self.header[0] = b'0' + u8::from(fullscreen);
    }
    pub(super) fn load(source: &Path, extended: bool) -> Self {
        if source
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
            && let Ok(settings) = Self::read(&source.with_extension("ini"), extended)
        {
            return settings;
        }
        Self {
            header: *b"01",
            names: Default::default(),
            tail: if extended { *b"00" } else { *b"01" },
            effect: (!extended).then_some(1),
        }
    }
    fn read(path: &Path, extended: bool) -> io::Result<Self> {
        let mut bytes = Vec::new();
        fs::File::open(path)?.take(1025).read_to_end(&mut bytes)?;
        if bytes.len() > 1024 || bytes.len() < 6 {
            return Err(invalid());
        }
        let header = [bytes[0], bytes[1]];
        let mut rest = &bytes[2..];
        let mut names: [Vec<u8>; 2] = Default::default();
        for name in &mut names {
            let n = rest
                .iter()
                .take(32)
                .position(|b| *b == 0)
                .ok_or_else(invalid)?;
            name.extend_from_slice(&rest[..n]);
            rest = &rest[n + 1..];
        }
        if rest.len() != if extended { 2 } else { 3 }
            || !header.iter().chain(rest).all(u8::is_ascii_digit)
        {
            return Err(invalid());
        }
        let effect = rest.get(2).map(|v| v - b'0');
        if effect.is_some_and(|v| v > 2) {
            return Err(invalid());
        }
        Ok(Self {
            header,
            names,
            tail: [rest[0], rest[1]],
            effect,
        })
    }
    fn filename(extended: bool) -> &'static str {
        if extended { "sc3-3d.ini" } else { "sc3.ini" }
    }
    fn store(&self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        let path = dir.join(Self::filename(self.effect.is_none()));
        let exists = match Self::read(&path, self.effect.is_none()) {
            Ok(_) => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };
        let mut out = tempfile::NamedTempFile::new_in(dir)?;
        out.write_all(&self.header)?;
        for name in &self.names {
            out.write_all(name)?;
            out.write_all(&[0])?;
        }
        out.write_all(&self.tail)?;
        if let Some(value) = self.effect {
            out.write_all(&[b'0' + value])?;
        }
        out.as_file().sync_all()?;
        if exists {
            out.persist(path)
        } else {
            out.persist_noclobber(path)
        }
        .map_err(|e| e.error)?;
        Ok(())
    }
}
impl Game {
    pub(super) fn apply_preferences(&mut self) -> io::Result<()> {
        for (group, raw) in self.preferences.names.iter().enumerate() {
            let encoding = if self.typography.simsun {
                encoding_rs::GBK
            } else {
                self.encoding
            };
            let (name, invalid) = encoding.decode_without_bom_handling(raw);
            if !invalid && !name.is_empty() {
                let index = self
                    .typography
                    .families()
                    .position(|n| n.eq_ignore_ascii_case(&name));
                if let Some(index) = index {
                    self.typography.select(group, index);
                }
            }
        }
        if let Some(value) = self.preferences.effect {
            self.state.set(102, i32::from(value))?;
        }
        Ok(())
    }
    pub(super) fn attach_preferences(&mut self, dir: &Path) -> io::Result<()> {
        match Preferences::read(
            &dir.join(Preferences::filename(self.extended)),
            self.extended,
        ) {
            Ok(settings) => {
                self.preferences = settings;
                self.apply_preferences()?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => eprintln!("SC3 settings ignored: {}", e.kind()),
        }
        Ok(())
    }
    pub(super) fn persist_preferences(&mut self, changed_font: Option<usize>) {
        let Some(dir) = &self.save_dir else {
            return;
        };
        if let Some(group) = changed_font
            && let Some(id) = self.typography.chosen(group)
            && let Some(name) = self.typography.families().nth(id)
        {
            let encoding = if self.typography.simsun {
                encoding_rs::GBK
            } else {
                self.encoding
            };
            let (bytes, _, loss) = encoding.encode(name);
            if loss || bytes.len() >= 32 {
                eprintln!("SC3 selected font cannot be encoded in the original record");
                return;
            }
            self.preferences.names[group] = bytes.into_owned();
        }
        if !self.extended
            && let Ok(value @ 0..=2) = self.state.get(102)
        {
            self.preferences.effect = Some(value as u8);
        }
        if let Err(e) = self.preferences.store(dir) {
            eprintln!("SC3 settings remain in memory: {}", e.kind());
        }
    }
}

#[test]
fn preference_boundaries() {
    for extended in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(Preferences::filename(extended));
        let mut prefs = Preferences::load(dir.path(), extended);
        prefs.store(dir.path()).unwrap();
        let initial = fs::read(&path).unwrap();
        prefs.display_mode(true);
        prefs.names[1] = vec![b'A'; 31];
        prefs.store(dir.path()).unwrap();
        let cold = Preferences::read(&path, extended).unwrap();
        assert_eq!(cold.header[0], b'1');
        assert_eq!(cold.names, prefs.names);
        assert!(Preferences::read(&path, !extended).is_err());
        Preferences::load(dir.path(), extended)
            .store(dir.path())
            .unwrap();
        assert_eq!(fs::read(&path).unwrap(), initial);
        for bad in [vec![], vec![0; 5], vec![b'0'; 1025], vec![b'A'; 40]] {
            fs::write(&path, &bad).unwrap();
            assert!(prefs.store(dir.path()).is_err());
            assert_eq!(fs::read(&path).unwrap(), bad);
        }
    }
}
