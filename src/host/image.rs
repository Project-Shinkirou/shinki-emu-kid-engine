use std::io;
#[cfg(windows)]
use windows::Win32::{Graphics::Imaging::*, System::Com::*};
pub struct Image {
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}
impl Image {
    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        Self::decode_surface(bytes).map(|(image, _)| image)
    }
    pub(super) fn decode_surface(bytes: &[u8]) -> io::Result<(Self, Option<u8>)> {
        if crate::identify(bytes) == crate::Payload::Cps {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "unrecognized CPS image container",
            ));
        }
        if crate::identify(bytes) == crate::Payload::Prt {
            let raw = crate::texture::prt(bytes)?;
            let reserved = (bytes[16..18] == [0, 0]).then_some(0);
            return Ok((
                Image {
                    w: raw.width,
                    h: raw.height,
                    rgba: raw.pixels,
                },
                reserved,
            ));
        }
        #[cfg(not(windows))]
        {
            if crate::identify(bytes) == crate::Payload::JpegXr {
                use jxr::{
                    AlphaMode, ChannelLayout, ColorFormat, DecodeRequest, DecodedSamples, JxrView,
                    PixelFormat,
                };
                let view = JxrView::parse(bytes).map_err(io::Error::other)?;
                let info = view.info();
                let w = info.width as usize;
                let h = info.height as usize;
                let pixels = w.checked_mul(h).ok_or_else(crate::invalid)?;
                if pixels == 0 || pixels > 32 * 1024 * 1024 {
                    return Err(crate::invalid());
                }
                let alpha = info.alpha_mode != AlphaMode::None;
                let gray = info.primary.color_format == ColorFormat::Luma;
                let (layout, channels) = match (gray, alpha) {
                    (true, false) => (ChannelLayout::Luma, 1),
                    (true, true) => (ChannelLayout::LumaAlpha, 2),
                    (false, false) => (ChannelLayout::Rgb, 3),
                    (false, true) => (ChannelLayout::Rgba, 4),
                };
                let request = DecodeRequest::new(PixelFormat::U8(layout));
                let image = view.decoder().decode(&request).map_err(io::Error::other)?;
                let DecodedSamples::U8(samples) = image.samples else {
                    return Err(crate::invalid());
                };
                if samples.len() != pixels * channels {
                    return Err(crate::invalid());
                }
                let mut rgba = Vec::with_capacity(pixels * 4);
                for pixel in samples.chunks_exact(channels) {
                    let mut rgb = if gray {
                        [pixel[0]; 3]
                    } else {
                        [pixel[0], pixel[1], pixel[2]]
                    };
                    let a = if alpha { pixel[channels - 1] } else { 255 };
                    if info.premultiplied_alpha && a != 0 {
                        for c in &mut rgb {
                            *c = ((u32::from(*c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255)
                                as u8;
                        }
                    }
                    rgba.extend_from_slice(&rgb);
                    rgba.push(a);
                }
                return Ok((Self { w, h, rgba }, (channels == 3).then_some(0)));
            }
            let reader = image::ImageReader::new(io::Cursor::new(bytes)).with_guessed_format()?;
            let (w, h) = reader.into_dimensions().map_err(io::Error::other)?;
            if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 32 * 1024 * 1024 {
                return Err(crate::invalid());
            }
            let image = image::load_from_memory(bytes).map_err(io::Error::other)?;
            let reserved = (!image.color().has_alpha()).then_some(0);
            Ok((
                Image {
                    w: w as usize,
                    h: h as usize,
                    rgba: image.into_rgba8().into_raw(),
                },
                reserved,
            ))
        }
        #[cfg(windows)]
        fn wic(bytes: &[u8]) -> windows::core::Result<(Image, Option<u8>)> {
            // The stream borrows the compressed buffer until all WIC interfaces drop.
            // COM is initialized and balanced on the decoding thread.
            unsafe {
                let _apt = super::media::Apartment::enter()?;
                let factory: IWICImagingFactory =
                    CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
                let stream = factory.CreateStream()?;
                stream.InitializeFromMemory(bytes)?;
                let decoder = factory.CreateDecoderFromStream(
                    &stream,
                    std::ptr::null(),
                    WICDecodeMetadataCacheOnDemand,
                )?;
                let frame = decoder.GetFrame(0)?;
                let (mut w, mut h) = (0, 0);
                frame.GetSize(&mut w, &mut h)?;
                if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 32 * 1024 * 1024 {
                    return Err(windows::Win32::Foundation::E_INVALIDARG.into());
                }
                let format = frame.GetPixelFormat()?;
                let reserved = [
                    GUID_WICPixelFormat24bppBGR,
                    GUID_WICPixelFormat24bppRGB,
                    GUID_WICPixelFormat32bppBGR,
                ]
                .contains(&format)
                .then_some(0);
                let src = factory.CreateFormatConverter()?;
                src.Initialize(
                    &frame,
                    &GUID_WICPixelFormat32bppRGBA,
                    WICBitmapDitherTypeNone,
                    None::<&IWICPalette>,
                    0.0,
                    WICBitmapPaletteTypeCustom,
                )?;
                let mut rgba = vec![0; (w * h * 4) as usize];
                src.CopyPixels(std::ptr::null(), w * 4, &mut rgba)?;
                Ok((
                    Image {
                        w: w as usize,
                        h: h as usize,
                        rgba,
                    },
                    reserved,
                ))
            }
        }
        #[cfg(windows)]
        wic(bytes).map_err(io::Error::other)
    }
    /// 1DD58 / 1DD88 allocate an indexed 8-bit surface for the PC matte.
    /// Retain raw coverage even if the PRT palette maps indices to colors.
    pub(super) fn decode_matte(bytes: &[u8]) -> io::Result<Self> {
        if crate::identify(bytes) != crate::Payload::Prt {
            return Self::decode(bytes);
        }
        let dimensions = bytes.get(12..16).ok_or_else(crate::invalid)?;
        let w = usize::from(u16::from_le_bytes([dimensions[0], dimensions[1]]));
        let h = usize::from(u16::from_le_bytes([dimensions[2], dimensions[3]]));
        let values = crate::texture::prt_mask(bytes, w, h)?;
        let mut rgba = Vec::with_capacity(w * h * 4);
        for v in values {
            rgba.extend_from_slice(&[v, v, v, 255]);
        }
        Ok(Self { w, h, rgba })
    }
    pub(super) fn add_mask(&mut self, bytes: &[u8]) -> io::Result<()> {
        let alpha = self.rgba.iter_mut().skip(3).step_by(4);
        if crate::identify(bytes) == crate::Payload::Prt {
            for (dst, value) in alpha.zip(crate::texture::prt_mask(bytes, self.w, self.h)?) {
                *dst = dst.saturating_add(value);
            }
        } else {
            // Replacement grayscale assets can be stored as RGB JPEG XR.
            let mask = Self::decode(bytes)?;
            if (mask.w, mask.h) != (self.w, self.h) {
                return Err(crate::invalid());
            }
            for (dst, src) in alpha.zip(mask.rgba.as_chunks::<4>().0) {
                *dst = dst.saturating_add(src[0]);
            }
        }
        Ok(())
    }

    /// N 1E8B0 / D 24230 composite on the CPU before texture upload.
    pub(super) fn composite_bitmap(&self, dst: &mut Self, mode: PixelMode) -> io::Result<()> {
        if (self.w, self.h) != (dst.w, dst.h) {
            return Err(crate::invalid());
        }
        // N 1D10F selects the MMX routine on an MMX-capable PC. The
        // extended build's CPU dispatch word starts at zero (scalar).
        let blend = if mode.extended() {
            BitmapBlend::Scalar
        } else {
            BitmapBlend::Mmx
        };
        for (source, out) in self
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst.rgba.as_chunks_mut::<4>().0)
        {
            blend_bitmap(out, source, u32::from(source[3]), blend);
        }
        Ok(())
    }
    pub fn draw(&self, screen: &mut [u8], stride: usize, x: i32, y: i32) {
        self.region(screen, stride, (x, y), [0, 0, self.w, self.h], 255)
    }
    pub fn region(
        &self,
        screen: &mut [u8],
        stride: usize,
        (x, y): (i32, i32),
        [left, top, w, h]: [usize; 4],
        opacity: u8,
    ) {
        self.modulated_region(
            screen,
            stride,
            (x, y),
            [left, top, w, h],
            [255, 255, 255, opacity],
        );
    }
    pub(super) fn modulated_region(
        &self,
        screen: &mut [u8],
        stride: usize,
        (x, y): (i32, i32),
        [left, top, w, h]: [usize; 4],
        [red, green, blue, opacity]: [u8; 4],
    ) {
        if stride == 0 {
            return;
        }
        for row in 0..h.min(self.h.saturating_sub(top)) {
            let sy = y.saturating_add(row as i32);
            if !(0..(screen.len() / 4 / stride) as i32).contains(&sy) {
                continue;
            }
            for col in 0..w.min(self.w.saturating_sub(left)) {
                let sx = x.saturating_add(col as i32);
                if !(0..stride as i32).contains(&sx) {
                    continue;
                }
                let p = ((row + top) * self.w + col + left) * 4;
                let q = (sy as usize * stride + sx as usize) * 4;
                let a = (u32::from(self.rgba[p + 3]) * u32::from(opacity) + 127) / 255;
                for (k, channel) in [red, green, blue].into_iter().enumerate() {
                    let source = (u32::from(self.rgba[p + k]) * u32::from(channel) + 127) / 255;
                    screen[q + k] =
                        ((source * a + u32::from(screen[q + k]) * (255 - a) + 127) / 255) as u8;
                }
            }
        }
    }
}

impl Image {
    /// Sample a transformed image. Displacement and dimensions use four fractional bits.
    pub fn viewport(
        &self,
        screen: &mut [u8],
        stride: usize,
        (x, y): (i32, i32),
        [sx, sy, w, h]: [i32; 4],
        opacity: u8,
    ) {
        if stride == 0 || w <= 0 || h <= 0 || opacity == 0 {
            return;
        }
        // Solve 0 <= (pixel - origin) * 16 + offset < span on each axis.
        // Both edges round up, including for negative fractional displacements.
        let bounds = |origin: i32, offset: i32, span: i32, limit: usize| {
            let edge = |v: i32| {
                let delta = (i64::from(v) - i64::from(offset) + 15) >> 4;
                ((i64::from(origin) + delta).max(0) as usize).min(limit)
            };
            edge(0)..edge(span)
        };
        let pixels = screen.as_chunks_mut::<4>().0;
        let cols = bounds(x, sx, w, stride);
        if cols.is_empty() {
            return;
        }
        for row in bounds(y, sy, h, pixels.len().div_ceil(stride)) {
            let dy = (row as i64 - i64::from(y)) * 16 + i64::from(sy);
            let py = dy * self.h as i64 / i64::from(h);
            let start = row * stride;
            // The caller may supply a partial last row.
            for col in cols.start..cols.end.min(pixels.len() - start) {
                let dx = (col as i64 - i64::from(x)) * 16 + i64::from(sx);
                let px = dx * self.w as i64 / i64::from(w);
                let pos = (py as usize * self.w + px as usize) * 4;
                let alpha = (u32::from(self.rgba[pos + 3]) * u32::from(opacity) + 127) / 255;
                let dst = &mut pixels[start + col];
                for (c, &v) in dst[..3].iter_mut().zip(&self.rgba[pos..pos + 3]) {
                    *c = ((u32::from(v) * alpha + u32::from(*c) * (255 - alpha) + 127) / 255) as u8;
                }
            }
        }
    }
}

#[test]
fn viewport_clips_fractional_edges_and_preserves_destination_alpha() {
    let image = Image {
        w: 2,
        h: 1,
        rgba: vec![10, 20, 30, 255, 40, 50, 60, 255],
    };
    let mut screen = [7; 22];
    // At x = 1 and 2, source coordinates are 15/32 and 31/32.
    // Both rows intersect, but the last row is one pixel short.
    image.viewport(&mut screen, 3, (0, 0), [-1, 0, 32, 17], 255);
    assert_eq!(
        screen,
        [
            7, 7, 7, 7, 10, 20, 30, 7, 40, 50, 60, 7, 7, 7, 7, 7, 10, 20, 30, 7, 7, 7
        ]
    );
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum PixelMode {
    #[default]
    Classic,
    Color16 {
        rgb565: bool,
        subtract: bool,
    },
    Argb8888 {
        subtract: bool,
    },
}
impl PixelMode {
    pub(super) fn extended(self) -> bool {
        self != Self::Classic
    }
    pub(super) fn low_color(self) -> bool {
        matches!(self, Self::Color16 { .. })
    }

    /// 26D0 enumerates texture masks. 36B1 prefers RGB565 over RGB555
    /// even if both were reported. Alpha textures always use ARGB4444.
    pub(super) fn color16(formats: &[[u16; 3]], subtract: bool) -> Self {
        Self::Color16 {
            subtract,
            rgb565: formats.contains(&[0xf800, 0x07e0, 0x001f]),
        }
    }

    /// D 473B / 47BA and 4BF4 / 4CE7 discard the low bits at upload.
    /// Replicate the retained bits to expand into the host RGBA buffer.
    pub(super) fn opaque(self, pixel: &mut [u8; 4]) {
        // 55A4 / 5806 / 58C3 allocate an alpha surface even for opaque
        // sources when the driver must rewrite the alpha plane in memory.
        if let Self::Color16 {
            subtract: false, ..
        } = self
        {
            self.alpha_rgb(pixel);
        } else if let Self::Color16 { rgb565, .. } = self {
            let five = |c: u8| (c & 0xf8) | (c >> 5);
            pixel[0] = five(pixel[0]);
            pixel[1] = if rgb565 {
                (pixel[1] & 0xfc) | (pixel[1] >> 6)
            } else {
                five(pixel[1])
            };
            pixel[2] = five(pixel[2]);
        }
        pixel[3] = 255;
    }

    pub(super) fn alpha_rgb(self, pixel: &mut [u8; 4]) {
        // D 4B90 and 50CA retain the upper nibble of each channel.
        if self.low_color() {
            for c in &mut pixel[..3] {
                *c = (*c >> 4) * 17;
            }
        }
    }

    pub(super) fn texture_alpha(self, source: u32) -> u32 {
        if self.low_color() {
            source / 17 * 17
        } else {
            source
        }
    }

    /// D 61C9 / 7D81 / 81DE set diffuse alpha only on devices with
    /// D3DTEXOPCAPS_SUBTRACT. The other path uses the uploaded alpha.
    pub(super) fn cutoff(self, percent: u32) -> u32 {
        match self {
            Self::Color16 { subtract: true, .. } | Self::Argb8888 { subtract: true } => {
                255 * (100 - percent.min(100)) / 100
            }
            _ => 0,
        }
    }
    pub(super) fn alpha(self, source: u32, level: u32) -> u32 {
        match self {
            Self::Classic => (source * level + 128) >> 8,
            Self::Color16 {
                subtract: false, ..
            } => (source * level * 15 / 255 / 100) * 17,
            Self::Argb8888 { subtract: false } => source * level / 100,
            _ => self
                .texture_alpha(source)
                .saturating_sub(self.cutoff(level)),
        }
    }
    pub(super) fn level(self, value: i32) -> u32 {
        let level = value.clamp(0, 256) as u32;
        if self.extended() {
            (level * 100) >> 8
        } else {
            level
        }
    }
}

/// Classic SC3 software blits and the extended renderer's percentage
/// opacity share the same clipped source rectangle.
pub(super) struct Blit<'a> {
    matte: Option<(&'a [u8], usize)>,
    mask: Option<(&'a [i32], bool)>,
    alpha_plane: bool,
    flags: u32,
    // D stores whole percentages. N retains the 0..=256 coefficient.
    level: u32,
    color: [u8; 4],
    key: Option<[u8; 4]>,
    reserved: Option<u8>,
    second: Option<&'a Image>,
    mode: PixelMode,
}
#[derive(Clone, Copy)]
enum BitmapBlend {
    Scalar,
    Mmx,
    Weighted,
}

fn blend_bitmap(dst: &mut [u8; 4], src: &[u8; 4], alpha: u32, kind: BitmapBlend) {
    // N 5DF0 / 5EF0 reject zero source alpha *before* multiplying.
    // A nonzero source rounded down to zero still applies 255/256 to
    // the destination. Only the plain MMX path copies 255 verbatim.
    if src[3] == 0 {
        return;
    }
    if matches!(kind, BitmapBlend::Mmx) && alpha == 255 {
        dst[..3].copy_from_slice(&src[..3]);
        return;
    }
    for c in 0..3 {
        dst[c] = ((u32::from(src[c]) * alpha + u32::from(dst[c]) * (255 - alpha)) >> 8) as u8;
    }
}

pub(super) fn blend_rgb(pixel: &mut [u8; 4], base: &[u8; 4], alpha: u32) {
    for channel in 0..3 {
        pixel[channel] = ((u32::from(pixel[channel]) * alpha
            + u32::from(base[channel]) * (256 - alpha))
            >> 8) as u8;
    }
}
impl<'a> Blit<'a> {
    pub(super) fn actor(
        flags: u32,
        level: i32,
        mode: PixelMode,
        mask: Option<(&'a [i32], bool)>,
    ) -> Self {
        let extended = mode.extended();
        Self {
            flags: if flags & 0x4000 != 0 || extended && flags & 0x10000 != 0 {
                0x4000
            } else {
                0x8000
            },
            level: mode.level(level),
            color: [0; 4],
            key: None,
            reserved: None,
            alpha_plane: true,
            second: None,
            mode,
            matte: None,
            mask,
        }
    }
    pub(super) fn new(
        reg: impl Fn(i32) -> i32,
        mode: PixelMode,
        reserved: Option<u8>,
        second: Option<&'a Image>,
    ) -> Self {
        let extended = mode.extended();
        let flags = reg(0) as u32;
        let [b, g, r, _] = reg(37).to_le_bytes();
        // The plain copy path branches around keying for -1. The
        // software mixers still compare the word, even for that sentinel.
        let raw_key = if flags & 0x20000 != 0 { reg(38) } else { -1 };
        let key = if !extended && (raw_key != -1 || flags & 0xd0000 != 0) {
            let [b, g, r, a] = raw_key.to_le_bytes();
            Some([r, g, b, a])
        } else {
            None
        };
        Self {
            flags,
            matte: None,
            mask: None,
            level: mode.level(reg(36)),
            color: [r, g, b, 255],
            key,
            reserved,
            alpha_plane: reserved.is_none(),
            second,
            mode,
        }
    }
    pub(super) fn matte(plane: &'a [u8], width: usize) -> Self {
        let mut blit = Self::new(|_| 0, PixelMode::Classic, None, None);
        blit.matte = Some((plane, width));
        blit
    }
    pub(super) fn with_alpha_plane(mut self, present: bool) -> Self {
        self.alpha_plane = present;
        self
    }
    fn write(&self, mut src: [u8; 4], dst: &mut [u8; 4], mask_row: usize, other: Option<&[u8; 4]>) {
        // The allocation, not the individual draw call, determines the
        // source channel precision and whether the source has an alpha plane.
        if self.mode.extended() {
            if self.alpha_plane {
                self.mode.alpha_rgb(&mut src);
            } else {
                self.mode.opaque(&mut src);
            }
        }
        let f = self.flags;
        if let Some(key) = self.key {
            let high = if f & 0x40000 != 0 {
                0
            } else {
                self.reserved.unwrap_or(src[3])
            };
            if [src[0], src[1], src[2], high] == key {
                return;
            }
        }
        if !self.mode.extended() && f & 0x40000 != 0 {
            blend_rgb(&mut src, &self.color, self.level);
        } else if let Some(base) = other {
            blend_rgb(&mut src, base, self.level);
        } else if f & 0x10000 != 0 && !self.mode.extended() {
            blend_rgb(&mut src, dst, self.level);
        } else if (self.mode.extended() && f & 0x1c000 != 0)
            || (!self.mode.extended() && f & 0x20000 == 0 && f & 0xc000 != 0)
        {
            if src[3] == 0 {
                return;
            }
            let mut a = u32::from(src[3]);
            if let Some((plane, invert)) = self.mask {
                let m = plane.get(mask_row).copied().unwrap_or(0);
                if self.mode.extended() {
                    // D 79B0 omits runs equal to the selected 0/1 key.
                    if mask_row >= 600 || m == i32::from(invert) {
                        return;
                    }
                } else {
                    let m = if invert { 255 - m } else { m };
                    if m == 0 {
                        return;
                    }
                    let m = m as u32;
                    a = (a * (m + (m >> 7))) >> 8;
                }
            } else if self.mode.extended() && f & 0x14000 != 0 {
                a = self.mode.alpha(a, self.level);
            } else if f & 0x4000 != 0 {
                a = (a * self.level) >> 8;
            }
            if self.mode.low_color() && (self.mask.is_some() || f & 0x14000 == 0) {
                a = self.mode.texture_alpha(a);
            }
            if self.mode.extended() {
                blend_rgb(&mut src, dst, a + (a >> 7));
            } else {
                let kind = if self.mask.is_some() || f & 0x4000 != 0 {
                    BitmapBlend::Weighted
                } else {
                    BitmapBlend::Mmx
                };
                blend_bitmap(dst, &src, a, kind);
                dst[3] = 255;
                return;
            }
        }
        src[3] = 255;
        *dst = src;
    }
}
impl Image {
    pub(super) fn blit(
        &self,
        pixels: &mut [u8],
        (x, y): (i32, i32),
        [left, top, w, h]: [usize; 4],
        blit: Blit<'_>,
    ) {
        let rows = h.min(self.h.saturating_sub(top));
        let cols = w.min(self.w.saturating_sub(left));
        // Both sources use the same clipped source coordinates but
        // retain their own row pitch (SC3 1BB6E, 1E940).
        let (rows, cols) = if let Some(other) = blit.second {
            (
                rows.min(other.h.saturating_sub(top)),
                cols.min(other.w.saturating_sub(left)),
            )
        } else {
            (rows, cols)
        };
        let x0 = (-x).clamp(0, cols as i32) as usize;
        let x1 = (800 - x).clamp(0, cols as i32) as usize;
        let y0 = (-y).clamp(0, rows as i32) as usize;
        let y1 = (600 - y).clamp(0, rows as i32) as usize;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        // N 1B538 rejects fully clipped rectangles first. 1F150 / 1F1D0
        // then overwrite both Y coordinates with the same scanline number.
        let (y, top, y0, y1) = if !blit.mode.extended() && blit.mask.is_some() {
            (0, 0, 0, self.h.min(600))
        } else {
            (y, top, y0, y1)
        };
        let src = self.rgba.as_chunks::<4>().0;
        let dst = pixels.as_chunks_mut::<4>().0;
        for row in y0..y1 {
            let start = (row + top) * self.w + left + x0;
            let out = (row as i32 + y) as usize * 800 + (x + x0 as i32) as usize;
            if let Some((plane, width)) = blit.matte {
                // N 1F34C scales the clipped destination X by four for both
                // pointers. 5C18 then steps through the mask one byte at a time.
                let offset = (out % 800) * 4;
                if offset >= width {
                    continue;
                }
                let index = (out / 800) * width + offset;
                let len = (x1 - x0).min(width - offset);
                let Some(alpha) = plane.get(index..index + len) else {
                    continue;
                };
                for ((src_pixel, d), &m) in src[start..start + len]
                    .iter()
                    .zip(&mut dst[out..])
                    .zip(alpha)
                {
                    if m != 0 {
                        let mut color = *src_pixel;
                        blend_rgb(&mut color, d, u32::from(m) + u32::from(m >> 7));
                        color[3] = 255;
                        *d = color;
                    }
                }
                continue;
            }
            let second = blit.second.map(|other| {
                let pos = (row + top) * other.w + left + x0;
                &other.rgba.as_chunks::<4>().0[pos..pos + (x1 - x0)]
            });
            // 7A4D offsets the destination only. Classic masks use screen rows.
            let mask_row = if blit.mode.extended() {
                row + top
            } else {
                out / 800
            };
            for (offset, (&s, d)) in src[start..start + (x1 - x0)]
                .iter()
                .zip(&mut dst[out..])
                .enumerate()
            {
                blit.write(s, d, mask_row, second.map(|line| &line[offset]));
            }
        }
    }
}
