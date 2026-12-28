use crate::{Result, invalid, word};
pub(crate) mod pc_png;

/// Unpremultiplied RGBA. External archive indices and texture variants are
/// resolved before calling these decoders.
pub struct Surface {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}
fn short(data: &[u8], at: usize) -> Result<usize> {
    Ok(u16::from_le_bytes(
        data.get(at..at + 2)
            .ok_or_else(invalid)?
            .try_into()
            .unwrap(),
    ) as usize)
}
fn dimensions(w: usize, h: usize) -> Result<Surface> {
    if w == 0 || h == 0 || w > 4096 || h > 4096 {
        return Err(invalid());
    }
    Ok(Surface {
        width: w,
        height: h,
        pixels: vec![0; w * h * 4],
    })
}
fn pixel(p: &[u8], offset: usize) -> Result<&[u8]> {
    p.get(offset..offset + 4).ok_or_else(invalid)
}
fn prt_plane(data: &[u8], w: usize, h: usize, bpp: usize) -> Result<(&[u8], usize)> {
    let offset = short(data, 10)?;
    if offset < 20 || w == 0 || h == 0 || w > 4096 || h > 4096 {
        return Err(invalid());
    }
    let stride = (w * bpp).next_multiple_of(4);
    Ok((
        data.get(offset..offset + stride * h).ok_or_else(invalid)?,
        stride,
    ))
}

/// N 1DF27 / D 23CA7 use the index bytes directly, even with a
/// non-grayscale palette. Ignore padding and the optional opacity tail.
pub(crate) fn prt_mask(data: &[u8], w: usize, h: usize) -> Result<impl Iterator<Item = u8> + '_> {
    if !data.starts_with(b"PRT\0")
        || short(data, 6)? != 8
        || short(data, 12)? != w
        || short(data, 14)? != h
    {
        return Err(invalid());
    }
    let (pixels, stride) = prt_plane(data, w, h, 1)?;
    Ok(pixels
        .chunks_exact(stride)
        .rev()
        .flat_map(move |row| row[..w].iter().copied()))
}

/// Plain PC image data only. N 1DA12 / D 238E2 read the palette
/// and color offsets independently. Color rows are bottom-up and padded
/// to a dword. D 23ABB copies the separate alpha plane top-down.
pub fn prt(data: &[u8]) -> Result<Surface> {
    if !data.starts_with(b"PRT\0") || data.len() < 20 {
        return Err(invalid());
    }
    let depth = short(data, 6)?;
    let palette_at = short(data, 8)?;
    let color_at = short(data, 10)?;
    let w = short(data, 12)?;
    let h = short(data, 14)?;
    let alpha = short(data, 16)? != 0;
    let bpp = match depth {
        8 => 1,
        24 => 3,
        _ => return Err(std::io::ErrorKind::Unsupported.into()),
    };
    let (colors, stride) = prt_plane(data, w, h, bpp)?;
    let end = color_at + colors.len();
    let palette = if depth == 8 {
        if palette_at < 20 || palette_at + 1024 > color_at {
            return Err(invalid());
        }
        Some(
            data.get(palette_at..palette_at + 1024)
                .ok_or_else(invalid)?,
        )
    } else {
        None
    };
    let opacity = if alpha {
        Some(data.get(end..end + w * h).ok_or_else(invalid)?)
    } else {
        None
    };
    let mut out = dimensions(w, h)?;
    for (y, row) in colors.chunks_exact(stride).rev().enumerate() {
        for x in 0..w {
            let bgr = if let Some(table) = palette {
                let start = usize::from(row[x]) * 4;
                &table[start..start + 3]
            } else {
                &row[3 * x..3 * x + 3]
            };
            let i = y * w + x;
            out.pixels[4 * i..4 * i + 4].copy_from_slice(&[
                bgr[2],
                bgr[1],
                bgr[0],
                opacity.map_or(255, |a| a[i]),
            ]);
        }
    }
    Ok(out)
}

/// PSP byte swizzling uses 16-byte-wide blocks of eight rows.
fn address(x: usize, y: usize, stride: usize) -> usize {
    (y / 8) * stride * 8 + (x / 16) * 128 + (y % 8) * 16 + x % 16
}
fn indexed<'a>(data: &[u8], position: usize, colors: &'a [u8]) -> Result<&'a [u8]> {
    pixel(
        colors,
        *data.get(position).ok_or_else(invalid)? as usize * 4,
    )
}
pub fn gim(data: &[u8]) -> Result<Surface> {
    gim_bitmap(data, false)
}

// Atlas source rectangles can address the last full swizzle tile.
// Ordinary images still use the declared logical height.
pub(crate) fn gim_bitmap(data: &[u8], include_tile: bool) -> Result<Surface> {
    if !data.starts_with(b"MIG.00.1PSP") {
        return Err(invalid());
    }
    let mut at = 16;
    let mut bitmap = None;
    let mut palette = None;
    while at < data.len() {
        if data.len() - at < 16 && data[at..].iter().all(|&b| b == 0) {
            break;
        }
        let header = data.get(at..at + 16).ok_or_else(invalid)?;
        let size = word(&header[4..]);
        let step = word(&header[8..]);
        let inner = word(&header[12..]);
        if size < 16
            || step < 16
            || step > size
            || size > data.len() - at
            || inner < 16
            || inner > size
        {
            return Err(invalid());
        }
        let kind = short(header, 0)?;
        if kind == 4 || kind == 5 {
            let d = &data[at + inner..at + size];
            if d.len() < 48 {
                return Err(invalid());
            }
            let start = word(&d[28..]);
            let stop = word(&d[32..]);
            let bytes = d.get(start..stop).ok_or_else(invalid)?;
            if kind == 4 {
                bitmap = Some((d, bytes))
            } else if short(d, 4)? == 3 {
                palette = Some(bytes)
            }
        }
        at += step;
    }
    let (info, raw) = bitmap.ok_or_else(invalid)?;
    let width = short(info, 8)?;
    let height = short(info, 10)?;
    let bpp = match short(info, 4)? {
        3 => 4,
        5 => 1,
        _ => return Err(invalid()),
    };
    let line = (width * bpp).next_multiple_of(16);
    let layout = short(info, 6)?;
    let padded = height.next_multiple_of(8);
    let rows = if include_tile && layout == 1 && raw.len() == line * padded {
        padded
    } else {
        height
    };
    let mut out = dimensions(width, rows)?;
    for y in 0..out.height {
        for x in 0..out.width {
            let pos = match layout {
                0 => y * line + x * bpp,
                1 => address(x * bpp, y, line),
                _ => return Err(invalid()),
            };
            let rgba = if bpp == 4 {
                pixel(raw, pos)?
            } else {
                indexed(raw, pos, palette.ok_or_else(invalid)?)?
            };
            let dst = (y * out.width + x) * 4;
            out.pixels[dst..dst + 4].copy_from_slice(rgba);
        }
    }
    Ok(out)
}
/// Read the rect list, selected palette and packed image tiles. BIP bundles
/// also carry optional per-layer metadata in the intermediate sections.
pub fn tiles(data: &[u8], palette: usize) -> Result<Surface> {
    tile_plane(data, palette, 0)?.ok_or_else(invalid)
}
pub(crate) fn tile_plane(data: &[u8], palette: usize, plane: usize) -> Result<Option<Surface>> {
    let count = word(data.get(..4).ok_or_else(invalid)?);
    if !(5..=256).contains(&count) {
        return Err(invalid());
    }
    let table = data.get(4..4 + count * 4).ok_or_else(invalid)?;
    let offsets: Vec<_> = table.as_chunks::<4>().0.iter().map(|b| word(b)).collect();
    if offsets[0] < 4 + table.len()
        || offsets[count - 1] > data.len()
        || offsets.windows(2).any(|w| w[1] < w[0])
    {
        return Err(invalid());
    }
    if plane >= count - 4 {
        return Ok(None);
    }
    let info = &data[offsets[plane]..offsets[plane + 1]];
    if plane != 0 && short(info, 0)? == 0 {
        return Ok(None);
    }
    let mut out = dimensions(short(info, 8)?, short(info, 10)?)?;
    let colors = data[offsets[count - 3]..offsets[count - 2]]
        .as_chunks::<1024>()
        .0
        .get(palette)
        .ok_or_else(invalid)?;
    let indices = &data[offsets[count - 2]..offsets[count - 1]];
    let n = short(info, 0)?;
    let rects = info.get(12..12 + 8 * n).ok_or_else(invalid)?;
    // PSP static pictures and animation planes share a 16-tile-wide
    // atlas. A rectangle can cross a source row even when only one tile
    // wide. Reassemble the whole plane before filtering across tile seams.
    let single = count == 5 && n == 1;
    let canvas_shape = match (out.width, out.height) {
        (480, 360) => count == 10 || single && rects[4..8] == [0, 0, 16, 12],
        (480, 720) => single && rects[4..8] == [0, 0, 16, 24],
        (480, 272) => single && rects[4..8] == [0, 0, 16, 10],
        _ => false,
    };
    if canvas_shape && indices.len().is_multiple_of(512 * 32) {
        let tile_rows = if out.height == 720 { 24 } else { 12 };
        let mut canvas = vec![[0u8; 4]; 512 * 32 * tile_rows];
        for r in rects.as_chunks::<8>().0 {
            let start = short(r, 2)?;
            let [x, y, w, h] = [r[4], r[5], r[6], r[7]].map(usize::from);
            if short(r, 0)? != 2 || x > 15 || y >= tile_rows || start + w * h > indices.len() / 1024
            {
                return Err(invalid());
            }
            for row in 0..h.min(tile_rows - y) {
                for col in 0..w.min(16 - x) {
                    let tile = start + row * w + col;
                    for line in 0..32 {
                        let src = (tile / 16 * 32 + line) * 512 + tile % 16 * 32;
                        let dst = ((y + row) * 32 + line) * 512 + (x + col) * 32;
                        for (pixel, &id) in canvas[dst..dst + 32]
                            .iter_mut()
                            .zip(&indices[src..src + 32])
                        {
                            let offset = usize::from(id) * 4;
                            pixel.copy_from_slice(&colors[offset..offset + 4]);
                        }
                    }
                }
            }
        }
        // Sample at 15/16 scale. A title image clips to 272 rows after scaling.
        for (i, dst) in out.pixels.chunks_exact_mut(4).enumerate() {
            let (u, v) = ((i % 480) * 32 + 1, (i / 480) * 32 + 1);
            let pos = v / 30 * 512 + u / 30;
            let (fx, fy) = ((u % 30) as u32, (v % 30) as u32);
            for (ch, c) in dst.iter_mut().enumerate() {
                let at = |offset: usize| u32::from(canvas[pos + offset][ch]);
                let a = at(0) * (30 - fx) + at(1) * fx;
                let b = at(512) * (30 - fx) + at(513) * fx;
                *c = ((a * (30 - fy) + b * fy + 450) / 900) as u8;
            }
        }
        return Ok(Some(out));
    }
    for r in rects.as_chunks::<8>().0 {
        if short(r, 0)? != 2 {
            return Err(invalid());
        }
        let base = short(r, 2)? * 1024;
        let [x, y, w, h] = [r[4], r[5], r[6], r[7]].map(|v| v as usize * 32);
        // The last row may start on the padded bottom boundary (e.g.
        // y=64 for a 62-line layer). Validate even fully clipped sources.
        if x > out.width || y > out.height.next_multiple_of(32) || base + w * h > indices.len() {
            return Err(invalid());
        }
        if y >= out.height {
            continue;
        }
        for row in 0..h.min(out.height - y) {
            for col in 0..w.min(out.width - x) {
                let pos = base + address(col, row, w);
                let dst = ((y + row) * out.width + x + col) * 4;
                out.pixels[dst..dst + 4].copy_from_slice(indexed(indices, pos, colors)?);
            }
        }
    }
    Ok(Some(out))
}
/// Decode an indexed TIM2 picture in a paragraph-addressed UI archive.
/// The table offsets are relative to the end of the padded directory.
pub fn member(bundle: &[u8], index: usize) -> Result<&[u8]> {
    let count = word(bundle.get(..4).ok_or_else(invalid)?);
    if count > 65536 || index >= count {
        return Err(invalid());
    }
    let base = (4 + count * 4).next_multiple_of(16);
    let table = bundle.get(4..4 + count * 4).ok_or_else(invalid)?;
    let offset = |n: usize| {
        word(&table[n * 4..])
            .checked_mul(16)
            .and_then(|v| base.checked_add(v))
            .ok_or_else(invalid)
    };
    let end = if index + 1 < count {
        offset(index + 1)?
    } else {
        bundle.len()
    };
    bundle.get(offset(index)?..end).ok_or_else(invalid)
}
pub fn tim2_member(bundle: &[u8], index: usize) -> Result<Surface> {
    tim2(member(bundle, index)?)
}
pub fn tim2(data: &[u8]) -> Result<Surface> {
    if !data.starts_with(b"TIM2") || short(data, 6)? == 0 {
        return Err(invalid());
    }
    let header = match data[5] {
        0 => 16,
        1 => 128,
        _ => return Err(invalid()),
    };
    let pic = data
        .get(header..)
        .filter(|v| v.len() >= 48)
        .ok_or_else(invalid)?;
    let size = word(pic);
    let clut_len = word(&pic[4..]);
    let bytes = word(&pic[8..]);
    let start = short(pic, 12)?;
    let entries = short(pic, 14)?;
    let palette_format = pic[18];
    // PC UI textures store a cropped PNG in place of the usual TIM2 pixels.
    // The size fields count the PNGFILE record alone, excluding the TIM2 header.
    if start == 48 && pic[19] == 3 && pic[start..].starts_with(b"PNGFILE3") {
        if bytes != size || clut_len != 0 || entries != 0 {
            return Err(invalid());
        }
        let mut out = dimensions(short(pic, 20)?, short(pic, 22)?)?;
        let record = pic[start..].get(..bytes).ok_or_else(invalid)?;
        pc_png::place(&mut out, record, 0, 0)?;
        return Ok(out);
    }
    // PC AFS thumbnails use direct RGBA32 instead of the indexed PSP variant.
    if pic[19] == 3 && entries == 0 && clut_len == 0 {
        let end = start.checked_add(bytes).ok_or_else(invalid)?;
        if start < 48 || end > size || size > pic.len() {
            return Err(invalid());
        }
        let mut surface = dimensions(short(pic, 20)?, short(pic, 22)?)?;
        let len = surface.pixels.len();
        let pixels = pic[start..end].get(..len).ok_or_else(invalid)?;
        surface.pixels.copy_from_slice(pixels);
        for alpha in surface.pixels.iter_mut().skip(3).step_by(4) {
            *alpha = alpha.saturating_mul(2);
        }
        return Ok(surface);
    }
    if start < 48
        || size > pic.len()
        || pic[19] != 5
        || palette_format & 63 != 3
        || entries != 256
        || clut_len < 1024
    {
        return Err(invalid());
    }
    let mut surface = dimensions(short(pic, 20)?, short(pic, 22)?)?;
    let end = start.checked_add(bytes).ok_or_else(invalid)?;
    if end.checked_add(clut_len).is_none_or(|v| v > size) || surface.width * surface.height > bytes
    {
        return Err(invalid());
    }
    let colors = &pic[end..end + 1024];
    for (rgba, &raw) in surface
        .pixels
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(&pic[start..end])
    {
        let id = if palette_format & 128 == 0 {
            (raw & 0xe7) | ((raw & 8) << 1) | ((raw & 16) >> 1)
        } else {
            raw
        };
        let p = usize::from(id) * 4;
        rgba.copy_from_slice(&colors[p..p + 4]);
        rgba[3] = rgba[3].saturating_mul(2);
    }
    Ok(surface)
}

#[test]
fn tile_at_clip_edge_still_checks_source() {
    let mut data = vec![0u8; 2092];
    for (i, value) in [5u32, 24, 44, 44, 1068, 2092].into_iter().enumerate() {
        data[i * 4..i * 4 + 4].copy_from_slice(&value.to_le_bytes());
    }
    data[24] = 1;
    data[32] = 32;
    data[34] = 32;
    data[36..44].copy_from_slice(&[2, 0, 0, 0, 1, 0, 1, 1]);
    assert!(tiles(&data, 0).unwrap().pixels.iter().all(|&x| x == 0));
    data[40] = 2;
    assert!(tiles(&data, 0).is_err());
    data[40] = 1;
    data[38] = 1;
    assert!(tiles(&data, 0).is_err());
    data[34] = 62;
    data[36..44].copy_from_slice(&[2, 0, 0, 0, 0, 2, 1, 1]);
    assert!(tiles(&data, 0).unwrap().pixels.iter().all(|&x| x == 0));
    data[41] = 3;
    assert!(tiles(&data, 0).is_err());
    data[41] = 2;
    data[38] = 1;
    assert!(tiles(&data, 0).is_err());
}

#[test]
fn psp_canvas_respects_atlas_row_boundaries() {
    for count in [5usize, 10] {
        let start = 4 + count * 4;
        let palette = start + 20;
        let indices = palette + 1024;
        let end = indices + 512 * 384;
        let mut data = vec![0u8; end];
        let mut table = vec![count, start];
        table.resize(count - 1, palette);
        table.extend([indices, end]);
        for (dst, value) in data.chunks_exact_mut(4).zip(table) {
            dst.copy_from_slice(&(value as u32).to_le_bytes());
        }
        data[start] = 1;
        data[start + 8..start + 12].copy_from_slice(&[224, 1, 104, 1]);
        data[start + 12..start + 20].copy_from_slice(&[2, 0, 0, 0, 0, 0, 16, 12]);
        data[palette + 4..palette + 8].fill(255);
        // Only the rightmost four columns carry color in the linear picture.
        for row in data[indices..].chunks_exact_mut(512) {
            row[508..].fill(1);
        }
        let image = tiles(&data, 0).unwrap();
        assert_eq!(&image.pixels[479 * 4..480 * 4], &[255; 4]);
        assert_eq!(&image.pixels[..4], &[0; 4]);
        if count == 5 {
            data[start + 10..start + 12].copy_from_slice(&272u16.to_le_bytes());
            data[start + 19] = 10;
            data[indices + 290 * 512..indices + 291 * 512].fill(1);
            let title = tiles(&data, 0).unwrap();
            assert_eq!(title.height, 272);
            assert_eq!(title.pixels[271 * 480 * 4], 26);
            assert_eq!(title.pixels[479 * 4], 255);
            // A scrolling still continues into the second 12 rows of tiles.
            data[start + 10..start + 12].copy_from_slice(&720u16.to_le_bytes());
            data[start + 19] = 24;
            assert!(tiles(&data, 0).is_err());
            data.resize(indices + 512 * 768, 0);
            let len = data.len() as u32;
            data[20..24].copy_from_slice(&len.to_le_bytes());
            data[indices + 512 * 384..].fill(1);
            let tall = tiles(&data, 0).unwrap();
            assert_eq!(tall.pixels[359 * 480 * 4], 0);
            assert_eq!(tall.pixels[360 * 480 * 4], 255);
            assert_eq!(tall.pixels.last(), Some(&255));
        }
        if count == 10 {
            // Adjacent destination tiles straddle tiles 15 and 16 in the source.
            data[start + 12..start + 20].copy_from_slice(&[2, 0, 15, 0, 0, 0, 2, 1]);
            data[indices + 512 * 32..indices + 512 * 32 + 32].fill(1);
            let split = tiles(&data, 0).unwrap();
            assert_eq!(&split.pixels[29 * 4..30 * 4], &[255; 4]);
            assert_eq!(split.pixels[30 * 4], 247);
            assert_eq!(split.pixels[31 * 4], 247);
            assert_eq!(split.pixels[60 * 4], 0);
        }
        data.truncate(end - 1);
        assert!(tiles(&data, 0).is_err());
    }
}
