//! The Album and Movie tasks share a page directory and a thumbnail grid.
//! Calls made from the gallery must leave script tasks and their layers alone.
use super::{
    Command, GraphicsState, Image, Player,
    screens::{self, Screen},
};
use crate::{bip::save::GALLERY_SEEN, invalid, texture, word};
use std::io;

const COLS: usize = 4;
const ROWS: usize = 3;
const CELLS: usize = COLS * ROWS;
const LEFT: usize = 32;
const TOP: usize = 54;
const W: usize = 96;
const H: usize = 54;
const X_STEP: usize = 104;
const Y_STEP: usize = 62;

#[derive(Default)]
pub(super) struct Catalog {
    stills: Vec<Page>,
    movies: Vec<Page>,
}
struct Page {
    condition: u16,
    cells: Vec<Cell>,
}
struct Cell {
    title: String,
    variants: Vec<u16>,
}
fn half(bytes: &[u8]) -> u16 {
    u16::from_le_bytes([bytes[0], bytes[1]])
}

impl Catalog {
    pub(super) fn parse(data: &[u8]) -> io::Result<Self> {
        let ptr = |at: usize| data.get(at..at + 4).map(word).ok_or_else(invalid);
        let pages = |pos: usize| -> io::Result<Vec<Page>> {
            let start = ptr(pos)?;
            if start == 0 {
                return Ok(Vec::new());
            }
            // Never7 English uses the same twelve 32-byte cells per page
            // with a distinct tag instead of explicit grid dimensions.
            let tagged = data.get(start..start + 4) == Some(&[0x1f, 0xf9, 0, 0]);
            if !tagged && data.get(start..start + 2) != Some(&[4, 3]) {
                return Ok(Vec::new());
            }
            let mut out = Vec::new();
            for row in data[start + 4..].as_chunks::<8>().0.iter().take(65) {
                let offset = word(row);
                if offset == 0 {
                    return Ok(out);
                }
                if tagged && half(&row[4..]) != 0x1751 {
                    return Err(invalid());
                }
                if out.len() == 64 {
                    return Err(invalid());
                }
                let records = data.get(offset..offset + 32 * CELLS).ok_or_else(invalid)?;
                let mut cells = Vec::with_capacity(CELLS);
                for raw in records.as_chunks::<32>().0 {
                    let label = half(&raw[6..]);
                    let title = if label == 0 {
                        String::new()
                    } else {
                        let names = ptr(if label >> 12 == 1 { 0x80 } else { 0x84 })?;
                        let name = ptr(names + usize::from(label & 4095) * 4)?;
                        let bytes = data.get(name..).ok_or_else(invalid)?;
                        let end = bytes
                            .iter()
                            .take(1024)
                            .position(|&c| c == 0)
                            .ok_or_else(invalid)?;
                        encoding_rs::SHIFT_JIS
                            .decode_without_bom_handling(&bytes[..end])
                            .0
                            .into_owned()
                    };
                    let variants = raw[8..28]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|v| half(v))
                        .take_while(|&id| id != 0)
                        .collect();
                    cells.push(Cell { title, variants });
                }
                out.push(Page {
                    condition: half(&row[6..]),
                    cells,
                });
            }
            Err(invalid())
        };
        Ok(Self {
            stills: pages(0x58)?,
            movies: pages(0x94)?,
        })
    }
    pub(super) fn totals(&self, player: &Player, movie: bool) -> (usize, usize, bool) {
        let mut total = 0;
        let mut unlocked = 0;
        let mut new = false;
        for page in self.pages(movie) {
            if player.vm.registers.read(page.condition) == 0 {
                continue;
            }
            for cell in &page.cells {
                for &id in &cell.variants {
                    total += 1;
                    #[cfg(test)]
                    if !player.progress.contains(&(22, id))
                        && std::env::var_os("KID_CHAPTER_AUDIT").is_some()
                    {
                        eprintln!("missing gallery movie={movie} id={id}");
                    }
                    if player.progress.contains(&(22, id)) {
                        unlocked += 1;
                        new |= !player.progress.contains(&(GALLERY_SEEN, id));
                    }
                }
            }
        }
        (unlocked, total, new)
    }
    fn pages(&self, movie: bool) -> &[Page] {
        if movie { &self.movies } else { &self.stills }
    }
}
struct View {
    image: Image,
    variant: usize,
    x: i32,
    y: i32,
}
struct Slide {
    previous: Image,
    page: usize,
    direction: i32,
    motion: screens::PageSlide,
}
pub(super) struct Gallery {
    movie: bool,
    pages: Vec<usize>,
    page: usize,
    selected: usize,
    focus: super::focus::Focus,
    sheet: Image,
    slide: Option<Slide>,
    background: Image,
    logo: Image,
    heading: Image,
    guide: Option<Image>,
    view: Option<View>,
    dirty: bool,
    error: bool,
}
fn sheet(player: &Player, movie: bool, index: usize) -> io::Result<Image> {
    let prefix = if movie { "MOVIE" } else { "ALBUM" };
    let file = format!("{prefix}_{index:02}.T2P");
    let root = player.movie_root.parent().ok_or_else(invalid)?;
    let s = texture::gim(&screens::bundle(root, file.as_bytes())?.ok_or_else(invalid)?)?;
    if s.width < COLS * W || s.height < ROWS * 72 {
        return Err(invalid());
    }
    Ok(Image {
        w: s.width,
        h: s.height,
        rgba: s.pixels,
    })
}
impl Player {
    pub(super) fn begin_gallery(&mut self, movie: bool) -> io::Result<bool> {
        let pages: Vec<_> = self
            .directory
            .gallery
            .pages(movie)
            .iter()
            .enumerate()
            .filter_map(|(i, p)| (self.vm.registers.read(p.condition) != 0).then_some(i))
            .collect();
        let Some(&first) = pages.first() else {
            return Ok(false);
        };
        let root = self.movie_root.parent().ok_or_else(invalid)?;
        let data = screens::bundle(root, b"ALBUM.BIP")?.ok_or_else(invalid)?;
        let mut gallery = Gallery {
            movie,
            sheet: sheet(self, movie, first)?,
            slide: None,
            pages,
            page: 0,
            selected: 0,
            focus: Default::default(),
            view: None,
            background: screens::picture(&data, 0)?,
            guide: screens::picture(&data, 3).ok(),
            heading: screens::picture(&data, if movie { 5 } else { 1 })?,
            logo: screens::picture(&data, 2)?,
            dirty: false,
            error: false,
        };
        gallery.select_first(self);
        if movie {
            self.stop_menu_music();
        }
        self.screen = Some(Screen::Gallery(Box::new(gallery)));
        self.pause_timing(true);
        Ok(true)
    }
}

impl Gallery {
    #[cfg(debug_assertions)]
    pub(super) fn trace_cursor(&self) -> String {
        format!(
            "gallery-{}-{}-{}-{}",
            self.page,
            self.selected,
            self.view.as_ref().map_or(0, |v| v.variant + 1),
            self.animating()
        )
    }
    #[cfg(debug_assertions)]
    pub(super) fn trace_row(&self, playing: bool) -> i32 {
        if playing {
            -9
        } else if self.movie {
            -5
        } else if self.view.is_some() {
            -4
        } else {
            -3
        }
    }
    pub(super) fn needs_frame(&self) -> bool {
        self.view.is_none()
    }
    fn animating(&self) -> bool {
        self.slide.is_some()
    }
    fn cells<'a>(&self, player: &'a Player) -> &'a [Cell] {
        &player.directory.gallery.pages(self.movie)[self.pages[self.page]].cells
    }
    fn select_first(&mut self, player: &Player) {
        if self.cells(player)[self.selected].variants.is_empty() {
            self.selected = self
                .cells(player)
                .iter()
                .position(|v| !v.variants.is_empty())
                .unwrap_or(0);
        }
    }
    fn change_page(&mut self, player: &Player, delta: i32) -> io::Result<()> {
        let next = (self.page as i32 + delta).rem_euclid(self.pages.len() as i32) as usize;
        if self.page != next {
            let new = sheet(player, self.movie, self.pages[next])?;
            let previous = std::mem::replace(&mut self.sheet, new);
            self.slide = Some(Slide {
                previous,
                page: self.page,
                direction: delta.signum(),
                motion: Default::default(),
            });
            self.page = next;
            self.selected = 0;
            self.select_first(player);
        }
        Ok(())
    }
    fn navigate(&mut self, player: &Player, step: i32, horizontal: bool) {
        let mut col = self.selected % COLS;
        let mut row = self.selected / COLS;
        for _ in 0..if horizontal { COLS } else { ROWS } {
            if horizontal {
                col = (col as i32 + step).rem_euclid(COLS as i32) as usize
            } else {
                row = (row as i32 + step).rem_euclid(ROWS as i32) as usize
            }
            let next = row * COLS + col;
            if !self.cells(player)[next].variants.is_empty() {
                self.selected = next;
                break;
            }
        }
    }
    fn open(&mut self, player: &mut Player, variant: usize) -> io::Result<()> {
        let id = self.cells(player)[self.selected]
            .variants
            .iter()
            .copied()
            .filter(|&id| player.progress.contains(&(22, id)))
            .nth(variant);
        let Some(id) = id else {
            self.view = None;
            return Ok(());
        };
        if self.movie {
            let entry = player
                .directory
                .movies
                .iter()
                .find(|e| e.thumbnail == id)
                .ok_or_else(invalid)?;
            player.movie = Some(player.open_movie(usize::from(entry.playback))?);
        } else {
            let (image, _) = GraphicsState::fetch(&mut player.graphics, id)?;
            self.view = Some(View {
                image,
                variant,
                x: 0,
                y: 0,
            });
        }
        Ok(())
    }
    fn mark_seen(&mut self, player: &mut Player, page: usize) {
        for cell in &player.directory.gallery.pages(self.movie)[self.pages[page]].cells {
            for &id in &cell.variants {
                if player.progress.contains(&(22, id)) {
                    self.dirty |= player.progress.insert((GALLERY_SEEN, id));
                }
            }
        }
    }
    fn input(&mut self, player: &mut Player, cmd: Option<Command>) -> io::Result<bool> {
        if let Some(view) = self.view.as_mut() {
            match cmd {
                Some(Command::Cancel) => self.view = None,
                Some(Command::Advance | Command::Click(..)) => {
                    let next = view.variant + 1;
                    self.open(player, next)?
                }
                Some(Command::Page(d)) => {
                    let next = view.variant.saturating_add_signed(d as isize);
                    self.open(player, next)?
                }
                Some(Command::Move(d)) => {
                    view.y = (view.y + d * 16).clamp(0, (view.image.h as i32 - 272).max(0))
                }
                Some(Command::Horizontal(d)) => {
                    view.x = (view.x + d * 16).clamp(0, (view.image.w as i32 - 480).max(0))
                }
                _ => {}
            }
            return Ok(true);
        }
        let old = self.page;
        match cmd {
            Some(Command::Cancel) => {
                self.mark_seen(player, self.page);
                if self.dirty
                    && player.progress_path.is_some()
                    && let Err(e) = player.persist_slots(None)
                {
                    eprintln!("KID gallery progress: {e}")
                }
                return Ok(false);
            }
            Some(Command::Move(d)) => self.navigate(player, d, false),
            Some(Command::Horizontal(d)) => self.navigate(player, d, true),
            Some(Command::Page(d)) => self.change_page(player, d)?,
            Some(Command::Advance) => self.open(player, 0)?,
            Some(Command::Click(x, y)) if y < TOP as i32 => {
                self.change_page(player, if x < 240 { -1 } else { 1 })?
            }
            Some(Command::Click(x, y)) if x >= LEFT as i32 && y >= TOP as i32 => {
                let dx = x as usize - LEFT;
                let dy = y as usize - TOP;
                if dx / X_STEP < COLS && dy / Y_STEP < ROWS && dx % X_STEP < W && dy % Y_STEP < H {
                    self.selected = dy / Y_STEP * COLS + dx / X_STEP;
                    self.open(player, 0)?;
                }
            }
            _ => {}
        }
        if old != self.page {
            self.mark_seen(player, old);
        }
        Ok(true)
    }
    fn draw_grid(
        &self,
        player: &Player,
        pixels: &mut [u8],
        page: usize,
        sheet: &Image,
        shift: i32,
    ) {
        for (n, cell) in player.directory.gallery.pages(self.movie)[self.pages[page]]
            .cells
            .iter()
            .enumerate()
        {
            if cell.variants.is_empty() {
                continue;
            }
            let col = n % COLS;
            let row = n / COLS;
            let x = (LEFT + col * X_STEP) as i32 + shift;
            let y = TOP + row * Y_STEP;
            let available = cell
                .variants
                .iter()
                .filter(|&&id| player.progress.contains(&(22, id)))
                .count();
            if available == 0 {
                self.logo.draw(pixels, 480, x, y as i32)
            } else {
                let alpha = if available == cell.variants.len() {
                    255
                } else {
                    128
                };
                sheet.region(
                    pixels,
                    480,
                    (x, y as i32),
                    [col * W, 9 + row * 72, W, H],
                    alpha,
                );
            }
        }
    }
    pub(super) fn frame(
        &mut self,
        player: &mut Player,
        cmd: Option<Command>,
    ) -> io::Result<Option<Vec<u8>>> {
        let cmd = if self.animating() && !matches!(cmd, Some(Command::Cancel)) {
            None
        } else {
            cmd
        };
        if player.movie.is_some() {
            match player.movie_frame(cmd, true) {
                Ok(Some(pixels)) => return Ok(Some(pixels)),
                Ok(None) => {}
                Err(e) => {
                    eprintln!("KID gallery movie: {e}");
                    self.error = true
                }
            }
        } else {
            if cmd.is_some() {
                self.error = false
            }
            match self.input(player, cmd) {
                Ok(false) => return Ok(None),
                Ok(true) => {}
                Err(e) => {
                    eprintln!("KID gallery: {e}");
                    self.error = true
                }
            }
        }
        let mut pixels = [0, 0, 0, 255].repeat(480 * 272);
        if let Some(view) = &self.view {
            let x = (480 - view.image.w as i32).max(0) / 2 - view.x;
            let y = (272 - view.image.h as i32).max(0) / 2 - view.y;
            view.image.draw(&mut pixels, 480, x, y);
            return Ok(Some(pixels));
        }
        if !player.scroll_art.backdrop(&mut pixels) {
            for y in (0..272).step_by(self.background.h) {
                for x in (0..480).step_by(self.background.w) {
                    self.background.draw(&mut pixels, 480, x, y)
                }
            }
        }
        screens::ScrollArt::heading(&mut pixels, &self.heading);
        let mut shift = 0;
        if let Some(slide) = &mut self.slide {
            let offset = slide.motion.advance();
            shift = (480 - offset) * slide.direction;
            if offset >= 480 {
                self.slide = None
            }
        }
        if let Some(slide) = &self.slide {
            self.draw_grid(
                player,
                &mut pixels,
                slide.page,
                &slide.previous,
                shift - 480 * slide.direction,
            );
        }
        self.draw_grid(player, &mut pixels, self.page, &self.sheet, shift);
        if !self.animating() {
            // 39E40..39EC8 set an explicit pink tint and use the
            // selected cell's bounds, independent of unlock state.
            let x = (LEFT + self.selected % COLS * X_STEP) as i32;
            let y = (TOP + self.selected / COLS * Y_STEP) as i32;
            self.focus.draw(
                &mut pixels,
                [x, y, W as i32, H as i32],
                [252, 153, 179],
                player.display_frame,
            );
            for n in 0..CELLS {
                let fresh = self.cells(player)[n].variants.iter().any(|&id| {
                    player.progress.contains(&(22, id))
                        && !player.progress.contains(&(GALLERY_SEEN, id))
                });
                if fresh {
                    let x = LEFT + n % COLS * X_STEP + 4;
                    let y = TOP + n / COLS * Y_STEP + 4;
                    player.scroll_art.fresh(&mut pixels, x as i32, y as i32);
                }
            }
        }
        let cell = &self.cells(player)[self.selected];
        let label = if self.error {
            "読み込みに失敗しました".to_string()
        } else if cell
            .variants
            .iter()
            .any(|&id| player.progress.contains(&(22, id)))
        {
            cell.title.clone()
        } else {
            String::new()
        };
        let page = format!("◀  {:02} / {:02}  ▶", self.page + 1, self.pages.len());
        super::super::paint_lines(
            &mut pixels,
            480,
            &mut player.font,
            &page,
            [328, 30, 18, 10, 14],
        )?;
        // 3A25C selects the page-change hint only for multiple pages.
        let entries: &[(usize, usize)] = if self.pages.len() > 1 { &[(9, 9)] } else { &[] };
        let guide = self.guide.as_ref().is_some_and(|sheet| {
            player
                .scroll_art
                .guide(&mut pixels, sheet, entries, player.settings.window_alpha)
        });
        if !label.is_empty() {
            super::super::paint_lines(
                &mut pixels,
                480,
                &mut player.font,
                &label,
                [16, if guide { 43 } else { 259 }, 18, 18, 14],
            )?;
        }
        Ok(Some(pixels))
    }
}

#[test]
fn tagged_gallery_checks_page_records() {
    let mut bytes = vec![0u8; 0x120 + CELLS * 32];
    bytes[0x58..0x5c].copy_from_slice(&0x100u32.to_le_bytes());
    bytes[0x100..0x104].copy_from_slice(&[0x1f, 0xf9, 0, 0]);
    bytes[0x104..0x108].copy_from_slice(&0x120u32.to_le_bytes());
    bytes[0x108..0x10a].copy_from_slice(&0x1751u16.to_le_bytes());
    bytes[0x128] = 7;
    let catalog = Catalog::parse(&bytes).unwrap();
    assert_eq!(catalog.stills[0].cells[0].variants, [7]);
    assert!(Catalog::parse(&bytes[..bytes.len() - 1]).is_err());
    bytes[0x108] = 0;
    assert!(Catalog::parse(&bytes).is_err());
    bytes[0x100] = 0;
    assert!(Catalog::parse(&bytes).unwrap().stills.is_empty());
    bytes[0x100..0x104].copy_from_slice(&[4, 3, 1, 0]);
    assert_eq!(Catalog::parse(&bytes).unwrap().stills[0].cells.len(), 12);
}

#[cfg(test)]
pub(super) fn audit_cells(player: &mut Player, movie: bool) -> io::Result<()> {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let gallery = |p: &Player| match &p.screen {
        Some(Screen::Gallery(g)) => (g.page, g.pages.len(), g.view.is_some(), g.error),
        _ => panic!("left gallery"),
    };
    let tick = |p: &mut Player, cmd| -> io::Result<()> {
        p.mixer_tick();
        p.render(cmd, Some(&cancel))?;
        Ok(())
    };
    let mut opened = 0;
    let mut blocked = 0;
    let pages = gallery(player).1;
    for page in 0..pages {
        assert_eq!(gallery(player), (page, pages, false, false));
        for n in 0..CELLS {
            let Some(Screen::Gallery(g)) = &player.screen else {
                panic!()
            };
            let count = g.cells(player)[n]
                .variants
                .iter()
                .filter(|&&id| player.progress.contains(&(22, id)))
                .count();
            let x = LEFT + (n % COLS) * X_STEP + W / 2;
            let y = TOP + (n / COLS) * Y_STEP + H / 2;
            eprintln!("movie={movie} page={page} cell={n} count={count}");
            tick(player, Some(Command::Click(x as i32, y as i32)))?;
            if movie && count > 0 {
                assert!(player.movie.is_some());
                let natural = std::env::var_os("KID_GALLERY_END").is_some();
                let start = std::time::Instant::now();
                let mut ticks = 0;
                while player.movie.is_some() && ticks < if natural { 36000 } else { 30 } {
                    ticks += 1;
                    std::thread::sleep(
                        std::time::Duration::from_secs_f64(ticks as f64 / 60.)
                            .saturating_sub(start.elapsed()),
                    );
                    tick(player, None)?;
                }
                if natural {
                    assert!(ticks > 30);
                    println!("natural movie page={page} cell={n} ticks={ticks}");
                } else {
                    assert!(player.movie.is_some());
                    tick(player, Some(Command::Start))?;
                }
                opened += 1;
            } else if !movie {
                for _ in 0..count {
                    assert!(gallery(player).2);
                    tick(player, Some(Command::Advance))?;
                    opened += 1;
                }
            }
            assert!(player.movie.is_none());
            assert_eq!(gallery(player), (page, pages, false, false));
            blocked += usize::from(count == 0);
        }
        tick(player, Some(Command::Page(1)))?;
        for _ in 0..64 {
            tick(player, None)?;
        }
    }
    assert_eq!(gallery(player).0, 0);
    assert_eq!(opened, player.directory.gallery.totals(player, movie).0);
    println!("movie={movie} pages={pages} opened={opened} locked_or_empty={blocked}");
    Ok(())
}
