//! Read-only SC3 and BIP banks. Keep bank-local resource numbers intact.
use super::{abi, audio::Audio, cri, image::Image};
use crate::{Archive, Kind, Payload, bip, identify, invalid, texture, waf, word};
use shinki_emu_sdk::vfs::{self, Entry, Format, ReadCache, ReadOnlyVfs};
use std::{
    cell::RefCell,
    collections::HashSet,
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::Path,
    sync::atomic::AtomicBool,
};

pub(super) static SC3: abi::VfsV1 = shinki_emu_sdk::vfs_table!(mount_sc3, sc3_tree);
pub(super) static BIP: abi::VfsV1 = shinki_emu_sdk::vfs_table!(mount_bip, bip_tree);

fn mount_sc3(root: &Path) -> io::Result<Box<dyn ReadOnlyVfs>> {
    native(root, Kind::Lnk)
}

fn mount_bip(root: &Path) -> io::Result<Box<dyn ReadOnlyVfs>> {
    native(root, Kind::Afs)
}

fn native(root: &Path, kind: Kind) -> io::Result<Box<dyn ReadOnlyVfs>> {
    let dir = vfs::DirectoryVfs::new(root)?;
    let entries = dir.entries()?;
    let prefix = loose_prefix(&entries, kind);
    let inner = mount_banks(&entries, kind, |name| dir.open(name))?;
    overlay(inner, Loose::Native(dir), prefix)
}

fn sc3_tree(tree: abi::FileTreeV1) -> io::Result<Box<dyn ReadOnlyVfs>> {
    tree_banks(tree, Kind::Lnk)
}
fn bip_tree(tree: abi::FileTreeV1) -> io::Result<Box<dyn ReadOnlyVfs>> {
    tree_banks(tree, Kind::Afs)
}

fn tree_banks(tree: abi::FileTreeV1, kind: Kind) -> io::Result<Box<dyn ReadOnlyVfs>> {
    // The VFS bridge retains the host tree throughout this browsing session.
    let tree = unsafe { vfs::FileTreeVfs::new(tree) }?;
    let entries = tree.entries()?;
    let prefix = loose_prefix(&entries, kind);
    let inner = mount_banks(&entries, kind, |name| tree.open(name))?;
    overlay(inner, Loose::Tree(tree), prefix)
}

fn loose_prefix(entries: &[Entry], kind: Kind) -> String {
    if kind != Kind::Afs {
        return String::new();
    }
    ["", "USRDIR/", "PSP_GAME/USRDIR/", "File/"]
        .into_iter()
        .find(|dir| {
            let script = format!("{dir}mac.afs");
            entries
                .iter()
                .any(|entry| entry.path.eq_ignore_ascii_case(&script))
        })
        .unwrap_or("")
        .to_owned()
}

struct Banks<R> {
    archives: Vec<RefCell<Archive<R>>>,
    // Both views have unique IDs, with the same underlying member.
    members: Vec<(usize, usize)>,
    entries: Vec<Entry>,
    cache: ReadCache,
}

fn mount_banks<R: Read + Seek + 'static>(
    entries: &[Entry],
    kind: Kind,
    open: impl Fn(&str) -> io::Result<R>,
) -> io::Result<Box<dyn ReadOnlyVfs>> {
    let prefix = if kind == Kind::Afs {
        ["", "USRDIR/", "PSP_GAME/USRDIR/", "File/"]
            .into_iter()
            .find_map(|dir| {
                let script = format!("{dir}mac.afs");
                entries
                    .iter()
                    .find(|e| e.path.eq_ignore_ascii_case(&script))
                    .map(|e| &e.path[..dir.len()])
            })
            .ok_or(io::ErrorKind::NotFound)?
    } else {
        ""
    };
    let mut names: Vec<_> = entries
        .iter()
        .filter_map(|entry| entry.path.strip_prefix(prefix))
        .collect();
    let mut banks = Banks {
        archives: vec![],
        members: vec![],
        entries: vec![],
        cache: ReadCache::default(),
    };
    let names_pc = names
        .iter()
        .any(|name| name.eq_ignore_ascii_case("bgmpc.afs"));
    names.sort();
    let mut used = HashSet::new();
    for bank in names {
        if !vfs::valid_path(bank) || bank.contains('/') {
            continue;
        }
        let path = Path::new(bank);
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !matches!(
            (kind, ext.as_str()),
            (Kind::Lnk, "lnk" | "dat") | (Kind::Afs, "afs")
        ) {
            continue;
        }
        let Some(stem) = path
            .file_stem()
            .and_then(|n| n.to_str())
            .filter(|n| vfs::valid_path(n))
        else {
            continue;
        };
        // Save and installer data can also have a .dat suffix.
        let Ok(mut archive) = open(&format!("{prefix}{bank}"))
            .map(BufReader::new)
            .and_then(Archive::parse)
        else {
            continue;
        };
        if archive.kind() != kind || archive.entries.is_empty() {
            continue;
        }
        if banks.members.len() + archive.entries.len() > abi::VFS_MAX_ENTRIES / 2 {
            return Err(invalid());
        }
        let namespace = if used.insert(stem.to_owned()) {
            stem
        } else {
            bank
        };
        let mut names = HashSet::new();
        let tiles = matches!(stem.to_ascii_lowercase().as_str(), "bg" | "ev" | "chr");
        let pc_ui = stem.eq_ignore_ascii_case("etc") && names_pc;
        for (index, item) in archive.entries.iter().enumerate() {
            let (decoded, _, bad) = encoding_rs::SHIFT_JIS.decode(&item.name);
            let mut name = decoded.replace('\\', "/");
            if bad
                || !vfs::valid_path(&name)
                || name.chars().any(char::is_control)
                || !names.insert(name.clone())
            {
                name = format!("__index_{index:06}");
                while !names.insert(name.clone()) {
                    name.push('_');
                }
            }
            let mut size = item.size;
            if item.packed && item.size >= 16 {
                let mut head = [0u8; 16];
                archive.reader.seek(SeekFrom::Start(item.offset))?;
                archive.reader.read_exact(&mut head)?;
                if head.starts_with(b"lnd\0") {
                    size = word(&head[8..]);
                }
            }
            let formats = match name
                .rsplit('.')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str()
            {
                "cps" | "prt" | "jxr" | "gim" | "tm2" | "t2p" => vec![Format::Png],
                "bip" if tiles => vec![Format::Png],
                "bip" if pc_ui && !name.eq_ignore_ascii_case("SSE.BIP") => vec![Format::Png],
                "waf" | "wav" | "ogg" | "adx" | "ahx" | "aac" => vec![Format::Wav],
                _ => vfs::formats_for(&name),
            };
            banks.members.push((banks.archives.len(), index));
            for path in [
                format!("archive/{bank}/{name}"),
                format!("logical/{namespace}/{name}"),
            ] {
                banks.entries.push(Entry {
                    id: banks.entries.len() as u64,
                    path,
                    size: size as u64,
                    formats: formats.clone(),
                });
            }
        }
        banks.archives.push(RefCell::new(archive));
    }
    if banks.members.is_empty() {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(Box::new(banks))
}

impl<R: Read + Seek> ReadOnlyVfs for Banks<R> {
    fn index(&self) -> io::Result<std::borrow::Cow<'_, [Entry]>> {
        Ok(std::borrow::Cow::Borrowed(&self.entries))
    }
    fn entries(&self) -> io::Result<Vec<Entry>> {
        Ok(self.entries.clone())
    }
    fn read(&self, id: u64, format: Format, offset: u64, dst: &mut [u8]) -> io::Result<usize> {
        let row = usize::try_from(id).map_err(|_| invalid())?;
        let meta = self.entries.get(row).ok_or_else(invalid)?;
        if format != Format::Raw && !meta.formats.contains(&format) {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let (bank, index) = self.members[row / 2];
        let mut archive = self.archives[bank].borrow_mut();
        let item = &archive.entries[index];
        if format == Format::Raw && !item.packed {
            if offset >= meta.size {
                return Ok(0);
            }
            let pos = item.offset + offset;
            let n = (meta.size - offset).min(dst.len() as u64) as usize;
            archive.reader.seek(SeekFrom::Start(pos))?;
            archive.reader.read_exact(&mut dst[..n])?;
            return Ok(n);
        }
        self.cache.read(id, format, offset, dst, || {
            let data = archive.read(index)?;
            match format {
                Format::Raw => Ok(data),
                Format::Png if meta.path.to_ascii_lowercase().ends_with(".bip") => {
                    let image = if texture::pc_png::is_atlas(&data) {
                        texture::pc_png::atlas(&data)?
                    } else {
                        let unpacked = bip::decompress(&data)?;
                        if texture::member(&unpacked, 0).is_ok_and(|s| s.starts_with(b"TIM2")) {
                            texture::tim2_member(&unpacked, 0)?
                        } else {
                            texture::tiles(&unpacked, 0)?
                        }
                    };
                    vfs::png(image.width as u32, image.height as u32, &image.pixels)
                }
                Format::Png if meta.path.to_ascii_lowercase().ends_with(".t2p") => {
                    let bytes = bip::decompress(&data)?;
                    let image = if bytes.starts_with(b"TIM2") {
                        texture::tim2(&bytes)?
                    } else {
                        texture::gim(&bytes)?
                    };
                    vfs::png(image.width as u32, image.height as u32, &image.pixels)
                }
                Format::Png if data.starts_with(b"TIM2") || data.starts_with(b"MIG.") => {
                    let image = if data.starts_with(b"TIM2") {
                        texture::tim2(&data)?
                    } else {
                        texture::gim(&data)?
                    };
                    vfs::png(image.width as u32, image.height as u32, &image.pixels)
                }
                Format::Png => {
                    let image = Image::decode(&data)?;
                    vfs::png(image.w as u32, image.h as u32, &image.rgba)
                }
                Format::Wav => audio(&data),
                Format::Utf8 => vfs::convert(format, &data),
            }
        })
    }
}

fn audio(data: &[u8]) -> io::Result<Vec<u8>> {
    let cancel = AtomicBool::new(false);
    let wave = (identify(data) == Payload::Waf)
        .then(|| waf::unpack(data))
        .transpose()?;
    let pcm = if data.starts_with(&[0x80, 0]) {
        cri::decode(data, &cancel)?
    } else {
        Audio::decode_pc(wave.as_ref().map_or(data, |w| &w.bytes), &cancel)?
    };
    let (start, end) = pcm.slice.unwrap_or((0, pcm.frames.len()));
    let frames = pcm.frames.get(start..end).ok_or_else(invalid)?;
    let frames = if let Some(wave) = wave {
        frames.get(..wave.frames).ok_or_else(invalid)?
    } else {
        frames
    };
    let samples: Vec<_> = frames
        .iter()
        .flat_map(|f| [f.left, f.right])
        .map(|v| (v * 32768.).round() as i16)
        .collect();
    vfs::wav(pcm.sample_rate, 2, &samples)
}

enum Loose {
    Native(vfs::DirectoryVfs),
    Tree(vfs::FileTreeVfs),
}

impl Loose {
    fn entries(&self) -> io::Result<Vec<Entry>> {
        match self {
            Self::Native(vfs) => vfs.entries(),
            Self::Tree(vfs) => vfs.entries(),
        }
    }

    fn open(&self, path: &str) -> io::Result<vfs::VfsReader> {
        match self {
            Self::Native(vfs) => vfs.open(path).map(vfs::VfsReader::Native),
            Self::Tree(vfs) => vfs.open(path).map(vfs::VfsReader::Tree),
        }
    }
}

enum OverlaySource {
    Inner(u64),
    Loose(String),
}

struct Overlay {
    inner: Box<dyn ReadOnlyVfs>,
    loose: Loose,
    entries: Vec<Entry>,
    sources: Vec<OverlaySource>,
    cache: ReadCache,
}

fn loose_path(relative: &str) -> Option<String> {
    let lower = relative.to_ascii_lowercase();
    if lower.starts_with(".shinki/")
        || lower.starts_with("save/")
        || lower.starts_with("savedata/")
    {
        return None;
    }
    let extension = lower
        .rsplit_once('.')
        .map(|(_, ext)| ext)
        .unwrap_or_default();
    if matches!(extension, "afs" | "lnk" | "exe" | "dll" | "dat") {
        return None;
    }
    let first = lower.split('/').next().unwrap_or_default();
    let system = matches!(
        first,
        "movie" | "bgm" | "append" | "fonts" | "font" | "system" | "chara" | "bg" | "ev"
    );
    if system || matches!(lower.as_str(), "init.bin" | "file.dir" | "key.conf") {
        Some(format!("logical/{lower}"))
    } else {
        None
    }
}

fn overlay(
    inner: Box<dyn ReadOnlyVfs>,
    loose: Loose,
    prefix: String,
) -> io::Result<Box<dyn ReadOnlyVfs>> {
    let mut entries = Vec::new();
    let mut sources = Vec::new();
    let mut seen = HashSet::new();
    for entry in inner.entries()? {
        if !seen.insert(entry.path.to_ascii_lowercase()) {
            continue;
        }
        entries.push(Entry {
            id: entries.len() as u64,
            path: entry.path,
            size: entry.size,
            formats: entry.formats,
        });
        sources.push(OverlaySource::Inner(entry.id));
    }
    for entry in loose.entries()? {
        let Some(relative) = entry.path.strip_prefix(&prefix) else {
            continue;
        };
        let Some(path) = loose_path(relative) else {
            continue;
        };
        if !seen.insert(path.to_ascii_lowercase()) {
            continue;
        }
        entries.push(Entry {
            id: entries.len() as u64,
            path: path.clone(),
            size: entry.size,
            formats: vfs::formats_for(&path),
        });
        sources.push(OverlaySource::Loose(entry.path));
    }
    Ok(Box::new(Overlay {
        inner,
        loose,
        entries,
        sources,
        cache: ReadCache::default(),
    }))
}

impl ReadOnlyVfs for Overlay {
    fn entries(&self) -> io::Result<Vec<Entry>> {
        Ok(self.entries.clone())
    }

    fn index(&self) -> io::Result<std::borrow::Cow<'_, [Entry]>> {
        Ok(std::borrow::Cow::Borrowed(&self.entries))
    }

    fn read(&self, id: u64, format: Format, offset: u64, dst: &mut [u8]) -> io::Result<usize> {
        let row = usize::try_from(id).map_err(|_| invalid())?;
        let entry = self.entries.get(row).ok_or_else(invalid)?;
        if format != Format::Raw && !entry.formats.contains(&format) {
            return Err(io::ErrorKind::Unsupported.into());
        }
        match &self.sources[row] {
            OverlaySource::Inner(inner_id) => self.inner.read(*inner_id, format, offset, dst),
            OverlaySource::Loose(relative) => {
                if format == Format::Raw {
                    if offset >= entry.size {
                        return Ok(0);
                    }
                    let want = entry.size.saturating_sub(offset).min(dst.len() as u64) as usize;
                    let mut file = self.loose.open(relative)?;
                    file.seek(SeekFrom::Start(offset))?;
                    let mut read = 0;
                    while read < want {
                        let count = file.read(&mut dst[read..want])?;
                        if count == 0 {
                            break;
                        }
                        read += count;
                    }
                    if read == 0 {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                    return Ok(read);
                }
                self.cache.read(id, format, offset, dst, || {
                    if entry.size > vfs::MAX_RESOURCE_BYTES as u64 {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    let mut bytes = vec![0; entry.size as usize];
                    self.loose.open(relative)?.read_exact(&mut bytes)?;
                    vfs::convert(format, &bytes)
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn browser(api: &abi::CoreApi, root: &Path) -> vfs::Browser {
        // Both tables and their callbacks are statically linked for these tests.
        unsafe {
            let table = api
                .table::<abi::VfsV1>(abi::VFS_EXTENSION, abi::VfsV1::HEADER)
                .unwrap()
                .unwrap();
            vfs::Browser::open(table, root).unwrap()
        }
    }

    #[test]
    #[ignore = "requires local SC3 and BIP game directories"]
    fn media_samples() {
        for (api, var) in [
            (&super::super::API, "KID_SC3_ROOT"),
            (&super::super::BIP_API, "KID_BIP_ROOT"),
        ] {
            let root = std::env::var_os(var).unwrap();
            let fs = browser(api, Path::new(&root));
            let entries = fs.entries().unwrap();
            eprintln!("{var}: {} entries", entries.len());
            for (fmt, magic) in [(Format::Png, b"\x89PNG"), (Format::Wav, b"RIFF")] {
                let file = entries
                    .iter()
                    .find(|e| {
                        e.path.starts_with("archive/") && e.size > 128 && e.formats.contains(&fmt)
                    })
                    .unwrap();
                let mut buf = [0; 4];
                assert_eq!(
                    fs.read(file.id, Format::Raw, file.size - 4, &mut buf)
                        .unwrap(),
                    4
                );
                assert_eq!(fs.read(file.id, fmt, 0, &mut buf).unwrap(), 4);
                assert_eq!(&buf, magic);
            }
        }
    }

    #[test]
    #[ignore = "requires local PC BIP resources"]
    fn pc_startup_banks() {
        let root = std::env::var_os("KID_BIP_ROOT").unwrap();
        let fs = browser(&super::super::BIP_API, Path::new(&root));
        let entries = fs.entries().unwrap();
        for name in [
            "etc/KID_LOGO.T2P",
            "etc/TT_BG0.T2P",
            "etc/TT_BG1.T2P",
            "etc/TITLE.BIP",
            "etc/OPTION.BIP",
            "etc/TEXT.BIP",
            "bg/BG_00.BIP",
            "chr/CHR_99.BIP",
            "ev/EV_PR01A.BIP",
        ] {
            let file = entries
                .iter()
                .find(|e| e.path == format!("logical/{name}"))
                .unwrap();
            let mut bytes = [0; 24];
            assert_eq!(
                fs.read(file.id, Format::Png, 0, &mut bytes).unwrap(),
                24,
                "{name}"
            );
            assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
            let w = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
            let h = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
            eprintln!("{name}: {w} x {h}");
            if name == "etc/KID_LOGO.T2P" {
                assert_eq!((w, h), (640, 480));
            }
        }
    }

    #[test]
    fn vfs_direct_tim2_thumbnail() {
        let mut bytes = vec![0u8; 68];
        bytes[..4].copy_from_slice(b"TIM2");
        bytes[6] = 1;
        bytes[16] = 52;
        bytes[24] = 4;
        bytes[28] = 48;
        bytes[35] = 3;
        bytes[36] = 1;
        bytes[38] = 1;
        bytes[64..].copy_from_slice(&[7, 8, 9, 128]);
        assert_eq!(texture::tim2(&bytes).unwrap().pixels, [7, 8, 9, 255]);
        bytes[24] = 3;
        assert!(texture::tim2(&bytes).is_err());
    }

    #[test]
    fn lnk_logical_size_ranges_and_invalid_names() {
        let temp = tempfile::tempdir().unwrap();
        let mut data = vec![0; 16 + 2 * 32];
        data[..4].copy_from_slice(b"LNK\0");
        data[4] = 2;
        data[20] = 6;
        data[24..28].copy_from_slice(b"../x");
        data[48] = 3;
        data[52] = 41;
        data[56..61].copy_from_slice(b"b.txt");
        data.extend_from_slice(b"abc");
        let mut header = [0; 16];
        header[..4].copy_from_slice(b"lnd\0");
        header[8] = 3;
        data.extend_from_slice(&header);
        data.extend_from_slice(b"\x02xyz");
        std::fs::write(temp.path().join("script.dat"), data).unwrap();
        let fs = browser(&super::super::API, temp.path());
        let entries = fs.entries().unwrap();
        assert_eq!(entries.len(), 4);
        assert!(entries.iter().all(|e| vfs::valid_path(&e.path)));
        assert_eq!(entries[3].path, "logical/script/b.txt");
        assert_eq!(entries[3].size, 3);
        let mut out = [0; 2];
        for (id, expected) in [(0, b"bc"), (1, b"bc"), (2, b"yz"), (3, b"yz")] {
            assert_eq!(fs.read(id, Format::Raw, 1, &mut out).unwrap(), 2);
            assert_eq!(&out, expected);
            assert_eq!(fs.read(id, Format::Raw, u64::MAX, &mut out).unwrap(), 0);
        }
        assert!(fs.read(4, Format::Raw, 0, &mut out).is_err());
        assert!(fs.read(0, Format::Png, 0, &mut out).is_err());
        assert!(mount_bip(temp.path()).is_err());
    }

    #[test]
    fn afs_unnamed_psp_member() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("PSP_GAME/USRDIR");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(
            base.join("mac.afs"),
            b"AFS\0\x01\0\0\0\x10\0\0\0\x03\0\0\0abc",
        )
        .unwrap();
        let fs = browser(&super::super::BIP_API, temp.path());
        assert_eq!(fs.entries().unwrap()[1].path, "logical/mac/__index_000000");
        let mut buf = [0; 3];
        assert_eq!(fs.read(0, Format::Raw, 0, &mut buf).unwrap(), 3);
        assert_eq!(buf, *b"abc");
        assert!(mount_sc3(temp.path()).is_err());
    }
}
