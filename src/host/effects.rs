use super::{Missing, game::lookup, image::Image, surfaces::Surfaces};
use crate::{Archive, vm::State};
use std::io;

pub(super) struct Renderer<'a> {
    pub extended: bool,
    pub prepared: Option<&'a mut PreparedEffects>,
    pub light: Option<&'a [u8; 64]>,
}

// The direct path has no resident restore script. Match the same
// bank checks and order as the script: filter before layers, then
// flash, particles and fog. A saved byte cannot start another bank.
pub(super) fn restore_modes(slot: &crate::slot::Slot) -> [Option<i32>; 4] {
    let data = slot.encoded();
    let particles = i32::from(data[105]);
    let overlay = i32::from(data[106]);
    let flash = i32::from(data[107]);
    [
        (overlay == 32).then_some(overlay),
        (12..=14).contains(&flash).then_some(flash),
        matches!(particles,15..=18|26..=30).then_some(particles),
        (19..=24).contains(&overlay).then_some(overlay),
    ]
}

type Decoded = io::Result<(Image, Option<u8>)>;
pub(super) type PreparedEffects = std::collections::BTreeMap<&'static str, Decoded>;

fn decode(system: &mut Archive, name: &str) -> Decoded {
    let id = lookup(system, name.as_bytes())?;
    Image::decode_surface(&system.read(id)?)
}
fn suppressed(mode: i32, reduced: bool) -> bool {
    reduced && matches!(mode,15..=24|26..=31)
}
pub(super) fn prepare_effects(
    system: &mut Archive,
    slot: &crate::slot::Slot,
    extended: bool,
    reduced: bool,
) -> PreparedEffects {
    let mut prepared = PreparedEffects::new();
    for mode in restore_modes(slot).into_iter().flatten() {
        if !suppressed(mode, reduced) {
            for &(_, name, _, _) in assets(extended, mode) {
                prepared.entry(name).or_insert_with(|| decode(system, name));
            }
        }
    }
    prepared
}

fn assets(extended: bool, mode: i32) -> &'static [(i32, &'static str, u16, u16)] {
    match (extended, mode) {
        (false, 15 | 16) => &[(37, "sakura2", 24, 24)],
        (true, 15 | 16) => &[(37, "sakura2_", 24, 24)],
        (false, 17 | 18) => &[(37, "sakura", 24, 24)],
        (true, 17 | 18) => &[(37, "sakura_", 24, 24)],
        (true, 19 | 20) => &[(42, "fog_a", 0, 0)],
        (true, 21) => &[(43, "fog_a", 0, 0)],
        (true, 22) => &[(42, "fog_c", 0, 0)],
        (true, 23 | 24) => &[(42, "fog_a", 0, 0), (43, "fog_b", 0, 0)],
        (false, 19) => &[(25, "fog2", 0, 0)],
        (false, 20) => &[(25, "fog3", 0, 0)],
        (false, 21) => &[(24, "fog5", 0, 0)],
        (false, 22) => &[(25, "fog1", 0, 0)],
        (false, 23) => &[(25, "fog3", 0, 0), (24, "fog4", 0, 0)],
        (false, 24) => &[(24, "fog2", 0, 0)],
        (false, 26) => &[(37, "rain", 16, 32)],
        (true, 26) => &[(37, "rain2", 16, 32)],
        (_, 27) => &[(24, "komore_lm", 320, 448)],
        (_, 28) => &[(24, "komore_rm", 320, 448)],
        (_, 29) => &[(24, "komore_ly", 320, 448)],
        (_, 30) => &[(24, "komore_ry", 320, 448)],
        (_, 31) => &[(25, "light", 0, 0)],
        (_, 32) => &[(25, "filter", 0, 0)],
        _ => &[],
    }
}

// SC3 has separate effect banks. A stop command addresses a category,
// not necessarily the value passed to the corresponding start command.
pub(super) fn effect(
    state: &mut State,
    system: &mut Archive,
    surfaces: &mut Surfaces,
    missing: &mut Missing,
    renderer: Renderer<'_>,
    start: bool,
    mode: i32,
) -> io::Result<()> {
    let extended = renderer.extended;
    // The extended filter refresh sets auxiliary word 145, but stores
    // the ordinary filter ID in the slot record (15760).
    // Both scripts request refresh from the graphics-settings task.
    // The classic table stops at 32, so reuse its filter rather than
    // falling through into the adjacent opcode table.
    let mode = if start && mode == 33 {
        if extended {
            state.set(145, 1)?;
        }
        32
    } else {
        mode
    };
    let (flags, bank): (&[u16], Option<i32>) = if start {
        match mode {
            // Both PC tables point here to a single RET (1A340 / 15990).
            0..=3 | 7..=11 | 25 => return Ok(()),
            4 => (&[56, 55], None),
            5 => (&[56, 54], None),
            6 => (&[56, 53], None),
            12 => (&[52, 53], Some(107)),
            13 => (&[52, 55], Some(107)),
            14 => (&[52, 54], Some(107)),
            15 | 17 => (&[40], Some(105)),
            16 | 18 => (&[41], Some(105)),
            20 if extended => (&[42], Some(106)),
            21 if extended => (&[46], Some(106)),
            23 if extended => (&[42, 44], Some(106)),
            24 if extended => (&[45, 46], Some(106)),
            19 | 20 | 22 => (&[43], Some(106)),
            21 | 24 => (&[44], Some(106)),
            23 => (&[43, 44], Some(106)),
            26 => (&[47], Some(105)),
            27 | 29 => (&[49], Some(105)),
            28 | 30 => (&[48], Some(105)),
            31 => (&[50], None),
            32 => (&[51], Some(106)),
            _ => {
                missing.record("SC3", 0x1001, Some(mode));
                return Ok(());
            }
        }
    } else {
        match mode {
            5 | 10 => return Ok(()),
            0 if extended => (&[42, 43], Some(106)),
            1 if extended => (&[42], Some(106)),
            3 if extended => (&[42, 44], Some(106)),
            4 if extended => (&[45, 46], Some(106)),
            0..=2 => (&[43], Some(106)),
            3 => (&[43, 44], Some(106)),
            4 => (&[44], Some(106)),
            6 => (&[47], Some(105)),
            7 => (&[48, 49], Some(105)),
            8 => return state.reset_effects(extended),
            9 => (&[50], None),
            11 => (&[52, 53, 54, 55], Some(107)),
            12 => (&[40, 41], Some(105)),
            13 => (&[51], Some(106)),
            _ => {
                missing.record("SC3", 0x1002, Some(mode));
                return Ok(());
            }
        }
    };
    if let Some(key) = bank {
        state.set(key, if start { mode } else { 0 })?;
    }
    // Reduced effects suppress the resource and task trigger, while the
    // original still records the requested bank for a later restore.
    if start && suppressed(mode, state.get(88)? != 0) {
        return Ok(());
    }
    for &flag in flags {
        state.set_flag(flag, start)
    }
    if !start {
        return Ok(());
    }
    let mut prepared = renderer.prepared;
    for &(slot, name, w, h) in assets(extended, mode) {
        let decoded = prepared
            .as_deref_mut()
            .and_then(|entries| entries.remove(name))
            .unwrap_or_else(|| decode(system, name));
        let Ok(im) = decoded else {
            surfaces.remove(slot);
            missing.record("SC3 effect surface", 0x1001, Some(mode));
            continue;
        };
        match mode {
            31 => {
                // 2E938 / 340B8: four square light sprites packed in a row.
                let regions = renderer.light.filter(|bytes| {
                    bytes.as_chunks::<16>().0.iter().all(|r| {
                        let [x, y, w, h] = std::array::from_fn(|i| crate::word(&r[4 * i..]));
                        w > 0
                            && h > 0
                            && x.saturating_add(w) <= im.0.w
                            && y.saturating_add(h) <= im.0.h
                    })
                });
                if let Some(table) = regions {
                    surfaces.install_decoded(slot, im, 2, table)?;
                } else {
                    missing.record("SC3 light atlas", 0x1001, Some(mode));
                    surfaces.install_decoded(slot, im, 0, &[])?;
                }
            }
            _ if w != 0 && h != 0 => surfaces.install_decoded(
                slot,
                im,
                1,
                &[w.to_le_bytes(), h.to_le_bytes()].concat(),
            )?,
            _ => surfaces.install_decoded(slot, im, 0, &[])?,
        }
    }
    Ok(())
}

// 7C90 and 80B0 split the texture into two horizontal tiles, each
// stretched over the viewport. The vertical split wraps the same tile.
// Interpolate the diffuse alpha across screen space, not texture space.
pub(super) fn fog(
    image: &Image,
    pixels: &mut [u8],
    format: super::image::PixelMode,
    reg: impl Fn(i32) -> i32,
) {
    const W: usize = 800;
    const H: usize = 600;
    if image.w == 0 || image.h == 0 || pixels.len() != W * H * 4 {
        return;
    }
    let mode = reg(37);
    let phase = reg(32).rem_euclid(2 * W as i32) as usize;
    let x = match mode {
        0 | 1 => phase,
        2 => 2 * W - 1 - phase,
        _ => return,
    };
    let y = if mode == 0 {
        0
    } else {
        reg(33).rem_euclid(H as i32) as usize
    };
    let cutoff = |percent: i32| format.cutoff(percent.clamp(0, 100) as u32) as i32;
    let top = cutoff(reg(44));
    let bottom = cutoff(reg(45));
    let columns: [usize; W] = std::array::from_fn(|col| ((x + col) % (2 * W)) * image.w / (2 * W));
    for (row, line) in pixels.as_chunks_mut::<{ W * 4 }>().0.iter_mut().enumerate() {
        let sy = ((row + y) % H) * image.h / H;
        let from = sy * image.w * 4;
        let source = image.rgba[from..from + image.w * 4].as_chunks::<4>().0;
        let threshold = (top + (bottom - top) * row as i32 / H as i32) as u8;
        for (dst, &col) in line.as_chunks_mut::<4>().0.iter_mut().zip(&columns) {
            let mut src = source[col];
            let alpha = format
                .texture_alpha(u32::from(src[3]))
                .saturating_sub(u32::from(threshold));
            if alpha == 0 {
                continue;
            }
            format.alpha_rgb(&mut src);
            super::image::blend_rgb(&mut src, dst, alpha + (alpha >> 7));
            src[3] = 255;
            *dst = src;
        }
    }
}
