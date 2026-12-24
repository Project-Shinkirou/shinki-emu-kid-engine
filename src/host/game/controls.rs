use super::{Command, Game, paint};

use std::{collections::VecDeque, io, sync::atomic::AtomicBool};

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Panel {
    #[default]
    Story,
    Hidden,
    History,
    Menu,
    Effects,
    Display,
    Fonts(usize),
    Save,
    Load,
    ConfirmSave,
    ConfirmExit,
    ConfirmTitle,
}
#[derive(Default)]
pub(super) struct Controls {
    pub panel: Panel,
    pub(super) held: bool,
    toggle_skip: bool,
    pub(super) effective_skip: bool,
    log: VecDeque<String>,
    at: usize,
    selection: usize,
    slot: usize,
    icon: u8,
    notice: String,
}
impl Controls {
    pub(super) fn restore_history(&mut self, icon: u8, pages: Vec<String>) {
        *self = Self {
            icon: icon % 5,
            log: pages.into(),
            ..Self::default()
        };
        self.at = self.log.len().saturating_sub(1);
    }
    pub(super) fn clear_history(&mut self) {
        self.log.clear();
        self.at = 0;
        if self.panel == Panel::History {
            self.set_panel(Panel::Story);
        }
    }
    pub(super) fn last_page(&self) -> Option<&str> {
        self.log.back().map(String::as_str)
    }
    pub fn remember(&mut self, line: &str) {
        if self.log.len() >= 1024 {
            self.log.pop_front();
        }
        self.log.push_back(line.to_owned());
        self.at = self.log.len().saturating_sub(1);
    }
    fn set_panel(&mut self, panel: Panel) {
        self.panel = panel;
        self.selection = 0;
        self.notice.clear();
    }
    fn history(&mut self, delta: i32) {
        if self.log.is_empty() {
            return;
        }
        self.panel = Panel::History;
        let n = self.at.saturating_add_signed(delta as isize);
        if n >= self.log.len() {
            self.set_panel(Panel::Story);
            self.at = self.log.len() - 1
        } else {
            self.at = n
        }
    }
}
impl Game {
    pub(crate) fn skipping(&self) -> bool {
        self.controls.panel == Panel::Story
            && !self.menu_input
            && self.options.is_empty()
            && self.story_choices.is_empty()
            && self.controls.effective_skip
    }
    // 574B / C14E test the toggle edge before the cancel edge. The
    // transition shortcut survives this poll even when turning skip off.
    pub(super) fn poll_skip(&mut self) -> io::Result<()> {
        let edge = self.state.input_masks[1];
        let toggle = std::mem::take(&mut self.controls.toggle_skip)
            || (edge & 0x800 != 0
                && self.controls.panel == Panel::Story
                && !self.menu_input
                && self.options.is_empty()
                && !self.state.flag(8)
                && self.state.get(101)? != 4);
        let toggle = toggle
            && self.state.get(141)? == 0
            && (self.state.get(101)? == 0 || self.state.get(139)? == 1);
        if toggle {
            self.state.set(2, self.state.get(2)? ^ 1)?;
        }
        if edge & 0x200 != 0 {
            self.state.set(2, 0)?;
        }
        self.sync_skip(toggle)
    }

    // Restore also publishes the current levels, without replaying an edge.
    pub(super) fn sync_skip(&mut self, toggled: bool) -> io::Result<()> {
        let enabled = self.state.get(315)? != 0;
        if !enabled {
            self.state.set(2, 0)?;
        }
        // 43544C / 43AC2C are written by the input poll, separately
        // from global 1. A script write to 315 takes effect next poll.
        self.controls.effective_skip = enabled
            && (self.state.get(2)? != 0
                || ((self.controls.held || self.state.input_masks[0] & 0x40 != 0)
                    && self.state.get(141)? == 0));
        let active = self.skipping();
        let mode = self.state.get(102)?;
        let shortcut =
            active || (toggled && (enabled || mode == 0)) || (!self.extended && mode == 0);
        self.state.set(1, i32::from(active))?;
        self.state.set(74, i32::from(shortcut))?;
        // N 5701..5717 derives 88 from the effect setting. D C121
        // clears it every poll and has no corresponding set branch.
        self.state
            .set(88, i32::from(!self.extended && matches!(mode, 0 | 1)))?;
        Ok(())
    }
    pub(super) fn control(
        &mut self,
        action: Option<Command>,
        cancelled: Option<&AtomicBool>,
    ) -> io::Result<Option<Command>> {
        use Command::*;
        use Panel::*;
        let Some(cmd) = action else { return Ok(None) };
        let idle = Ok(Some(Move(0)));
        if let Hold(v) = cmd {
            self.controls.held = v;
            return idle;
        }
        if self.controls.panel == Story {
            // An active script review owns its own close and repeat keys.
            if self.state.flag(8)
                || self.state.get(12)? != 0
                || matches!(self.state.get(101)?, 2..=4)
            {
                return Ok(action);
            }
            if self.state.get(141)? != 0 {
                if matches!(cmd, Advance | Click(..) | Cancel | Space | Hide) {
                    self.hide_dialogue(false)?;
                }
                return idle;
            }
            if matches!(cmd, Hide) && self.window_managed() {
                if !self.skipping()
                    && self.state.flag(6)
                    && self.state.get(54)? == 0
                    && self.state.get(52)? != 0
                {
                    self.state.set(2, 0)?;
                    self.hide_dialogue(true)?;
                }
                return idle;
            }
            // 51F4 / BB94 route the upper bank's first bit to the
            // resident group-2 review task. Mouse wheel uses a separate bit.
            if self.pad.edge() & 0x10000 != 0
                && (self.state.flag(6) || self.state.get(86)? != 0)
                && matches!(self.state.get(101)?, 0 | 10)
                && (self.group == 2
                    || self
                        .suspended
                        .iter()
                        .chain(&self.parents)
                        .any(|t| t.group == 2))
            {
                self.state.set(2, 0)?;
                self.audio.clear_voice();
                self.state.set_flag(8, true);
                return Ok(action);
            }
            // 5263 / BC03 test the upper-bank menu edge independently
            // of guest waits. Only the host overlay consumes this action.
            if self.pad.edge() & 0x40000 != 0 {
                if !self.menu_input
                    && matches!(self.state.get(101)?, 0 | 1 | 10)
                    && self.state.get(104)? == 0
                    && self.state.get(12)? == 0
                    && self.state.get(143)? == 0
                {
                    self.state.set(2, 0)?;
                    self.controls.set_panel(Menu);
                    return idle;
                }
                return Ok(action);
            }
            if self.waiting
                && matches!(
                    cmd,
                    Move(_)
                        | Advance
                        | Click(..)
                        | Cancel
                        | Space
                        | Horizontal(_)
                        | Page(_)
                        | Icon(_)
                )
            {
                return Ok(action);
            }
        }
        let c = &mut self.controls;
        if matches!(cmd, Cancel | Space) {
            let dest = match c.panel {
                Story if !self.menu_input => Menu,
                ConfirmSave => Save,
                ConfirmExit | ConfirmTitle | Effects | Fonts(_) | Display => Menu,
                _ => Story,
            };
            c.set_panel(dest);
            return idle;
        }
        if c.panel == Hidden {
            if matches!(cmd, Advance | Click(..) | Hide) {
                c.set_panel(Story)
            }
            return idle;
        }
        if c.panel == Story {
            match cmd {
                Hide if !self.menu_input => c.set_panel(Hidden),
                // Physical edges are applied by poll_skip after sampling.
                ToggleSkip if !self.menu_input && self.options.is_empty() => {
                    c.toggle_skip = self.pad.edge() & 0x800 == 0;
                }
                Page(d) if !self.menu_input => c.history(d),
                Advance | Click(..) | Move(_) => return Ok(action),
                _ => {}
            }
            return idle;
        }
        if c.panel == History {
            match cmd {
                Page(d) | Move(d) => c.history(d),
                Advance | Click(..) => c.set_panel(Story),
                _ => {}
            }
            return idle;
        }
        let slots = matches!(c.panel, Save | Load);
        let count = if slots {
            5
        } else if c.panel == Menu {
            10 + 2 * usize::from(!self.extended)
        } else if matches!(c.panel, Fonts(_)) {
            self.typography.families().count().max(1)
        } else if c.panel == Effects {
            3
        } else {
            2
        };
        let confirm = match cmd {
            Move(d) => {
                if slots {
                    c.slot = (c.slot as i32 + d).rem_euclid(100) as usize
                } else {
                    c.selection = (c.selection as i32 + d).rem_euclid(count as i32) as usize
                }
                false
            }
            Page(d) | Horizontal(d) if slots => {
                c.slot = (c.slot as i32 + d * 5).rem_euclid(100) as usize;
                false
            }
            Icon(d) if c.panel == Save => {
                c.icon = (i32::from(c.icon) + d).rem_euclid(5) as u8;
                false
            }
            Click(x, y) => {
                if let Some(row) = super::super::pick(800, 600, count, x, y) {
                    if slots {
                        c.slot = c.slot / 5 * 5 + row
                    } else {
                        c.selection = row
                    }
                    true
                } else {
                    false
                }
            }
            Advance => true,
            _ => false,
        };
        if !confirm {
            return idle;
        }
        match c.panel {
            Menu => {
                let selected = c.selection;
                self.menu_command(selected)?;
            }
            Display => {
                let fullscreen = c.selection == 0;
                if self.switch_display(fullscreen) {
                    self.controls.set_panel(Story);
                } else {
                    self.controls.notice = "宿主未切换显示模式".into();
                }
            }
            Fonts(group) => {
                if self.typography.select(group, c.selection) {
                    c.set_panel(Story);
                    self.persist_preferences(Some(group));
                } else {
                    c.notice = "字体不可用".into();
                }
            }
            Effects => {
                let mode = c.selection as i32;
                let old = self.state.get(102)?;
                if old == 2 && mode != 2 {
                    self.state.clear_visual_flags(false);
                } else if old != 2 && mode == 2 {
                    self.state.set_flag(14, true);
                }
                self.state.set(102, mode)?;
                c.set_panel(Story);
                self.persist_preferences(None);
            }
            Save => c.set_panel(ConfirmSave),
            ConfirmSave if c.selection == 1 => {
                self.state.set(98, c.slot as i32)?;
                self.state.set(97, c.icon.into())?;
                match self.write_slot() {
                    Ok(()) => self.controls.set_panel(Story),
                    Err(e) => self.controls.notice = format!("写入失败 {e}"),
                }
            }
            ConfirmSave => c.set_panel(Save),
            Load => {
                let slot = c.slot as u8;
                match self.read_record(slot) {
                    Ok(record) => {
                        if self.resume_slot(record, cancelled).is_err() {
                            self.controls.notice = "无法恢复此槽位".into();
                        } else {
                            self.controls.set_panel(Story);
                        }
                    }
                    Err(_) => self.controls.notice = "无法读取此槽位".into(),
                }
            }
            ConfirmTitle if c.selection == 1 => {
                self.restart()?;
                return Ok(None);
            }
            ConfirmExit if c.selection == 1 => self.ended = true,
            ConfirmTitle | ConfirmExit => c.set_panel(Menu),
            _ => {}
        }
        idle
    }
    fn menu_enabled(&self, selected: usize) -> io::Result<bool> {
        let context = self.state.get(101)?;
        let story = matches!(context, 0 | 10);
        Ok(match selected {
            1 | 2 => {
                let save = selected == 1;
                let managed = self.polls_flag(if save { 11 } else { 12 });
                let files = context == 0
                    && (self.state.flag(6) || self.state.get(86)? == 1)
                    && self.state.get(139)? == 0;
                (!managed || files)
                    && (!save
                        || (self.save_dir.is_some()
                            && self.options.is_empty()
                            && self.bookmark.is_some()))
            }
            3 => story && self.options.is_empty(),
            4 => {
                !self.window_managed()
                    || (story
                        && self.state.flag(6)
                        && self.state.get(54)? == 0
                        && self.state.get(52)? != 0)
            }
            6 => story,
            8 | 9 => self.typography.families().next().is_some(),
            10 => !self.extended,
            11 => !self.extended && self.display.available(),
            _ => true,
        })
    }
    fn menu_command(&mut self, selected: usize) -> io::Result<()> {
        use Panel::*;
        if !self.menu_enabled(selected)? {
            self.controls.notice = "当前不可用".into();
            return Ok(());
        }
        match selected {
            0 => self.controls.set_panel(Story),
            1 | 2 => {
                let save = selected == 1;
                let flag = if save { 11 } else { 12 };
                if self.polls_flag(flag) {
                    // 20CBD / 25A79 and 20CD5 / 25A90 let the resident
                    // script own its browser and all subsequent prompts.
                    self.state.set_flag(flag, true);
                    self.state.set(101, if save { 3 } else { 2 })?;
                    self.controls.set_panel(Story);
                    self.waiting = true;
                } else {
                    self.controls.set_panel(if save { Save } else { Load });
                }
            }
            3 => {
                self.state.set(2, 1)?;
                self.controls.set_panel(Story);
            }
            4 if self.window_managed() => {
                self.controls.set_panel(Story);
                self.hide_dialogue(true)?;
            }
            4 => self.controls.set_panel(Hidden),
            5 => {
                self.controls.at = self.controls.log.len().saturating_sub(1);
                self.controls.set_panel(History);
            }
            6 | 7 => {
                let title = selected == 6;
                let flag = if title { 19 } else { 18 };
                if self.polls_flag(flag) {
                    self.state.set_flag(flag, true);
                    self.controls.set_panel(Story);
                    self.waiting = true;
                } else {
                    self.controls
                        .set_panel(if title { ConfirmTitle } else { ConfirmExit });
                }
            }
            8 | 9 => {
                let group = selected - 8;
                self.controls.set_panel(Fonts(group));
                self.controls.selection = self.typography.chosen(group).unwrap_or(0);
            }
            11 if !self.extended => {
                self.controls.set_panel(Display);
                self.controls.selection = usize::from(!self.display.fullscreen().unwrap_or(false));
            }
            10 if !self.extended => {
                self.controls.set_panel(Effects);
                self.controls.selection = self.state.get(102)?.clamp(0, 2) as usize;
            }
            _ => self.controls.notice = "当前不可用".into(),
        }
        Ok(())
    }
    pub(super) fn overlay(&mut self, mut pixels: Vec<u8>) -> io::Result<Vec<u8>> {
        use Panel::*;
        let c = &self.controls;
        let mut options = vec![];
        let mut selection = c.selection;
        let mut message = match c.panel {
            Hidden | Story => return Ok(pixels),
            History => c.log.get(c.at).cloned().unwrap_or_default(),
            Menu => {
                options = [
                    "返回",
                    "存档",
                    "读取",
                    "跳到下个选项",
                    "隐藏文字",
                    "回看",
                    "返回标题",
                    "退出",
                    "字体（普通）",
                    "字体（女孩子）",
                ]
                .into_iter()
                .map(str::to_owned)
                .collect();
                if !self.extended {
                    options.push("画面效果".into());
                    options.push("显示模式 (Alt+Enter)".into());
                }
                for (index, label) in options.iter_mut().enumerate() {
                    if !self.menu_enabled(index)? {
                        label.push_str("（不可用）");
                    }
                }
                String::new()
            }
            Fonts(group) => {
                options = self
                    .typography
                    .families()
                    .enumerate()
                    .map(|(i, name)| {
                        if Some(i) == self.typography.chosen(group) {
                            format!("● {name}")
                        } else {
                            name.to_owned()
                        }
                    })
                    .collect();
                if group == 0 {
                    "字体（普通）"
                } else {
                    "字体（女孩子）"
                }
                .into()
            }
            Display => {
                options = vec!["全屏显示".into(), "视窗模式".into()];
                "显示模式".into()
            }
            Effects => {
                options = ["省略渐变和效果", "仅省略效果", "全部显示"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                "画面效果".into()
            }
            Save | Load => {
                let base = c.slot / 5 * 5;
                selection = c.slot - base;
                for idx in base..base + 5 {
                    let label = match self.read_number(idx as u8) {
                        Ok(slot) => format!(
                            "{:02}    {:02}/{:02}",
                            idx,
                            slot.encoded()[1],
                            slot.encoded()[2]
                        ),
                        Err(_) => format!("{idx:02}    —"),
                    };
                    options.push(label)
                }
                let heading = if c.panel == Save { "存档" } else { "读取" };
                format!("{heading}  {}/20    图标 {}", base / 5 + 1, c.icon)
            }
            ConfirmSave | ConfirmExit | ConfirmTitle => {
                options = vec!["取消".into(), "确定".into()];
                match c.panel {
                    ConfirmSave => format!("写入槽位 {:02}？", c.slot),
                    ConfirmExit => "退出游戏？".into(),
                    _ => "返回标题画面？".into(),
                }
            }
        };
        if !c.notice.is_empty() {
            message.clone_from(&c.notice)
        }
        paint(
            &mut pixels,
            800,
            &mut self.font,
            &message,
            &options,
            selection,
        )?;
        Ok(pixels)
    }
}
