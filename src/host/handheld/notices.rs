use super::Player;
use std::io;

#[derive(Default)]
pub(super) struct Notices {
    title: String,
    title_ticks: u16,
    date: String,
    date_ticks: u16,
    unread_ticks: u8,
    pub(super) unread_message: bool,
    calendar: Option<String>,
    pub(super) saved_title: Vec<u8>,
}

fn date([year, month, day, weekday]: [i32; 4]) -> String {
    const DAYS: [&str; 7] = [
        "（Ｓｕｎ）",
        "（Ｍｏｎ）",
        "（Ｔｕｅ）",
        "（Ｗｅｄ）",
        "（Ｔｈｕ）",
        "（Ｆｒｉ）",
        "（Ｓａｔ）",
    ];
    let suffix = DAYS.get(weekday as usize).copied().unwrap_or_default();
    format!("{:04}／{month:02}／{day:02}{suffix}", year + 2000)
}
impl Notices {
    pub(super) fn dismiss(&mut self) {
        self.unread_ticks = 0;
        self.unread_message = false;
        self.title_ticks = 0;
        self.date_ticks = 0;
    }
    pub(super) fn active(&self) -> bool {
        self.title_ticks != 0 || self.date_ticks != 0 || self.unread_ticks != 0
    }
    fn opacity(&self) -> [u16; 2] {
        [
            self.title_ticks.min(240 - self.title_ticks).min(64),
            self.date_ticks.min(64),
        ]
    }
    pub(super) fn unread(&mut self) {
        self.unread_ticks = 30;
    }
    pub(super) fn tick(&mut self) -> bool {
        let hide_unread = self.unread_ticks == 1;
        self.unread_ticks = self.unread_ticks.saturating_sub(1);
        let before = self.opacity();
        self.title_ticks = self.title_ticks.saturating_sub(1);
        self.date_ticks = self.date_ticks.saturating_sub(1);
        self.opacity() != before || hide_unread
    }
    pub(super) fn show_date(&mut self, values: [i32; 4]) {
        self.date = date(values);
        self.date_ticks = 230 + 5 * self.date.chars().count() as u16;
    }
    pub(super) fn draw(
        &self,
        pixels: &mut [u8],
        font: &mut super::super::font::Face,
    ) -> io::Result<()> {
        let [title, date] = self.opacity();
        for (text, x, y, level) in [
            (
                "未読",
                426,
                18,
                if self.unread_ticks != 0 || self.unread_message {
                    64
                } else {
                    0
                },
            ),
            (self.title.as_str(), 16, 18, title),
            (self.date.as_str(), 416, 40, date),
            (self.calendar.as_deref().unwrap_or_default(), 64, 48, 64),
        ] {
            if text.is_empty() || level == 0 {
                continue;
            }
            let left = if x == 416 {
                x - 16 * text.chars().count().min(26) as i32
            } else {
                x
            };
            let mut line = vec![0u8; 480 * 22 * 4];
            super::super::paint_lines(&mut line, 480, font, text, [left, 17, 22, 0, 16])?;
            for (src, dst) in line.as_chunks::<4>().0.iter().zip(
                pixels
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .skip((y - 17) * 480),
            ) {
                let a = u32::from(src[0]) * u32::from(level) / 64;
                for c in &mut dst[..3] {
                    *c += (((255 - u32::from(*c)) * a) / 255) as u8;
                }
            }
        }
        Ok(())
    }
}
impl Player {
    pub(super) fn show_calendar(&mut self, hide: bool) {
        let value = |key| i32::from(self.vm.registers.read(key));
        self.notices.calendar = if hide {
            None
        } else if value(0x6009) == 255 {
            Some(format!(
                "Ｃｌｕｓｔｅｒ：{:02}　{}",
                value(0x6006),
                self.directory
                    .results
                    .chapters
                    .get(self.chapter)
                    .map_or("", |c| c.label.as_str())
            ))
        } else {
            Some(format!(
                "Ｄａｔｅ：{}",
                date([value(0x6008), value(0x6009), value(0x600a), value(0x600b)])
            ))
        }
    }
    pub(super) fn title_notice(&mut self, title: String, display: bool) -> io::Result<()> {
        self.begin_trace(None)?;
        self.trace.entry(6 + u8::from(self.chapter_seen), &title);
        if !display {
            return Ok(());
        }
        self.notices.title_ticks = if self.skip_active() { 176 } else { 240 };
        // 26934 always takes the screen label from the chapter directory.
        // 51 can supply a different label for the trace and resume record.
        self.notices.title = self
            .directory
            .results
            .chapters
            .get(self.chapter)
            .map(|c| c.title.clone())
            .unwrap_or(title);
        Ok(())
    }
}
