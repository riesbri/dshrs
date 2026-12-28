//! Voice dictation state as seen by the composer.

use super::{App, Connection};
use crate::voice;
use crossterm::event::{KeyEvent, KeyEventKind};
use std::time::Instant;

impl App {
    fn voice_composer_focused(&self) -> bool {
        self.modal.is_none()
            && self.shown_find().is_none()
            && self.interactions.is_empty()
            && self.connection != Connection::Resuming
    }

    pub(super) fn voice_command_draft(&self) -> bool {
        let draft = self.shown_draft();
        draft.is_shell_command()
            || (draft.text().starts_with('/') && draft.is_visible_single_line())
    }

    pub(super) fn voice_sync_focus(&mut self) {
        if !self.voice_composer_focused() {
            self.voice_cancel();
        }
    }

    pub fn voice_key(&mut self, key: KeyEvent, now: Instant) -> voice::Action {
        if !self.voice_composer_focused() {
            return voice::Action::None;
        }
        let command_draft = self.voice_command_draft();
        if command_draft && key.kind != KeyEventKind::Release {
            return voice::Action::None;
        }
        let action = match self.voice_gate.event(key, self.voice_mode, now) {
            voice::Action::InsertSpace if command_draft => voice::Action::None,
            action => action,
        };
        if action != voice::Action::None {
            // Dictation writes in the prompt, like typing.
            self.agent_list.unfocus();
            self.refresh_sessions_prefetch(now);
        }
        action
    }

    pub fn voice_deadline(&self) -> Option<Instant> {
        if self.voice_mode == voice::Mode::Hold
            && self.voice_composer_focused()
            && !self.voice_command_draft()
        {
            self.voice_gate.deadline()
        } else {
            None
        }
    }

    pub fn voice_tick(&mut self, now: Instant) -> voice::Action {
        if self.voice_mode == voice::Mode::Hold
            && self.voice_composer_focused()
            && !self.voice_command_draft()
        {
            self.voice_gate.tick(now)
        } else {
            voice::Action::None
        }
    }

    pub(super) fn voice_set_mode(&mut self, mode: voice::Mode) {
        if self.voice_mode != mode {
            self.voice_mode = mode;
            self.voice_cancel();
        }
    }

    pub(super) fn voice_cancel(&mut self) {
        self.voice_gate.reset();
        #[cfg(feature = "voice")]
        if matches!(
            self.voice_state,
            voice::State::Recording | voice::State::Finalizing
        ) {
            self.voice_generation = self.voice_generation.wrapping_add(1);
        }
        self.voice_state = if self.voice_mode == voice::Mode::Disabled {
            voice::State::Disabled
        } else {
            voice::State::Ready
        };
        self.voice_level = 0.0;
        self.voice_partial.clear();
        self.voice_error = None;
    }

    pub fn voice_fail(&mut self, error: String) {
        self.voice_cancel();
        self.voice_state = voice::State::Error;
        self.voice_error = Some(error);
    }

    #[cfg(feature = "voice")]
    pub fn voice_wait_for_worker(&mut self) {
        self.voice_gate.reset();
        if self.voice_state != voice::State::Finalizing {
            self.voice_fail("Previous recording is still winding down · try again shortly".into());
        }
    }

    /// Advance the recording generation and enter recording state.
    #[cfg(feature = "voice")]
    pub fn voice_start(&mut self) -> u64 {
        self.voice_generation = self.voice_generation.wrapping_add(1);
        self.voice_state = voice::State::Recording;
        self.voice_level = 0.0;
        self.voice_partial.clear();
        self.voice_error = None;
        self.voice_finalized.clear();
        self.voice_generation
    }

    #[cfg(feature = "voice")]
    pub fn voice_stop(&mut self) {
        if self.voice_state == voice::State::Recording {
            self.voice_state = voice::State::Finalizing;
            self.voice_level = 0.0;
        }
    }

    /// Apply only live events for the current, still-focused recording.
    #[cfg(feature = "voice")]
    pub fn voice_event(&mut self, generation: u64, event: voice::VoiceEvent) -> bool {
        use voice::VoiceEvent;
        if generation != self.voice_generation
            || !self.voice_composer_focused()
            || !matches!(
                self.voice_state,
                voice::State::Recording | voice::State::Finalizing
            )
        {
            return false;
        }
        match event {
            VoiceEvent::Level(level) if self.voice_state == voice::State::Recording => {
                self.voice_level = (level * 16.0).clamp(0.0, 1.0)
            }
            VoiceEvent::Partial(text) if self.voice_state == voice::State::Recording => {
                self.voice_partial = text
            }
            VoiceEvent::Final(text)
                if !self.voice_command_draft()
                    && self.voice_finalized != text
                    && !text.trim().is_empty() =>
            {
                self.on_page(|app| {
                    app.draft.paste(&text);
                    app.draft.insert(' ');
                    app.reconcile_composer_selection();
                });
                self.voice_finalized = text;
                self.voice_partial.clear();
            }
            VoiceEvent::Error(error) => self.voice_fail(error),
            VoiceEvent::Stopped => self.voice_cancel(),
            _ => return false,
        }
        self.refresh_sessions_prefetch(Instant::now());
        true
    }
}
