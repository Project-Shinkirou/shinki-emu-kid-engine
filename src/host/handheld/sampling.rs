//! Linear screen texture sampling. 70E00 passes both C6 filter fields
//! from the same setting. Coordinates below refer to texel edges.
pub(super) const W: usize = 480;
pub(super) const H: usize = 272;

#[derive(Clone, Copy)]
struct Axis {
    lo: usize,
    hi: usize,
    weight: u32,
}

impl Axis {
    fn new(edge: f32, size: usize) -> Self {
        let center = (edge - 0.5).clamp(0.0, (size - 1) as f32);
        let lo = center as usize;
        Self {
            lo,
            hi: (lo + 1).min(size - 1),
            weight: ((center - lo as f32) * 256.0) as u32,
        }
    }
}

pub(in crate::host) fn tile(im: &super::Image, u: f32, v: f32) -> [u8; 4] {
    let axis = |x: f32, n: usize| {
        let t = (x - 0.5).rem_euclid(n as f32);
        let lo = t as usize % n;
        Axis {
            lo,
            hi: (lo + 1) % n,
            weight: (t.fract() * 256.) as u32,
        }
    };
    interpolate(&im.rgba, im.w, axis(u, im.w), axis(v, im.h))
}
fn interpolate(src: &[u8], stride: usize, x: Axis, y: Axis) -> [u8; 4] {
    let row = |v: usize, channel: usize| {
        let base = 4 * v * stride + channel;
        u32::from(src[base + 4 * x.lo]) * (256 - x.weight)
            + u32::from(src[base + 4 * x.hi]) * x.weight
    };
    std::array::from_fn(|c| {
        ((row(y.lo, c) * (256 - y.weight) + row(y.hi, c) * y.weight + 32768) >> 16) as u8
    })
}

pub(in crate::host) fn sample(src: &[u8], u: f32, v: f32) -> [u8; 4] {
    interpolate(src, W, Axis::new(u, W), Axis::new(v, H))
}

// 76D5C receives destination extents in sixteenths of a pixel and
// truncates source coordinates to whole texels before submission.
pub(super) fn stretch(
    src: &[u8],
    dst: &mut [u8],
    [x, y, w, h]: [usize; 4],
    [left, top, dw, dh]: [usize; 4],
) {
    if dw == 0 || dh == 0 || src.len() != W * H * 4 {
        return;
    }
    let cols: [Axis; W] =
        std::array::from_fn(|i| Axis::new(x as f32 + ((16 * i + 8) * w) as f32 / dw as f32, W));
    for (j, row) in dst
        .as_chunks_mut::<{ 4 * W }>()
        .0
        .iter_mut()
        .skip(top)
        .take((dh + 8) / 16)
        .enumerate()
    {
        let sy = Axis::new(y as f32 + ((16 * j + 8) * h) as f32 / dh as f32, H);
        for (pixel, &sx) in row
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .skip(left)
            .take((dw + 8) / 16)
            .zip(&cols)
        {
            *pixel = interpolate(src, W, sx, sy);
        }
    }
}

// 76D5C maps integer source texels to a destination in sixteenths.
// Clip at pixel centers so adjoining strips share a single boundary.
pub(in crate::host) fn sprite(
    image: &super::Image,
    dst: &mut [u8],
    [x, y, w, h]: [i32; 4],
    [left, top, dw, dh]: [i32; 4],
    [r, g, b, opacity]: [u8; 4],
) {
    if dw <= 0 || dh <= 0 || opacity == 0 || image.w == 0 || image.h == 0 {
        return;
    }
    let bounds = |start: i32, span: i32, limit: i32| {
        let edge = |v: i32| ((v + 7) >> 4).clamp(0, limit) as usize;
        edge(start)..edge(start + span)
    };
    let cols = bounds(left, dw, W as i32);
    let rows = bounds(top, dh, H as i32);
    if cols.is_empty() || rows.is_empty() {
        return;
    }
    let horizontal: Vec<_> = cols
        .clone()
        .map(|i| {
            Axis::new(
                x as f32 + ((i as i32 * 16 + 8 - left) * w) as f32 / dw as f32,
                image.w,
            )
        })
        .collect();
    for j in rows {
        let v = Axis::new(
            y as f32 + ((j as i32 * 16 + 8 - top) * h) as f32 / dh as f32,
            image.h,
        );
        for (i, &u) in cols.clone().zip(&horizontal) {
            let tex = interpolate(&image.rgba, image.w, u, v);
            let a = (u32::from(tex[3]) * u32::from(opacity) + 127) / 255;
            let pos = (j * W + i) * 4;
            for (c, modulation) in [r, g, b].into_iter().enumerate() {
                let src = (u32::from(tex[c]) * u32::from(modulation) + 127) / 255;
                dst[pos + c] = ((src * a + u32::from(dst[pos + c]) * (255 - a) + 127) / 255) as u8;
            }
        }
    }
}
