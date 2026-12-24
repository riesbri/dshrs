//! The Subagents section of `/settings`: a checklist of the models a subagent
//! may run on, and the one used when none is named. Each choice is saved at
//! once; Harness owns the list and which models exist.
use super::{
    BrowserBlock, Mode, Pending, PendingKind, Row, SettingsUi, Status, Step, next_request,
};
use crate::{
    app::Tone,
    composer::Composer,
    dialog,
    display::{review_flat, safe_text},
    settings::{
        ModelRoute, SettingId, SettingSource, SettingsCall, SettingsError, SettingsReply,
        SubagentModels, SubagentOutcome,
    },
    theme,
    transcript::truncate,
    transport::ProviderModels,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::UnicodeWidthStr;

const MAIN_MODEL: &str = "Same as main session";
/// Tallest the checklist grows; it keeps its height while filtering.
const MAX_HEIGHT: u16 = 26;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SubagentRow {
    Allowed,
    Default,
}

impl SubagentRow {
    const ALL: [Self; 2] = [Self::Allowed, Self::Default];

    fn name(self) -> &'static str {
        match self {
            Self::Allowed => "Allowed models",
            Self::Default => "Default model",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Allowed => "Subagent models",
            Self::Default => "Default subagent model",
        }
    }

    pub(super) fn description(self) -> &'static str {
        match self {
            Self::Allowed => {
                "Models you can ask for by name, or part of it, when you want a subagent. With none allowed, subagents run on the main session's model. Applies to the next subagent."
            }
            Self::Default => {
                "Runs a subagent you named no model for. Forked subagents always use the main session's model, and so do workflows unless they name another."
            }
        }
    }
}

/// How current the list of models is.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ModelRead {
    /// From an earlier read, possibly empty.
    #[default]
    Cached,
    Loading,
    Ready,
    Failed(String),
}

/// What Harness holds, and what it is being asked to hold.
#[derive(Default)]
pub(super) struct Subagents {
    models: Option<SubagentModels>,
    /// Shown as already chosen while its save is on the way.
    saving: Option<(Vec<ModelRoute>, Option<ModelRoute>)>,
    catalog: Vec<ProviderModels>,
    read: ModelRead,
}

impl Subagents {
    pub(super) fn set(&mut self, models: Option<SubagentModels>) {
        self.models = models;
        self.saving = None;
    }

    pub(super) fn available(&self) -> bool {
        self.models.is_some()
    }

    pub(super) fn read_only(&self) -> Option<&str> {
        let models = self.models.as_ref().filter(|models| !models.editable)?;
        Some(models.reason.as_deref().unwrap_or("not editable here"))
    }

    fn allowed(&self) -> &[ModelRoute] {
        match (&self.saving, &self.models) {
            (Some((allowed, _)), _) => allowed,
            (None, Some(models)) => &models.allowed,
            (None, None) => &[],
        }
    }

    fn default(&self) -> Option<&ModelRoute> {
        match &self.saving {
            Some((_, default)) => default.as_ref(),
            None => self.models.as_ref()?.default.as_ref(),
        }
    }

    /// Harness's name for a model, or its ID when it lists none.
    fn name(&self, route: &ModelRoute) -> String {
        let listed = self.listed(route).filter(|name| !name.trim().is_empty());
        review_flat(listed.unwrap_or(&route.model))
    }

    fn listed(&self, route: &ModelRoute) -> Option<&str> {
        let provider = self
            .catalog
            .iter()
            .find(|entry| entry.provider == route.provider)?;
        let (_, name) = provider.models.iter().find(|(id, _)| *id == route.model)?;
        Some(name)
    }

    /// Only a finished read of a provider that answered proves a model gone.
    fn missing(&self, route: &ModelRoute) -> bool {
        self.read == ModelRead::Ready
            && self.listed(route).is_none()
            && !self
                .catalog
                .iter()
                .any(|entry| entry.provider == route.provider && entry.error.is_some())
    }

    fn summary(&self, row: SubagentRow, room: usize) -> String {
        match row {
            SubagentRow::Default => self
                .default()
                .map_or_else(|| MAIN_MODEL.into(), |route| self.name(route)),
            SubagentRow::Allowed => {
                let allowed = self.allowed();
                if allowed.is_empty() {
                    return "None".into();
                }
                let names: Vec<_> = allowed.iter().map(|route| self.name(route)).collect();
                let all = names.join(", ");
                if all.width() <= room {
                    all
                } else if allowed.len() == 1 {
                    truncate(&all, room)
                } else {
                    format!("{} models", allowed.len())
                }
            }
        }
    }
}

/// One line of a model list; no route is the main session's model.
struct Entry {
    route: Option<ModelRoute>,
    group: String,
    label: String,
    detail: String,
}

/// The open checklist, or the open choice of a default.
pub(super) struct ModelList {
    row: SubagentRow,
    query: Composer,
    entries: Vec<Entry>,
    /// Index into the entries that match the query.
    selected: usize,
    /// Allowed when the list opened: they stay on top, so a tick moves nothing.
    pinned: Vec<ModelRoute>,
    notice: Option<(String, Tone)>,
}

impl ModelList {
    fn matching(&self) -> Vec<usize> {
        let query = self.query.text().to_lowercase();
        let tokens: Vec<_> = query.split_whitespace().collect();
        (0..self.entries.len())
            .filter(|index| {
                let entry = &self.entries[*index];
                let route = entry
                    .route
                    .as_ref()
                    .map(|route| format!("{}/{}", route.provider, route.model));
                let text = format!("{} {}", entry.label, route.unwrap_or_default()).to_lowercase();
                tokens.iter().all(|token| text.contains(token))
            })
            .collect()
    }

    fn current(&self) -> Option<&Entry> {
        let index = *self.matching().get(self.selected)?;
        self.entries.get(index)
    }

    pub(super) fn select(&mut self, index: usize) {
        self.selected = index.min(self.matching().len().saturating_sub(1));
    }

    pub(super) fn paste(&mut self, text: &str) {
        if self.row == SubagentRow::Allowed {
            self.query.paste(&text.replace(['\n', '\r'], " "));
            self.selected = 0;
        }
    }

    /// Lists what `subagents` knows now, keeping the highlighted model.
    fn fill(&mut self, subagents: &Subagents) {
        let kept = self.current().map(|entry| entry.route.clone());
        let entry = |route: &ModelRoute, group: &str, detail: String| Entry {
            route: Some(route.clone()),
            group: group.into(),
            label: subagents.name(route),
            detail,
        };
        let provider = |route: &ModelRoute| {
            let provider = review_flat(&route.provider);
            if subagents.missing(route) {
                format!("{provider} · not listed now")
            } else {
                provider
            }
        };
        self.entries.clear();
        match self.row {
            SubagentRow::Allowed => {
                let pinned = &self.pinned;
                self.entries.extend(
                    pinned
                        .iter()
                        .map(|route| entry(route, "Allowed", provider(route))),
                );
                for listed in &subagents.catalog {
                    let group = review_flat(&listed.provider);
                    for (id, name) in &listed.models {
                        let route = ModelRoute {
                            provider: listed.provider.clone(),
                            model: id.clone(),
                        };
                        if !pinned.contains(&route) {
                            let detail = if name == id {
                                String::new()
                            } else {
                                review_flat(id)
                            };
                            self.entries.push(entry(&route, &group, detail));
                        }
                    }
                }
            }
            SubagentRow::Default => {
                self.entries.push(Entry {
                    route: None,
                    group: String::new(),
                    label: MAIN_MODEL.into(),
                    detail: String::new(),
                });
                let allowed = subagents.allowed();
                let other = subagents.default().filter(|route| !allowed.contains(route));
                self.entries.extend(
                    allowed
                        .iter()
                        .chain(other)
                        .map(|route| entry(route, "", provider(route))),
                );
            }
        }
        if let Some(kept) = kept {
            let position = self
                .matching()
                .iter()
                .position(|index| self.entries[*index].route == kept);
            self.select(position.unwrap_or(self.selected));
        }
    }
}

impl SettingsUi {
    pub(super) fn visible_subagents(&self) -> Vec<SubagentRow> {
        if !self.subagents.available() {
            return Vec::new();
        }
        let tokens = self.query_tokens();
        SubagentRow::ALL
            .into_iter()
            .filter(|row| {
                let text = format!("subagents {} {}", row.name(), row.description()).to_lowercase();
                tokens.iter().all(|token| text.contains(token))
            })
            .collect()
    }

    /// The models Harness lists, for names and for the checklist.
    pub fn set_models(&mut self, models: &[ProviderModels], read: ModelRead) {
        self.subagents.catalog = models.to_vec();
        self.subagents.read = read;
        if let Mode::Models(list) = &mut self.mode {
            list.fill(&self.subagents);
        }
    }

    pub(super) fn open_models(&mut self, row: SubagentRow) -> Step {
        if let Some(reason) = self.subagents.read_only() {
            self.notice = Some((format!("Read-only: {reason}"), Tone::Warning));
            return Step::Stay;
        }
        if row == SubagentRow::Default
            && self.subagents.allowed().is_empty()
            && self.subagents.default().is_none()
        {
            self.notice = Some(("Allow a model first".into(), Tone::Info));
            return Step::Stay;
        }
        self.notice = None;
        let mut list = ModelList {
            row,
            query: Composer::default(),
            entries: Vec::new(),
            selected: 0,
            pinned: self.subagents.allowed().to_vec(),
            notice: None,
        };
        list.fill(&self.subagents);
        if row == SubagentRow::Default {
            let default = self.subagents.default();
            list.selected = list
                .entries
                .iter()
                .position(|entry| entry.route.as_ref() == default)
                .unwrap_or(0);
        }
        self.mode = Mode::Models(Box::new(list));
        if row == SubagentRow::Allowed {
            self.list_models()
        } else {
            Step::Stay
        }
    }

    fn list_models(&mut self) -> Step {
        if self.subagents.read == ModelRead::Loading {
            return Step::Stay;
        }
        self.subagents.read = ModelRead::Loading;
        Step::ListModels
    }

    pub(super) fn models_key(&mut self, key: KeyEvent) -> Step {
        let Mode::Models(list) = &mut self.mode else {
            return Step::Stay;
        };
        let searchable = list.row == SubagentRow::Allowed;
        let last = list.matching().len().saturating_sub(1);
        match key.code {
            KeyCode::Esc => return self.back_to_browser(None),
            KeyCode::Enter => return self.choose(),
            // A space separates search terms once there are any.
            KeyCode::Char(' ') if list.query.is_empty() => return self.choose(),
            KeyCode::F(5) if searchable => return self.list_models(),
            KeyCode::Up | KeyCode::BackTab => list.selected = list.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab => list.selected = (list.selected + 1).min(last),
            KeyCode::PageUp => list.selected = list.selected.saturating_sub(8),
            KeyCode::PageDown => list.selected = (list.selected + 8).min(last),
            KeyCode::Backspace if searchable => {
                list.query.backspace();
                list.selected = 0;
            }
            KeyCode::Char(ch)
                if searchable
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                list.query.insert(ch);
                list.selected = 0;
            }
            _ => return Step::Stay,
        }
        list.notice = None;
        Step::Stay
    }

    /// Ticks or unticks the highlighted model, or makes it the default.
    fn choose(&mut self) -> Step {
        let Mode::Models(list) = &mut self.mode else {
            return Step::Stay;
        };
        // One save at a time: each replaces the state the last one left.
        if self.pending.is_some() {
            return Step::Stay;
        }
        let Some(route) = list.current().map(|entry| entry.route.clone()) else {
            return Step::Stay;
        };
        let Some(models) = &self.subagents.models else {
            return Step::Stay;
        };
        let (mut allowed, mut default) = (models.allowed.clone(), models.default.clone());
        list.notice = None;
        match (list.row, route) {
            (SubagentRow::Allowed, Some(route)) => {
                if let Some(index) = allowed.iter().position(|allowed| *allowed == route) {
                    allowed.remove(index);
                    if default.as_ref() == Some(&route) {
                        default = None;
                        list.notice = Some((
                            "It was the default; now the main session's model is".into(),
                            Tone::Info,
                        ));
                    }
                } else {
                    allowed.push(route);
                }
            }
            (SubagentRow::Allowed, None) => return Step::Stay,
            (SubagentRow::Default, route) => {
                if default == route {
                    return self.back_to_browser(None);
                }
                default = route;
            }
        }
        let request_id = next_request();
        let call = SettingsCall::Subagents {
            allowed: allowed.clone(),
            default: default.clone(),
            revision: models.revision.clone(),
        };
        self.subagents.saving = Some((allowed, default));
        self.pending = Some(Pending {
            request_id,
            kind: PendingKind::Subagents,
        });
        Step::Send { request_id, call }
    }

    pub(super) fn apply_subagents(&mut self, result: Result<SettingsReply, SettingsError>) -> Step {
        // Whatever happened, only what Harness holds is shown from here on.
        self.subagents.saving = None;
        let outcome = match result {
            Ok(SettingsReply::Subagents(outcome)) => outcome,
            Ok(_) => {
                return self.models_notice(
                    "Harness sent an unexpected settings reply".into(),
                    Tone::Error,
                );
            }
            Err(error) if error.unconfirmed => {
                return self.models_notice(
                    format!(
                        "Not confirmed: {} · reopen /settings to check",
                        error.message
                    ),
                    Tone::Error,
                );
            }
            Err(error) => {
                return self.models_notice(format!("Not saved: {}", error.message), Tone::Error);
            }
        };
        match outcome {
            SubagentOutcome::Updated(models) => {
                self.subagents.set(Some(models));
                if matches!(&self.mode, Mode::Models(list) if list.row == SubagentRow::Default) {
                    let name = self.subagents.summary(SubagentRow::Default, 0);
                    return self
                        .back_to_browser(Some((format!("Default model · {name}"), Tone::Info)));
                }
                Step::Stay
            }
            SubagentOutcome::Conflict(models) => {
                self.subagents.set(Some(models));
                if let Mode::Models(list) = &mut self.mode {
                    list.pinned = self.subagents.allowed().to_vec();
                    list.fill(&self.subagents);
                }
                self.models_notice(
                    "Changed in another window; nothing was saved. Choose again".into(),
                    Tone::Warning,
                )
            }
            SubagentOutcome::ReadOnly { reason, models } => {
                if let Some(models) = models.or(self.subagents.models.take()) {
                    self.subagents.set(Some(SubagentModels {
                        editable: false,
                        reason: Some(reason.clone()),
                        ..models
                    }));
                }
                self.back_to_browser(Some((format!("Read-only: {reason}"), Tone::Warning)))
            }
            SubagentOutcome::Unavailable { reason } => {
                self.subagents.set(None);
                self.normalize_selection();
                self.back_to_browser(Some((reason, Tone::Warning)))
            }
        }
    }

    /// Says something where the user is looking.
    fn models_notice(&mut self, message: String, tone: Tone) -> Step {
        let notice = Some((message, tone));
        match &mut self.mode {
            Mode::Models(list) => list.notice = notice,
            Mode::Browse | Mode::Edit(_) => self.notice = notice,
        }
        Step::Stay
    }

    /// The number, and where it comes from unless that is Harness itself.
    fn limit_summary(&self, id: SettingId) -> String {
        let Some(entry) = self.entry(id) else {
            return String::new();
        };
        match entry.source {
            SettingSource::Default => entry.value.to_string(),
            source => format!("{} · {}", entry.value, source.label()),
        }
    }

    pub(super) fn subagent_blocks(&self, room: usize) -> Vec<BrowserBlock> {
        let t = theme::get();
        let shown = self.visible_subagents();
        let limit = self
            .visible_ids()
            .contains(&SettingId::ActiveSubagents)
            .then(|| self.entry(SettingId::ActiveSubagents))
            .flatten();
        if (shown.is_empty() && limit.is_none()) || !matches!(self.status, Status::Ready { .. }) {
            return Vec::new();
        }
        let column = SubagentRow::ALL
            .iter()
            .map(|row| row.name().width())
            .max()
            .unwrap_or(0)
            + 3;
        let mut blocks = vec![BrowserBlock::heading("Subagents")];
        let models = shown
            .into_iter()
            .map(|row| (Row::Subagent(row), row.name()));
        let limit = limit.map(|entry| (Row::Setting(entry.id), Self::def(entry).name));
        for (index, (row, name)) in models.chain(limit).enumerate() {
            let selected = self.selected == Some(row);
            let name = truncate(name, room.saturating_sub(2));
            let gap = column.saturating_sub(name.width());
            let left = room.saturating_sub(2 + name.width() + gap);
            let value = match row {
                Row::Subagent(row) => self.subagents.summary(row, left),
                Row::Setting(id) => self.limit_summary(id),
                Row::Own(_) => String::new(),
            };
            let value = truncate(&value, left);
            blocks.push(BrowserBlock {
                selected,
                row: Some(index),
                lines: vec![line(
                    room,
                    selected,
                    vec![
                        (name, t.text(), t.selection_primary()),
                        (" ".repeat(gap), Style::default(), t.selection_fill()),
                        (value, t.subdued(), t.selection_secondary()),
                    ],
                )],
            });
        }
        blocks
    }

    pub(super) fn render_models(&self, frame: &mut Frame, area: Rect, list: &ModelList) {
        let t = theme::get();
        let checklist = list.row == SubagentRow::Allowed;
        let width = dialog::fit_width(area, 84, 88);
        let room = usize::from(width.saturating_sub(4));
        let mut head = Vec::new();
        let mut caret = None;
        if checklist {
            let (query, column) = list.query.search_window(room.saturating_sub(2));
            caret = Some(2 + column);
            head.push(Line::from(vec![
                Span::styled("⌕ ", t.accent()),
                if query.is_empty() {
                    Span::styled("Search models…", t.muted())
                } else {
                    Span::styled(query.to_owned(), t.text())
                },
            ]));
            head.push(Line::styled("─".repeat(room), t.chrome()));
        }

        let matching = list.matching();
        // One column for the whole list, so filtering does not shift it.
        let labels = list.entries.iter().map(|entry| entry.label.width()).max();
        let column = labels.unwrap_or(0).min(room / 2);
        // Lines of the list, and which match each one is.
        let mut lines: Vec<(Line, Option<usize>)> = Vec::new();
        let mut group = "";
        for (position, index) in matching.iter().enumerate() {
            let entry = &list.entries[*index];
            if entry.group != group {
                if !lines.is_empty() {
                    lines.push((Line::default(), None));
                }
                group = &entry.group;
                let style = t.accent().add_modifier(Modifier::BOLD);
                let heading = truncate(group, room.saturating_sub(2));
                lines.push((Line::styled(format!("  {heading}"), style), None));
            }
            let row = self.model_line(entry, column, checklist, position == list.selected, room);
            lines.push((row, Some(position)));
        }
        if lines.is_empty() {
            let empty = match &self.subagents.read {
                // A match may still be on its way.
                ModelRead::Cached | ModelRead::Loading => "Loading models from Harness…",
                _ if !list.entries.is_empty() => "No models match",
                ModelRead::Ready => "No models listed · check /providers",
                ModelRead::Failed(_) => "No models to show",
            };
            lines.push((Line::styled(format!("  {empty}"), t.muted()), None));
        }

        let status = self.models_status(list);
        let foot = [Line::default(), truncated(&status.0, status.1, room)];
        let wanted = if checklist {
            MAX_HEIGHT
        } else {
            (head.len() + lines.len() + foot.len() + 2) as u16
        };
        let rect = dialog::place(area, width, wanted);
        let inner_height = usize::from(rect.height.saturating_sub(2));
        // On a very short terminal the list outlives what surrounds it.
        let foot = if inner_height >= head.len() + foot.len() + 2 {
            &foot[..]
        } else {
            &[]
        };
        let capacity = inner_height.saturating_sub(head.len() + foot.len()).max(1);
        let at = lines
            .iter()
            .position(|(_, position)| *position == Some(list.selected))
            .unwrap_or(0);
        // Keeps the first model's heading in view, and centers further down.
        let start = at
            .saturating_sub(capacity / 2)
            .min(lines.len().saturating_sub(capacity));
        let first = head.len();
        let shown = &lines[start..(start + capacity).min(lines.len())];
        let hits: Vec<_> = shown
            .iter()
            .enumerate()
            .filter_map(|(line, (_, position))| Some((first + line, (*position)?)))
            .collect();

        let mut rows = head;
        rows.extend(shown.iter().map(|(line, _)| line.clone()));
        rows.resize(first + capacity, Line::default());
        rows.extend(foot.iter().cloned());
        let hint = if checklist {
            "enter allow/remove · ↑↓ select · f5 refresh · esc back"
        } else {
            "enter choose · ↑↓ select · esc back"
        };
        let counter = checklist.then(|| format!("{} allowed", self.subagents.allowed().len()));
        let inner = dialog::frame(frame, rect, list.row.title(), counter.as_deref(), hint);
        Self::clickable(inner, hits);
        frame.render_widget(Paragraph::new(rows), inner);
        if let Some(column) = caret
            && inner.width > 2
        {
            let x = inner.x + (column as u16).min(inner.width.saturating_sub(1));
            frame.set_cursor_position((x, inner.y));
        }
    }

    fn model_line(
        &self,
        entry: &Entry,
        column: usize,
        checklist: bool,
        selected: bool,
        room: usize,
    ) -> Line<'static> {
        let t = theme::get();
        let route = entry.route.as_ref();
        let default = self.subagents.default();
        let on = if checklist {
            route.is_some_and(|route| self.subagents.allowed().contains(route))
        } else {
            route == default
        };
        let mark = match (checklist, on) {
            (true, true) => "[✓] ",
            (true, false) => "[ ] ",
            (false, true) => "✓ ",
            (false, false) => "  ",
        };
        let badge = if checklist && on && route == default {
            "  default"
        } else {
            ""
        };
        // A long name takes the room of its detail, never of the badge.
        let left = room.saturating_sub(2 + mark.width() + badge.width());
        let label = truncate(&entry.label, left);
        let gap = (column + 2).saturating_sub(label.width()).max(2);
        let left = left.saturating_sub(label.width() + gap);
        let detail = if entry.detail.is_empty() || left < 8 {
            String::new()
        } else {
            format!("{}{}", " ".repeat(gap), truncate(&entry.detail, left))
        };
        let good = if on { t.fg(t.good) } else { t.muted() };
        line(
            room,
            selected,
            vec![
                (mark.into(), good, t.selection_on(good)),
                (label, t.text(), t.selection_primary()),
                (detail, t.muted(), t.selection_secondary()),
                (badge.into(), t.accent(), t.selection_on(t.accent())),
            ],
        )
    }

    /// The line under the list: what went wrong, what is under way, or what the
    /// highlighted model is.
    fn models_status(&self, list: &ModelList) -> (String, Style) {
        let t = theme::get();
        if let Some((message, tone)) = &list.notice {
            return (safe_text(message), super::tone_style(t, *tone));
        }
        if self.subagents.saving.is_some() {
            return ("Saving…".into(), t.muted());
        }
        if list.row == SubagentRow::Allowed {
            match &self.subagents.read {
                ModelRead::Loading if !list.matching().is_empty() => {
                    return ("Refreshing models from Harness…".into(), t.muted());
                }
                ModelRead::Failed(error) => {
                    let message = format!("Could not list models: {error}");
                    return (safe_text(&message), t.fg(t.warn));
                }
                _ => {}
            }
            // A provider that failed would otherwise just be absent.
            let failed: Vec<_> = self
                .subagents
                .catalog
                .iter()
                .filter(|entry| entry.error.is_some())
                .map(|entry| review_flat(&entry.provider))
                .collect();
            if !failed.is_empty() {
                let message = format!("Could not list {} · see /providers", failed.join(", "));
                return (message, t.fg(t.warn));
            }
        }
        let route = list.current().and_then(|entry| entry.route.as_ref());
        let text = route.map(|route| format!("{}/{}", route.provider, route.model));
        (review_flat(&text.unwrap_or_default()), t.muted())
    }
}

fn truncated(text: &str, style: Style, room: usize) -> Line<'static> {
    let flat = text.replace('\n', " ");
    Line::styled(truncate(&flat, room), style)
}

/// A full-width row of `(text, style, style when selected)` parts.
fn line(room: usize, selected: bool, parts: Vec<(String, Style, Style)>) -> Line<'static> {
    let t = theme::get();
    let used = 2 + parts.iter().map(|(text, ..)| text.width()).sum::<usize>();
    let mut spans = vec![if selected {
        Span::styled("▌ ", t.selection_marker())
    } else {
        Span::raw("  ")
    }];
    spans.extend(
        parts
            .into_iter()
            .map(|(text, plain, chosen)| Span::styled(text, if selected { chosen } else { plain })),
    );
    if selected {
        let fill = " ".repeat(room.saturating_sub(used));
        spans.push(Span::styled(fill, t.selection_fill()));
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests;
