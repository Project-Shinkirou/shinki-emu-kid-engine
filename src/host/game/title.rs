//! Title composition and polling, driven by the SC3 task sequence.
use super::{Game, companion, image, stem};
use crate::invalid;
use std::io;
const WIDTH: i32 = 250;
const HEIGHT: i32 = 48;
const ROWS: i32 = 6;
const LEFT: i32 = 76;
const TOP: i32 = 264;

// Both PC dispatchers reference a run of five mask names in reverse
// storage order immediately before the secondary background filename.
fn masks(data: &[u8], prefix: &[u8]) -> Option<Vec<Vec<u8>>> {
    let secondary = [prefix, b"_bg2.cps"].concat();
    let start = data
        .windows(secondary.len())
        .position(|w| w.eq_ignore_ascii_case(&secondary))?;
    let masks: Vec<_> = data[..start]
        .rsplit(|&b| b == 0)
        .filter(|v| !v.is_empty())
        .take(5)
        .map(<[u8]>::to_vec)
        .collect();
    (masks.len() == 5
        && masks.iter().all(|v| {
            v.len() <= 24
                && v.get(..prefix.len())
                    .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
                && v.to_ascii_lowercase().ends_with(b".cps")
        }))
    .then_some(masks)
}

impl Game {
    pub(crate) fn move_pointer(&mut self, x: i32, y: i32) {
        self.pointer = (x, y)
    }
    fn load_title(&mut self) -> io::Result<()> {
        // 8FF7 selects a color-keyed sheet. F504 selects the alpha
        // variant. Only pair resources with the same background prefix.
        let suffixes: [&[u8]; 2] = if self.extended {
            [b"_menu2", b"_menu"]
        } else {
            [b"_menu", b"_menu2"]
        };
        let prefix = suffixes
            .iter()
            .find_map(|suffix| {
                self.system.entries().iter().find_map(|entry| {
                    let name = stem(&entry.name).to_ascii_lowercase();
                    let prefix = name.strip_suffix(*suffix)?;
                    super::lookup(&self.system, &[prefix, b"_bg"].concat()).ok()?;
                    Some(prefix.to_vec())
                })
            })
            .ok_or_else(invalid)?;
        let prefix = prefix.as_slice();
        let bg = [prefix, b"_bg"].concat();
        let mut background = image(&mut self.system, &bg)?;
        let mut active = [false; 5];
        for (i, flag) in active[..4].iter_mut().enumerate() {
            *flag = self.state.get(203 + i as i32)? != 0
        }
        active[4] = (207..=209).try_fold(0i32, |sum, i| {
            self.state.get(i).map(|n| sum.wrapping_add(n))
        })? != 0;
        // Both builds clear the secondary bitmap's alpha before accumulating
        // route masks. D keeps the bitmap in slot 24 when loading its menu texture.
        let secondary = [prefix, b"_bg2"].concat();
        if active.contains(&true)
            || (self.extended && super::lookup(&self.system, &secondary).is_ok())
        {
            let mut overlay = image(&mut self.system, &secondary)?;
            for px in overlay.rgba.as_chunks_mut::<4>().0 {
                px[3] = 0;
            }
            if active.contains(&true) {
                if let Some(names) = companion::find(&self.source, |data, _| masks(data, prefix)) {
                    for (name, enabled) in names.iter().zip(active) {
                        if enabled {
                            let index = super::lookup(&self.system, name)?;
                            overlay.add_mask(&self.system.read(index)?)?;
                        }
                    }
                    overlay.composite_bitmap(&mut background, self.surfaces.mode)?;
                } else {
                    self.missing.record("SC3 title masks", 0x1026, None);
                }
            }
            if self.extended {
                self.surfaces.install_bitmap(24, (overlay, None), 0, &[])?;
            }
        }
        let mut selected = None;
        for suffix in suffixes {
            let key = [prefix, suffix].concat();
            let Ok(id) = super::lookup(&self.system, &key) else {
                continue;
            };
            let bytes = self.system.read(id)?;
            let Ok((mut menu, reserved)) = super::Image::decode_surface(&bytes) else {
                continue;
            };
            if menu.w != WIDTH as usize || menu.h != (HEIGHT * ROWS) as usize {
                continue;
            }
            let keyed = suffix == b"_menu";
            if keyed == self.extended {
                self.missing
                    .record("SC3 alternate title sheet", 0x1026, Some(id as i32));
            }
            if keyed && self.extended {
                for pixel in menu.rgba.as_chunks_mut::<4>().0 {
                    pixel[3] = if pixel[..3] == [0, 255, 0] { 0 } else { 255 };
                }
            }
            self.title_color_key = keyed && !self.extended;
            selected = Some((
                menu,
                if keyed && self.extended {
                    None
                } else {
                    reserved
                },
            ));
            break;
        }
        self.surfaces.install_decoded(
            24,
            selected.ok_or_else(invalid)?,
            1,
            &[WIDTH as u8, 0, HEIGHT as u8, 0],
        )?;
        self.prepare_background(8, 2)?;
        self.bg_name = bg;
        self.background = Some(background.into());
        self.origin = (0, 0);
        for id in [0, 23, 56, 59] {
            self.state.set(id, 0)?
        }
        self.menu_input = false;
        Ok(())
    }
    pub(super) fn title_command(&mut self, mode: i32) -> io::Result<()> {
        match mode {
            0 => self.load_title(),
            1 => {
                let selected = self.state.get(0)?;
                if !(1..=ROWS).contains(&selected) {
                    return self.state.local(0, 0);
                }
                self.state.local(32, LEFT << 16)?;
                self.state
                    .local(33, (TOP + (selected - 1) * HEIGHT) << 16)?;
                self.state.local(34, 140)?;
                self.state.local(35, (24 << 16) + selected - 1)?;
                if !self.extended {
                    self.state.local(38, 0xff00)?
                }
                self.state.local(
                    0,
                    if self.title_color_key {
                        0x20020000
                    } else {
                        0x20008000
                    },
                )
            }
            2 => {
                let (x, y) = self.state.pointer;
                let mut selected = self.state.get(0)?;
                if y != 2000 {
                    selected = if (LEFT..LEFT + WIDTH).contains(&x)
                        && (TOP..TOP + HEIGHT * ROWS).contains(&y)
                    {
                        1 + (y - TOP) / HEIGHT
                    } else {
                        0
                    };
                }
                let keys = self.state.input_masks[1];
                if keys & 4 != 0 {
                    // N 409050 / D 40F550 use unsigned JBE/JNB for
                    // keyboard navigation even when y=2000 retains word 0.
                    selected = if selected as u32 <= 1 {
                        ROWS
                    } else {
                        selected.wrapping_sub(1)
                    }
                }
                if keys & 8 != 0 {
                    selected = if selected as u32 >= ROWS as u32 {
                        1
                    } else {
                        selected + 1
                    }
                }
                #[cfg(debug_assertions)]
                if !self.menu_input
                    && (keys & 0x100 == 0 || selected == 0)
                    && std::env::var_os("KID_SC3_EVENTS").is_some()
                {
                    let flags = (200..=210)
                        .filter(|&i| self.state.get(i).unwrap_or_default() != 0)
                        .collect::<Vec<_>>();
                    eprintln!("SC3 title ready flags={flags:?}");
                }
                self.menu_input = keys & 0x100 == 0 || selected == 0;
                self.state.set(0, selected)
            }
            _ => Ok(()),
        }
    }
}
