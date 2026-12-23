//! Drawing for the custom provider editor: the dialog, its confirmation
//! questions and the model form.

use super::{
    Ask, KeyChoice, ModelForm, ModelRow, Phase, ProviderEditor, Row, model_details, model_rows,
};
use crate::{
    app::Tone,
    composer::Composer,
    custom_wire::{Confirmation, CustomCaps, CustomModel, Reasoning},
    theme,
    transcript::truncate,
};
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::UnicodeWidthStr;

const LABEL: usize = 14;

impl ProviderEditor {
    pub fn render(&mut self, frame: &mut Frame) {
        if let Some(discover) = &mut self.discover {
            return discover.picker.render(frame);
        }
        if let Some(reasoning) = self.form.as_ref().and_then(|form| form.reasoning.as_ref()) {
            return reasoning.picker.render(frame);
        }
        let t = theme::get();
        crate::dialog::backdrop(frame);
        let area = frame.area();
        let width = crate::dialog::fit_width(area, 72, 96);
        let rendered = self.lines(usize::from(width.saturating_sub(4)));
        let height = (rendered.lines.len() as u16 + 3).min(area.height);
        let popup = crate::dialog::place(area, width, height);
        let title = match &self.form {
            Some(form) => match form.index {
                Some(_) => format!(" Edit model · {} ", form.fields[0].text()),
                None => " Add model ".to_owned(),
            },
            None if self.create => " Add custom provider ".to_owned(),
            None => format!(" Edit provider · {} ", self.id.text()),
        };
        let hint = if self.ask.is_some() {
            "←→ choose · enter confirm · esc no".to_owned()
        } else if let Some(form) = &self.form {
            form.hint(&self.caps)
        } else if matches!(self.focused(), Row::Model(_)) {
            "tab next · ctrl+s · esc close · enter edit · backspace remove".to_owned()
        } else {
            "tab next · enter select · ctrl+s save · f5 reload · esc close".to_owned()
        };
        let inner = crate::dialog::frame(frame, popup, &title, None, &hint);
        let Rendered {
            lines: rows,
            focus: focus_line,
            cursor,
            hits,
        } = rendered;
        let budget = usize::from(inner.height);
        // Keep the focused line visible in short terminals.
        let start = focus_line.saturating_sub(budget.saturating_sub(1));
        let shown: Vec<Line> = rows.into_iter().skip(start).take(budget).collect();
        for (line, columns, row) in hits {
            if (start..start + budget).contains(&line) {
                let area = Rect::new(
                    inner.x + columns.start as u16,
                    inner.y + (line - start) as u16,
                    columns.len() as u16,
                    1,
                );
                crate::mouse::row(area.intersection(inner), row, row);
            }
        }
        frame.render_widget(Paragraph::new(shown).style(t.text()), inner);
        if let Some((line, column)) = cursor
            && line >= start
            && line < start + budget
        {
            let x = inner.x + (column as u16).min(inner.width.saturating_sub(1));
            frame.set_cursor_position((x, inner.y + (line - start) as u16));
        }
    }

    /// Lines, the focused line and a caret `(line, column)` for text fields.
    fn lines(&self, room: usize) -> Rendered {
        let t = theme::get();
        if let Some((ask, yes)) = &self.ask {
            let mut out: Vec<Line<'static>> = self
                .ask_text(ask)
                .iter()
                .flat_map(|text| wrap(text, room))
                .map(Line::raw)
                .collect();
            out.push(Line::default());
            let (no, yes_label) = match ask {
                Ask::Discard => ("Keep editing", "Discard changes"),
                Ask::Remove => ("Keep", "Remove provider"),
                Ask::DeleteKey { .. } => ("Keep key", "Delete key"),
                Ask::Harness { discover: true, .. } => ("Don't send", "Send to this endpoint"),
                Ask::Harness { .. } => ("Don't save", "Save and send"),
            };
            let style = |on: bool| if on { t.selected() } else { t.subdued() };
            out.push(Line::from(vec![
                Span::styled(format!(" {no} "), style(!*yes)),
                Span::raw("  "),
                Span::styled(format!(" {yes_label} "), style(*yes)),
            ]));
            let focus = out.len() - 1;
            return Rendered {
                lines: out,
                focus,
                cursor: None,
                hits: button_columns(0, &[no, yes_label])
                    .enumerate()
                    .map(|(index, columns)| (focus, columns, index))
                    .collect(),
            };
        }
        if let Some(form) = &self.form {
            return form.lines(room);
        }
        let notice = |text: String| Rendered {
            lines: wrap(&text, room).into_iter().map(Line::raw).collect(),
            focus: 0,
            cursor: None,
            hits: Vec::new(),
        };
        match &self.phase {
            Phase::Loading => return notice("Loading from Harness…".into()),
            Phase::Failed(reason) => return notice(format!("Could not load: {reason} · F5 retry")),
            Phase::Ready if !self.caps.capable => {
                return notice(
                    self.caps
                        .reason
                        .clone()
                        .unwrap_or_else(|| "Harness cannot edit custom providers here".into()),
                );
            }
            Phase::Ready => {}
        }
        let mut view = View::new(self.focused(), room);
        if self.create {
            view.text(
                "Provider ID",
                Row::Id,
                &self.id,
                false,
                "lowercase-words, fixed once saved",
            );
        } else {
            view.value(
                "Provider ID",
                Some(Row::Id),
                vec![
                    Span::raw(truncate(
                        self.id.text(),
                        view.value_room().saturating_sub(8),
                    )),
                    Span::styled(" · fixed", t.muted()),
                ],
            );
        }
        view.text("Display name", Row::Name, &self.name, false, "optional");
        view.text(
            "Base URL",
            Row::Url,
            &self.url,
            false,
            "https://gateway.example/v1",
        );
        view.value(
            "Protocol",
            Some(Row::Protocol),
            vec![Span::raw(format!(
                "‹ {} ›",
                self.api().unwrap_or("none advertised")
            ))],
        );
        let base_key = self.base.as_ref().and_then(|base| base.key_ref.clone());
        if self.key_choice == KeyChoice::Typed {
            view.text("API key", Row::Key, &self.key, true, "Backspace to cancel");
        } else {
            let text = match (self.key_choice, &base_key) {
                (KeyChoice::Keep, Some(reference)) => {
                    let state = self
                        .base
                        .as_ref()
                        .and_then(|b| b.key.clone())
                        .unwrap_or_default();
                    let mut text = if state.configured {
                        format!("•••• {reference}")
                    } else if state.unknown {
                        format!("{reference} (state unknown)")
                    } else {
                        format!("{reference} not set")
                    };
                    if let Some(source) = state.source {
                        text.push_str(&format!(" ({source})"));
                    }
                    text
                }
                (KeyChoice::None, Some(reference)) => format!("none · stop naming {reference}"),
                _ => "none".into(),
            };
            view.value(
                "API key",
                Some(Row::Key),
                vec![Span::raw(format!("‹ {text} ›"))],
            );
        }
        if let Some(base) = &self.base {
            if !base.shared_with.is_empty() {
                view.note(&format!("key shared with {}", base.shared_with.join(", ")));
            }
            if !base.headers.is_empty() {
                view.value(
                    "Headers",
                    None,
                    vec![Span::styled(
                        format!("{} (kept)", base.headers.join(", ")),
                        t.muted(),
                    )],
                );
            }
        }
        if self.key_choice != KeyChoice::Typed
            && (base_key.is_none() || self.key_choice == KeyChoice::None)
        {
            view.note("Pinned Harness refuses keyless requests; a local server accepts any placeholder key.");
        }
        view.value(
            "Models",
            None,
            vec![Span::styled(
                format!("{} configured", self.models.len()),
                t.subdued(),
            )],
        );
        for (index, draft) in self.models.iter().enumerate() {
            view.action(Row::Model(index), &model_summary(&draft.model));
        }
        view.action(Row::AddModel, "+ Add model");
        view.action(Row::Fetch, "Fetch available models");
        let rows = self.rows();
        if rows.contains(&Row::DeleteKey) {
            view.action(Row::DeleteKey, "Delete saved key…");
        }
        if rows.contains(&Row::Remove) {
            view.action(Row::Remove, "Remove provider…");
        } else if self.base.as_ref().is_some_and(|base| base.inherited) {
            view.note("Declared by an inherited layer; remove it there.");
        }
        let blocked = self.write_blocked();
        view.buttons(blocked.is_some());
        // Rows are reported by identity; focus counts positions.
        let position = |row: &Row| rows.iter().position(|shown| shown == row);
        let hits = view
            .hits
            .drain(..)
            .filter_map(|(line, columns, row)| Some((line, columns, position(&row)?)))
            .collect();
        let status = self
            .status
            .clone()
            .or_else(|| blocked.map(|reason| (reason, Tone::Warning)));
        if let Some((text, tone)) = status {
            let style = match tone {
                Tone::Info => t.muted(),
                Tone::Warning | Tone::Error => t.accent(),
            };
            for chunk in wrap(&text, room).into_iter().take(3) {
                view.out.push(Line::styled(chunk, style));
            }
        }
        view.finish(hits)
    }

    pub(super) fn ask_text(&self, ask: &Ask) -> Vec<String> {
        match ask {
            Ask::Discard => vec!["Discard the changes in this editor? Nothing was saved.".into()],
            Ask::Remove => vec![
                format!("Remove {} from this profile?", self.id.text()),
                "Its credential is kept. If this route is selected, prompts stay blocked until you pick another model.".into(),
            ],
            Ask::DeleteKey { reference } => {
                let mut text = vec![format!("Delete the stored credential {reference}?")];
                let shared = self.base.as_ref().map(|b| b.shared_with.clone()).unwrap_or_default();
                if shared.is_empty() {
                    text.push("Other routes or Harness features that name it will lose it too.".into());
                } else {
                    text.push(format!("{} also use it, and may other features.", shared.join(", ")));
                }
                text
            }
            Ask::Harness { confirm, .. } => harness_text(confirm),
        }
    }
}

/// Rendered editor lines, the line to keep visible and an optional caret.
struct Rendered {
    lines: Vec<Line<'static>>,
    focus: usize,
    cursor: Option<(usize, usize)>,
    /// Clickable rows, by focus position.
    hits: Vec<Hit<usize>>,
}

/// A clickable line, its columns and the row it focuses.
type Hit<R> = (usize, std::ops::Range<usize>, R);

/// The columns of a button row's buttons, the first starting at `start`.
fn button_columns(start: usize, labels: &[&str]) -> impl Iterator<Item = std::ops::Range<usize>> {
    let mut next = start;
    labels.iter().map(move |label| {
        let from = next;
        let to = from + label.width() + 2;
        next = to + 2;
        from..to
    })
}

/// A horizontal action row; the focused button uses the selection style.
fn button_line(focused: Option<usize>, buttons: &[(&str, bool)]) -> Line<'static> {
    let t = theme::get();
    let mut spans = vec![Span::raw("  ")];
    for (index, (label, enabled)) in buttons.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw("  "));
        }
        let style = if focused == Some(index) {
            t.selected()
        } else if *enabled {
            t.text()
        } else {
            t.muted()
        };
        spans.push(Span::styled(format!(" {label} "), style));
    }
    Line::from(spans)
}

/// Lays out labelled rows and tracks where the focused row landed.
struct View {
    out: Vec<Line<'static>>,
    focused: Row,
    room: usize,
    focus: usize,
    cursor: Option<(usize, usize)>,
    hits: Vec<Hit<Row>>,
}

impl View {
    fn new(focused: Row, room: usize) -> Self {
        Self {
            out: Vec::new(),
            focused,
            room,
            focus: 0,
            cursor: None,
            hits: Vec::new(),
        }
    }

    fn value_room(&self) -> usize {
        self.room.saturating_sub(LABEL + 2).max(1)
    }

    fn value(&mut self, label: &str, row: Option<Row>, value: Vec<Span<'static>>) {
        let t = theme::get();
        let on = row.is_some_and(|row| row == self.focused);
        if on {
            self.focus = self.out.len();
        }
        if let Some(row) = row {
            self.hits.push((self.out.len(), 0..self.room, row));
        }
        let mut spans = vec![
            Span::styled(
                if on { "▌ " } else { "  " },
                if on { t.selection_marker() } else { t.text() },
            ),
            Span::styled(
                format!("{label:<LABEL$}"),
                if on { t.accent() } else { t.subdued() },
            ),
        ];
        spans.extend(value);
        self.out.push(Line::from(spans));
    }

    fn text(&mut self, label: &str, row: Row, composer: &Composer, mask: bool, placeholder: &str) {
        let t = theme::get();
        let room = self.value_room();
        let (window, caret) = composer.search_window(room);
        if row == self.focused {
            self.cursor = Some((self.out.len(), 2 + LABEL + caret));
        }
        let value = if composer.is_empty() {
            Span::styled(truncate(placeholder, room), t.muted())
        } else if mask {
            // Keys are printable ASCII (Harness refuses anything else), one cell each.
            Span::raw("•".repeat(window.chars().count()))
        } else {
            Span::raw(window.to_owned())
        };
        self.value(label, Some(row), vec![value]);
    }

    /// A label-less actionable row. The marker sits immediately before the
    /// action text and the text itself carries the focus accent, so focus is
    /// visible from both proximity and style. Rows never shift horizontally.
    fn action(&mut self, row: Row, text: &str) {
        let t = theme::get();
        let on = row == self.focused;
        if on {
            self.focus = self.out.len();
        }
        self.hits.push((self.out.len(), 0..self.room, row));
        self.out.push(Line::from(vec![
            Span::styled(
                if on { "▌ " } else { "  " },
                if on { t.selection_marker() } else { t.text() },
            ),
            Span::styled(
                truncate(text, self.room.saturating_sub(2).max(1)),
                if on { t.accent() } else { t.text() },
            ),
        ]));
    }

    fn note(&mut self, text: &str) {
        let t = theme::get();
        let indent = " ".repeat(LABEL + 2);
        for chunk in wrap(text, self.value_room()) {
            self.out
                .push(Line::styled(format!("{indent}{chunk}"), t.muted()));
        }
    }

    fn buttons(&mut self, blocked: bool) {
        self.out.push(Line::default());
        if matches!(self.focused, Row::Cancel | Row::Save) {
            self.focus = self.out.len();
        }
        let focused = match self.focused {
            Row::Cancel => Some(0),
            Row::Save => Some(1),
            _ => None,
        };
        for (columns, row) in
            button_columns(2, &["Cancel", "Save provider"]).zip([Row::Cancel, Row::Save])
        {
            self.hits.push((self.out.len(), columns, row));
        }
        self.out.push(button_line(
            focused,
            &[("Cancel", true), ("Save provider", !blocked)],
        ));
    }

    fn finish(self, hits: Vec<Hit<usize>>) -> Rendered {
        Rendered {
            lines: self.out,
            focus: self.focus,
            cursor: self.cursor,
            hits,
        }
    }
}

impl ModelForm {
    /// One contextual hint for the focused field, shown in the dialog border.
    /// Navigation comes first so a narrow border drops the field detail, not
    /// the keys needed to leave the form.
    fn hint(&self, caps: &CustomCaps) -> String {
        let focus = match model_rows(self.index)[self.focus] {
            ModelRow::Id => "required · exact endpoint ID".to_owned(),
            ModelRow::Name => "optional display name".into(),
            ModelRow::Context | ModelRow::MaxTokens => "tokens · empty inherits".into(),
            ModelRow::Input if caps.modalities.is_empty() => {
                "comma-separated · empty inherits".into()
            }
            ModelRow::Input => format!("{} · empty inherits", caps.modalities.join(",")),
            ModelRow::Reasoning => "enter choose · map level[=wire]".into(),
            ModelRow::Remove => "enter remove from this draft".into(),
            ModelRow::Done => "enter save model".into(),
        };
        format!("tab next · esc cancel · {focus}")
    }

    fn lines(&self, room: usize) -> Rendered {
        let t = theme::get();
        let mut out = Vec::new();
        let mut focus_line = 0;
        let mut cursor = None;
        let mut hits = Vec::new();
        let value_room = room.saturating_sub(LABEL + 2).max(1);
        let labels = [
            "Model ID",
            "Name",
            "Context",
            "Max output",
            "Input",
            "Reasoning",
        ];
        let hints = [
            "Required", "Optional", "Inherit", "Inherit", "Inherit", "Inherit",
        ];
        let rows = model_rows(self.index);
        for (position, row) in rows.iter().enumerate() {
            let Some(index) = row.field() else {
                continue;
            };
            let on = position == self.focus;
            hits.push((out.len(), 0..room, position));
            if on {
                focus_line = out.len();
            }
            let (window, caret) = self.fields[index].search_window(value_room);
            if on {
                cursor = Some((out.len(), 2 + LABEL + caret));
            }
            let value = if self.fields[index].is_empty() {
                Span::styled(truncate(hints[index], value_room), t.muted())
            } else {
                Span::raw(window.to_owned())
            };
            out.push(Line::from(vec![
                Span::styled(
                    if on { "▌ " } else { "  " },
                    if on { t.selection_marker() } else { t.text() },
                ),
                Span::styled(
                    format!("{:<LABEL$}", labels[index]),
                    if on { t.accent() } else { t.subdued() },
                ),
                value,
            ]));
        }
        // Keep validation and the latest summary above the actions, so a
        // short dialog that scrolls to a focused button still shows them.
        if let Some(error) = &self.error {
            for chunk in wrap(error, room).into_iter().take(2) {
                out.push(Line::styled(chunk, t.accent()));
            }
        }
        if let Some(notice) = &self.notice {
            for chunk in wrap(notice, room).into_iter().take(2) {
                out.push(Line::styled(chunk, t.muted()));
            }
        }
        out.push(Line::default());
        let buttons: &[(&str, bool)] = if self.index.is_some() {
            &[("Remove model", true), ("Done", true)]
        } else {
            &[("Done", true)]
        };
        let focused = match rows[self.focus] {
            ModelRow::Remove => Some(0),
            ModelRow::Done => Some(buttons.len() - 1),
            _ => None,
        };
        if focused.is_some() {
            focus_line = out.len();
        }
        // The buttons are the form's last rows.
        let labels: Vec<&str> = buttons.iter().map(|(label, _)| *label).collect();
        let first = rows.len() - buttons.len();
        hits.extend(
            button_columns(2, &labels)
                .enumerate()
                .map(|(index, columns)| (out.len(), columns, first + index)),
        );
        out.push(button_line(focused, buttons));
        Rendered {
            lines: out,
            focus: focus_line,
            cursor,
            hits,
        }
    }
}

/// One question for everything Harness asked about this operation.
fn harness_text(confirm: &Confirmation) -> Vec<String> {
    let target = confirm.base_url.as_deref().unwrap_or("this endpoint");
    let reference = confirm.key_ref.as_deref().unwrap_or("its key");
    let state = match (&confirm.source, confirm.unknown) {
        (_, true) => " (state unknown)".to_owned(),
        (Some(source), false) => format!(" ({source})"),
        (None, false) => String::new(),
    };
    let mut text = Vec::new();
    if confirm.reuse.is_some() {
        text.push(format!(
            "{reference} may already be set{state}. Use it for this provider?"
        ));
    }
    if let Some(previous) = &confirm.previous_url {
        text.push(format!("From: {previous}"));
        text.push(format!("To:   {target}"));
    }
    if confirm.expose_ref && confirm.reuse.is_none() {
        text.push(if confirm.interim {
            format!(
                "The saved {reference}{state} would serve {target} until the new key is stored, \
                 or for good if storing it fails."
            )
        } else {
            format!("The saved {reference}{state} would be sent to {target} (value not shown).")
        });
    }
    if !confirm.headers.is_empty() {
        text.push(format!(
            "Saved headers sent there: {}",
            confirm.headers.join(", ")
        ));
    }
    if confirm.overwrite.is_some() {
        text.push(format!(
            "The typed key replaces {reference} for {} too.",
            confirm.shared_with.join(", ")
        ));
    }
    text
}

fn model_summary(model: &CustomModel) -> String {
    let mut text = model.id.clone();
    let details = model_details(model);
    if !details.is_empty() {
        text.push_str("  ");
        text.push_str(&details);
    }
    match &model.reasoning {
        Reasoning::Off => text.push_str(" · no reasoning"),
        Reasoning::Levels(levels) => text.push_str(&format!(" · {} levels", levels.len())),
        Reasoning::Inherit => {}
    }
    if !model.extra.is_empty() {
        text.push_str(&format!(" · +{}", model.extra.join("+")));
    }
    text
}

fn wrap(text: &str, room: usize) -> Vec<String> {
    let room = room.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split(' ') {
        if !line.is_empty() && line.width() + 1 + word.width() > room {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
        .into_iter()
        .map(|line| truncate(&line, room))
        .collect()
}
