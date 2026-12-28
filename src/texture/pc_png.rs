//! PC BIP and TIM2 textures use the same cropped PNG record.
use super::{Surface, dimensions, invalid, short, word};
use std::io::Result;

pub(super) fn place(out: &mut Surface, record: &[u8], x: usize, y: usize) -> Result<()> {
    let header = record.get(..124).ok_or_else(invalid)?;
    let w = word(&header[8..]);
    let h = word(&header[12..]);
    let dx = word(&header[108..]);
    let dy = word(&header[112..]);
    let pw = word(&header[116..]);
    let ph = word(&header[120..]);
    if word(&header[24..]) != record.len()
        || pw == 0
        || ph == 0
        || x >= out.width
        || y >= out.height
        || w > out.width - x
        || h > out.height - y
        || dx >= w
        || dy >= h
        || pw > w - dx
        || ph > h - dy
    {
        return Err(invalid());
    }
    let png = &record[124..];
    if png.get(16..20) != Some(&(pw as u32).to_be_bytes())
        || png.get(20..24) != Some(&(ph as u32).to_be_bytes())
    {
        return Err(invalid());
    }
    let image = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .map_err(|_| invalid())?
        .into_rgba8();
    for (row, src) in image.as_raw().chunks_exact(pw * 4).enumerate() {
        let dst = ((y + dy + row) * out.width + x + dx) * 4;
        out.pixels[dst..dst + src.len()].copy_from_slice(src);
    }
    Ok(())
}

fn sections(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let n = word(data.get(..4)?);
    if !(5..=256).contains(&n) {
        return None;
    }
    let table = data.get(4..4 + n * 4)?;
    let at = |i: usize| word(&table[i * 4..]);
    let payload = data.get(at(n - 2)..at(n - 1))?.strip_prefix(b"EMUARC__")?;
    Some((data.get(at(0)..at(1))?, payload))
}

pub(crate) fn is_atlas(data: &[u8]) -> bool {
    sections(data).is_some()
}

/// The first plane is the base image. Additional character planes are not
/// composited without an expression selection from the script.
pub(crate) fn atlas(data: &[u8]) -> Result<Surface> {
    let (info, payload) = sections(data).ok_or_else(invalid)?;
    let n = short(info, 0)?;
    if n == 0 || n > 256 {
        return Err(invalid());
    }
    let rows = info.get(12..12 + n * 28).ok_or_else(invalid)?;
    let mut out = dimensions(short(rows, 20)?, short(rows, 22)?)?;
    for row in rows.chunks_exact(28) {
        let x = short(row, 8)?;
        let y = short(row, 10)?;
        let tile = payload.get(word(&row[24..])..).ok_or_else(invalid)?;
        if !tile.starts_with(b"PNGFILE2") || x >= out.width || y >= out.height {
            return Err(invalid());
        }
        let len = word(tile.get(24..28).ok_or_else(invalid)?);
        place(&mut out, tile.get(..len).ok_or_else(invalid)?, x, y)?;
    }
    Ok(out)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pc_png_crop_and_truncation() {
        let mut data = vec![0; 124];
        data[..8].copy_from_slice(b"PNGFILE3");
        let pixel = [17, 39, 61, 96];
        data.extend(shinki_emu_sdk::vfs::png(1, 1, &pixel).unwrap());
        let size = data.len() as u32;
        for (offset, value) in [
            (8, 2u32),
            (12, 2),
            (24, size),
            (108, 1),
            (112, 1),
            (116, 1),
            (120, 1),
        ] {
            data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        let mut out = dimensions(4, 3).unwrap();
        place(&mut out, &data, 2, 1).unwrap();
        assert!(out.pixels[..44].iter().all(|&p| p == 0));
        assert_eq!(out.pixels[44..], pixel);
        assert!(place(&mut out, &data, 3, 1).is_err());
        data[108] = 2;
        assert!(place(&mut out, &data, 0, 0).is_err());
        data[108] = 1;
        data.pop();
        assert!(place(&mut out, &data, 0, 0).is_err());
    }
}
