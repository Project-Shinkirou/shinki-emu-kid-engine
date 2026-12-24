use super::Effect;
use crate::host::{
    handheld::sampling::{sample, sprite, tile},
    image::Image,
};

#[derive(Default)]
pub(super) struct Art {
    n7: bool,
    images: [Option<Image>; 12],
}
impl Art {
    pub(super) fn load(n7: bool, load: impl Fn(usize) -> Option<Image>) -> Self {
        Self {
            n7,
            images: std::array::from_fn(|i| {
                let size = match i {
                    2 => (32, 64),
                    3 | 11 => (64, 64),
                    4 => (64, 16),
                    5 => (32, 128),
                    _ => return None,
                };
                load(i).filter(|im| (im.w, im.h) == size)
            }),
        }
    }
    pub(super) fn available(&self, k: u8) -> bool {
        let i = match k {
            1 | 2 | 25 => return true,
            4 => 4,
            5 => 3,
            6 => 5,
            9 => 2,
            36 => 11,
            _ => return false,
        };
        self.images[i].is_some()
    }
}
#[derive(Default)]
pub(super) struct State {
    petals: [Vec<[[f32; 4]; 4]>; 2],

    tick: u32,
    particles: Vec<Particle>,
    pending: Vec<[i32; 6]>,
    uv: [i64; 2],
}
#[derive(Default, Clone)]
struct Particle {
    x: i32,
    y: i32,
    dx: i32,
    dy: i32,
    z: i32,
    phase: i32,
    angles: [i32; 3],
    curve: [[i32; 2]; 4],
}
pub(super) fn alive(e: &Effect) -> bool {
    match e.kind {
        9 => e.age < 12 && (e.span == 0 || e.age < e.span),
        // Age here is post-draw. The native task compares the pre-draw
        // counter and still submits at equality (E17 28048 -> 27F9C).
        1 | 2 | 4 | 6 if e.leaving => !e.visual.particles.is_empty() && e.age <= 600,
        1 | 2 | 4 | 6 => e.span == 0 || e.age <= e.span,
        5 | 25 => e.span == 0 || e.age < e.span,
        36 => e.span == 0 || e.age < e.span + e.params[4].max(1) as u32 + e.params[5].max(1) as u32,
        _ => true,
    }
}
fn mix(dst: &mut [u8], rgb: [u8; 3], alpha: i32, add: bool) {
    let a = alpha.clamp(0, 255);
    for (d, c) in dst.iter_mut().zip(rgb) {
        *d = ((i32::from(*d) * if add { 255 } else { 255 - a } + i32::from(c) * a + 127) / 255)
            .min(255) as u8
    }
}
pub(super) fn draw(e: &mut Effect, art: &Art, dst: &mut [u8], frame: u32) {
    let p = e.params.map(i32::from);
    let im = |i: usize| art.images[i].as_ref().unwrap();
    match e.kind {
        9 => {
            let x = 64 * e.age.min(11) as i32;
            let rev = p[0] != 0;
            sprite(
                im(2),
                dst,
                [0, 0, 32, 32],
                [if rev { 464 - x } else { x - 16 }, 120, 32, 32].map(|v| v * 16),
                [255; 4],
            );
            sprite(
                im(2),
                dst,
                [if rev { 14 } else { 2 }, 32, 16, 32],
                [if rev { 480 - x } else { 0 }, 120, x, 32].map(|v| v * 16),
                [255; 4],
            );
        }
        36 => {
            let n = e.age.min(200000) as i32 + 1;
            let duration = p[4].max(1);
            if n < duration {
                let size = 12 + 372 * n / duration;
                for side in [-1, 1] {
                    let coord = |i: usize, delta| p[i] * 4 / 5 + side * delta;
                    let lerp = |a: i32, b: i32| {
                        a + (((b - a) as i64 * n as i64) / duration as i64) as i32 - size / 2
                    };
                    sprite(
                        im(11),
                        dst,
                        [0, 0, 64, 64],
                        [
                            lerp(coord(0, 26), coord(2, 102)),
                            lerp(coord(1, 0), coord(3, 0)),
                            size,
                            size,
                        ]
                        .map(|v| 16 * v),
                        [255, 255, 192, 255],
                    );
                }
            }
            let a = if e.span == 0 || n <= duration + e.span as i32 {
                255 * n.min(duration) / duration
            } else {
                255 - 255 * (n - duration - e.span as i32) / p[5].max(1)
            };
            for pixel in dst.chunks_exact_mut(4) {
                mix(pixel, [255; 3], a, false)
            }
        }
        25 => wave(dst, frame),
        5 => fog(dst, im(3), art.n7, &p, &mut e.visual),
        1 | 2 | 6 => draw_particles(e, art, dst, &p),
        _ => {}
    }
    if e.kind == 5 {
        e.visual.tick = e.visual.tick.wrapping_add(1)
    }
}
fn wave(dst: &mut [u8], frame: u32) {
    let old = dst.to_vec();
    let mut grid = [[[0f32; 2]; 61]; 35];
    for (j, row) in grid.iter_mut().enumerate() {
        for (i, a) in row.iter_mut().enumerate() {
            let d = (i as i32 * 8 - 240).pow(2) + (j as i32 * 8 - 136).pow(2);
            // ULJM05433 2F790..2F870: independent signed fixed-point
            // conversion paths for texture displacement and vertex color.
            let phase = 4 * d - ((frame << 16) as i32) / 120;
            let sine = Effect::sine(phase);
            let amplitude = 96 * sine;
            let weight = (3600 - (d >> 4)).max(0);
            let scaled = if amplitude < 0 {
                amplitude + 65535
            } else {
                amplitude
            };
            let y = j as i32 * 8 + ((scaled >> 20) * weight) / 3600;
            let light = (((scaled >> 16) * weight) / 3600) >> 4;
            *a = [
                y.clamp(0, 272) as f32,
                (127 + ((light << 7) + 768) / 12) as f32,
            ];
        }
    }
    for (i, d) in dst.chunks_exact_mut(4).enumerate() {
        let (x, y) = (i % 480, i / 480);
        let (u, v) = (x / 8, y / 8);
        let (a, b) = (((x % 8) as f32 + 0.5) / 8., ((y % 8) as f32 + 0.5) / 8.);
        let interp = |k: usize| {
            if a + b <= 1. {
                grid[v][u + 1][k] * a + grid[v + 1][u][k] * b + grid[v][u][k] * (1. - a - b)
            } else {
                grid[v][u + 1][k] * (1. - b)
                    + grid[v + 1][u][k] * (1. - a)
                    + grid[v + 1][u + 1][k] * (a + b - 1.)
            }
        };
        let mut px = sample(&old, x as f32 + 0.5, interp(0));
        let light = interp(1);
        for c in &mut px[..3] {
            *c = (f32::from(*c) * light / 255.).round() as u8
        }
        d.copy_from_slice(&px);
    }
}
fn fog(dst: &mut [u8], im: &Image, n7: bool, p: &[i32; 16], s: &mut State) {
    // 287E4..288DC uses integer slopes per 60 ticks. Each leg
    // clamps to its endpoint before reversing, including descending pairs.
    let ramp = |i: usize, scale: i64, tick: u32| {
        let start = p[i] as i64 * scale;
        let delta = (p[i + 1] - p[i]) as i64 * scale;
        let step = delta / (60 * i64::from(p[i + 2].max(1)));
        if step == 0 || p[i + 2] == 0 {
            return start;
        }
        let leg = (delta.abs() + step.abs() - 1) / step.abs();
        let t = i64::from(tick) % (2 * leg);
        if t < leg {
            start + t * step
        } else {
            start + delta - (t - leg) * step
        }
    };
    let osc = |i: usize| {
        let period = p[i + 2].max(1) as u32;
        let phase = (s.tick.wrapping_mul(1 + 65536 / (5 * period)) & 65535) >> 5;
        p[i] as f32
            + (p[i + 1] - p[i]) as f32
                * (0.5 + 0.5 * Effect::sine((phase << 5) as i32) as f32 / 65536.)
    };
    let (uv, alpha) = if n7 {
        let uv: [f32; 2] = std::array::from_fn(|i| {
            s.uv[i] = (s.uv[i] - 2 * ramp(8 + i * 3, 256, s.tick)) % (1 << 25);
            ((s.uv[i] >> [15, 13][i]) & 1023) as f32 / 16.
        });
        let intensity = ramp(5, 65536, s.tick.wrapping_add(1)) >> 16;
        (
            uv,
            [3, 4].map(|i| ((intensity * p[i] as i64 / 15) * 2).clamp(0, 255) as f32),
        )
    } else {
        (
            [osc(8), osc(11)],
            [3, 4].map(|i| ((osc(5) * 128.) as i32 * p[i] >> 8) as f32 * 2.),
        )
    };
    for (i, d) in dst.chunks_exact_mut(4).enumerate() {
        let y = ((i / 480) as f32 + if n7 { 0.5 } else { 104.5 }) / 480.;
        let c = tile(
            im,
            uv[0] + ((i % 480) as f32 + 0.5) * 64. / 480.,
            uv[1] + y * 64.,
        );
        let rgb = std::array::from_fn(|k| {
            if n7 {
                (c[k] as i32 * p[k] / 31).clamp(0, 255) as u8
            } else {
                c[k]
            }
        });
        let alpha = alpha[0] + (alpha[1] - alpha[0]) * y;
        mix(d, rgb, (alpha * c[3] as f32 / 255.) as i32, false)
    }
}

pub(super) fn advance(e: &mut Effect, seed: &mut u64) {
    if !matches!(e.kind, 1 | 2 | 4 | 6) {
        return;
    }
    let p = e.params.map(i32::from);
    e.visual.pending.clear();
    for group in &mut e.visual.petals {
        group.clear()
    }
    let warm = if e.visual.tick == 0 && e.mode == 1 && !e.leaving {
        if e.kind < 4 { 30 } else { 300 }
    } else {
        0
    };
    for step in 0..=warm {
        particles(e.kind, seed, &p, e.leaving, &mut e.visual, step == warm)
    }
    e.visual.tick = e.visual.tick.wrapping_add(1);
}
fn draw_particles(e: &mut Effect, art: &Art, d: &mut [u8], p: &[i32; 16]) {
    for [x, y, z, dx, dy, phase] in e.visual.pending.drain(..).rev() {
        match e.kind {
            1 => {
                let n = dx.abs().max(dy.abs()).max(1);
                let rgb = std::array::from_fn(|k| (p[4 + k] * 17).clamp(0, 255) as u8);
                for i in 0..=n {
                    let x = (x + i * dx / n).rem_euclid(640);
                    let y = y + i * dy / n;
                    if (0..480).contains(&x) && (0..272).contains(&y) {
                        mix(
                            &mut d[4 * (480 * y + x) as usize..],
                            rgb,
                            17 * (p[7] * (n - i) + p[8] * i) / n,
                            false,
                        )
                    }
                }
            }
            2 => {
                let (sn, cs) = (-(p[1] as f32).to_radians()).sin_cos();
                let points = [
                    (-30., -50., 16),
                    (-6., 400., 0),
                    (0., -50., 96),
                    (6., 400., 0),
                    (30., -50., 16),
                ]
                .map(|(x, y, c)| {
                    [
                        x as f32 + cs * x - sn * y,
                        y as f32 + sn * x + cs * y,
                        (c - phase).max(0) as f32 * 255. / 128.,
                        0.,
                    ]
                });
                let rgb = std::array::from_fn(|i| (p[i + 2] * 17).clamp(0, 255) as u8);
                for v in points.windows(3) {
                    triangle(d, v, |dst, alpha, _| mix(dst, rgb, alpha as i32, true))
                }
            }
            6 => {
                let lerp = |i: usize, j: usize| p[i] + (p[j] - p[i]) * z / 128;
                let x = (x / 16 + Effect::sine(phase) / 2048).rem_euclid(640);
                let size = lerp(4, 5);
                sprite(
                    art.images[5].as_ref().unwrap(),
                    d,
                    [0, 32 * dx, 32, 32],
                    [16 * x, (y >> 4) << 4, 16 * size, 16 * size],
                    [255, 255, 255, (lerp(6, 7).clamp(0, 255) as u8) & !1],
                )
            }
            _ => unreachable!(),
        }
    }
}
// CFD0 and 272A8 both call BBB5C. Use the same stream as script draws.
fn particles(kind: u8, seed: &mut u64, p: &[i32; 16], leaving: bool, s: &mut State, visible: bool) {
    let mut rand = |n: i32| crate::scene::random_step(seed) % n;
    let rain = |a: &mut Particle, rand: &mut dyn FnMut(i32) -> i32| {
        a.x = rand(640);
        a.y = -2 * rand(300);
        let speed = 150 + rand(50);
        let angle = (90 + p[1] + rand(6) - 3).wrapping_mul(65536) / 360;
        a.dx = speed * crate::host::handheld::motion::wave(angle, true) / 65536;
        a.dy = speed * Effect::sine(angle) / 65536;
    };
    let count = match kind {
        1 => p[0].clamp(0, 1000) as usize,
        2 => 30,
        4 => p[0].clamp(0, 256) as usize,
        _ => 100,
    };
    let slots = if kind == 1 { 1000 } else { count };
    if !leaving {
        s.particles.resize_with(slots, || Particle {
            phase: -1,
            ..Default::default()
        });
        if kind == 1 {
            for a in &mut s.particles {
                if a.phase < 0 {
                    rain(a, &mut rand);
                    a.phase = 0;
                }
            }
        }
    }
    let mut spawn_snow = !leaving && s.tick % ((p[3] / 2).max(1) as u32) == 0;
    // 6D08 links command blocks at the head of an ordering bucket.
    // 28AB0 chooses a bucket by depth, not an additive blend mode.
    let petals = &mut s.petals;
    let mut slot = 0;
    for a in &mut s.particles {
        if a.phase < 0 {
            if leaving {
                continue;
            }
            match kind {
                2 => {
                    a.phase = 255;
                    a.dy = -1 - rand(3);
                    a.x = p[0] + rand(192) - 96;
                    a.y = rand(80) - 40;
                    a.z = 1000 + rand(500);
                }
                4 => {
                    a.angles = std::array::from_fn(|_| rand(4096));
                    let x = rand(1312) - 400;
                    a.curve = [
                        [x, -rand(100)],
                        [rand(480), rand(272)],
                        [rand(480), rand(272)],
                        [x + 128 + 128 * rand(4), 272],
                    ];
                    a.z = 500 + rand(2000);
                    a.phase = 0;
                }
                6 if spawn_snow => {
                    spawn_snow = false;
                    a.phase = 0;
                    a.x = rand(480) * 16;
                    a.y = -rand(100) * 16;
                    a.z = rand(128);
                    a.dx = rand(4)
                }
                _ => continue,
            }
        }
        let alive = match kind {
            1 => {
                slot += 1;
                if slot > count {
                    if leaving {
                        a.phase = -1
                    }
                    continue;
                }
                if a.y > 272 {
                    if leaving {
                        a.phase = -1;
                        continue;
                    }
                    rain(a, &mut rand)
                }
                a.x = a.x.rem_euclid(640);
                if visible {
                    s.pending.push([a.x, a.y, a.z, a.dx, a.dy, a.phase]);
                }
                a.x += a.dx / 6 + 1;
                a.y += a.dy / 6 + 1;
                true
            }
            2 => {
                a.phase += a.dy;
                if a.phase < 8 {
                    a.phase = 8;
                    a.dy = 1 + rand(3)
                }
                if visible && a.phase < 96 {
                    s.pending.push([a.x, a.y, a.z, a.dx, a.dy, a.phase]);
                }
                a.phase < 256
            }
            4 => {
                if visible {
                    for (i, n) in [227, 170, 113].into_iter().enumerate() {
                        a.angles[i] = (a.angles[i] + rand(n)) as i16 as i32;
                    }
                    let t = a.phase as f32 / 4096.;
                    let u = 1. - t;
                    let coord = |i: usize| {
                        [u * u * u, 3. * t * u * u, 3. * t * t * u, t * t * t]
                            .into_iter()
                            .zip(a.curve)
                            .map(|(w, c)| w * c[i] as f32)
                            .sum::<f32>()
                    };
                    let scale = (p[1] * (2500 - a.z) / 1500) as f32 / 128.;
                    let [(sx, cx), (sy, cy), (sz, cz)] = a.angles.map(|v| {
                        ((v % 4096 - 2048) as f32 * f32::from_bits(0x40490fd8) / 4096.).sin_cos()
                    });
                    // 28464 and Never7 27DD0: half-turn in 4096 units.
                    // Vertices are truncated to 1/16 and shifted before submission.
                    let project = |v: f32| (((v * 16.) as i32) >> 4) as f32;
                    let quad = [
                        (-8., -8., 0., 0.),
                        (8., -8., 15., 0.),
                        (-8., 8., 0., 15.),
                        (8., 8., 15., 15.),
                    ]
                    .map(|(x, y, u, v)| {
                        let xx = cy * x + sy * sx * y;
                        let yy = cx * y;
                        [
                            project(coord(0) + scale * (cz * xx - sz * yy)),
                            project(coord(1) + scale * (sz * xx + cz * yy)),
                            u,
                            v,
                        ]
                    });
                    petals[usize::from(a.z < 1500)].push(quad);
                }
                a.phase += ((3000 - a.z) / 40 / 4).max(5) + 1;
                a.phase < 4096
            }
            _ => {
                let lerp = |i: usize, j: usize| p[i] + (p[j] - p[i]) * a.z / 128;
                if visible {
                    s.pending.push([a.x, a.y, a.z, a.dx, a.dy, a.phase]);
                }
                a.phase = (a.phase + 256) & 65535;
                a.x = a.x.wrapping_add(p[11]);
                a.y = a.y.wrapping_add(lerp(9, 8) + 1);
                a.y <= p[10] * 16
            }
        };
        if !alive {
            a.phase = -1
        }
    }
    if leaving {
        s.particles.retain(|a| a.phase >= 0)
    }
    if !visible {
        s.tick = s.tick.wrapping_add(1)
    }
}
// 6C54/6D08 thread GE blocks through the ordering table. Depth
// affects submission only. Both halves must use the same particle tick.
pub(super) fn bucket(e: &Effect, art: &Art) -> u8 {
    match e.kind {
        1 if e.params[2] != 0 => 1,
        4 => 1,
        5 if art.n7 => 1,
        6 => match e.params[12] {
            0 => 4,
            2 => 5,
            _ => 1,
        },
        11 | 13 => 5,
        _ => 4,
    }
}
pub(super) fn flush_petals(e: &mut Effect, art: &Art, d: &mut [u8], bucket: u8) {
    let Some(im) = art.images[4].as_ref() else {
        return;
    };
    let quads = &mut e.visual.petals[usize::from(bucket == 4)];
    for quad in quads.drain(..).rev() {
        for v in quad.windows(3) {
            triangle(d, v, |dst, u, v| {
                let [r, g, b, alpha] = tile(im, u.clamp(0.5, 15.5), v.clamp(0.5, 15.5));
                mix(dst, [r, g, b], alpha.into(), false)
            })
        }
    }
}
fn triangle(dst: &mut [u8], v: &[[f32; 4]], paint: impl Fn(&mut [u8], f32, f32)) {
    let (a, b, c) = (v[0], v[1], v[2]);
    let det = (b[1] - c[1]) * (a[0] - c[0]) + (c[0] - b[0]) * (a[1] - c[1]);
    if det.abs() < 0.001 {
        return;
    }
    let range = |k: usize, n: usize| {
        (a[k].min(b[k]).min(c[k]).floor() as usize)
            ..(a[k].max(b[k]).max(c[k]).ceil() as usize).min(n)
    };
    for j in range(1, 272) {
        for i in range(0, 480) {
            let (x, y) = (i as f32 + 0.5 - c[0], j as f32 + 0.5 - c[1]);
            let u = ((b[1] - c[1]) * x + (c[0] - b[0]) * y) / det;
            let w = ((c[1] - a[1]) * x + (a[0] - c[0]) * y) / det;
            if u >= 0. && w >= 0. && u + w <= 1. {
                let attr = |k: usize| a[k] * u + b[k] * w + c[k] * (1. - u - w);
                paint(&mut dst[(j * 480 + i) * 4..], attr(2), attr(3))
            }
        }
    }
}
