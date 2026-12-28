//! System screens can be called from the title or from the running scene.
//! Returning leaves the caller's menu selection intact.
use super::{Archive, Command, Image, Player, decompress, invalid, texture};
use crate::bip::save::Settings;
use std::{io, path::Path};

pub(super) fn bundle(root: &Path, name: &[u8]) -> io::Result<Option<Vec<u8>>> {
    let mut archive = Archive::open(root.join("etc.afs"))?;
    let Some(index) = archive
        .entries()
        .iter()
        .position(|e| e.name.eq_ignore_ascii_case(name))
    else {
        return Ok(None);
    };
    decompress(&archive.read(index)?).map(Some)
}
pub(super) fn vignette(bundle: &[u8], preview: bool) -> Option<Vec<u8>> {
    let image = picture(bundle, 7).ok()?;
    if (image.w, image.h) != (32, 32) {
        return None;
    }
    let mut white = image;
    for p in white.rgba.chunks_exact_mut(4) {
        p[..3].fill(255);
    }
    let mut screen = vec![0; 480 * 272 * 4];
    super::sampling::sprite(
        &white,
        &mut screen,
        [0, 0, 32, 32],
        if preview {
            [0, 0, 120 * 16, 90 * 16]
        } else {
            [0, 0, 480 * 16, 272 * 16]
        },
        [255; 4],
    );
    if preview {
        // E17 4DF30 / N7 4D554 scissor, independent of the 120x90 sprite.
        return Some(
            screen
                .chunks_exact(480 * 4)
                .take(68)
                .flat_map(|row| row[..120 * 4].iter().step_by(4).copied())
                .collect(),
        );
    }
    Some(screen.into_iter().step_by(4).collect())
}
pub(super) fn picture(data: &[u8], index: usize) -> io::Result<Image> {
    bitmap(data, index, false)
}
pub(super) fn atlas(data: &[u8], index: usize) -> io::Result<Image> {
    bitmap(data, index, true)
}
fn bitmap(data: &[u8], index: usize, tile: bool) -> io::Result<Image> {
    let member = texture::member(data, index)?;
    let src = if member.starts_with(b"TIM2") {
        texture::tim2(member)?
    } else {
        texture::gim_bitmap(member, tile)?
    };
    Ok(Image {
        w: src.width,
        h: src.height,
        rgba: src.pixels,
    })
}

/// 79DE8 / 79E04 / 79E34. A one-pixel bias lets the increasing
/// fixed-point coordinate reach its exact integer destination.
#[derive(Default, Clone)]
pub(super) struct PageSlide(i32);
impl PageSlide {
    pub(super) fn advance(&mut self) -> i32 {
        self.toward(480)
    }
    pub(super) fn at(position: i32) -> Self {
        Self(position << 12)
    }
    pub(super) fn position(&self) -> i32 {
        self.0 >> 12
    }
    pub(super) fn toward(&mut self, target: i32) -> i32 {
        self.step_toward(target, 8)
    }
    pub(super) fn step_toward(&mut self, target: i32, divisor: i32) -> i32 {
        let biased = target + i32::from(self.position() < target);
        self.0 += ((biased << 12) - self.0) / divisor;
        self.0 >> 12
    }
}
/// 63484 / 634D4 / 635CC. Keep the selected row in the viewport until
/// an edge forces scrolling. Page movement scrolls the viewport first.
#[derive(Clone, Copy, Default)]
pub(super) struct ListCursor {
    pub index: usize,
    pub first: usize,
}
impl ListCursor {
    pub fn select(&mut self, index: usize, rows: usize) {
        self.index = index;
        self.first = self.first.min(index).max(index.saturating_sub(rows - 1));
    }
    pub fn navigate(&mut self, count: usize, rows: usize, direction: i32, page: usize) {
        if count == 0 || direction == 0 {
            return;
        }
        let last = count - 1;
        let forward = direction > 0;
        if (forward && self.index == last) || (!forward && self.index == 0) {
            self.select(if forward { 0 } else { last }, rows);
        } else if page == 0 {
            self.select(
                self.index
                    .saturating_add_signed(direction as isize)
                    .min(last),
                rows,
            );
        } else {
            let step = (direction as isize).saturating_mul(page as isize);
            self.first = self
                .first
                .saturating_add_signed(step)
                .min(count.saturating_sub(rows));
            self.select(self.index.saturating_add_signed(step).min(last), rows);
        }
    }
}

/// 3994 maps TEX members to 0x90-byte descriptors in graphics bank zero.
#[derive(Default)]
pub(super) struct ScrollArt {
    images: Option<(Image, Image)>,
    window: Option<Image>,
    pub(super) dialogue: Option<[Image; 2]>,
    pub(super) green_dialogue: Option<[Image; 2]>,
    pub(super) green_plate: Option<[Image; 2]>,
    pub(super) speaker_plate: Option<[Image; 2]>,
    background: Option<Image>,
    guide: Option<[Image; 3]>,
    settings_guide: Option<Image>,
    settings_heading: Option<Image>,
    pub(super) slots: Option<super::slots::SlotArt>,
    pub(super) trace_art: Option<[Image; 2]>,
    pub(super) choices: super::selection::ChoiceArt,
    badge: Option<Image>,
    visible: bool,
    bounce: i32,
    moving: bool,
}
impl ScrollArt {
    pub(super) fn tick(&mut self, frame: u32) {
        self.moving = false;
        self.visible = (frame / 20) & 1 == 0;
        // 62FB8 uses the display counter, not the number of menu redraws.
        let phase = (frame << 10) as i32;
        self.bounce = (super::motion::wave(phase, false) / 16384).abs();
    }
    pub fn load(base: &Path) -> io::Result<Self> {
        let Some(bundle) = bundle(base, b"TEX.BIP")? else {
            return Ok(Self::default());
        };
        let strip = picture(&bundle, 10)?;
        let arrows = picture(&bundle, 12)?;
        if (strip.w, strip.h, arrows.w, arrows.h) != (8, 32, 48, 48) {
            return Err(invalid());
        }
        let nested = |index| {
            crate::texture::member(&bundle, index)
                .ok()
                .and_then(|packed| decompress(packed).ok())
        };
        Ok(Self {
            background: picture(&bundle, 9)
                .ok()
                .filter(|im| (im.w, im.h) == (480, 272)),
            guide: (|| {
                Some([
                    picture(&bundle, 28).ok()?,
                    picture(&bundle, 29).ok()?,
                    atlas(&bundle, 30).ok()?,
                ])
            })()
            .filter(|[a, b, c]| (a.w, a.h, b.w, b.h, c.w, c.h) == (24, 24, 24, 24, 24, 160)),
            slots: nested(1).and_then(|data| super::slots::SlotArt::load(&data)),
            settings_heading: self::bundle(base, b"OPTION.BIP")
                .ok()
                .flatten()
                .and_then(|data| picture(&data, 2).ok())
                .filter(|im| (im.w, im.h) == (184, 24)),
            settings_guide: nested(4)
                .and_then(|data| picture(&data, 6).ok())
                .filter(|im| (im.w, im.h) == (48, 192)),
            trace_art: nested(2)
                .and_then(|data| Some([picture(&data, 1).ok()?, picture(&data, 2).ok()?]))
                .filter(|[labels, badge]| {
                    (labels.w, labels.h, badge.w, badge.h) == (48, 192, 10, 10)
                }),
            choices: super::selection::ChoiceArt::load(&bundle),
            speaker_plate: (|| Some([atlas(&bundle, 41).ok()?, atlas(&bundle, 16).ok()?]))()
                .filter(|[fill, edge]| (fill.w, fill.h, edge.w, edge.h) == (144, 24, 143, 24))
                .or_else(|| {
                    // The taller English Never7 layout pairs 17 with 16.
                    let pair = [atlas(&bundle, 17).ok()?, atlas(&bundle, 16).ok()?];
                    (pair.iter().all(|im| (im.w, im.h) == (143, 24))
                        && atlas(&bundle, 14).ok()?.h == 88)
                        .then_some(pair)
                }),
            dialogue: (|| Some([atlas(&bundle, 40).ok()?, atlas(&bundle, 14).ok()?]))()
                .filter(|pair| pair.iter().all(|a| (a.w, a.h) == (480, 72)))
                .or_else(|| {
                    // The taller Never7 TEX uses 15 for the fill. GIM stores
                    // 84 visible rows rounded up to 88 in the tiled surface.
                    let pair = [atlas(&bundle, 15).ok()?, atlas(&bundle, 14).ok()?];
                    pair.iter().all(|a| (a.w, a.h) == (480, 88)).then_some(pair)
                }),
            green_plate: (|| Some([atlas(&bundle, 44).ok()?, atlas(&bundle, 16).ok()?]))()
                .filter(|[fill, edge]| (fill.w, fill.h, edge.w, edge.h) == (144, 24, 143, 24)),
            green_dialogue: (|| Some([atlas(&bundle, 43).ok()?, atlas(&bundle, 14).ok()?]))()
                .filter(|pair| pair.iter().all(|a| (a.w, a.h) == (480, 72))),
            window: atlas(&bundle, 6)
                .ok()
                .filter(|im| im.w == 72 && im.h == 112),
            images: Some((strip, arrows)),
            badge: picture(&bundle, 13).ok().filter(|v| (v.w, v.h) == (8, 8)),
            ..Default::default()
        })
    }
    // 46264 submits four strips of descriptor 11, clipped at 480.
    pub(super) fn backdrop(&self, pixels: &mut [u8]) -> bool {
        if let Some(bg) = &self.background {
            bg.draw(pixels, 480, 0, 0);
            true
        } else {
            false
        }
    }
    // 39CF8 extends the final two columns of the page heading.
    pub(super) fn heading(pixels: &mut [u8], image: &Image) {
        let left = image.w.saturating_sub(2);
        if left == 0 || left >= 480 {
            return;
        }
        image.region(pixels, 480, (0, 0), [0, 0, left, image.h], 255);
        super::sampling::sprite(
            image,
            pixels,
            [left as i32, 0, 2, image.h as i32],
            [
                left as i32 * 16,
                0,
                (640 - left as i32) * 16,
                image.h as i32 * 16,
            ],
            [255; 4],
        );
    }
    // 6388C pairs a common button atlas with the screen's own captions.
    pub(super) fn guide(
        &self,
        pixels: &mut [u8],
        labels: &Image,
        entries: &[(usize, usize)],
        alpha: u8,
    ) -> bool {
        let Some([base, tint, buttons]) = &self.guide else {
            return false;
        };
        if labels.w < 48
            || entries
                .iter()
                .any(|&(button, label)| button * 16 >= buttons.h || label * 16 >= labels.h)
        {
            return false;
        }
        for (im, a) in [(base, 255), (tint, alpha.saturating_mul(2))] {
            super::sampling::sprite(
                im,
                pixels,
                [0, 0, 24, 24],
                [0, 248 * 16, 480 * 16, 24 * 16],
                [255, 255, 255, a],
            );
        }
        let step = 480 / (entries.len() + 1);
        for (i, &(button, label)) in entries.iter().enumerate() {
            let center = ((i + 1) * step) as i32;
            buttons.region(
                pixels,
                480,
                (center - 36, 254),
                [0, button * 16, 24, 16],
                255,
            );
            labels.region(
                pixels,
                480,
                (center - 12, 254),
                [0, label * 16, 48, 16],
                255,
            );
        }
        true
    }
    // 63F64 draws both nine-slice planes from bank-zero descriptor 3.
    // 63B5C rounds the height before multiplying by the animation phase.
    pub(super) fn window(&self, pixels: &mut [u8], [x, y, w, h]: [i32; 4], phase: i32, alpha: u8) {
        let phase = phase.clamp(0, 32);
        if phase == 0 {
            return;
        }
        let Some(sheet) = &self.window else {
            for row in pixels
                .as_chunks_mut::<1920>()
                .0
                .iter_mut()
                .skip(y.max(0) as usize)
                .take(h.max(0) as usize)
            {
                for pixel in row
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .skip(x.max(0) as usize)
                    .take(w.max(0) as usize)
                {
                    for channel in &mut pixel[..3] {
                        *channel = *channel / 2 + 32;
                    }
                }
            }
            return;
        };
        let mid_w = (w * 16 - 512).max(0) * phase / 32;
        let mid_h = ((h * 16 - 80) / 64).max(0) * phase * 2;
        let left = x * 16 + (w * 16 - mid_w) / 2 - phase * 16;
        let top = y * 16 + (h * 16 - mid_h) / 2 - phase * 8;
        let widths = [phase * 16, mid_w, phase * 16];
        let heights = [phase * 8, mid_h, phase * 8];
        for (base, opacity) in [(56, 255), (0, alpha.saturating_mul(2))] {
            let mut dy = top;
            for (dh, (v, sh)) in heights.into_iter().zip([(0, 16), (16, 24), (40, 16)]) {
                let mut dx = left;
                for (dw, (u, sw)) in widths.into_iter().zip([(0, 32), (32, 8), (40, 32)]) {
                    super::sampling::sprite(
                        sheet,
                        pixels,
                        [u, base + v, sw, sh],
                        [dx, dy, dw, dh],
                        [128, 128, 128, opacity],
                    );
                    dx += dw;
                }
                dy += dh;
            }
        }
    }
    // 62500 uses bank zero descriptor 5A0h and (display_frame / 20) & 1.
    pub fn fresh(&mut self, pixels: &mut [u8], x: i32, y: i32) {
        if let Some(image) = &self.badge {
            self.moving = true;
            if self.visible {
                image.draw(pixels, 480, x, y)
            }
        }
    }
    /// 62C8C / 62F40. Keep the two integer divisions separate.
    pub fn draw(
        &mut self,
        pixels: &mut [u8],
        [x, y, height]: [i32; 3],
        first: usize,
        count: usize,
        rows: usize,
    ) {
        if count == 0 || height < 6 || y + height + 24 <= 0 {
            return;
        }
        let span = (height - 6) as usize;
        let top = 1 + span * first / count;
        let body = span - span * count.saturating_sub(rows) / count;
        let Some((strip, arrows)) = &self.images else {
            return;
        };
        // Two fixed caps, stretching only the middle four source rows.
        let mut segment = |offset: usize, source: usize, length: usize| {
            strip.region(pixels, 480, (x, y + offset as i32), [0, source, 8, 2], 255);
            for i in 0..length {
                let row = source + 2 + (2 * i + 1) * 2 / length;
                strip.region(
                    pixels,
                    480,
                    (x, y + (offset + 2 + i) as i32),
                    [0, row, 8, 1],
                    255,
                );
            }
            strip.region(
                pixels,
                480,
                (x, y + (offset + 2 + length) as i32),
                [0, source + 6, 8, 2],
                255,
            );
        };
        segment(top, 8, body);
        segment(0, 0, span + 2);
        let bounce = self.bounce;
        self.moving |= count > rows;
        if first > 0 {
            arrows.region(pixels, 480, (x - 8, y - 18 - bounce), [0, 24, 24, 24], 255);
        }
        if first + rows < count {
            arrows.region(
                pixels,
                480,
                (x - 8, y + height - 6 + bounce),
                [24, 24, 24, 24],
                255,
            );
        }
    }
}

pub(super) enum Screen {
    System {
        save: bool,
        yes: bool,
        message: Option<&'static str>,
    },
    Shortcuts(super::shortcuts::Menu),
    Results(Box<super::results::Log>),
    Music(Box<super::music::Room>),
    Tips(Box<super::tips::Reader>),
    Gallery(Box<super::gallery::Gallery>),
    Help {
        page: Image,
        ticks: u8,
        closing: bool,
    },
    Settings {
        cursor: usize,
        options: Options,
        previous: Settings,
        previous_positions: [i32; 2],
        previous_native: crate::bip::save::NativeOptions,
        previous_voices: u32,
        error: bool,
        reset: bool,
    },
}
// O10. Group navigation and editor dismissal are separate from value changes.
const SCREEN_POS: usize = 64;
const WINDOW_POS: usize = 65;
const FONT_STYLE: usize = 66;
type Editor = (&'static str, &'static [usize]);
const GROUPS: [&[Editor]; 5] = [
    &[
        ("スクリーンアジャスト", &[SCREEN_POS]),
        ("ウィンドウアジャスト", &[WINDOW_POS]),
        ("ウィンドウアルファ", &[0]),
    ],
    &[
        ("サウンドボリューム", &[10, 9, 8, 12, 11]),
        ("サウンド出力", &[26]),
        ("ボイスハイライト", &[14]),
        ("ボイスハイライトボリューム", &[15]),
    ],
    &[
        ("テキストスピード", &[1]),
        ("テキストとボイスのシンクロ", &[13]),
        ("選択肢の既読色", &[4]),
        ("フォント", &[FONT_STYLE]),
    ],
    &[
        ("オートプレイのインターバル", &[2]),
        ("スキップ動作", &[3]),
        ("スキップ設定", &[16, 17, 18]),
        ("スターティングモード", &[23]),
    ],
    &[
        ("クイックセーブ", &[5, 6, 7]),
        ("テキストログリセット", &[24]),
        ("クイックセーブリセット", &[25]),
        ("情報表示", &[19, 20, 21, 22]),
    ],
];

#[derive(Default)]
pub(super) struct Options {
    group: usize,
    row: usize,
    editing: bool,
    list: bool,
    confirm: Option<bool>,
}
impl Options {
    #[cfg(test)]
    pub(super) fn test_state(&self) -> (usize, usize, bool) {
        (self.group, self.row, self.editing)
    }
    fn editor(&self) -> Editor {
        GROUPS[self.group][self.row]
    }
    fn navigate(&mut self, cmd: Option<Command>, cursor: &mut usize) -> Option<Command> {
        if self.list {
            return cmd;
        }
        if self.editing {
            match cmd {
                Some(Command::Cancel | Command::Advance) => {
                    self.editing = false;
                    *cursor = 0;
                }
                Some(Command::Move(d)) if self.editor().1.len() == 1 => {
                    return Some(Command::Horizontal(d));
                }
                other => return other,
            }
        } else {
            match cmd {
                Some(Command::Horizontal(d) | Command::Page(d)) => {
                    self.group = (self.group as i32 + d.signum()).rem_euclid(5) as usize;
                    self.row = 0;
                }
                Some(Command::Move(d)) => {
                    self.row =
                        (self.row as i32 + d).rem_euclid(GROUPS[self.group].len() as i32) as usize
                }
                Some(Command::Advance) => self.editing = true,
                Some(Command::Hide) => self.list = true,
                Some(Command::Start) => self.confirm = Some(false),
                Some(Command::Click(_, y))
                    if y >= 38 && y < 38 + 32 * GROUPS[self.group].len() as i32 =>
                {
                    self.row = ((y - 38) / 32) as usize;
                    self.editing = true;
                }
                Some(Command::Cancel) => return cmd,
                _ => {}
            }
        }
        None
    }
}

const LABELS: [&str; 31] = [
    "ウィンドウ濃度",
    "メッセージ速度",
    "オートプレイ間隔",
    "スキップ範囲",
    "選択履歴の色",
    "選択時のクイックセーブ",
    "イベント時のクイックセーブ",
    "終了時のクイックセーブ",
    "ＢＧＭ音量",
    "効果音音量",
    "ボイス音量",
    "システム音量",
    "ムービー音量",
    "ボイスと文字の同期",
    "ボイス中の音量調整",
    "ボイス中の音量",
    "未読時のスキップ",
    "未読の通知表示",
    "未読の通知音",
    "未読メッセージ表示",
    "シーン情報",
    "時計表示",
    "シーンタイトル表示",
    "開始時の動作",
    "履歴の整理",
    "クイックセーブの整理",
    "サウンドモード",
    "選択肢オートセレクト",
    "イベントスキップ",
    "STARTボタン",
    "初期設定に戻す",
];
const RESET: usize = LABELS.len() - 1;
const VISIBLE: usize = 8;
fn first(cursor: usize, total: usize) -> usize {
    cursor
        .saturating_sub(VISIBLE / 2)
        .min(total.saturating_sub(VISIBLE))
}
const TOP: usize = 38;
const HEIGHT: usize = 23;
const _: () = assert!(TOP + HEIGHT * VISIBLE <= 222);
fn edit_value(s: &mut Settings, positions: &mut [i32; 2], id: usize, d: i32) {
    match id {
        SCREEN_POS => positions[0] = (positions[0] - d.signum()).clamp(-16, 72),
        WINDOW_POS => positions[1] = (positions[1] - d.signum()).clamp(0, 200),
        _ => adjust(s, id, d),
    }
}

#[test]
fn placement_limits() {
    let mut s = Settings::default();
    let mut positions = [0; 2];
    for (delta, expected) in [(1, [-16, 0]), (-1, [72, 200])] {
        for _ in 0..256 {
            for id in [SCREEN_POS, WINDOW_POS] {
                edit_value(&mut s, &mut positions, id, delta);
            }
        }
        assert_eq!(positions, expected);
    }
    edit_value(&mut s, &mut positions, WINDOW_POS, 1);
    assert_eq!(positions, [72, 199]);
    assert!(s == Settings::default());
}

fn adjust(s: &mut Settings, id: usize, d: i32) {
    if id >= SCREEN_POS {
        return;
    }
    let step = |v: u8| i32::from(v).saturating_add(d).clamp(0, 128) as u8;
    match id {
        0 => s.window_alpha = step(s.window_alpha),
        1 => s.speed = step(s.speed),
        2 => s.auto_delay = step(s.auto_delay),
        3 => s.skip_unread = !s.skip_unread,
        4 => s.mark_choices = !s.mark_choices,
        5..=7 => s.quick_mask ^= 1 << (id - 5),
        8..=12 => s.volume[id - 8] = step(s.volume[id - 8]),
        13 => s.message_sync = !s.message_sync,
        14 => s.voice_mode = u8::from(s.voice_mode == 0),
        15 => s.voice_down = step(s.voice_down),
        16 => s.skip_stop = (i32::from(s.skip_stop) + d.signum()).rem_euclid(3) as u8,
        17 | 18 => s.skip_info ^= 1 << (id - 17),
        19..=21 => s.info_mask ^= 1 << (id - 19),
        23 => s.game_start = (i32::from(s.game_start) + d.signum()).rem_euclid(3) as u8,
        24 => s.log_init = (i32::from(s.log_init) + d.signum()).rem_euclid(4) as u8,
        25 => s.quick_init = (i32::from(s.quick_init) + d.signum()).rem_euclid(4) as u8,
        id if id > RESET => s.voice_mask ^= 1 << (id - RESET - 1),
        29 => s.start_skips = !s.start_skips,
        28 => s.event_skip = (i32::from(s.event_skip) + d.signum()).rem_euclid(3) as u8,
        27 => s.select_auto = (i32::from(s.select_auto) + d.signum()).rem_euclid(4) as u8,
        26 => s.mono = !s.mono,
        22 => s.title_overlay = !s.title_overlay,
        _ => {}
    }
}
impl Player {
    pub(crate) fn screen_open(&self) -> bool {
        self.screen.is_some()
    }
    pub(crate) fn screen_animating(&self) -> bool {
        (self.scroll_art.moving && self.screen.is_some())
            || matches!(&self.screen,Some(Screen::Results(log)) if log.animating())
            || matches!(&self.screen,Some(Screen::Music(room)) if room.animating())
            || self.movie.is_some()
            || matches!(&self.screen,Some(Screen::Gallery(g)) if g.needs_frame())
            || matches!(
                self.screen,
                Some(Screen::Help { ticks: 0..=9, .. } | Screen::Help { closing: true, .. })
            )
    }
    pub(super) fn begin_help(&mut self) -> io::Result<()> {
        let root = self.movie_root.parent().ok_or_else(invalid)?;
        let data = bundle(root, b"HELP.BIP")?.ok_or_else(invalid)?;
        let page = picture(&data, 0)?;
        if (page.w, page.h) != (480, 272) {
            return Err(invalid());
        }
        self.screen = Some(Screen::Help {
            page,
            ticks: 0,
            closing: false,
        });
        self.pause_timing(true);
        Ok(())
    }
    fn edit_option(&mut self, id: usize, d: i32) {
        if id == FONT_STYLE {
            self.native_options.step_font(d);
        } else {
            edit_value(&mut self.settings, &mut self.positions, id, d);
        }
    }
    fn reset_preferences(&mut self) {
        self.native_options = Default::default();
        self.settings = Settings::default();
        self.positions = [0; 2];
        // Both option confirmation tasks call 1680. 1754 clears the
        // encountered-speaker bits separately from the enable mask.
        self.encountered_voices = 0;
    }
    pub(super) fn begin_settings(&mut self) {
        self.screen = Some(Screen::Settings {
            cursor: 0,
            options: Options::default(),
            previous: self.settings,
            previous_positions: self.positions,
            previous_native: self.native_options,
            previous_voices: self.encountered_voices,
            error: false,
            reset: false,
        });
        self.pause_timing(true);
    }
    pub(super) fn screen_frame(
        &mut self,
        cmd: Option<Command>,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> io::Result<Option<Vec<u8>>> {
        let mut screen = self.screen.take().ok_or_else(invalid)?;
        self.scroll_art.tick(self.display_frame);
        let mut pixels = [0, 0, 0, 255].repeat(480 * 272);
        match &mut screen {
            Screen::System { save, yes, message } => {
                if message.is_some() {
                    if matches!(
                        cmd,
                        Some(
                            Command::Cancel
                                | Command::Advance
                                | Command::Start
                                | Command::Click(..)
                        )
                    ) {
                        self.pause_timing(false);
                        return Ok(None);
                    }
                } else if let Some(accept) = super::slots::confirm(yes, cmd) {
                    if !accept {
                        self.pause_timing(false);
                        return Ok(None);
                    }
                    let result = if *save {
                        self.write_system(None)
                    } else {
                        self.reload_system()
                    };
                    *message = Some(match result {
                        Ok(()) if *save => "システムデータをセーブしました。",
                        Ok(()) => {
                            self.stop_menu_music();
                            self.invalidate_title_background();
                            "システムデータをロードしました。"
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {
                            "システムデータがありません。"
                        }
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                            "データが更新されています。ロードしてください。"
                        }
                        Err(e) => {
                            eprintln!("KID system data: {}", e.kind());
                            "データにアクセスできません。"
                        }
                    });
                }
                let prompt = message.unwrap_or(if *save {
                    "システムデータをセーブしますか？"
                } else {
                    "システムデータをロードしますか？"
                });
                let x = (480 - prompt.chars().count() as i32 * 14) / 2;
                super::super::paint_lines(
                    &mut pixels,
                    480,
                    &mut self.font,
                    prompt,
                    [x, 121, 22, 10, 14],
                )?;
                if message.is_none() {
                    let label = if *yes {
                        "▶ はい     いいえ"
                    } else {
                        "   はい   ▶ いいえ"
                    };
                    super::super::paint_lines(
                        &mut pixels,
                        480,
                        &mut self.font,
                        label,
                        [154, 164, 22, 10, 14],
                    )?;
                }
            }
            Screen::Shortcuts(menu) => {
                if !menu.frame(self, cmd, &mut pixels)? {
                    return Ok(None);
                }
            }
            Screen::Results(log) => {
                if !log.frame(self, cmd, &mut pixels)? {
                    return Ok(None);
                }
            }
            Screen::Music(room) => {
                if !room.frame(self, cmd, &mut pixels, cancel)? {
                    return Ok(None);
                }
            }
            Screen::Gallery(gallery) => {
                return match gallery.frame(self, cmd)? {
                    Some(frame) => {
                        self.screen = Some(screen);
                        Ok(Some(frame))
                    }
                    None => Ok(None),
                };
            }
            Screen::Tips(reader) => {
                if !reader.frame(self, cmd, &mut pixels)? {
                    return Ok(None);
                }
            }
            Screen::Help {
                page,
                ticks,
                closing,
            } => {
                if *ticks == 10 && matches!(cmd, Some(Command::Cancel)) {
                    *closing = true
                }
                if *closing {
                    *ticks = ticks.saturating_sub(1);
                    if *ticks == 0 {
                        return Ok(None);
                    }
                } else {
                    *ticks = (*ticks + 1).min(10)
                }
                let alpha = (u16::from(*ticks) * 255 / 10) as u8;
                page.region(&mut pixels, 480, (0, 0), [0, 0, 480, 272], alpha);
            }
            Screen::Settings {
                cursor,
                options,
                previous,
                previous_positions,
                previous_native,
                previous_voices,
                error,
                reset,
            } => {
                let cmd = if let Some(yes) = options.confirm {
                    match cmd {
                        Some(Command::Horizontal(d)) if d != 0 => options.confirm = Some(!yes),
                        Some(Command::Advance) => {
                            if yes {
                                self.reset_preferences();
                                self.refresh_mix();
                                *error = false;
                            }
                            options.confirm = None;
                        }
                        _ => {}
                    }
                    None
                } else {
                    options.navigate(cmd, cursor)
                };
                let browsing = !options.list && !options.editing;
                // 57DDC permits toggling speakers only after an encounter.
                let mut rows: Vec<_> = if options.list {
                    (0..RESET)
                        .chain(
                            (0..32)
                                .filter(|bit| self.encountered_voices & (1u32 << bit) != 0)
                                .map(|bit| RESET + 1 + bit),
                        )
                        .chain([RESET])
                        .collect()
                } else {
                    options.editor().1.to_vec()
                };
                *cursor = (*cursor).min(rows.len().saturating_sub(1));
                let before = self.settings;
                // Idle render frames must leave the confirmation pending.
                let cmd = if *reset && cmd.is_some() {
                    *reset = false;
                    let reset_y = (TOP + HEIGHT * (VISIBLE - 1)) as i32;
                    let confirm = matches!(cmd, Some(Command::Advance))
                        || matches!(cmd,Some(Command::Click(320..480,y)) if (reset_y..reset_y+HEIGHT as i32).contains(&y));
                    match cmd {
                        _ if confirm => {
                            self.reset_preferences();
                            if options.list {
                                rows.truncate(RESET);
                                rows.push(RESET);
                                *cursor = RESET;
                            }
                            *error = false;
                            None
                        }
                        Some(Command::Cancel) => None,
                        other => other,
                    }
                } else {
                    cmd
                };
                match cmd {
                    Some(Command::Cancel) => {
                        if *error {
                            self.native_options = *previous_native;
                            self.settings = *previous;
                            self.positions = *previous_positions;
                            self.encountered_voices = *previous_voices;
                            self.refresh_mix();
                            return Ok(None);
                        }
                        if (self.native_options == *previous_native && self.settings == *previous && self.positions == *previous_positions && self.encountered_voices == *previous_voices)
                            || self.progress_path.is_none()
                            // The title System Save action commits the edits.
                            // Closing the editor only updates this session.
                            || (self.on_title() && self.explicit_title_save())
                        {
                            return Ok(None);
                        }
                        match self.persist_slots(None) {
                            Ok(()) => return Ok(None),
                            Err(e) => {
                                eprintln!("KID settings write failed: {e}");
                                *error = true
                            }
                        }
                    }
                    Some(Command::Move(d)) => {
                        *cursor = (*cursor as i32 + d).rem_euclid(rows.len() as i32) as usize
                    }
                    Some(Command::Click(x, y))
                        if (TOP..TOP + HEIGHT * VISIBLE.min(rows.len()))
                            .contains(&(y as usize)) =>
                    {
                        *cursor = (first(*cursor, rows.len()) + (y as usize - TOP) / HEIGHT)
                            .min(rows.len() - 1);
                        if rows[*cursor] == RESET && x >= 320 {
                            *reset = true
                        } else if x >= 320 {
                            self.edit_option(rows[*cursor], if x < 388 { -1 } else { 1 });
                            *error = false
                        }
                    }
                    Some(Command::Horizontal(d)) if d != 0 => {
                        self.edit_option(rows[*cursor], d.signum());
                        *error = false
                    }
                    Some(Command::Page(d)) if d != 0 => {
                        self.edit_option(rows[*cursor], d.signum() * 8);
                        *error = false
                    }
                    Some(Command::Advance) if rows[*cursor] == RESET => *reset = true,
                    Some(Command::Advance)
                        if matches!(rows[*cursor], 3..=7 | 13 | 14 |16..=29)
                            || rows[*cursor] > RESET =>
                    {
                        self.edit_option(rows[*cursor], 1);
                        *error = false
                    }
                    _ => {}
                }
                if before.mono != self.settings.mono
                    || before.volume != self.settings.volume
                    || before.voice_down != self.settings.voice_down
                {
                    self.refresh_mix()
                }
                if browsing {
                    let mut paint = |label: &str, x, y| {
                        super::super::paint_lines(
                            &mut pixels,
                            480,
                            &mut self.font,
                            label,
                            [x, y, 24, 16, 14],
                        )
                    };
                    paint(&format!("オプション  {}/5", options.group + 1), 20, 24)?;
                    for (j, (label, _)) in GROUPS[options.group].iter().enumerate() {
                        paint(
                            &format!("{} {}", if j == options.row { "▶" } else { "　" }, label),
                            20,
                            56 + 32 * j as i32,
                        )?;
                    }
                    if let Some(yes) = options.confirm {
                        paint(
                            if yes {
                                "初期化しますか　【はい】　いいえ"
                            } else {
                                "初期化しますか　はい　【いいえ】"
                            },
                            20,
                            210,
                        )?;
                    } else {
                        paint("START  初期化    F2  一覧", 20, 210)?;
                    }
                    if *error {
                        paint("保存できません", 20, 240)?;
                    }
                    if let Some(heading) = &self.scroll_art.settings_heading {
                        heading.draw(&mut pixels, 480, 296, 222);
                    }
                } else {
                    let start = first(*cursor, rows.len());
                    let focused = *cursor - start;
                    for (y, line) in pixels.as_chunks_mut::<1920>().0.iter_mut().enumerate() {
                        let shade = if (TOP + focused * HEIGHT..TOP + (focused + 1) * HEIGHT - 1)
                            .contains(&y)
                        {
                            [36, 84, 128, 255]
                        } else {
                            [10, 21, 41, 255]
                        };
                        line.as_chunks_mut::<4>().0.fill(shade);
                    }
                    let s = &self.settings;
                    let mut line = |text: &str, x, y| {
                        super::super::paint_lines(
                            &mut pixels,
                            480,
                            &mut self.font,
                            text,
                            [x, y, HEIGHT as i32, 16, 14],
                        )
                    };
                    if options.list {
                        line(
                            &format!("オプション　{:02} / {:02}", *cursor + 1, rows.len()),
                            20,
                            24,
                        )?;
                    } else {
                        line(options.editor().0, 20, 24)?;
                    }
                    for (pos, &i) in rows.iter().enumerate().skip(start).take(VISIBLE) {
                        let y = (TOP + HEIGHT * (pos - start) + 18) as i32;
                        if i >= SCREEN_POS {
                            line(options.editor().0, 22, y)?;
                        } else if i > RESET {
                            line(&format!("キャラクターボイス {:02}", i - RESET - 1), 22, y)?;
                        } else {
                            line(LABELS[i], 22, y)?;
                        }
                        let value = match i {
                            SCREEN_POS | WINDOW_POS => self.positions[i - SCREEN_POS].to_string(),
                            FONT_STYLE => self.native_options.font_mode().to_string(),
                            0 => s.window_alpha.to_string(),
                            1 => s.speed.to_string(),
                            2 => s.auto_delay.to_string(),
                            3 => if s.skip_unread { "すべて" } else { "既読" }.to_owned(),
                            4 => if s.mark_choices { "ON" } else { "OFF" }.to_owned(),
                            5..=7 => if s.quick_mask & (1 << (i - 5)) != 0 {
                                "ON"
                            } else {
                                "OFF"
                            }
                            .to_owned(),
                            id if id > RESET => if s.voice_mask & (1 << (id - RESET - 1)) != 0 {
                                "ON"
                            } else {
                                "OFF"
                            }
                            .to_owned(),
                            RESET => if *reset { "決定？" } else { "決定" }.to_owned(),
                            13 => if s.message_sync { "ON" } else { "OFF" }.to_owned(),
                            14 => if s.voice_mode == 0 { "OFF" } else { "ON" }.to_owned(),
                            15 => s.voice_down.to_string(),
                            16 => ["オート", "一時停止", "解除"][usize::from(s.skip_stop.min(2))]
                                .to_owned(),
                            17 | 18 => if s.skip_info & (1 << (i - 17)) != 0 {
                                "ON"
                            } else {
                                "OFF"
                            }
                            .to_owned(),
                            19..=21 => if s.info_mask & (1 << (i - 19)) != 0 {
                                "ON"
                            } else {
                                "OFF"
                            }
                            .to_owned(),
                            23 => {
                                ["通常", "オート", "スキップ"][usize::from(s.game_start)].to_owned()
                            }
                            24 => ["保持", "開始時", "読込時", "以降削除"][usize::from(s.log_init)]
                                .to_owned(),
                            25 => ["保持", "開始時", "読込時", "以降削除"]
                                [usize::from(s.quick_init)]
                            .to_owned(),
                            29 => if s.start_skips {
                                "スキップ"
                            } else {
                                "メニュー"
                            }
                            .to_owned(),
                            28 => ["再生", "スキップ", "毎回選択"]
                                [usize::from(s.event_skip.min(2))]
                            .to_owned(),
                            27 => ["なし", "チェック", "ランダム", "未選択"]
                                [usize::from(s.select_auto)]
                            .to_owned(),
                            26 => if s.mono {
                                "モノラル"
                            } else {
                                "ステレオ"
                            }
                            .to_owned(),
                            22 => if s.title_overlay { "ON" } else { "OFF" }.to_owned(),
                            _ => s.volume[i - 8].to_string(),
                        };
                        line(&format!("◀  {value}  ▶"), 342, y)?;
                    }
                    if *reset || *error {
                        line(
                            if *reset {
                                "もう一度決定すると設定を初期化します"
                            } else {
                                "保存できません。戻ると変更を破棄します"
                            },
                            20,
                            264,
                        )?;
                    } else if let Some(sheet) = self.scroll_art.settings_guide.as_ref() {
                        self.scroll_art.guide(
                            &mut pixels,
                            sheet,
                            &[(0, 3), (1, 0), (4, 1), (5, 2)],
                            self.settings.window_alpha,
                        );
                    } else {
                        line("← → 変更    取消で戻る", 20, 264)?;
                    }
                    if let Some(heading) = &self.scroll_art.settings_heading {
                        heading.draw(&mut pixels, 480, 296, 222);
                    }
                }
            }
        }
        self.screen = Some(screen);
        Ok(Some(pixels))
    }
}

#[test]
fn fixed_setting_boundaries() {
    for row in 0..RESET {
        let mut s = Settings::default();
        let slider = |s: &Settings| match row {
            0 => s.window_alpha,
            1 => s.speed,
            2 => s.auto_delay,
            8..=12 => s.volume[row - 8],
            15 => s.voice_down,
            _ => unreachable!(),
        };
        if matches!(row, 0..=2 | 8..=12 | 15) {
            for (direction, limit) in [(-8, 0), (8, 128)] {
                for _ in 0..17 {
                    adjust(&mut s, row, direction);
                }
                assert_eq!(slider(&s), limit, "row {row}");
                let edge = s;
                adjust(&mut s, row, direction / 8);
                assert!(s == edge, "row {row}");
                adjust(&mut s, row, -direction / 8);
                assert_eq!(slider(&s).abs_diff(limit), 1);
            }
        } else {
            let period = match row {
                16 | 23 | 28 => 3,
                24 | 25 | 27 => 4,
                _ => 2,
            };
            for direction in [-1, 1] {
                let initial = s;
                for n in 1..=period {
                    adjust(&mut s, row, direction);
                    assert_eq!(s == initial, n == period, "row {row}");
                }
            }
        }
    }
}

#[test]
fn dynamic_voice_bits_are_independent() {
    for mask in [0, u32::MAX, 0x8000_0001, 0x5555_aaaa] {
        let original = Settings {
            voice_mask: mask,
            ..Settings::default()
        };
        let mut s = original;
        for bit in 0..32 {
            adjust(&mut s, RESET + 1 + bit, -1);
            assert_eq!(s.voice_mask, mask ^ (1 << bit));
            adjust(&mut s, RESET + 1 + bit, 1);
            assert!(s == original);
        }
    }
}
