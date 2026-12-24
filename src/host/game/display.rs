//! Classic SC3 requests a host presentation change. The ABI surface
//! and the logical coordinates remain 800 x 600 in both modes.
use shinki_emu_abi as abi;
use shinki_emu_sdk::{
    native::{ServiceContext, window_request},
    runtime::WindowCommand,
};
use std::sync::{Arc, atomic::Ordering};

#[derive(Default)]
pub(super) struct Display {
    services: Option<Arc<ServiceContext>>,
    sequence: u64,
}

impl Display {
    pub(super) fn available(&self) -> bool {
        self.services.is_some()
    }

    fn request(&mut self) -> Option<(&ServiceContext, u64)> {
        let services = self.services.as_deref()?;
        if services.is_cancelled() {
            return None;
        }
        self.sequence = self.sequence.checked_add(1)?;
        Some((services, self.sequence))
    }

    pub(super) fn fullscreen(&mut self) -> Option<bool> {
        let (services, id) = self.request()?;
        let window = services.window?;
        let query = window.request?;
        let epoch = services.epoch.load(Ordering::Acquire);
        let request = abi::WindowRequest {
            session_epoch: services.session,
            context_epoch: epoch,
            request_id: id,
            kind: abi::WINDOW_QUERY_STATE,
            flags: 0,
            text: abi::Bytes::EMPTY,
            pixels: abi::Bytes::EMPTY,
            width: 0,
            height: 0,
            x: 0,
            y: 0,
            autohide_ms: 0,
            buttons: std::ptr::null(),
            button_count: 0,
            caption: abi::Bytes::EMPTY,
            initial_text: abi::Bytes::EMPTY,
        };
        let mut result = abi::WindowResult {
            selected_button: 0,
            reserved: 0,
            valid_fields: 0,
            fullscreen: 0,
            width: 0,
            height: 0,
            x: 0,
            y: 0,
            input: abi::TextBuffer {
                data: std::ptr::null_mut(),
                capacity: 0,
                len: 0,
            },
            visible: 0,
            minimized: 0,
        };
        let mut diagnostic = abi::Error::default();
        services.waiting.store(true, Ordering::Release);
        // SAFETY: the session owns the service until the worker has joined.
        // Query has no buffers and all arguments live through this call.
        let status = unsafe { query(window.context, &request, &mut result, &mut diagnostic) };
        services.waiting.store(false, Ordering::Release);
        if status != abi::OK
            || services.is_cancelled()
            || services.epoch.load(Ordering::Acquire) != epoch
            || result.valid_fields & abi::WINDOW_RESULT_MODE == 0
        {
            return None;
        }
        match result.fullscreen {
            abi::FULLSCREEN_WINDOWED => Some(false),
            abi::FULLSCREEN_BORDERLESS | abi::FULLSCREEN_EXCLUSIVE => Some(true),
            _ => None,
        }
    }

    pub(super) fn set(&mut self, fullscreen: bool) -> bool {
        let Some((services, id)) = self.request() else {
            return false;
        };
        // SDK validates the returned mode and the service epoch.
        window_request(services, id, &WindowCommand::SetFullscreen(fullscreen)).is_ok()
    }
}

impl super::Game {
    pub(in crate::host) fn supports_display(&self) -> bool {
        !self.extended
    }
    pub(in crate::host) fn attach_display(&mut self, services: Arc<ServiceContext>) {
        if services.window.is_some() {
            self.display.services = Some(services);
        }
    }

    pub(super) fn switch_display(&mut self, fullscreen: bool) -> bool {
        if !self.display.set(fullscreen) {
            return false;
        }
        self.preferences.display_mode(fullscreen);
        self.persist_preferences(None);
        true
    }

    pub(in crate::host) fn button(
        &mut self,
        code: u16,
        down: bool,
        x: i32,
        y: i32,
    ) -> std::io::Result<()> {
        if matches!(code, 2..=11 | 14) && self.audio.has_file_controls() {
            if down {
                if code == 14 {
                    if let Err(error) = self.audio.replay_last() {
                        self.audio_failure = Some(error.kind());
                    }
                } else {
                    let digit = if code == 11 { 0 } else { code as u8 - 1 };
                    self.audio.pc_digit(digit, self.pad.shift_down());
                }
            }
            return Ok(());
        }
        // 203DB handles WM_SYSKEYDOWN VK_RETURN before normal key polling.
        if self.supports_display() && down && matches!(code, 0x1c | 0x9c) && self.pad.alt_down() {
            if self.state.get(12)? == 0
                && let Some(current) = self.display.fullscreen()
            {
                self.state.set(2, 0)?;
                if !self.switch_display(!current) {
                    eprintln!("SC3 window mode request declined");
                }
            }
            return Ok(());
        }
        self.pad.update(code, down, x, y);
        Ok(())
    }
}
