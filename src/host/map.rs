use super::image::Image;
use crate::{Archive, bip, invalid, texture};
use std::{
    io,
    path::{Path, PathBuf},
};

type Point = (i32, i32);
#[derive(Default)]
struct Route {
    points: Vec<Point>,
    progress: usize,
}
#[derive(Default)]
pub struct Map {
    path: PathBuf,
    active: bool,
    labels: Option<Image>,
    dot: Option<Image>,
    points: [Option<(u8, Point)>; 4],
    routes: [Route; 2],
    frame: usize,
}
impl Map {
    pub fn new(root: &Path) -> Self {
        Self {
            path: root.join("etc.afs"),
            ..Default::default()
        }
    }
    pub fn enable(&mut self, enabled: bool) -> io::Result<()> {
        self.active = enabled;
        if !enabled {
            return Ok(());
        }
        self.points.fill(None);
        self.routes = Default::default();
        self.frame = 0;
        if self.labels.is_none() {
            let mut archive = Archive::open(&self.path)?;
            let id = super::game::lookup(&archive, b"MAP")?;
            let pack = bip::decompress(&archive.read(id)?)?;
            // The extended map service assigns TIM2 indices 23,25,24 to
            // texture slots 20,21,22. Coordinates come from the scene.
            let load = |idx| -> io::Result<Image> {
                let im = texture::tim2_member(&pack, idx)?;
                Ok(Image {
                    w: im.width,
                    h: im.height,
                    rgba: im.pixels,
                })
            };
            self.labels = Some(load(23)?);
            self.dot = Some(load(25)?);
        }
        Ok(())
    }
    pub fn point(&mut self, slot: u8, kind: u8, x: i16, y: i16) -> io::Result<()> {
        let cell = self.points.get_mut(slot as usize).ok_or_else(invalid)?;
        *cell = (kind != 0xfe).then_some((kind, (x.into(), y.into())));
        Ok(())
    }
    pub fn route(&mut self, slot: u8, source: &[u8], offset: usize) -> io::Result<usize> {
        let route = self.routes.get_mut(slot as usize).ok_or_else(invalid)?;
        let mut points = Vec::new();
        if offset != 0 {
            let mut data = source.get(offset..).ok_or_else(invalid)?;
            loop {
                let x = i16::from_le_bytes(data.get(..2).ok_or_else(invalid)?.try_into().unwrap());
                if x == -1 {
                    break;
                }
                let record = data.get(..4).ok_or_else(invalid)?;
                let y = i16::from_le_bytes([record[2], record[3]]);
                if points.len() >= 4096 {
                    return Err(invalid());
                }
                points.push((x.into(), y.into()));
                data = &data[4..];
            }
        }
        let ticks = points.len() * 16;
        *route = Route {
            points,
            progress: 0,
        };
        Ok(ticks)
    }
    pub fn draw(&mut self, pixels: &mut [u8]) {
        if !self.active {
            return;
        }
        let (Some(labels), Some(dot)) = (&self.labels, &self.dot) else {
            return;
        };
        let pulse =
            (128. + 127. * (std::f64::consts::TAU * (self.frame % 120) as f64 / 120.).sin()) as u8;
        for &(kind, (x, y)) in self.points.iter().flatten() {
            if kind != 255 {
                labels.region(
                    pixels,
                    480,
                    (x, y),
                    [0, usize::from(kind) * 20, 64, 20],
                    255,
                )
            }
            dot.region(pixels, 480, (x - 4, y - 4), [0, 0, 8, 8], pulse);
        }
        for route in &mut self.routes {
            for (i, pair) in route.points.windows(2).enumerate() {
                let available = route.progress.saturating_sub(i * 32).min(32);
                if available == 0 {
                    break;
                }
                let [(x0, y0), (x1, y1)] = [pair[0], pair[1]];
                for t in 0..available as i32 {
                    let x = x0 + (x1 - x0) * t / 32;
                    let y = y0 + (y1 - y0) * t / 32;
                    dot.region(pixels, 480, (x - 2, y - 2), [0, 0, 4, 4], 255)
                }
            }
            route.progress = (route.progress + 2).min(route.points.len() * 32);
        }
        self.frame = self.frame.wrapping_add(1);
    }
}
