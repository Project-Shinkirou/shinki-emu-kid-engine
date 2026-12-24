//! Static data only. Resolve guest addresses within an initialized PE32
//! section without loading the companion executable into the process.
use crate::word;
use std::{io::Read, path::Path};
pub(super) fn value(d: &[u8], at: usize) -> Option<usize> {
    Some(word(d.get(at..at.checked_add(4)?)?))
}
fn short(d: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(d.get(at..at + 2)?.try_into().ok()?) as usize)
}
pub(super) fn find<T>(root: &Path, parse: impl Fn(&[u8], usize) -> Option<T>) -> Option<T> {
    scan(root, |_, data, va| parse(data, va))
}

pub(super) fn select(source: &Path, startup: &[u8], sub: &[u8]) -> Option<std::path::PathBuf> {
    scan(source, |path, data, _| {
        let contains = |name: &[u8]| {
            !name.is_empty()
                && data
                    .split(|&b| b == 0)
                    .any(|part| part.eq_ignore_ascii_case(name))
        };
        (contains(startup) && contains(sub)).then(|| path.to_owned())
    })
}

fn scan<T>(root: &Path, parse: impl Fn(&Path, &[u8], usize) -> Option<T>) -> Option<T> {
    let mut paths: Vec<_> = if root.is_file() {
        vec![root.to_owned()]
    } else {
        std::fs::read_dir(root)
            .ok()?
            .flatten()
            .filter(|e| {
                e.file_type().is_ok_and(|t| t.is_file())
                    && e.path()
                        .extension()
                        .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
            })
            .map(|e| e.path())
            .collect()
    };
    paths.sort();
    for path in paths {
        let Ok(file) = std::fs::File::open(&path) else {
            continue;
        };
        let mut bytes = Vec::new();
        if file.take(16 * 1024 * 1024).read_to_end(&mut bytes).is_ok()
            && let Some(catalog) = from_pe(&bytes, &|data, va| parse(&path, data, va))
        {
            return Some(catalog);
        }
    }
    None
}
fn from_pe<T>(file: &[u8], parse: &impl Fn(&[u8], usize) -> Option<T>) -> Option<T> {
    if !file.starts_with(b"MZ") {
        return None;
    }
    let pe = value(file, 60)?;
    let header = file.get(pe..)?;
    if !header.starts_with(b"PE\0\0") || short(header, 24)? != 0x10b {
        return None;
    }
    let image_base = value(header, 52)?;
    let sections = header.get(24 + short(header, 20)?..)?;
    for section in sections.as_chunks::<40>().0.iter().take(short(header, 6)?) {
        if !section.starts_with(b".data\0") {
            continue;
        }
        let start = value(section, 20)?;
        let d = file.get(start..start.checked_add(value(section, 16)?)?)?;
        let va = image_base.checked_add(value(section, 12)?)?;
        if let Some(result) = parse(d, va) {
            return Some(result);
        }
    }
    None
}

// Both renderer variants place consecutive (effect, restart, end) triples
// after this diagnostic. The first zero triple terminates the directory.
// Offsets describe DirectSound PCM bytes, not compressed archive offsets.
#[derive(Default)]
pub(super) struct EffectTables {
    pub ranges: std::collections::BTreeMap<usize, (usize, usize)>,
    pub light: Option<[u8; 64]>,
}

pub(super) fn effect_tables(root: &Path) -> EffectTables {
    const MARK: &[u8] = b"Load Pic load error\n\0\0\0\0\0\0\0\0";
    find(root, |data, _| {
        let at = data.windows(MARK.len()).position(|s| s == MARK)? + MARK.len();
        let mut result = std::collections::BTreeMap::new();
        for (i, row) in data[at..].as_chunks::<12>().0.iter().take(1001).enumerate() {
            let id = value(row, 0)?;
            let start = value(row, 4)?;
            let end = value(row, 8)?;
            if (id, start, end) == (0, 0, 0) {
                // One padding dword precedes the strip of four rectangles.
                // The first two coordinates account for the remaining zeros.
                let pos = at + i * 12 + 4;
                let light = data
                    .get(pos..pos + 64)
                    .and_then(|bytes| bytes.try_into().ok());
                return (!result.is_empty()).then_some(EffectTables {
                    ranges: result,
                    light,
                });
            }
            if id > 999 || start >= end || result.insert(id, (start, end)).is_some() {
                return None;
            }
        }
        None
    })
    .unwrap_or_default()
}

/// D 24A29 / B90A. The companion INI is a binary record, not text.
/// Windowed mode uses the desktop depth. Manager supplies RGBA8.
pub(super) fn pixel_mode(source: &Path, extended: bool) -> super::super::image::PixelMode {
    use super::super::image::PixelMode;
    if !extended {
        return PixelMode::Classic;
    }
    // The emulated device supports subtraction. The upload profile allows
    // comparison with devices that lack the original 0x200 operation bit.
    let subtract = std::env::var_os("KID_ENGINE_SC3_BLEND").is_none_or(|v| v != "upload");
    let mut header = [0; 2];
    if source
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        && std::fs::File::open(source.with_extension("ini"))
            .and_then(|mut f| f.read_exact(&mut header))
            .is_ok()
        && header[0] == b'1'
        && header[1].is_ascii_digit()
    {
        // Both opaque 16-bit formats are available in the CPU renderer.
        PixelMode::color16(
            &[[0x7c00, 0x03e0, 0x001f], [0xf800, 0x07e0, 0x001f]],
            subtract,
        )
    } else {
        PixelMode::Argb8888 { subtract }
    }
}
