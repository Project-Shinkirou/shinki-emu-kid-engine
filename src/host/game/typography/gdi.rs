//! Keep GDI handles local to the calling thread. Only measured font
//! descriptions and owned coverage maps cross session boundaries.
use std::{cell::RefCell, collections::HashMap, sync::Arc};
use windows::Win32::{Foundation::COLORREF, Graphics::Gdi::*};

pub(crate) struct Glyph {
    pub width: usize,
    pub origin: (i32, i32),
    pub mask: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Fonts {
    faces: HashMap<usize, LOGFONTW>,
    cache: RefCell<HashMap<(usize, char), Arc<Glyph>>>,
}

pub(super) struct Family {
    pub name: String,
    face: LOGFONTW,
}

// 9CB0 / 10210 accept horizontal, fixed-pitch TrueType faces whose
// character set has its high bit set. The menu reserves twenty entries.
pub(super) fn families() -> Vec<Family> {
    use windows::Win32::Foundation::LPARAM;
    unsafe extern "system" fn collect(
        face: *const LOGFONTW,
        _metrics: *const TEXTMETRICW,
        kind: u32,
        ctx: LPARAM,
    ) -> i32 {
        // SAFETY: EnumFontFamiliesW calls synchronously with a valid
        // LOGFONTW and the pointer to our local vector.
        let (face, out) = unsafe { (&*face, &mut *(ctx.0 as *mut Vec<Family>)) };
        if kind & 4 == 0
            || face.lfCharSet.0 & 128 == 0
            || face.lfPitchAndFamily & 1 == 0
            || face.lfFaceName[0] == 64
        {
            return 1;
        }
        let end = face.lfFaceName.iter().position(|&c| c == 0).unwrap_or(31);
        if end != 0 {
            out.push(Family {
                name: String::from_utf16_lossy(&face.lfFaceName[..end]),
                face: *face,
            });
        }
        i32::from(out.len() < 20)
    }
    let mut out = Vec::<Family>::new();
    // SAFETY: the desktop DC is released on the acquiring thread.
    unsafe {
        let dc = GetDC(None);
        if !dc.is_invalid() {
            EnumFontFamiliesW(
                dc,
                windows::core::PCWSTR::null(),
                Some(collect),
                LPARAM(std::ptr::from_mut(&mut out) as isize),
            );
            ReleaseDC(None, dc);
        }
    }
    out
}

struct Canvas {
    dc: HDC,
    font: HFONT,
    bitmap: HBITMAP,
}
impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: this DC owns the only selections of our private objects.
        // Destroying it first deselects them before deletion.
        unsafe {
            let _ = DeleteDC(self.dc);
            if !self.font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.font.0));
            }
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            }
        }
    }
}
impl Canvas {
    fn new(face: &LOGFONTW) -> Option<Self> {
        // SAFETY: LOGFONTW is an initialized local copy, including a
        // terminated UTF-16 name. No guest pointers reach GDI.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let canvas = Self {
                dc,
                font: CreateFontIndirectW(face),
                bitmap: HBITMAP::default(),
            };
            if canvas.font.is_invalid() || SelectObject(dc, HGDIOBJ(canvas.font.0)).is_invalid() {
                return None;
            }
            Some(canvas)
        }
    }
    fn measure(&self) -> Option<TEXTMETRICW> {
        let mut metrics = TEXTMETRICW::default();
        // SAFETY: the selected font and output storage outlive the call.
        unsafe { GetTextMetricsW(self.dc, &mut metrics) }
            .as_bool()
            .then_some(metrics)
    }
    fn raster(mut self, ch: char) -> Option<Glyph> {
        let metrics = self.measure()?;
        let width = metrics.tmMaxCharWidth.checked_add(2)?;
        let height = metrics.tmHeight;
        if !(1..=132).contains(&width) || !(1..=128).contains(&height) {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut storage = std::ptr::null_mut();
        let mut utf16 = [0; 2];
        let text = ch.encode_utf16(&mut utf16);
        let len = (width * height * 4) as usize;
        // SAFETY: a top-down 32-bit DIB has a width*4 stride. The bitmap
        // stays selected and alive until the flushed pixels are copied.
        unsafe {
            self.bitmap =
                CreateDIBSection(Some(self.dc), &info, DIB_RGB_COLORS, &mut storage, None, 0)
                    .ok()?;
            if storage.is_null() {
                return None;
            }
            let ptr = storage.cast::<u8>();
            ptr.write_bytes(0, len);
            if SelectObject(self.dc, HGDIOBJ(self.bitmap.0)).is_invalid() {
                return None;
            }
            let _ = SetBkColor(self.dc, COLORREF(0));
            let _ = SetTextColor(self.dc, COLORREF(0xffffff));
            if !TextOutW(self.dc, 0, 0, text).as_bool() || !GdiFlush().as_bool() {
                return None;
            }
            let mask = std::slice::from_raw_parts(ptr, len)
                .as_chunks::<4>()
                .0
                .iter()
                .map(|px| px[1])
                .collect();
            Some(Glyph {
                width: width as usize,
                origin: (0, 0),
                mask,
            })
        }
    }
}

impl Fonts {
    pub(super) fn install(&mut self, idx: usize, row: &[u8; 64], name: &str) -> Option<i32> {
        let words = row.as_chunks::<4>().0;
        let fields: [i32; 16] = std::array::from_fn(|i| i32::from_le_bytes(words[i]));
        let mut face = LOGFONTW {
            lfHeight: fields[0],
            lfEscapement: fields[2],
            lfOrientation: fields[3],
            lfWeight: fields[4],
            lfItalic: fields[5] as u8,
            lfUnderline: fields[6] as u8,
            lfStrikeOut: fields[7] as u8,
            lfCharSet: FONT_CHARSET(fields[8] as u8),
            lfOutPrecision: FONT_OUTPUT_PRECISION(fields[9] as u8),
            lfClipPrecision: FONT_CLIP_PRECISION(fields[10] as u8),
            lfQuality: FONT_QUALITY(fields[11] as u8),
            lfPitchAndFamily: fields[12] as u8,
            ..Default::default()
        };
        for (slot, ch) in face.lfFaceName[..31].iter_mut().zip(name.encode_utf16()) {
            *slot = ch
        }
        self.fit(idx, face, fields[1])
    }
    pub(super) fn variant(
        &mut self,
        key: usize,
        style: usize,
        family: &Family,
        height: i32,
        half: i32,
    ) -> Option<i32> {
        let mut face = family.face;
        face.lfHeight = height;
        face.lfWeight = self.faces.get(&style).map_or(600, |base| base.lfWeight);
        face.lfFaceName[31] = 0;
        self.fit(key, face, half)
    }
    fn fit(&mut self, idx: usize, mut face: LOGFONTW, half: i32) -> Option<i32> {
        // 9D46 / 102A6: keep the original half-cell width while adjusting
        // the requested font width against tmMaxCharWidth.
        for width in (1..=half + 6).rev() {
            face.lfWidth = width;
            let metrics = Canvas::new(&face)?.measure()?;
            if !(8..=128).contains(&metrics.tmHeight) {
                return None;
            }
            if metrics.tmMaxCharWidth <= 2 * half {
                self.faces.insert(idx, face);
                return Some(metrics.tmHeight);
            }
            face.lfHeight = metrics.tmHeight;
        }
        None
    }
    pub(super) fn glyph(&self, style: usize, ch: char) -> Option<Arc<Glyph>> {
        let face = self.faces.get(&style)?;
        let mut cache = self.cache.borrow_mut();
        if let Some(glyph) = cache.get(&(style, ch)) {
            return Some(glyph.clone());
        }
        let glyph = Arc::new(Canvas::new(face)?.raster(ch)?);
        if cache.len() >= 1024 {
            cache.clear()
        }
        cache.insert((style, ch), glyph.clone());
        Some(glyph)
    }
}
