//! Keyboard and paste input, routed to the surface that owns it.

use super::{
    ADD_CUSTOM_PROVIDER, Accept, App, AuthAttempt, Effect, ProviderRead, TOAST, Tone,
    derived_reference,
};
use crate::{
    composer::{COMMAND, Composer, Edited},
    display::safe_text,
    interaction::{Interaction, Step},
    modal::{Action, Modal, PickerKind},
    picker::Picker,
    transcript::{Cell, Display},
    transport::{Control, Secret},
    viewport::Motion,
    voice,
    work::ui::Action as WorkAction,
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::time::Instant;

/// Whether a key report is delivered. Of the releases only two mean anything:
/// Escape's ends its hold on the viewport, and `x`'s lets a second press stop.
pub fn takes_key(key: KeyEvent) -> bool {
    key.kind != KeyEventKind::Release || matches!(key.code, KeyCode::Esc | KeyCode::Char('x'))
}

impl App {
    pub(super) fn picked(&mut self, kind: PickerKind, value: String) -> Option<Effect> {
        match kind {
            PickerKind::Permissions {
                revision,
                current,
                options,
                ..
            } => {
                self.modal = None;
                let preset = options.into_iter().find(|preset| preset.value == value)?;
                self.choose_permission(preset, revision, current)
            }
            PickerKind::ToolOutputs => {
                self.modal = None;
                self.tool_inspector = None;
                self.tool_jump = Some(value.clone());
                self.transcript.toggle_tool(value);
                None
            }
            PickerKind::ToolRuns => {
                let id = value
                    .strip_prefix("run:")
                    .and_then(|id| id.parse::<u64>().ok())?;
                let view = self.transcript_view();
                if !self.transcript.has_run(id, view) {
                    self.notify("Tool run is no longer in the transcript", Tone::Warning);
                    return None;
                }
                self.modal = None;
                self.tool_inspector = None;
                // Same anchor as a mouse toggle when the run is on screen;
                // otherwise bring the run's summary into view so it can be
                // inspected.
                if !self.transcript.has_evicted_rows() {
                    let visible = self.selection.view().and_then(|selected| {
                        let row = self.transcript.run_row(id)?;
                        Some((
                            selected,
                            row >= selected.top && row < selected.top + selected.page,
                        ))
                    });
                    match visible {
                        Some((selected, true)) => {
                            if selected.top < selected.committed {
                                self.anchor = self.transcript.anchor(selected.top);
                            } else {
                                self.live_anchor = Some(selected.top - selected.committed);
                            }
                        }
                        Some((_, false)) | None => {
                            self.run_jump = Some(id);
                            self.anchor = None;
                        }
                    }
                }
                self.transcript.toggle_run(id, view);
                None
            }
            PickerKind::Providers if value == ADD_CUSTOM_PROVIDER => {
                if !self.bridge {
                    self.notify("Custom providers need the Harness bridge", Tone::Warning);
                    return None;
                }
                self.open_provider_editor(None)
            }
            PickerKind::Providers => {
                let picker = Picker::new(&format!("{value} · actions"), "", "");
                self.open_picker(PickerKind::ProviderActions(value), picker);
                self.update_provider_picker();
                None
            }
            PickerKind::ProviderActions(provider) => {
                if !self
                    .provider_actions(&provider)
                    .iter()
                    .any(|item| item.value == value)
                {
                    return None;
                }
                let row = self
                    .providers
                    .iter()
                    .find(|row| row.provider == provider)?
                    .clone();
                let control = match value.as_str() {
                    "models" => return self.open_models(&format!("{provider}/")),
                    "edit-custom" => return self.open_provider_editor(Some(&provider)),
                    "setkey" => {
                        self.modal = Some(Modal::Secret {
                            reference: row
                                .key_ref
                                .or_else(|| derived_reference(&provider))
                                .unwrap_or_default(),
                            provider,
                            shared_with: row.key_shared_with,
                            input: Composer::default(),
                        });
                        return None;
                    }
                    "clearkey" => Control::ClearKey {
                        provider,
                        shared_with: row.key_shared_with,
                    },
                    "activate" => Control::Activate { provider },
                    "deactivate" => Control::Deactivate { provider },
                    "forget" => Control::Forget {
                        key: row.sign_in.as_ref()?.key.clone(),
                    },
                    "cancel-signin" => {
                        let attempt = self
                            .signing_in
                            .as_ref()
                            .filter(|a| a.provider == provider)?
                            .id;
                        self.modal = None;
                        return self.cancel_sign_in(attempt);
                    }
                    method => {
                        let method = method.strip_prefix("signin:")?.to_owned();
                        let sign_in = row.sign_in.as_ref()?;
                        if let Some(active) = &self.signing_in {
                            self.notify(
                                format!("Sign-in to {} is already pending", active.provider),
                                Tone::Warning,
                            );
                            return None;
                        }
                        self.modal = None;
                        self.auth_sequence += 1;
                        let attempt = self.auth_sequence;
                        self.signing_in = Some(AuthAttempt {
                            id: attempt,
                            provider,
                            cancelling: false,
                        });
                        self.push(Cell::Notice(safe_text(&format!(
                            "Signing in to {}…",
                            sign_in.label
                        ))));
                        self.viewport.follow_tail();
                        return Some(Effect::Control(Control::SignIn {
                            attempt,
                            key: sign_in.key.clone(),
                            method: Some(method),
                        }));
                    }
                };
                self.modal = None;
                Some(Effect::Control(control))
            }
            PickerKind::Context => {
                self.modal = None;
                if value == "toggle" {
                    self.context_meter = !self.context_meter;
                    self.notify(
                        if self.context_meter {
                            "Context meter on"
                        } else {
                            "Context meter off"
                        },
                        Tone::Info,
                    );
                    if self.context_meter {
                        self.request_context_refresh()
                    } else {
                        self.context_refresh_after = false;
                        None
                    }
                } else {
                    self.open_context_dashboard()
                }
            }
            PickerKind::Cache => {
                self.modal = None;
                if value == "toggle" {
                    self.cache_meter = !self.cache_meter;
                    self.notify(
                        if self.cache_meter {
                            "Cache meter on"
                        } else {
                            "Cache meter off"
                        },
                        Tone::Info,
                    );
                    if self.cache_meter {
                        self.request_cache_refresh(false)
                    } else {
                        self.cache_refresh_after = false;
                        None
                    }
                } else {
                    self.open_cache_dashboard()
                }
            }
            PickerKind::Efforts => {
                self.modal = None;
                self.set_effort(&value)
            }
            PickerKind::ThinkingModes => {
                self.modal = None;
                self.set_thinking(&value);
                None
            }
            PickerKind::DisplayModes => {
                self.modal = None;
                if let Some(display) = Display::parse(&value) {
                    self.set_display(display);
                    self.prefer("view", display.id());
                }
                None
            }
            PickerKind::EnterModes => {
                self.modal = None;
                self.set_enter(&value);
                None
            }
            PickerKind::Skills => {
                self.modal = None;
                // The draft can be back behind the picker: history keeps it.
                self.clear_draft();
                self.draft.replace(&format!("/{value} "));
                None
            }
            PickerKind::Themes { .. } => {
                crate::theme::set(&value);
                self.modal = None;
                self.prefer("theme", value);
                self.notify(format!("Theme: {}", crate::theme::get().name), Tone::Info);
                None
            }
            PickerKind::Models | PickerKind::AgentModels(_) if value.is_empty() => None,
            PickerKind::AgentModels(child_id) => {
                self.modal = None;
                self.select_agent_model(&child_id, &value, None);
                None
            }
            PickerKind::AgentEfforts { child_id, route } => {
                self.modal = None;
                let effort = (value != "default").then_some(value);
                self.select_agent_model(&child_id, &route, effort);
                None
            }
            PickerKind::Models => {
                self.modal = None;
                self.supersede_reasoning_cycle();
                self.notify(format!("Switching to {value}"), Tone::Info);
                Some(Effect::Control(Control::SelectModel {
                    route: value,
                    effort: None,
                }))
            }
        }
    }

    /// A paste from the terminal. Some terminals send its line breaks as CR,
    /// as if typed; text with CR and no LF came from one of those.
    pub fn terminal_paste(&mut self, text: &str) {
        if text.contains('\r') && !text.contains('\n') {
            self.on_page(|app| app.paste(&text.replace('\r', "\n")));
        } else {
            self.on_page(|app| app.paste(text));
        }
        self.refresh_sessions_prefetch(Instant::now());
    }

    pub fn paste(&mut self, text: &str) {
        self.agent_list.unfocus();
        self.reconcile_composer_selection();
        let over = self.editable_selection();
        let in_panel = self
            .focused_paste_editor()
            .and_then(|panel| panel.selected());
        self.cancel_selection();
        if self.find.is_some() && self.modal.is_none() && self.interactions.is_empty() {
            let sanitized = crate::display::find_query(text);
            if let Some(find) = &mut self.find {
                find.query.paste(&sanitized);
            }
            self.sync_find();
            return;
        }
        if let Some(interaction) = self.interactions.front_mut() {
            interaction.paste(&safe_text(text));
            return;
        }
        match &mut self.modal {
            Some(Modal::PasteEditor) => {
                if let Some(editor) = self.paste_editor.as_deref_mut() {
                    editor.paste(text, in_panel);
                }
            }
            Some(active) => active.paste(&safe_text(text)),
            None => self.paste_draft(text, over),
        }
        self.sync_tool_inspector_hint();
    }

    pub fn approval_active(&self) -> bool {
        self.interactions
            .front()
            .is_some_and(Interaction::is_approval)
    }

    /// See `Interaction::approval_waiting_for_idle`.
    pub fn approval_waiting_for_idle(&self) -> bool {
        self.interactions
            .front()
            .is_some_and(Interaction::approval_waiting_for_idle)
    }

    pub fn approval_input_idle(&mut self) -> bool {
        self.interactions
            .front_mut()
            .is_some_and(Interaction::approval_input_idle)
    }

    #[cfg(test)]
    pub fn key(&mut self, key: KeyEvent) -> Option<Effect> {
        self.key_at(key, Instant::now())
    }

    #[cfg(test)]
    pub fn key_at(&mut self, key: KeyEvent, now: Instant) -> Option<Effect> {
        self.handle_key_with_voice(key, now)
    }

    pub fn key_received_at(&mut self, key: KeyEvent) -> Option<Effect> {
        self.handle_key_with_voice(key, Instant::now())
    }

    pub(super) fn handle_key_with_voice(&mut self, key: KeyEvent, now: Instant) -> Option<Effect> {
        let effect = self.on_page(|app| app.page_key(key, now));
        self.refresh_sessions_prefetch(now);
        effect
    }

    fn page_key(&mut self, mut key: KeyEvent, now: Instant) -> Option<Effect> {
        // The Kitty protocol reports Ctrl, Alt or Shift itself being pressed.
        if matches!(key.code, KeyCode::Modifier(_)) {
            return None;
        }
        // With the Kitty protocol, Ctrl+Shift+Z arrives as Ctrl and a capital
        // Z, without Shift.
        if matches!(key.code, KeyCode::Char(ch) if ch.is_uppercase())
            && key.modifiers.intersects(KeyModifiers::CONTROL | COMMAND)
        {
            key.modifiers |= KeyModifiers::SHIFT;
        }
        self.reconcile_composer_selection();
        if let Some(effect) = self.copy_key(key) {
            return effect;
        }
        if (key.code == KeyCode::Esc && !key.modifiers.intersects(COMMAND))
            || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
        {
            self.voice_cancel();
        }
        let revision = self.transcript.revision();
        let effect = self.handle_key(key, now);
        self.restore_paste_editor();
        // Keys that leave the transcript unchanged (navigation, filtering,
        // unrelated shortcuts) never touch the inspector; a key that mutated
        // it refreshes once here.
        if self.transcript.revision() != revision {
            self.sync_tool_inspector();
        }
        self.track_completion();
        // The activity row's times are the main agent's.
        if !self.viewing() {
            self.track_verb(now);
            // The turn-finished row gives way once you start the next prompt.
            if !self.draft.is_empty() {
                self.finished = None;
            }
        }
        self.voice_sync_focus();
        if matches!(
            effect,
            Some(Effect::NewSession | Effect::Resume(_) | Effect::Submit(_))
        ) {
            self.voice_cancel();
        }
        if self.voice_command_draft() && self.voice_state != voice::State::Recording {
            self.voice_gate.reset();
        }
        effect
    }

    fn review_modal_key(&mut self, key: KeyEvent) -> Option<Effect> {
        let id = self.next_review_request();
        if let Some(Modal::Review(review)) = &mut self.modal {
            let action = review.key(key, id, self.bridge);
            return self.review_action(action);
        }
        self.sync_tool_inspector_hint();
        None
    }

    fn work_modal_key(&mut self, key: KeyEvent, now: Instant) -> Option<Effect> {
        let action = if let Some(Modal::Work(ui)) = &mut self.modal {
            let action = ui.key(key, &self.work, now);
            let calls = ui.take_calls();
            self.work.read_whole_workflows(ui.expanded_workflows(), now);
            (Some(action), calls)
        } else {
            (None, Vec::new())
        };
        self.queue_work_calls(action.1);
        match action.0 {
            Some(WorkAction::Close) => return self.close_work(now),
            Some(WorkAction::Open(target)) => {
                self.close_work(now);
                self.open_agent_view(target, now);
                return None;
            }
            Some(WorkAction::Call(call)) => {
                // The key's action call is sent ahead of any calls
                // queued alongside it, as its returned effect.
                return Some(Effect::Control(Control::Work(call)));
            }
            _ => {}
        }
        self.sync_tool_inspector_hint();
        None
    }

    fn handle_key(&mut self, key: KeyEvent, now: Instant) -> Option<Effect> {
        // Only these releases have meaning outside the composer.
        if key.kind == KeyEventKind::Release {
            match key.code {
                KeyCode::Esc => self.viewport.escape_released(),
                KeyCode::Char('x') => {
                    self.stop_confirm.released();
                    if let Some(Modal::Work(ui)) = &mut self.modal {
                        ui.key_released();
                    }
                }
                _ => {}
            }
            return None;
        }

        // Command chords edit the prompt and the paste panel. Anywhere else
        // they do nothing, and Cmd+Esc is never Esc.
        let command = key.modifiers.intersects(COMMAND);
        let edits = self.composer_focused() || self.focused_paste_editor().is_some();
        if command && (!edits || key.code == KeyCode::Esc) {
            return None;
        }

        self.kills.before(key);
        self.reset_word_clicks();
        self.mouse.rest();
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        // Exact chords only: a shifted letter is a typed capital and must stay
        // text. Ctrl+Shift is the fallback on terminals that report Option as a
        // composed character instead of Alt (for example Ghostty outside U.S.
        // layouts); a legacy terminal sends plain Ctrl+G/Ctrl+P there instead.
        let ctrl_shift = key.modifiers == (KeyModifiers::CONTROL | KeyModifiers::SHIFT);
        let plan_chord = (key.modifiers == KeyModifiers::ALT && key.code == KeyCode::Char('g'))
            || (ctrl_shift && matches!(key.code, KeyCode::Char('g' | 'G')));
        let permission_chord = (key.modifiers == KeyModifiers::ALT
            && key.code == KeyCode::Char('p'))
            || (ctrl_shift && matches!(key.code, KeyCode::Char('p' | 'P')));
        if let Some(range) = self.editable_selection()
            && let Some(effect) = self.selection_key(range, key)
        {
            self.cancel_selection();
            self.clear_armed = None;
            self.quit_armed = None;
            return effect;
        }
        // Discovery borrows Ctrl+D for bulk selection; elsewhere it quits.
        let discovery_owns_ctrl_d =
            matches!(&self.modal, Some(Modal::ProviderEditor(editor)) if editor.claims_ctrl_d());
        if key.modifiers == KeyModifiers::CONTROL
            && key.code == KeyCode::Char('z')
            && key.kind == KeyEventKind::Press
        {
            return Some(Effect::Suspend);
        }
        if self.focused_paste_editor().is_some() {
            return self.paste_editor_key(key, now);
        }
        if self.agent_list.focused()
            && self.modal.is_none()
            && self.interactions.is_empty()
            && let Some(effect) = self.agent_list_key(key, now)
        {
            return effect;
        }
        if control && key.code == KeyCode::Char('d') && !discovery_owns_ctrl_d {
            return self.delete_or_quit(key, now);
        }
        let clear_armed = self.clear_armed.take().is_some_and(|at| now < at + TOAST);
        if self.composer_selection.active() || self.chrome_selection.active() {
            self.composer_selection.cancel();
            self.chrome_selection.cancel();
            if key.code == KeyCode::Esc {
                self.viewport.claim_escape(now);
                return None;
            }
        }
        if self.selection.active() && !matches!(self.modal, Some(Modal::Inspection(_))) {
            let copied = !self.selection.dragging();
            self.cancel_selection();
            // A plan-review panel leaves the transcript selectable, so its
            // selection owns Escape first, exactly like the ordinary view.
            if key.code == KeyCode::Esc
                && self.modal.is_none()
                && (self.interactions.is_empty() || self.plan_review_active())
            {
                if copied {
                    self.viewport.follow_tail();
                }
                self.viewport.claim_escape(now);
                return None;
            }
        }
        if command {
            self.quit_armed = None;
            self.composer_selection.follow_caret();
            self.edit_draft(key);
            return None;
        }
        // Local find owns typing while its bar is open, unless a dialog,
        // interaction or held selection already owns the keyboard.
        if self.find.is_some()
            && self.modal.is_none()
            && self.interactions.is_empty()
            && !self.selection.active()
        {
            return self.handle_find_key(key, now);
        }
        // Escape that returns to the tail, a press just after, or the repeats
        // of a press the viewport took belong to the viewport: they never
        // reach an approval, an interrupt or the draft.
        if key.code == KeyCode::Esc
            && self.modal.is_none()
            && self
                .viewport
                .escape(now, key.kind == crossterm::event::KeyEventKind::Repeat)
        {
            return None;
        }
        if matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
            && self.interactions.front().is_some_and(|interaction| {
                interaction.scroll_call(key.code == KeyCode::PageDown, true)
            })
        {
            return None;
        }
        let scrolls = matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
            || (self
                .interactions
                .front()
                .is_some_and(Interaction::is_questions)
                && ((shift && matches!(key.code, KeyCode::Up | KeyCode::Down))
                    || (control && matches!(key.code, KeyCode::Home | KeyCode::End))));
        if let Some(interaction) = self.interactions.front()
            && (self.modal.is_none() || interaction.is_approval())
            && !scrolls
        {
            return self.interaction_key(key);
        }
        if control && key.code == KeyCode::Char('c') {
            // A held key is one press: it must not go on to clear or quit.
            return (key.kind == KeyEventKind::Press)
                .then(|| self.interrupt_key(now))
                .flatten();
        }
        self.quit_armed = None;

        if key.code == KeyCode::F(5)
            && matches!(
                self.picker_kind(),
                Some(PickerKind::Providers | PickerKind::ProviderActions(_))
            )
        {
            return self.refresh_open_providers();
        }
        if control
            && key.code == KeyCode::Char('t')
            && matches!(
                self.picker_kind(),
                Some(PickerKind::ToolOutputs | PickerKind::ToolRuns)
            )
        {
            self.switch_tool_inspector();
            return None;
        }
        if matches!(self.modal, Some(Modal::Sessions(_))) {
            return self.session_modal_key(key);
        }
        if matches!(self.modal, Some(Modal::Review(_))) {
            return self.review_modal_key(key);
        }
        if matches!(self.modal, Some(Modal::Work(_))) {
            return self.work_modal_key(key, now);
        }
        if matches!(self.modal, Some(Modal::ProviderEditor(_))) {
            return self.editor_modal_key(key);
        }
        if matches!(self.modal, Some(Modal::Settings(_))) {
            return self.settings_modal_key(key);
        }
        if self.modal.is_some() {
            return self.dialog_key(key);
        }

        if self.scroll_key(key, now) {
            return None;
        }

        if key.kind == KeyEventKind::Repeat
            && key.code == KeyCode::Enter
            && !shift
            && !alt
            && !control
        {
            return None;
        }
        let key = self.step_chord(key);
        let suggestions = self.suggestions();
        if !suggestions.is_empty() {
            if key.code == KeyCode::BackTab
                || (key.code == KeyCode::Tab && shift)
                || plan_chord
                || permission_chord
            {
                // Completion owns the keyboard; no mode shortcut acts here.
                return None;
            }
            match key.code {
                KeyCode::Up => {
                    self.popup = self.popup.saturating_sub(1);
                    return None;
                }
                KeyCode::Down => {
                    self.popup = (self.popup + 1).min(suggestions.len() - 1);
                    return None;
                }
                KeyCode::Tab | KeyCode::Enter if !shift && !alt && !control => {
                    let index = self.popup.min(suggestions.len() - 1);
                    let chosen = suggestions.into_iter().nth(index)?;
                    return self.accept_suggestion(chosen, key.code == KeyCode::Enter);
                }
                // Esc closes the menu before it can mean interrupt or clear.
                KeyCode::Esc if matches!(suggestions[0].accept, Accept::File(_)) => {
                    self.files.dismissed = self.lookup().map(|word| word.range.start);
                    self.files.shell = None;
                    return None;
                }
                _ => {}
            }
        }

        if key.code == KeyCode::BackTab
            || (key.code == KeyCode::Tab && shift)
            || plan_chord
            || permission_chord
        {
            // Consume every event kind so a repeat of Ctrl+Shift+P cannot
            // fall through to the Ctrl+P paste editor.
            if key.kind != KeyEventKind::Press {
                return None;
            }
            let cycle = key.code == KeyCode::BackTab || (key.code == KeyCode::Tab && shift);
            if self.viewing() {
                if cycle {
                    self.cycle_agent_reasoning();
                } else {
                    self.notify("That applies to the main agent · esc returns", Tone::Info);
                }
                return None;
            }
            if cycle {
                return self.cycle_reasoning();
            }
            if plan_chord {
                return self.toggle_plan_mode();
            }
            return self.cycle_permission();
        }

        self.composer_key(key, now, clear_armed)
    }

    /// Ctrl-P and Ctrl-N are Up and Down, except that Ctrl-P opens a block
    /// when the prompt has one. Stepping on through history with it does not
    /// stop at a recalled prompt's block.
    fn step_chord(&mut self, key: KeyEvent) -> KeyEvent {
        let stepping = std::mem::take(&mut self.stepping) && self.showing_history_entry();
        let code = match key.code {
            _ if key.modifiers != KeyModifiers::CONTROL => return key,
            KeyCode::Char('p') if stepping || self.draft.collapsed_pastes().is_empty() => {
                KeyCode::Up
            }
            KeyCode::Char('n') => KeyCode::Down,
            _ => return key,
        };
        self.stepping = true;
        KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            ..key
        }
    }

    /// A key for the interaction in front: an approval, question or sign-in
    /// prompt.
    pub(super) fn interaction_key(&mut self, key: KeyEvent) -> Option<Effect> {
        let interaction = self.interactions.front_mut()?;
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let step = if !interaction.is_approval() && control && key.code == KeyCode::Char('c') {
            interaction.dismiss()
        } else {
            interaction.key(key)
        };
        self.interaction_step(step)
    }

    pub(super) fn interaction_step(&mut self, step: Step) -> Option<Effect> {
        match step {
            Step::Stay => None,
            Step::Control(Control::CancelSignIn { attempt }) => self.cancel_sign_in(attempt),
            Step::Control(control) => {
                self.interactions.pop_front();
                Some(Effect::Control(control))
            }
            Step::Done(reply, summary) => {
                let ticket = self.interactions.pop_front()?.ticket();
                if !summary.is_empty() {
                    self.push(Cell::Notice(safe_text(&summary)));
                    self.viewport.follow_tail();
                }
                Some(Effect::Respond(ticket, reply))
            }
        }
    }

    /// Ctrl+C: closes what is open, else interrupts the turn, else stops the
    /// shell command, else clears the draft, else quits on the second press.
    /// With a subagent on screen it stops nothing: that would be out of sight.
    fn interrupt_key(&mut self, now: Instant) -> Option<Effect> {
        if matches!(self.modal, Some(Modal::Work(_))) {
            self.quit_armed = None;
            return self.close_work(now);
        }
        if self.dismiss_modal().is_some() {
            self.quit_armed = None;
            return None;
        }
        if self.viewing() {
            if self.draft.is_empty() {
                self.close_agent_view(now);
            } else {
                self.clear_draft();
            }
            return None;
        }
        if self.running && self.bridge && !self.stopping {
            return self.interrupt();
        }
        if self.shell_running() && !self.shell_stopping() {
            return self.stop_shell();
        }
        if self.plugin_command_running() && !self.plugin_command_stopping() {
            return self.stop_plugin_command();
        }
        if !self.draft.is_empty() {
            self.clear_draft();
            return None;
        }
        if self.cancellable_compaction().is_some() {
            return self.cancel_compaction();
        }
        self.quit_key("ctrl+c", now)
    }

    /// Stops the running turn. Asking twice changes nothing, and could hit the
    /// queued turn that starts next.
    fn interrupt(&mut self) -> Option<Effect> {
        if self.stopping {
            self.notify("Still stopping", Tone::Info);
            return None;
        }
        self.stopping = true;
        self.quit_armed = None;
        self.notify("Interrupt requested", Tone::Warning);
        Some(Effect::Interrupt)
    }

    /// Quits on the second press, after saying what that would end.
    pub(super) fn quit_key(&mut self, key: &str, now: Instant) -> Option<Effect> {
        if self.quit_armed.take().is_some_and(|at| now < at + TOAST) {
            return Some(Effect::Quit);
        }
        self.quit_armed = Some(now);
        let hint = if self.stopping {
            format!("Still stopping · press {key} again to quit")
        } else if self.running {
            format!("A turn is running · press {key} again to quit")
        } else if self.shell_running() {
            format!("A shell command is running · press {key} again to quit")
        } else if self.plugin_command_running() {
            format!("A command is running · press {key} again to quit")
        } else {
            format!("Press {key} again to quit")
        };
        self.notify(hint, Tone::Warning);
        None
    }

    /// A key for an open dialog without key handling of its own.
    fn dialog_key(&mut self, key: KeyEvent) -> Option<Effect> {
        let active = self.modal.as_mut()?;
        let action = active.key(key, &self.history);
        match action {
            Action::Stay => {
                // The theme picker previews whatever is highlighted.
                if let Some(Modal::Picker {
                    picker,
                    kind: PickerKind::Themes { .. },
                }) = &self.modal
                    && let Some(item) = picker.current()
                {
                    crate::theme::set(&item.value);
                }
            }
            Action::Close => {
                if matches!(self.modal, Some(Modal::PermissionRead { .. }))
                    || matches!(self.picker_kind(), Some(PickerKind::Permissions { .. }))
                {
                    self.dismiss_permission();
                    return None;
                }
                self.modal = match self.dismiss_modal() {
                    Some(Modal::Conflict { previous, .. }) => previous.map(|modal| *modal),
                    _ => None,
                };
                self.reconcile_restored_sessions();
            }
            Action::RetryConflict(session) => {
                // The composer swap from the original dispatch is
                // still in flight; committing happens at attach.
                self.pending_session_view = match self.modal.take() {
                    Some(Modal::Conflict { previous, .. }) => previous.map(|modal| *modal),
                    _ => None,
                };
                return Some(Effect::Resume(session));
            }
            Action::Recall(index) => {
                self.modal = None;
                self.show_history(self.history_base + index, true);
            }
            Action::Picked(kind, value) => return self.picked(kind, value),
            Action::Secret {
                provider,
                key,
                shared_with,
            } => {
                self.modal = None;
                if matches!(self.provider_read, ProviderRead::Ready) {
                    return Some(Effect::Control(Control::SetKey {
                        provider,
                        key: Secret::new(key),
                        shared_with,
                    }));
                }
            }
        }
        // Moving or typing in the inspector may leave a lost target; keep
        // its hint current without rebuilding the cached rows.
        self.sync_tool_inspector_hint();
        None
    }

    /// Keys that move the transcript whatever else has the keyboard; true when
    /// `key` was one of them.
    pub(super) fn scroll_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::PageUp => {
                self.viewport.page(-1, now);
            }
            KeyCode::PageDown => {
                self.viewport.page(1, now);
            }
            KeyCode::Up if shift => {
                self.viewport.scroll_by(-1, Motion::Instant, now);
            }
            KeyCode::Down if shift => {
                self.viewport.scroll_by(1, Motion::Instant, now);
            }
            KeyCode::Home if control => {
                self.viewport.top(now);
            }
            KeyCode::End if control => {
                self.viewport.end(now);
            }
            _ => return false,
        }
        true
    }

    /// An editing key on the draft; past its first or last row, history and
    /// the subagent list.
    fn edit_draft(&mut self, key: KeyEvent) {
        let revision = self.draft.revision();
        match self
            .draft
            .edit_key(&mut self.kills, key, self.composer_width)
        {
            Edited::Done | Edited::Ignored => {}
            Edited::Refused(reason) => self.notify(reason, Tone::Warning),
            Edited::Above => {
                if self.browsing.is_some()
                    || self.viewing()
                    || !(self.recall_shell() || self.recall_queue())
                {
                    self.recall(-1);
                }
                return;
            }
            Edited::Below => {
                // Forward through history first, then on into the list below.
                let enters = self.browsing.is_none()
                    && key.kind == KeyEventKind::Press
                    && key.modifiers.is_empty();
                if !(enters && self.agent_list.focus()) {
                    self.recall(1);
                }
                return;
            }
            Edited::Undo => return self.undo(),
            Edited::Redo => return self.redo(),
        }
        if self.draft.revision() != revision {
            self.popup = 0;
        }
    }

    /// A key for the composer: editing, history and its shortcuts.
    /// `clear_armed` says the previous key was the first Esc of a clear.
    fn composer_key(&mut self, key: KeyEvent, now: Instant, clear_armed: bool) -> Option<Effect> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        self.composer_selection.follow_caret();
        match key.code {
            KeyCode::Esc if self.give_up_paste() => {}
            KeyCode::Esc
                if let Some(active) = &self.signing_in
                    && !active.cancelling =>
            {
                return self.cancel_sign_in(active.id);
            }
            // Esc leaves shell mode before it stops anything.
            KeyCode::Esc if self.draft.text() == "!" => self.close_command(),
            // Esc closes the slash menu together with the command that opened it.
            KeyCode::Esc if !self.suggestions().is_empty() => self.close_command(),
            KeyCode::Esc if self.viewing() => {
                if key.kind == KeyEventKind::Press {
                    self.close_agent_view(now);
                }
            }
            KeyCode::Tab if self.shell_draft() => self.complete_shell(),
            KeyCode::Esc
                if self.running
                    && self.bridge
                    && !(self.stopping
                        && (self.shell_running() || self.plugin_command_running())) =>
            {
                // The repeats of a press that closed something stop nothing.
                return (key.kind == KeyEventKind::Press)
                    .then(|| self.interrupt())
                    .flatten();
            }
            KeyCode::Esc if self.shell_running() => {
                return (key.kind == KeyEventKind::Press)
                    .then(|| self.stop_shell())
                    .flatten();
            }
            KeyCode::Esc if self.plugin_command_running() => {
                return (key.kind == KeyEventKind::Press)
                    .then(|| self.stop_plugin_command())
                    .flatten();
            }
            KeyCode::Esc if self.cancellable_compaction().is_some() => {
                return self.cancel_compaction();
            }
            KeyCode::Esc if self.draft.is_empty() => {}
            KeyCode::Esc if clear_armed && key.kind == KeyEventKind::Press => self.clear_draft(),
            KeyCode::Esc => {
                self.clear_armed = Some(now);
                self.notify("Press esc again to clear the prompt", Tone::Info);
            }
            KeyCode::Enter if !(shift || alt || control) => return self.submit(),
            KeyCode::Char('p') if control => {
                if let Some(block) = self.draft.nearest_block() {
                    self.open_paste_editor(block);
                }
            }
            KeyCode::Char('f') if control => self.open_find(""),
            KeyCode::Char('r') if control => self.modal = Some(Modal::history()),
            KeyCode::Char('t') if control => self.open_tool_inspector(false),
            KeyCode::Char('o') if control => {
                // Detailed is the inspection view; Ctrl-O toggles it and
                // returns to the mode chosen before. Reasoning is unchanged:
                // it follows /thinking only.
                let next = if self.display == Display::Detailed {
                    self.display_restore
                } else {
                    Display::Detailed
                };
                self.set_display(next);
            }
            KeyCode::Char('?') if self.draft.is_empty() => self.modal = Some(Modal::Help),
            KeyCode::Char('g') if control && !shift && !alt => return Some(Effect::Editor),
            KeyCode::Char('v') if control => return self.paste_key(None),
            KeyCode::Char('s') if control => self.stash_draft(),
            KeyCode::Backspace if self.draft.is_empty() && self.submitted_images != 0 => {
                self.notify("Wait for Harness to accept the attachments", Tone::Warning);
            }
            KeyCode::Backspace if self.draft.is_empty() && !self.staged.is_empty() => {
                if let Some(image) = self.unstage_last() {
                    self.notify(format!("Removed {}", image.name), Tone::Info);
                }
            }
            _ => self.edit_draft(key),
        }
        None
    }
}
