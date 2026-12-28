//! Mouse input: wheels, clicks and transcript, composer, chrome and dialog
//! selections.

use super::{App, Effect, Tone};
use crate::{
    commands::Command,
    composer_selection::ComposerSelection,
    modal::{Modal, PickerKind},
    mouse::{Chip, Mode, Target},
    select::{self, Direction},
    transcript::Toggle,
    viewport::Motion,
    wrap::RowCopy,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use std::time::Instant;

pub(super) struct WordClick {
    pub(super) at: Instant,
    pub(super) position: (u16, u16),
    pub(super) range: (select::Point, select::Point),
    /// Live or committed, first row of the source, and the source's identity.
    pub(super) source: (bool, usize, u64),
    pub(super) fingerprint: u64,
}

impl WordClick {
    pub(super) fn follows(&self, previous: &Self) -> bool {
        select::nearby_click((self.position, self.at), (previous.position, previous.at))
            && self.source == previous.source
            && self.range == previous.range
            && self.fingerprint == previous.fingerprint
    }
}

impl App {
    /// Handles one mouse report. `None` when nothing on screen can change.
    pub fn mouse_event(&mut self, mouse: MouseEvent, at: Instant) -> Option<Option<Effect>> {
        let result = self.on_page(|app| app.page_mouse_event(mouse, at));
        if !matches!(mouse.kind, MouseEventKind::Moved) {
            self.refresh_sessions_prefetch(at);
        }
        result
    }

    fn page_mouse_event(&mut self, mouse: MouseEvent, at: Instant) -> Option<Option<Effect>> {
        let (x, y) = (mouse.column, mouse.row);
        let wheel = match mouse.kind {
            MouseEventKind::ScrollUp => Some(false),
            MouseEventKind::ScrollDown => Some(true),
            _ => None,
        };
        // Reports sent before the terminal applied a mode change.
        match self.mouse.mode {
            Mode::Off => return None,
            Mode::Scroll if wheel.is_none() => return None,
            _ => {}
        }
        if mouse.modifiers.contains(KeyModifiers::SHIFT) {
            // Shift-drag is the terminal's native selection path.
            self.cancel_selection();
            return Some(None);
        }
        if let Some(down) = wheel {
            return self.wheel(x, y, down, Instant::now()).then_some(None);
        }
        let plain = mouse.modifiers.is_empty();
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) if plain => {
                self.mouse_down_at(x, y, at);
            }
            MouseEventKind::Drag(MouseButton::Left) if plain => {
                self.mouse_drag(x, y, Instant::now());
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if !plain {
                    self.abandon_gesture();
                }
                return Some(self.mouse_up_at(x, y, Instant::now()));
            }
            MouseEventKind::Down(_) => {
                self.abandon_gesture();
            }
            // Plain motion only ever moves the hover.
            MouseEventKind::Moved => return self.mouse.moved(x, y).then_some(None),
            _ => return None,
        }
        Some(None)
    }

    /// One wheel report scrolls what is under the pointer: the open dialog,
    /// the completion menu, a draft too long for its box, or the transcript.
    pub fn wheel(&mut self, x: u16, y: u16, down: bool, now: Instant) -> bool {
        if !self.interactions.is_empty() {
            return self.transcript_wheel(down, now);
        }
        self.mouse.text.cancel();
        let arrow = KeyEvent::new(
            if down { KeyCode::Down } else { KeyCode::Up },
            KeyModifiers::NONE,
        );
        match &mut self.modal {
            Some(Modal::Work(_)) => {
                self.work_wheel(x, y, down);
            }
            Some(Modal::Inspection(_)) => {
                self.inspection_wheel(down);
            }
            Some(Modal::PasteEditor) => {
                let rows = usize::from(self.viewport.wheel_rows.max(1));
                if let Some(editor) = &mut self.paste_editor {
                    editor.wheel(down, rows);
                }
            }
            Some(Modal::Help | Modal::Secret { .. } | Modal::Conflict { .. }) => return false,
            Some(modal) => match modal.list() {
                Some(list) => list.wheel(down),
                // These scroll, or move a short list's selection, by key.
                None => return self.handle_key_with_voice(arrow, now).is_none(),
            },
            None if self.agent_list.contains(x, y) && self.agent_list.wheel(down) => {}
            None if self.mouse.over_surface(x, y) => {
                let last = self.suggestions().len().saturating_sub(1);
                self.popup = if down {
                    (self.popup + 1).min(last)
                } else {
                    self.popup.saturating_sub(1)
                };
            }
            None => {
                self.reconcile_composer_selection();
                let rows = usize::from(self.viewport.wheel_rows.max(1));
                if self.composer_selection.contains(x, y)
                    && self.composer_selection.wheel(down, rows)
                {
                    return true;
                }
                return self.transcript_wheel(down, now);
            }
        }
        true
    }

    /// Does what the clicked target stands for, through its key's own path.
    pub(super) fn click(&mut self, target: Target, now: Instant) -> Option<Effect> {
        match target {
            Target::Link(url) => Some(Effect::OpenLink(url)),
            Target::Open(chip) => self.open_chip(chip, now),
            Target::Agent(key) => {
                self.open_agent(&key, now);
                None
            }
            Target::Key(key) if !self.interactions.is_empty() => self.interaction_key(key),
            Target::Key(key) => {
                let effect = self.handle_key_with_voice(key, now);
                // No release follows, so the viewport must not wait for one.
                self.viewport.escape_released();
                effect
            }
            Target::Row { index, .. } => {
                if let Some(interaction) = self.interactions.front_mut() {
                    let step = interaction.click(index);
                    return self.interaction_step(step);
                }
                let confirm = match &mut self.modal {
                    Some(Modal::Work(ui)) => {
                        let again = ui.select_row(index, &self.work, now);
                        let calls = ui.take_calls();
                        self.queue_work_calls(calls);
                        again
                    }
                    Some(modal) => modal.select_row(index),
                    None => {
                        self.popup = index;
                        true
                    }
                };
                let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
                confirm
                    .then(|| self.handle_key_with_voice(enter, now))
                    .flatten()
            }
        }
    }

    /// Opens a title or footer item's screen. The draft stays as it is:
    /// running the slash command would clear it.
    fn open_chip(&mut self, chip: Chip, now: Instant) -> Option<Effect> {
        let command = match chip {
            Chip::Context => Some(Command::Context),
            Chip::Cache => Some(Command::Cache),
            Chip::Permissions => Some(Command::Permission),
            Chip::Model => Some(Command::Model),
            Chip::Reasoning => Some(Command::Reasoning),
            _ => None,
        };
        if let Some(command) = command.filter(|_| self.viewing()) {
            self.refuse_beside_agent(&format!("{} applies to", command.name()));
            return None;
        }
        let command = match chip {
            Chip::Latest => {
                self.viewport.end(now);
                return None;
            }
            Chip::Context => return self.open_context_dashboard(),
            Chip::Cache => return self.open_cache_dashboard(),
            Chip::Work => return self.open_work(now),
            Chip::Permissions => {
                let effect = self.open_permissions(None);
                if matches!(self.picker_kind(), Some(PickerKind::Permissions { .. })) {
                    // No typed command opened it, so choosing consumes none.
                    self.permission_origin = None;
                }
                return effect;
            }
            Chip::Model => Command::Model,
            Chip::Reasoning => Command::Reasoning,
            Chip::Usage => Command::Usage,
            Chip::Shortcuts => Command::Help,
        };
        let draft = std::mem::take(&mut self.draft);
        let browsing = self.browsing.take();
        let effect = self.run_with(command, String::new());
        self.draft = draft;
        self.browsing = browsing;
        effect
    }

    /// Copy rows of the whole transcript, committed and live.
    pub fn copy_rows(&self, committed: usize, start: usize, count: usize) -> Vec<RowCopy> {
        let end = start + count;
        let mut rows = self
            .transcript
            .copy_rows(start, end.min(committed).saturating_sub(start));
        let live = &self.live_rows.copy;
        let from = start.saturating_sub(committed).min(live.len());
        let to = end.saturating_sub(committed).clamp(from, live.len());
        rows.extend_from_slice(&live[from..to]);
        rows
    }

    /// Wheel scrolling while the Work dashboard owns the screen.
    pub fn work_wheel(&mut self, x: u16, y: u16, down: bool) -> bool {
        if let Some(Modal::Work(ui)) = &mut self.modal {
            let scrolled = ui.wheel((x, y), down, &self.work, Instant::now());
            let calls = ui.take_calls();
            self.queue_work_calls(calls);
            scrolled
        } else {
            false
        }
    }

    /// Wheel scrolling inside the docked inspection panel.
    pub fn inspection_wheel(&mut self, down: bool) -> bool {
        if let Some(Modal::Inspection(panel)) = &mut self.modal {
            panel.wheel(down);
            true
        } else {
            false
        }
    }

    /// Wheel scrolling over the transcript. A pending question keeps its
    /// panel visible but does not capture the wheel; approvals and other
    /// interactions still do, exactly as before.
    pub fn transcript_wheel(&mut self, down: bool, now: Instant) -> bool {
        if self.modal.is_none()
            && let Some(interaction) = self.interactions.front()
            && interaction.is_approval()
        {
            return interaction.scroll_call(down, false);
        }
        if self.modal.is_some()
            || self
                .interactions
                .front()
                .is_some_and(|interaction| !interaction.is_questions())
        {
            return false;
        }
        self.cancel_selection();
        self.viewport.wheel(down, now);
        true
    }

    /// Another button or a modifier took over: what was pressed is no click.
    fn abandon_gesture(&mut self) {
        self.reset_word_clicks();
        if let Some(editor) = &mut self.paste_editor {
            editor.cancel_selection();
        }
        self.composer_selection.cancel();
        self.chrome_selection.cancel();
        self.mouse.rest();
    }

    pub fn reset_word_clicks(&mut self) {
        self.reset_transcript_clicks();
        if let Some(editor) = &mut self.paste_editor {
            editor.reset_clicks();
        }
        self.composer_selection.reset_clicks();
        self.chrome_selection.reset_clicks();
    }

    fn reset_transcript_clicks(&mut self) {
        self.click_press = None;
        self.last_word_click = None;
    }

    pub fn cancel_selection(&mut self) {
        self.mouse.text.cancel();
        if let Some(editor) = &mut self.paste_editor {
            editor.cancel_selection();
        }
        self.cancel_page_selection();
    }

    /// Drops selections on the page, keeping one in the dialog over it.
    pub fn cancel_page_selection(&mut self) {
        self.composer_selection.invalidate();
        self.chrome_selection.cancel();
        self.cancel_transcript_selection();
    }

    pub(super) fn cancel_transcript_selection(&mut self) {
        self.reset_transcript_clicks();
        self.selection.cancel();
        self.steers.end_selection();
        self.viewport.thaw();
    }

    pub(super) fn reconcile_composer_selection(&mut self) {
        if self.modal.is_some() || !self.interactions.is_empty() {
            self.composer_selection.invalidate();
        } else {
            self.composer_selection.reconcile(&self.draft);
        }
    }

    /// A drag under way in the Ctrl-P panel.
    fn panel_drag(&mut self) -> Option<&mut ComposerSelection> {
        self.focused_paste_editor()?
            .selection()
            .filter(|selection| selection.dragging())
    }

    pub fn selection_deadline(&self) -> Option<Instant> {
        self.paste_editor
            .as_ref()
            .and_then(|editor| editor.deadline())
            .or(self.shown_selections().0.deadline())
            .or(self.shown_selections().1.deadline())
    }

    /// Advance an auto-scroll at the pointer's edge. Returns true when the
    /// viewport moved and the next frame must be drawn.
    pub fn selection_tick(&mut self, now: Instant) -> bool {
        self.on_page(|app| app.page_selection_tick(now))
    }

    fn page_selection_tick(&mut self, now: Instant) -> bool {
        if let Some(selection) = self.panel_drag() {
            return selection.tick(now);
        }
        self.reconcile_composer_selection();
        if self.composer_selection.dragging() {
            return self.composer_selection.tick(now);
        }
        let Some(direction) = self.selection.auto_due(now) else {
            return false;
        };
        self.scroll_selection(direction, now)
    }

    fn scroll_selection(&mut self, direction: Direction, now: Instant) -> bool {
        let Some(view) = self.selection.view() else {
            self.selection.stop_auto();
            return false;
        };
        let moved = match direction {
            Direction::Up if view.top > 0 => {
                self.viewport.scroll_by(-1, Motion::Instant, now);
                true
            }
            Direction::Down if view.top + view.page < view.total => {
                self.viewport.scroll_by(1, Motion::Instant, now);
                true
            }
            _ => false,
        };
        if moved {
            self.selection.keep_edge(direction);
            self.selection.continue_auto(now);
        } else {
            self.selection.stop_auto();
        }
        moved
    }

    #[cfg(test)]
    pub fn mouse_down(&mut self, x: u16, y: u16) -> bool {
        self.mouse_down_at(x, y, Instant::now())
    }

    /// The presented region under this press owns the whole gesture.
    pub fn mouse_down_at(&mut self, x: u16, y: u16, now: Instant) -> bool {
        if self.modal.is_none() && !self.agent_list.contains(x, y) {
            self.agent_list.unfocus();
        }
        if !self.mouse.down(x, y, now) {
            self.cancel_selection();
            return false;
        }
        if let Some(editor) = self.focused_paste_editor()
            && let Some(selection) = editor.selection()
        {
            return selection.down(x, y, now);
        }
        if self.mouse.over_surface(x, y) {
            self.cancel_selection();
            return self.mouse.select_text(x, y);
        }
        if self.modal.is_some()
            || (!self.plan_review_active()
                && (!self.interactions.is_empty() || !self.suggestions().is_empty()))
        {
            self.cancel_selection();
            return false;
        }
        self.reconcile_composer_selection();
        if self.chrome_selection.down(x, y, now) {
            self.composer_selection.cancel();
            if self.selection.active() {
                self.cancel_transcript_selection();
            } else {
                self.reset_transcript_clicks();
            }
            return true;
        }
        if self.composer_selection.down(x, y, now) {
            if self.selection.active() {
                self.cancel_transcript_selection();
            } else {
                self.reset_transcript_clicks();
            }
            return true;
        }
        let Some(point) = self.selection.point_at(x, y) else {
            self.cancel_transcript_selection();
            return false;
        };
        if self.selection.dragging() {
            self.reset_word_clicks();
        }
        self.click_press = Some(((x, y), now));
        self.click_find_pinned = self.viewport.find_owned();
        let following_tail = !self.viewport.away_from_tail();
        self.steers.begin_selection(following_tail);
        self.selection.begin(point);
        self.viewport.freeze();
        true
    }

    /// Left button drag. The transcript rectangle clamps the point; the top
    /// and bottom rows arm auto-scroll even while the pointer is stationary.
    pub fn mouse_drag(&mut self, x: u16, y: u16, now: Instant) -> bool {
        if self.mouse.dragged(x, y) {
            return true;
        }
        if let Some(selection) = self.panel_drag() {
            selection.extend(x, y, now);
            return true;
        }
        if self.mouse.text.dragging() {
            self.mouse.text.extend(x, y);
            return true;
        }
        if self.chrome_selection.dragging() {
            self.chrome_selection.extend(x);
            return true;
        }
        self.reconcile_composer_selection();
        if self.composer_selection.dragging() {
            self.composer_selection.extend(x, y, now);
            return true;
        }
        if !self.selection.dragging() {
            return false;
        }
        self.reset_word_clicks();
        let Some((point, edge)) = self.selection.point_clamped(x, y) else {
            self.cancel_selection();
            return false;
        };
        self.selection
            .extend(point, edge.map(|direction| (direction, y)), now);
        if let Some(direction) = edge {
            self.scroll_selection(direction, now);
        }
        true
    }

    /// Left button up without a reported release point; used by unit tests.
    #[cfg(test)]
    pub fn mouse_up(&mut self) -> Option<Effect> {
        if !self.selection.dragging() {
            return None;
        }
        self.selection.stop_auto();
        self.finish_copy()
    }

    /// Up uses the release coordinates as the final endpoint; terminals do not
    /// always emit a final Drag after the last motion.
    pub fn mouse_up_at(&mut self, x: u16, y: u16, now: Instant) -> Option<Effect> {
        if let Some(target) = self.mouse.up(x, y, now) {
            self.cancel_selection();
            return self.click(target, now);
        }
        if self.panel_drag().is_some() {
            let text = self.focused_paste_editor()?.mouse_up(x, y, now)?;
            return Some(self.copy_text(text));
        }
        if self.mouse.text.dragging() {
            let text = self.mouse.text.up(x, y)?;
            return Some(self.copy_text(text));
        }
        if self.chrome_selection.dragging() {
            let text = self.chrome_selection.up(x, y)?;
            return Some(self.copy_text(text));
        }
        self.reconcile_composer_selection();
        if self.composer_selection.dragging() {
            let Some(range) = self.composer_selection.up(x, y, now) else {
                self.place_caret(x, y);
                return None;
            };
            let Some(text) = self.draft.text().get(range.source) else {
                self.composer_selection.invalidate();
                return None;
            };
            return Some(self.copy_text(text.to_owned()));
        }
        if !self.selection.dragging() {
            return None;
        }
        if let Some((position, pressed_at)) = self.click_press.take()
            && position == (x, y)
        {
            if self.click_toggle(x, y, pressed_at) {
                return None;
            }
            // Compare the presses, but wait for release to distinguish a
            // click from an ordinary drag starting on the same word.
            let click = self.word_click_at(x, y, pressed_at);
            if let Some(click) = &click
                && self
                    .last_word_click
                    .as_ref()
                    .is_some_and(|previous| click.follows(previous))
            {
                self.last_word_click = None;
                self.selection.begin(click.range.0);
                self.selection.extend(click.range.1, None, now);
                return self.finish_copy();
            }
            self.cancel_transcript_selection();
            self.last_word_click = click;
            return None;
        }
        self.reset_word_clicks();
        if let Some((point, _)) = self.selection.point_clamped(x, y) {
            self.selection.extend(point, None, now);
        }
        self.finish_copy()
    }

    /// A plain click in the draft moves the caret there, unless the find bar
    /// has the keyboard.
    fn place_caret(&mut self, x: u16, y: u16) {
        if self.find.is_none()
            && let Some(at) = self.composer_selection.place(x, y)
        {
            self.draft.place(at);
            self.popup = 0;
            self.track_completion();
        }
    }

    /// A stationary click on a disclosure target (a run heading, a `+N
    /// lines` row, a call's icon or a thought's `✻`) toggles it in place.
    /// Targets carry no copy text, so this never competes with word copy,
    /// and a drag that starts on one is still an ordinary selection.
    fn click_toggle(&mut self, x: u16, y: u16, at: Instant) -> bool {
        enum Target {
            /// The streaming thought's `✻`.
            Live,
            Cell(u64, Toggle),
        }
        if self.transcript.has_evicted_rows() {
            return false;
        }
        let Some(view) = self.selection.view() else {
            return false;
        };
        let Some(point) = self.selection.point_at(x, y) else {
            return false;
        };
        let target = if point.row >= view.committed {
            let row = point.row - view.committed;
            self.live_rows
                .targets
                .iter()
                .any(|hit| {
                    hit.row == row
                        && hit.toggle != Toggle::Stream
                        && (hit.cols.0..hit.cols.1).contains(&point.col)
                })
                .then_some(Target::Live)
        } else {
            self.transcript
                .hit(point.row, point.col)
                .map(|(id, toggle)| Target::Cell(id, toggle))
        };
        let Some(target) = target else {
            return false;
        };
        let resume_find = self.click_find_pinned && self.find.is_some();
        // A consumed click always releases the hold, even when the target
        // has gone stale and nothing toggles.
        let repeat = self
            .last_toggle
            .is_some_and(|previous| select::nearby_click(((x, y), at), previous));
        self.last_toggle = Some(((x, y), at));
        self.cancel_transcript_selection();
        if resume_find {
            self.viewport.resume_find_pin();
        }
        if repeat {
            return true;
        }
        // Keep the clicked row where it is: rows below it move, the page
        // does not. Expanding at the tail pauses following.
        let pin = |app: &mut Self| {
            if view.top < view.committed {
                app.anchor = app.transcript.anchor(view.top);
            } else {
                app.live_anchor = Some(view.top - view.committed);
            }
        };
        match target {
            // Only the stream the target was drawn for: a commit or a newer
            // stream since the press makes it stale.
            Target::Live | Target::Cell(_, Toggle::Stream)
                if self.live.is_some() && self.live_rows_epoch == self.live_epoch =>
            {
                pin(self);
                self.live_thought_expanded = !self.live_thought_expanded;
            }
            Target::Live | Target::Cell(_, Toggle::Stream) => {}
            Target::Cell(id, toggle) => {
                pin(self);
                self.transcript.toggle(id, toggle);
            }
        }
        true
    }

    fn word_click_at(&self, x: u16, y: u16, at: Instant) -> Option<WordClick> {
        if self.transcript.has_evicted_rows() {
            return None;
        }
        let view = self.selection.view()?;
        let point = self.selection.point_at(x, y)?;
        let live = point.row >= view.committed;
        let (first, rows, id) = if live {
            (
                view.committed,
                self.live_rows.copy.as_slice(),
                self.live_source,
            )
        } else {
            self.transcript.copy_cell_at(point.row)?
        };
        let (mut start, mut end) = select::word_at(
            rows,
            select::Point {
                row: point.row - first,
                col: point.col,
            },
        )?;
        let fingerprint = select::word_fingerprint(rows, start, end);
        start.row += first;
        end.row += first;
        Some(WordClick {
            at,
            position: (x, y),
            range: (start, end),
            source: (live, first, id),
            fingerprint,
        })
    }

    fn finish_copy(&mut self) -> Option<Effect> {
        let Some((start, end)) = self.selection.finish() else {
            self.cancel_selection();
            return None;
        };
        let Some(text) = self.selected_text(start, end) else {
            self.cancel_selection();
            return None;
        };
        // Keep presenting the copied rows for the highlight. Navigation or
        // another interaction releases them and shows the current transcript.
        Some(self.copy_text(text))
    }

    pub(super) fn copy_text(&mut self, text: String) -> Effect {
        let count = text.chars().count();
        self.notify(format!("Copy sent · {count} characters"), Tone::Info);
        Effect::Copy(text)
    }

    pub(super) fn selected_text(&self, start: select::Point, end: select::Point) -> Option<String> {
        let view = self.selection.view()?;
        if end.row >= view.total || self.transcript.has_evicted_rows() {
            return None;
        }
        let count = end.row + 1 - start.row;
        let rows = self.copy_rows(view.committed, start.row, count);
        if rows.len() != count {
            return None;
        }
        let local_start = select::Point {
            row: 0,
            col: start.col,
        };
        let local_end = select::Point {
            row: end.row - start.row,
            col: end.col,
        };
        select::extract(&rows, local_start, local_end)
    }
}
