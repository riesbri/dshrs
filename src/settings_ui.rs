//! Native `/settings` modal: a searchable, category-grouped browser plus a
//! value selector for one reviewed Harness setting.
//!
//! Harness owns values, validation, layers and persistence through the narrow
//! bridge adapter; this module owns only transient presentation state. It is
//! loaded lazily when `/settings` opens and never reads the composer, staged
//! attachments or session state.
use crate::{
    app::Tone,
    composer::Composer,
    dialog,
    settings::{
        BaseSource, SettingDef, SettingId, SettingSource, SettingView, SettingsAction,
        SettingsCall, SettingsError, SettingsOutcome, SettingsReply, SettingsSnapshot, definition,
    },
    theme,
    transcript::truncate,
};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    Frame,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use unicode_width::UnicodeWidthStr;

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);
const EXTERNAL_REASON_FALLBACK: &str = "Profile changed externally or overridden by a home patch/command-line overlay; reopening the window may be required";

fn next_request() -> u64 {
    NEXT_REQUEST.fetch_add(1, Ordering::Relaxed)
}

mod interface;
mod subagents;
pub use interface::Interface;
use interface::Preference;
pub use subagents::ModelRead;
use subagents::{ModelList, SubagentRow, Subagents};

/// One selectable line of the browser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Subagent(SubagentRow),
    Setting(SettingId),
    /// dshrs's own.
    Own(Preference),
}

/// What the app should do after a key, paste or reply.
#[derive(Debug, PartialEq)]
pub enum Step {
    Stay,
    Close,
    Send {
        request_id: u64,
        call: SettingsCall,
    },
    /// dshrs's own settings changed.
    Prefer(Interface),
    /// The model checklist needs Harness's current models.
    ListModels,
}

#[derive(Clone, Debug, PartialEq)]
enum PendingKind {
    Read,
    Write { setting: SettingId },
    Subagents,
}

#[derive(Debug, PartialEq)]
struct Pending {
    request_id: u64,
    kind: PendingKind,
}

enum Status {
    Loading,
    Ready { empty_reason: Option<String> },
    Unavailable(String),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
enum ChoiceAction {
    Reset,
    Set(f64),
    NoOp,
}

struct ChoiceRow {
    label: String,
    detail: String,
    badge: Option<&'static str>,
    value: f64,
    action: ChoiceAction,
}

struct EditState {
    setting: SettingId,
    choices: Vec<ChoiceRow>,
    selected: usize,
    /// Digits typed for a number that is not listed.
    typed: String,
    error: Option<String>,
}

enum Mode {
    Browse,
    Edit(EditState),
    Models(Box<ModelList>),
}

pub struct SettingsUi {
    status: Status,
    entries: Vec<SettingView>,
    query: Composer,
    selected: Option<Row>,
    pub interface: Interface,
    subagents: Subagents,
    mode: Mode,
    pending: Option<Pending>,
    notice: Option<(String, Tone)>,
    /// Row offset into wrapped detail text, scrolled with Left/Right when the
    /// description or read-only reason does not fit the terminal height.
    detail_scroll: Cell<usize>,
    detail_max: Cell<usize>,
}
struct BrowserBlock {
    selected: bool,
    /// Position among the browser's settings, for clicks.
    row: Option<usize>,
    lines: Vec<Line<'static>>,
}

impl BrowserBlock {
    fn heading(text: &str) -> Self {
        let t = theme::get();
        Self {
            selected: false,
            row: None,
            lines: vec![Line::from(Span::styled(
                format!("  {text}"),
                t.accent().add_modifier(Modifier::BOLD),
            ))],
        }
    }
}

fn empty_reason() -> String {
    "No reviewed settings are available in this Harness profile.".into()
}

fn tone_style(t: &theme::Theme, tone: Tone) -> Style {
    match tone {
        Tone::Info => t.accent(),
        Tone::Warning => t.fg(t.warn),
        Tone::Error => t.fg(t.bad),
    }
}

fn source_style(t: &theme::Theme, source: SettingSource) -> Style {
    match source {
        SettingSource::External => t.fg(t.warn),
        SettingSource::User => t.accent(),
        SettingSource::Default | SettingSource::Inherited | SettingSource::Unknown => t.muted(),
    }
}

fn current_badge(source: SettingSource) -> &'static str {
    match source {
        SettingSource::External => "read-only",
        SettingSource::User => "custom",
        SettingSource::Default | SettingSource::Inherited => "current",
        SettingSource::Unknown => "unknown",
    }
}

/// Longest number the editor takes.
const MAX_DIGITS: usize = 3;

fn build_choices(entry: &SettingView, typed: Option<f64>) -> (Vec<ChoiceRow>, usize) {
    let def = definition(entry.id);
    let mut choices = Vec::with_capacity(def.presets.len() + 2);
    let default_label = match entry.base_source {
        BaseSource::Inherited => "Inherited",
        BaseSource::Default => "Default",
        BaseSource::Unknown => "Unknown",
    };
    let default_detail = format!(
        "{} · {}",
        def.kind.format(entry.base_value),
        entry.base_source.label()
    );
    let default_current = entry.source != SettingSource::User && entry.value == entry.base_value;
    choices.push(ChoiceRow {
        label: default_label.into(),
        detail: default_detail,
        badge: default_current.then(|| current_badge(entry.source)),
        value: entry.base_value,
        action: if entry.reset_allowed() {
            ChoiceAction::Reset
        } else {
            ChoiceAction::NoOp
        },
    });
    let mut current_index = default_current.then_some(0);
    let preset_match = def
        .presets
        .iter()
        .any(|preset| preset.value as f64 == entry.value);
    if entry.source == SettingSource::User && !preset_match {
        current_index = Some(choices.len());
        choices.push(ChoiceRow {
            label: def.kind.format(entry.value),
            detail: "Current custom value".into(),
            badge: Some("custom"),
            value: entry.value,
            action: ChoiceAction::NoOp,
        });
    }
    for preset in def.presets {
        let value = preset.value as f64;
        let matching = entry.value == value;
        if matching && current_index.is_none() {
            current_index = Some(choices.len());
        }
        choices.push(ChoiceRow {
            label: def.kind.format(value),
            detail: preset.detail.into(),
            badge: matching.then(|| current_badge(entry.source)),
            value,
            action: ChoiceAction::Set(value),
        });
    }
    let Some(value) = typed else {
        return (choices, current_index.unwrap_or(0));
    };
    let listed = choices.iter().position(|choice| choice.value == value);
    let index = listed.unwrap_or(choices.len());
    if listed.is_none() {
        choices.push(ChoiceRow {
            label: def.kind.format(value),
            detail: "Your number".into(),
            badge: None,
            value,
            action: ChoiceAction::Set(value),
        });
    }
    (choices, index)
}

impl Mode {
    fn choice_action(&self, selected: usize) -> Option<ChoiceAction> {
        match self {
            Self::Browse | Self::Models(_) => None,
            Self::Edit(edit) => edit
                .choices
                .get(selected)
                .map(|choice| choice.action.clone()),
        }
    }
}

impl SettingsUi {
    /// Open the browser and queue one lazy `settings/describe` read.
    pub fn open() -> (Self, Step) {
        let request_id = next_request();
        let ui = Self {
            status: Status::Loading,
            entries: Vec::new(),
            query: Composer::default(),
            selected: None,
            interface: Interface::default(),
            subagents: Subagents::default(),
            mode: Mode::Browse,
            pending: Some(Pending {
                request_id,
                kind: PendingKind::Read,
            }),
            notice: None,
            detail_scroll: Cell::new(0),
            detail_max: Cell::new(0),
        };
        (
            ui,
            Step::Send {
                request_id,
                call: SettingsCall::List,
            },
        )
    }

    pub fn awaits(&self, request_id: u64) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| pending.request_id == request_id)
    }

    /// Forget a dismissed modal's pending reply; only a write needs reporting.
    pub fn abandon(&mut self) -> Option<u64> {
        self.pending.take().and_then(|pending| match pending.kind {
            PendingKind::Write { .. } | PendingKind::Subagents => Some(pending.request_id),
            PendingKind::Read => None,
        })
    }

    fn entry(&self, id: SettingId) -> Option<&SettingView> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    fn def(entry: &SettingView) -> &'static SettingDef {
        definition(entry.id)
    }

    fn matches(&self, entry: &SettingView, tokens: &[String]) -> bool {
        if tokens.is_empty() {
            return true;
        }
        let def = Self::def(entry);
        // Search stable metadata only: the effective value and source label
        // change after an edit and must not make a setting vanish mid-search.
        let haystack = format!(
            "{} {} {} {} {}",
            def.name,
            def.provider,
            def.category.label(),
            entry.id.wire(),
            def.description,
        )
        .to_lowercase();
        tokens.iter().all(|token| haystack.contains(token))
    }

    fn query_tokens(&self) -> Vec<String> {
        self.query
            .text()
            .to_lowercase()
            .split_whitespace()
            .map(str::to_owned)
            .collect()
    }

    fn visible_ids(&self) -> Vec<SettingId> {
        let tokens = self.query_tokens();
        SettingId::ALL
            .into_iter()
            .filter(|id| {
                self.entry(*id)
                    .is_some_and(|entry| self.matches(entry, &tokens))
            })
            .collect()
    }

    /// Every selectable line, in the order drawn.
    fn rows(&self) -> Vec<Row> {
        let subagents = self.visible_subagents().into_iter().map(Row::Subagent);
        let settings = self.visible_ids().into_iter().map(Row::Setting);
        let own = self.visible_preferences().into_iter().map(Row::Own);
        subagents.chain(settings).chain(own).collect()
    }

    fn select_at(&mut self, index: usize) {
        self.selected = self.rows().get(index).copied();
    }

    /// A click on a drawn row; Enter follows it.
    pub fn select_row(&mut self, index: usize) {
        match self.mode {
            Mode::Browse => self.select_at(index),
            Mode::Edit(_) if self.pending.is_none() => self.set_editor_selected(index),
            Mode::Edit(_) => {}
            Mode::Models(ref mut list) => list.select(index),
        }
    }

    /// Never lands on dshrs's own settings by itself: an Enter typed while
    /// Harness's are loading must not change one.
    fn normalize_selection(&mut self) {
        let rows = self.rows();
        if self
            .selected
            .is_none_or(|selected| !rows.contains(&selected))
        {
            self.selected = rows.into_iter().find(|row| !matches!(row, Row::Own(_)));
        }
    }

    fn select_first_visible(&mut self) {
        self.select_at(0);
    }

    fn pending_write(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| !matches!(pending.kind, PendingKind::Read))
    }

    fn scroll_detail(&mut self, forward: bool) {
        let max = self.detail_max.get();
        let next = if forward {
            self.detail_scroll.get().saturating_add(1).min(max)
        } else {
            self.detail_scroll.get().saturating_sub(1)
        };
        self.detail_scroll.set(next);
    }

    fn reset_detail_scroll(&self) {
        self.detail_scroll.set(0);
    }

    fn start_read(&mut self, keep_entries: bool) -> Step {
        if self.pending.is_some() {
            return Step::Stay;
        }
        let request_id = next_request();
        self.pending = Some(Pending {
            request_id,
            kind: PendingKind::Read,
        });
        // Loaded rows are never discarded at the start of a refresh; only an
        // initial read (or an explicit capable=false snapshot) clears them.
        if !keep_entries && self.entries.is_empty() {
            self.entries.clear();
            self.status = Status::Loading;
        }
        self.notice = None;
        Step::Send {
            request_id,
            call: SettingsCall::List,
        }
    }

    fn refresh(&mut self) -> Step {
        let keep = !self.entries.is_empty();
        self.start_read(keep)
    }

    fn browser_key(&mut self, key: KeyEvent) -> Step {
        let searchable = matches!(self.status, Status::Loading | Status::Ready { .. });
        if key.code == KeyCode::Esc {
            return Step::Close;
        }
        if key.code == KeyCode::F(5) {
            if matches!(self.status, Status::Unavailable(_) | Status::Failed(_)) {
                return self.start_read(false);
            }
            if matches!(self.status, Status::Ready { .. }) {
                return self.refresh();
            }
            return Step::Stay;
        }
        // Without Harness's settings only dshrs's own are left to choose.
        if !searchable
            && !matches!(
                key.code,
                KeyCode::Enter | KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::BackTab
            )
        {
            return Step::Stay;
        }
        let rows = self.rows();
        let count = rows.len();
        let selected_row = self
            .selected
            .and_then(|selected| rows.iter().position(|row| *row == selected));
        match key.code {
            KeyCode::Enter if let Some(Row::Own(preference)) = self.selected => {
                self.cycle(preference)
            }
            KeyCode::Enter if matches!(self.status, Status::Ready { .. }) => {
                if self.pending.is_some() {
                    return Step::Stay;
                }
                let selected = match self.selected {
                    Some(Row::Setting(selected)) => selected,
                    Some(Row::Subagent(row)) => return self.open_models(row),
                    _ => return Step::Stay,
                };
                let Some(entry) = self.entry(selected).cloned() else {
                    return Step::Stay;
                };
                if !entry.editable {
                    let reason = entry.reason.as_deref().unwrap_or(EXTERNAL_REASON_FALLBACK);
                    self.notice = Some((format!("Read-only: {reason}"), Tone::Warning));
                    return Step::Stay;
                }
                let (choices, selected) = build_choices(&entry, None);
                self.notice = None;
                self.reset_detail_scroll();
                self.mode = Mode::Edit(EditState {
                    setting: entry.id,
                    choices,
                    selected,
                    typed: String::new(),
                    error: None,
                });
                Step::Stay
            }
            KeyCode::Up | KeyCode::BackTab if count > 0 => {
                let index = match selected_row {
                    Some(index) => index.saturating_sub(1),
                    None => count - 1,
                };
                self.select_at(index);
                self.notice = None;
                self.reset_detail_scroll();
                Step::Stay
            }
            KeyCode::Down | KeyCode::Tab if count > 0 => {
                let index = match selected_row {
                    Some(index) => (index + 1).min(count - 1),
                    None => 0,
                };
                self.select_at(index);
                self.notice = None;
                self.reset_detail_scroll();
                Step::Stay
            }
            KeyCode::PageUp if count > 0 => {
                let index = selected_row.unwrap_or(0).saturating_sub(8).min(count - 1);
                self.select_at(index);
                self.notice = None;
                self.reset_detail_scroll();
                Step::Stay
            }
            KeyCode::PageDown if count > 0 => {
                let index = selected_row.unwrap_or(0).saturating_add(8).min(count - 1);
                self.select_at(index);
                self.notice = None;
                self.reset_detail_scroll();
                Step::Stay
            }
            KeyCode::Left => {
                self.scroll_detail(false);
                Step::Stay
            }
            KeyCode::Right => {
                self.scroll_detail(true);
                Step::Stay
            }
            KeyCode::Backspace => {
                self.query.backspace();
                self.select_first_visible();
                self.notice = None;
                self.reset_detail_scroll();
                Step::Stay
            }
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.query.insert(ch);
                self.select_first_visible();
                self.notice = None;
                self.reset_detail_scroll();
                Step::Stay
            }
            _ => Step::Stay,
        }
    }

    fn close_editor(&mut self) {
        self.mode = Mode::Browse;
    }

    fn submit_write(&mut self, setting: SettingId, action: SettingsAction, revision: u64) -> Step {
        let request_id = next_request();
        self.set_edit_error(None);
        let call = SettingsCall::Update {
            id: setting,
            action,
            revision,
        };
        self.pending = Some(Pending {
            request_id,
            kind: PendingKind::Write { setting },
        });
        Step::Send { request_id, call }
    }

    fn back_to_browser(&mut self, notice: Option<(String, Tone)>) -> Step {
        self.close_editor();
        self.notice = notice;
        self.reset_detail_scroll();
        Step::Stay
    }

    fn editor_key(&mut self, key: KeyEvent) -> Step {
        let Mode::Edit(edit) = &self.mode else {
            return Step::Stay;
        };
        let count = edit.choices.len();
        let selected = edit.selected;
        let setting = edit.setting;
        match key.code {
            KeyCode::Esc => self.back_to_browser(None),
            KeyCode::Enter => {
                if self.pending.is_some() {
                    return Step::Stay;
                }
                let Some(action) = self.mode.choice_action(selected) else {
                    return Step::Stay;
                };
                let Some(entry) = self.entry(setting).cloned() else {
                    return self.back_to_browser(Some((
                        "This setting is no longer available.".into(),
                        Tone::Warning,
                    )));
                };
                if !entry.editable {
                    let reason = entry.reason.as_deref().unwrap_or(EXTERNAL_REASON_FALLBACK);
                    return self
                        .back_to_browser(Some((format!("Read-only: {reason}"), Tone::Warning)));
                }
                match action {
                    ChoiceAction::NoOp => {
                        let message = if entry.source == SettingSource::Inherited {
                            "Inherited value cannot be reset here".into()
                        } else if entry.source == SettingSource::Unknown {
                            "Configuration source is unavailable; nothing to reset".into()
                        } else if entry.source == SettingSource::User {
                            format!(
                                "No change · {} · Custom",
                                Self::def(&entry).kind.format(entry.value)
                            )
                        } else {
                            format!(
                                "Already using Harness default · {}",
                                Self::def(&entry).kind.format(entry.value)
                            )
                        };
                        self.back_to_browser(Some((message, Tone::Info)))
                    }
                    ChoiceAction::Reset => {
                        if !entry.reset_allowed() {
                            return self.back_to_browser(Some((
                                "No profile override to reset".into(),
                                Tone::Info,
                            )));
                        }
                        self.submit_write(setting, SettingsAction::Reset, entry.revision)
                    }
                    ChoiceAction::Set(value) => {
                        if entry.value == value {
                            return self.back_to_browser(Some((
                                format!("Already set to {}", Self::def(&entry).kind.format(value)),
                                Tone::Info,
                            )));
                        }
                        self.submit_write(setting, SettingsAction::Set(value), entry.revision)
                    }
                }
            }
            KeyCode::Up | KeyCode::BackTab if count > 0 => {
                if self.pending.is_some() {
                    return Step::Stay;
                }
                self.set_editor_selected(selected.saturating_sub(1));
                Step::Stay
            }
            KeyCode::Down | KeyCode::Tab if count > 0 => {
                if self.pending.is_some() {
                    return Step::Stay;
                }
                self.set_editor_selected((selected + 1).min(count.saturating_sub(1)));
                Step::Stay
            }
            KeyCode::PageUp if count > 0 => {
                if self.pending.is_some() {
                    return Step::Stay;
                }
                self.set_editor_selected(selected.saturating_sub(8).min(count.saturating_sub(1)));
                Step::Stay
            }
            KeyCode::PageDown if count > 0 => {
                if self.pending.is_some() {
                    return Step::Stay;
                }
                self.set_editor_selected((selected.saturating_add(8)).min(count.saturating_sub(1)));
                Step::Stay
            }
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.type_digits(ch.encode_utf8(&mut [0; 4]));
                Step::Stay
            }
            KeyCode::Backspace => {
                self.retype(|typed| {
                    typed.pop();
                });
                Step::Stay
            }
            KeyCode::Left => {
                self.scroll_detail(false);
                Step::Stay
            }
            KeyCode::Right => {
                self.scroll_detail(true);
                Step::Stay
            }
            _ => Step::Stay,
        }
    }

    /// Lists the number typed so far, and highlights it.
    fn retype(&mut self, change: impl FnOnce(&mut String)) {
        let Mode::Edit(edit) = &self.mode else { return };
        if self.pending.is_some() || !definition(edit.setting).kind.typed() {
            return;
        }
        let Some(entry) = self.entry(edit.setting).cloned() else {
            return;
        };
        if let Mode::Edit(edit) = &mut self.mode {
            change(&mut edit.typed);
            (edit.choices, edit.selected) = build_choices(&entry, edit.typed.parse().ok());
            edit.error = None;
        }
    }

    fn type_digits(&mut self, text: &str) {
        self.retype(|typed| {
            for digit in text.trim().chars() {
                if !digit.is_ascii_digit() || typed.len() == MAX_DIGITS {
                    break;
                }
                if digit != '0' || !typed.is_empty() {
                    typed.push(digit);
                }
            }
        });
    }

    fn set_editor_selected(&mut self, selected: usize) {
        if let Mode::Edit(edit) = &mut self.mode {
            edit.selected = selected;
            edit.error = None;
        }
    }

    fn set_edit_error(&mut self, error: Option<String>) {
        if let Mode::Edit(edit) = &mut self.mode {
            edit.error = error;
        }
    }

    pub fn key(&mut self, key: KeyEvent) -> Step {
        if key.kind == KeyEventKind::Release {
            return Step::Stay;
        }
        match &self.mode {
            Mode::Browse => self.browser_key(key),
            Mode::Edit(_) => self.editor_key(key),
            Mode::Models(_) => self.models_key(key),
        }
    }

    pub fn paste(&mut self, text: &str) {
        if let Mode::Models(list) = &mut self.mode {
            return list.paste(text);
        }
        if matches!(self.mode, Mode::Edit(_)) {
            return self.type_digits(text);
        }
        if !matches!(self.status, Status::Loading | Status::Ready { .. }) {
            return;
        }
        self.query.paste(&text.replace(['\n', '\r'], " "));
        self.select_first_visible();
        self.notice = None;
        self.reset_detail_scroll();
    }

    fn replace_entry(&mut self, view: SettingView) {
        if let Some(existing) = self.entries.iter_mut().find(|entry| entry.id == view.id) {
            *existing = view;
        } else {
            self.entries.push(view);
        }
        self.entries.sort_by_key(|entry| {
            SettingId::ALL
                .iter()
                .position(|id| *id == entry.id)
                .unwrap_or(usize::MAX)
        });
        self.normalize_selection();
    }

    fn remove_entry(&mut self, id: SettingId) {
        self.entries.retain(|entry| entry.id != id);
        self.normalize_selection();
    }

    fn apply_read(&mut self, result: Result<SettingsReply, SettingsError>) {
        match result {
            Ok(SettingsReply::Snapshot(snapshot)) => self.apply_snapshot(snapshot),
            Ok(_) => self.apply_read_error("Harness sent an unexpected settings reply".into()),
            Err(error) => self.apply_read_error(error.message),
        }
    }

    fn apply_read_error(&mut self, message: String) {
        if self.entries.is_empty() {
            self.entries.clear();
            self.status = Status::Failed(message);
        } else {
            if matches!(self.status, Status::Loading) {
                self.status = Status::Ready { empty_reason: None };
            }
            self.notice = Some((
                format!("Could not refresh settings: {message}"),
                Tone::Warning,
            ));
        }
    }

    fn apply_snapshot(&mut self, snapshot: SettingsSnapshot) {
        self.reset_detail_scroll();
        if !snapshot.capable {
            self.entries.clear();
            self.subagents.set(None);
            self.status = Status::Unavailable(
                snapshot
                    .reason
                    .unwrap_or_else(|| "Harness settings are unavailable in this profile".into()),
            );
            self.selected = None;
            return;
        }
        self.entries = snapshot.settings;
        self.subagents.set(snapshot.subagents);
        self.entries.sort_by_key(|entry| {
            SettingId::ALL
                .iter()
                .position(|id| *id == entry.id)
                .unwrap_or(usize::MAX)
        });
        self.status = Status::Ready {
            empty_reason: snapshot.reason,
        };
        self.normalize_selection();
    }

    pub fn apply(&mut self, request_id: u64, result: Result<SettingsReply, SettingsError>) -> Step {
        let Some(pending) = self.pending.as_ref() else {
            return Step::Stay;
        };
        if pending.request_id != request_id {
            return Step::Stay;
        }
        let pending = self.pending.take().expect("checked pending request");
        match pending.kind {
            PendingKind::Read => {
                self.apply_read(result);
                Step::Stay
            }
            PendingKind::Write { setting } => self.apply_write(setting, result),
            PendingKind::Subagents => self.apply_subagents(result),
        }
    }

    fn apply_write(
        &mut self,
        setting: SettingId,
        result: Result<SettingsReply, SettingsError>,
    ) -> Step {
        let outcome = match result {
            Ok(SettingsReply::Outcome(outcome)) => outcome,
            Ok(SettingsReply::Snapshot(_) | SettingsReply::Subagents(_)) => {
                return self.write_failed(SettingsError::confirmed(
                    "Harness sent an unexpected settings reply",
                ));
            }
            Err(error) => return self.write_failed(error),
        };
        let carried = match &outcome {
            SettingsOutcome::Updated { setting }
            | SettingsOutcome::Conflict { setting, .. }
            | SettingsOutcome::ReadOnly { setting, .. } => setting.as_ref(),
            SettingsOutcome::Unchanged { setting } => Some(setting),
            SettingsOutcome::Unavailable { .. } => None,
        };
        if carried.is_some_and(|view| view.id != setting) {
            return self.write_failed(SettingsError::confirmed(
                "Harness sent an unexpected settings reply",
            ));
        }
        match outcome {
            SettingsOutcome::Updated { setting: view } => {
                if let Some(view) = view {
                    let message = format!(
                        "Updated {} · {} · {}",
                        definition(view.id).provider,
                        definition(view.id).kind.format(view.value),
                        view.source.label()
                    );
                    self.replace_entry(view);
                    self.back_to_browser(Some((message, Tone::Info)))
                } else {
                    self.close_editor();
                    let step = self.refresh();
                    self.notice = Some((
                        "Setting updated; refreshing available settings".into(),
                        Tone::Info,
                    ));
                    step
                }
            }
            SettingsOutcome::Unchanged { setting: view } => {
                let message = format!(
                    "No change · {} · {}",
                    definition(view.id).provider,
                    definition(view.id).kind.format(view.value)
                );
                self.replace_entry(view);
                self.back_to_browser(Some((message, Tone::Info)))
            }
            SettingsOutcome::Conflict { setting: view, .. } => {
                if let Some(view) = view {
                    self.replace_entry(view);
                    self.back_to_browser(Some((
                        "Setting changed elsewhere; refreshed current value".into(),
                        Tone::Warning,
                    )))
                } else {
                    self.close_editor();
                    let step = self.refresh();
                    self.notice = Some((
                        "Setting changed elsewhere; refreshing current value".into(),
                        Tone::Warning,
                    ));
                    step
                }
            }
            SettingsOutcome::ReadOnly {
                reason,
                setting: view,
            } => {
                if let Some(mut view) = view {
                    view.source = SettingSource::External;
                    view.editable = false;
                    view.reason = Some(reason.clone());
                    self.replace_entry(view);
                } else if let Some(entry) =
                    self.entries.iter_mut().find(|entry| entry.id == setting)
                {
                    entry.source = SettingSource::External;
                    entry.editable = false;
                    entry.reason = Some(reason.clone());
                }
                self.back_to_browser(Some((format!("Read-only: {reason}"), Tone::Warning)))
            }
            SettingsOutcome::Unavailable { reason } => {
                self.remove_entry(setting);
                self.back_to_browser(Some((
                    format!("Setting unavailable: {reason}"),
                    Tone::Warning,
                )))
            }
        }
    }

    fn write_failed(&mut self, error: SettingsError) -> Step {
        let message = if error.unconfirmed {
            format!(
                "Update unconfirmed: {} · reopen /settings to check",
                error.message
            )
        } else {
            format!("Could not update setting: {}", error.message)
        };
        if let Mode::Edit(edit) = &mut self.mode {
            edit.error = Some(message);
        } else {
            self.notice = Some((message, Tone::Error));
        }
        Step::Stay
    }

    fn render_hint(&self, scrollable: bool, room: usize) -> String {
        let full = match &self.mode {
            Mode::Browse => match self.status {
                Status::Loading | Status::Ready { .. } => {
                    "↑↓ navigate · enter change · f5 refresh · esc close · ←→ detail"
                }
                Status::Failed(_) => "f5 retry · esc close",
                Status::Unavailable(_) => "esc close",
            },
            Mode::Models(_) => "",
            Mode::Edit(edit) if definition(edit.setting).kind.typed() => {
                "↑↓ select or type a number · enter apply · esc back"
            }
            Mode::Edit(_) => "↑↓ select · enter apply · esc back · ←→ detail",
        };
        if !scrollable {
            return full.to_owned();
        }
        // dialog::frame reserves two border cells plus the leading/trailing
        // hint spaces; when the full hint does not fit, prioritize keeping the
        // detail-scroll shortcut visible instead of silently dropping it.
        let available = room.saturating_sub(4);
        if full.width() <= available {
            return full.to_owned();
        }
        for compact in [
            "esc close · ←→ detail",
            "esc · ←→ detail",
            "←→ detail",
            "←→",
        ] {
            if compact.width() <= available {
                return compact.to_owned();
            }
        }
        "←→ detail".to_owned()
    }

    fn wrapped_lines(text: &str, style: Style, width: usize) -> Vec<Line<'static>> {
        let room = width.max(1);
        let sanitized: String = crate::display::safe_text(text);
        let spans: [Span<'static>; 1] = [Span::raw(sanitized).style(style)];
        crate::wrap::wrap(&spans, room, &[], &[])
    }

    fn push_wrapped(
        rows: &mut Vec<Line<'static>>,
        text: String,
        style: Style,
        width: usize,
        limit: usize,
    ) {
        rows.extend(
            Self::wrapped_lines(&text, style, width)
                .into_iter()
                .take(limit),
        );
    }

    /// Truncate a detail row without ellipsizing away its leading value segment
    /// (for example `5,000 ms` in `5,000 ms · Harness default`).
    fn truncate_detail(text: &str, width: usize) -> String {
        if text.width() <= width {
            return text.to_owned();
        }
        let truncated = truncate(text, width);
        if let Some((head, _)) = text.split_once(" · ")
            && head.width() <= width
            && !truncated.starts_with(head)
        {
            return head.to_owned();
        }
        truncated
    }

    fn push_detail(
        &self,
        rows: &mut Vec<Line<'static>>,
        detail: Vec<Line<'static>>,
        viewport: usize,
    ) {
        if detail.is_empty() || viewport == 0 {
            self.detail_max.set(0);
            self.detail_scroll.set(0);
            return;
        }
        let max = detail.len().saturating_sub(viewport);
        self.detail_max.set(max);
        let start = self.detail_scroll.get().min(max);
        self.detail_scroll.set(start);
        rows.extend(detail.into_iter().skip(start).take(viewport));
    }

    fn current_rows(entry: &SettingView, room: usize) -> Vec<Line<'static>> {
        let t = theme::get();
        let value = Self::def(entry).kind.format(entry.value);
        let source = entry.source.label();
        let value_style = match entry.source {
            SettingSource::External => t.fg(t.warn),
            SettingSource::User => t.accent(),
            _ => t.text(),
        };
        let full = format!("Current: {value} · {source}");
        if full.width() <= room {
            return vec![Line::from(vec![
                Span::styled("Current: ".to_owned(), t.muted()),
                Span::styled(format!("{value} · {source}"), value_style),
            ])];
        }
        let prefix = "Current: ";
        if prefix.width() + value.width() <= room {
            let mut rows = vec![Line::from(vec![
                Span::styled(prefix.to_owned(), t.muted()),
                Span::styled(value, value_style),
            ])];
            rows.extend(Self::wrapped_lines(source, t.muted(), room));
            rows
        } else {
            let mut rows = vec![Line::from(Span::styled("Current:".to_owned(), t.muted()))];
            rows.extend(Self::wrapped_lines(&value, value_style, room));
            rows.extend(Self::wrapped_lines(source, t.muted(), room));
            rows
        }
    }

    fn browser_entry_lines(
        def: &SettingDef,
        entry: &SettingView,
        selected: bool,
        room: usize,
    ) -> Vec<Line<'static>> {
        let t = theme::get();
        let source = entry.source.label();
        let source_width = source.width();
        let label_room = room.saturating_sub(2 + source_width + 2);
        let label = truncate(def.name, label_room);
        let mut spans = vec![if selected {
            Span::styled("▌ ", t.selection_marker())
        } else {
            Span::raw("  ")
        }];
        spans.push(Span::styled(
            label.clone(),
            if selected {
                t.selection_primary()
            } else {
                t.text()
            },
        ));
        let used = 2 + label.width();
        let gap = room.saturating_sub(used + source_width);
        if gap > 0 {
            spans.push(Span::styled(
                " ".repeat(gap),
                if selected {
                    t.selection_fill()
                } else {
                    Style::default()
                },
            ));
        }
        let style = source_style(t, entry.source);
        spans.push(Span::styled(
            source.to_owned(),
            if selected {
                t.selection_on(style)
            } else {
                style
            },
        ));
        let mut lines = vec![Line::from(spans)];

        // The effective value leads the detail row, and the distinguishing
        // provider label (API key vs Account) is kept even on narrow terminals
        // by shortening "DeepSeek · …" or wrapping it onto its own line.
        let value = Self::def(entry).kind.format(entry.value);
        let indent = if room >= 4 { "  " } else { "" };
        let avail = room.saturating_sub(indent.width());
        let full = format!("{value} · {}", def.provider);
        let short = format!("{value} · {}", def.short_provider);
        let segments: Vec<String> = if full.width() <= avail {
            vec![full]
        } else if short.width() <= avail {
            vec![short]
        } else if value.width() <= avail {
            vec![value, def.short_provider.to_owned()]
        } else {
            vec![
                Self::truncate_detail(&value, avail),
                def.short_provider.to_owned(),
            ]
        };
        for segment in segments {
            let detail = Self::truncate_detail(&segment, avail);
            let mut detail_spans = Vec::new();
            if selected {
                if !indent.is_empty() {
                    detail_spans.push(Span::styled(indent.to_owned(), t.selection_fill()));
                }
                detail_spans.push(Span::styled(detail.clone(), t.selection_secondary()));
                let used = indent.width() + detail.width();
                if used < room {
                    detail_spans.push(Span::styled(" ".repeat(room - used), t.selection_fill()));
                }
            } else {
                if !indent.is_empty() {
                    detail_spans.push(Span::raw(indent));
                }
                detail_spans.push(Span::styled(detail, t.muted()));
            }
            lines.push(Line::from(detail_spans));
        }
        lines
    }

    /// The first line shown, so the selected setting is in view.
    fn browser_start(blocks: &[BrowserBlock], capacity: usize) -> usize {
        let mut ranges = Vec::with_capacity(blocks.len());
        let mut total = 0;
        for block in blocks {
            let next = total + block.lines.len();
            ranges.push(total..next);
            total = next;
        }
        let selected = blocks
            .iter()
            .position(|block| block.selected)
            .and_then(|index| {
                let range = ranges[index].clone();
                (!range.is_empty()).then_some(range)
            });
        let max_start = total.saturating_sub(capacity);
        match selected {
            Some(range) if range.len() <= capacity => range
                .end
                .saturating_sub(capacity)
                .min(range.start)
                .min(max_start),
            Some(range) => range.start.min(max_start),
            None => 0,
        }
    }

    fn browser_viewport(blocks: &[BrowserBlock], capacity: usize) -> Vec<Line<'static>> {
        let start = Self::browser_start(blocks, capacity);
        blocks
            .iter()
            .flat_map(|block| block.lines.iter().cloned())
            .skip(start)
            .take(capacity)
            .collect()
    }

    fn provider_header_lines(def: &SettingDef, room: usize) -> Vec<Line<'static>> {
        let t = theme::get();
        let style = t.accent().add_modifier(Modifier::BOLD);
        if def.provider.width() <= room {
            vec![Line::from(Span::styled(def.provider.to_owned(), style))]
        } else if def.short_provider.width() <= room {
            vec![Line::from(Span::styled(
                def.short_provider.to_owned(),
                style,
            ))]
        } else {
            Self::wrapped_lines(def.short_provider, style, room)
        }
    }

    fn render_browser(&self, frame: &mut Frame, area: ratatui::layout::Rect) {
        let t = theme::get();
        let width = dialog::fit_width(area, 96, 96);
        let room = usize::from(width.saturating_sub(4));
        let mut rows = Vec::new();
        let mut cursor_col = None;
        let searchable = matches!(self.status, Status::Loading | Status::Ready { .. });
        if searchable {
            let placeholder = "Search settings…";
            let (query, caret) = self.query.search_window(room.saturating_sub(2));
            rows.push(Line::from(vec![
                Span::styled("⌕ ", t.accent()),
                if query.is_empty() {
                    Span::styled(placeholder, t.muted())
                } else {
                    Span::styled(query.to_owned(), t.text())
                },
            ]));
            if room > 0 {
                rows.push(Line::styled("─".repeat(room), t.chrome()));
            }
            cursor_col = Some(2 + caret);
        }
        let mut blocks: Vec<BrowserBlock> = Vec::new();
        let selectable = self.rows();
        let position = |wanted| selectable.iter().position(|row| *row == wanted);
        let preferences =
            self.preference_blocks(selectable.len() - self.visible_preferences().len(), room);
        blocks.extend(self.subagent_blocks(room));
        let mut message_rows = Vec::new();
        match &self.status {
            Status::Loading => {
                Self::push_wrapped(
                    &mut message_rows,
                    "Reading settings from Harness…".into(),
                    t.muted(),
                    room,
                    4,
                );
            }
            Status::Unavailable(reason) => {
                Self::push_wrapped(
                    &mut message_rows,
                    format!("Settings unavailable: {reason}"),
                    t.fg(t.warn),
                    room,
                    6,
                );
            }
            Status::Failed(message) => {
                let text = format!("Could not read settings: {}", message.as_str());
                Self::push_wrapped(&mut message_rows, text, t.fg(t.warn), room, 6);
            }
            Status::Ready {
                empty_reason: reason,
            } => {
                let visible = self.visible_ids();
                if self.entries.is_empty() && !self.subagents.available() {
                    let fallback = empty_reason();
                    Self::push_wrapped(
                        &mut message_rows,
                        reason.as_deref().unwrap_or(&fallback).to_owned(),
                        t.muted(),
                        room,
                        4,
                    );
                } else if selectable.is_empty() {
                    Self::push_wrapped(
                        &mut message_rows,
                        "No settings match this search.".into(),
                        t.muted(),
                        room,
                        3,
                    );
                } else {
                    for category in [crate::settings::SettingCategory::Providers] {
                        let category_ids: Vec<_> = visible
                            .iter()
                            .copied()
                            .filter(|id| {
                                self.entry(*id)
                                    .is_some_and(|entry| Self::def(entry).category == category)
                            })
                            .collect();
                        if category_ids.is_empty() {
                            continue;
                        }
                        blocks.push(BrowserBlock::heading(category.label()));
                        for id in category_ids {
                            if let Some(entry) = self.entry(id) {
                                let def = Self::def(entry);
                                let selected = self.selected == Some(Row::Setting(id));
                                blocks.push(BrowserBlock {
                                    selected,
                                    row: position(Row::Setting(id)),
                                    lines: Self::browser_entry_lines(def, entry, selected, room),
                                });
                            }
                        }
                    }
                }
            }
        }
        blocks.extend(preferences);
        let mut notice_rows = Vec::new();
        if let Some((message, tone)) = &self.notice {
            Self::push_wrapped(
                &mut notice_rows,
                message.clone(),
                tone_style(t, *tone),
                room,
                3,
            );
        }
        let mut detail = Vec::new();
        let mut describe = |text: &str, reason: Option<&str>| {
            detail.extend(Self::wrapped_lines(text, t.muted(), room));
            if let Some(reason) = reason {
                detail.extend(Self::wrapped_lines(
                    &format!("Read-only: {reason}"),
                    t.fg(t.warn),
                    room,
                ));
            }
        };
        match self.selected {
            Some(Row::Setting(selected)) if matches!(self.status, Status::Ready { .. }) => {
                if let Some(entry) = self.entry(selected) {
                    let reason = (entry.source == SettingSource::External)
                        .then(|| entry.reason.as_deref().unwrap_or(EXTERNAL_REASON_FALLBACK));
                    describe(Self::def(entry).description, reason);
                }
            }
            Some(Row::Subagent(row)) => describe(row.description(), self.subagents.read_only()),
            Some(Row::Own(preference)) => describe(preference.description(), None),
            Some(Row::Setting(_)) | None => {}
        }
        let max_inner = usize::from(area.height).saturating_sub(2).max(1);
        // What stands in for Harness's settings goes above dshrs's own.
        if !blocks.is_empty() {
            let room = max_inner.saturating_sub(rows.len() + blocks.len());
            rows.extend(message_rows.drain(..).take(room));
        }
        let mut hits = Vec::new();
        let detail_viewport = if !blocks.is_empty() {
            // Keep the selected entry fully visible while reserving room for
            // the nearby detail pane (and a notice when there is room).
            let remaining = max_inner.saturating_sub(rows.len());
            let selected_height = blocks
                .iter()
                .find(|block| block.selected)
                .map_or(0, |block| block.lines.len());
            let keep_selected = selected_height.min(remaining);
            let detail_reserve = if detail.is_empty() {
                0
            } else {
                detail
                    .len()
                    .min(2)
                    .min(remaining.saturating_sub(keep_selected))
            };
            let notice_reserve = if notice_rows.is_empty() {
                0
            } else {
                notice_rows.len().min(2).min(
                    remaining
                        .saturating_sub(keep_selected)
                        .saturating_sub(detail_reserve),
                )
            };
            let list_capacity = remaining.saturating_sub(detail_reserve + notice_reserve);
            let first = rows.len();
            let start = Self::browser_start(&blocks, list_capacity);
            let mut line = 0;
            for block in &blocks {
                for _ in &block.lines {
                    if let Some(row) = block.row
                        && (start..start + list_capacity).contains(&line)
                    {
                        hits.push((first + line - start, row));
                    }
                    line += 1;
                }
            }
            rows.extend(Self::browser_viewport(&blocks, list_capacity));
            let left = max_inner.saturating_sub(rows.len());
            let notice_take = notice_rows.len().min(left);
            rows.extend(notice_rows.into_iter().take(notice_take));
            let left = max_inner.saturating_sub(rows.len());
            detail.len().min(left)
        } else {
            rows.extend(message_rows);
            if rows.len() > max_inner {
                rows.truncate(max_inner);
            }
            let left = max_inner.saturating_sub(rows.len());
            let notice_take = notice_rows.len().min(left);
            rows.extend(notice_rows.into_iter().take(notice_take));
            let left = max_inner.saturating_sub(rows.len());
            detail.len().min(left)
        };
        self.push_detail(&mut rows, detail, detail_viewport);
        let hint = self.render_hint(self.detail_max.get() > 0, room);
        let height = (rows.len() as u16)
            .saturating_add(2)
            .clamp(3, area.height.max(3));
        let rect = dialog::place(area, width, height);
        let inner = dialog::frame(frame, rect, "Settings", None, &hint);
        Self::clickable(inner, hits);
        frame.render_widget(Paragraph::new(rows), inner);
        if let Some(column) = cursor_col
            && inner.width > 2
        {
            let x = inner.x + (column as u16).min(inner.width.saturating_sub(1));
            frame.set_cursor_position((x, inner.y));
        }
    }

    fn push_choice_row(
        rows: &mut Vec<Line<'static>>,
        choice: &ChoiceRow,
        chosen: bool,
        label_width: usize,
        aligned: bool,
        badge_width: usize,
        room: usize,
    ) {
        let t = theme::get();
        let max_label_room = room.saturating_sub(2);
        let label_room = if aligned {
            label_width.min(max_label_room)
        } else {
            choice.label.width().min(max_label_room)
        };
        let label = truncate(&choice.label, label_room);
        let gap_style = if chosen {
            t.selection_fill()
        } else {
            Style::default()
        };
        let pad_style = if chosen {
            t.selection_fill()
        } else {
            Style::default()
        };
        let mut spans = vec![if chosen {
            Span::styled("▌ ", t.selection_marker())
        } else {
            Span::raw("  ")
        }];
        spans.push(Span::styled(
            label.clone(),
            if chosen {
                t.selection_primary()
            } else {
                t.text()
            },
        ));
        let mut used = 2 + label.width();
        if aligned {
            let label_pad = label_room.saturating_sub(label.width());
            if label_pad > 0 {
                spans.push(Span::styled(" ".repeat(label_pad), pad_style));
                used += label_pad;
            }
        }
        let gap = if aligned {
            let align_width = 2 + label_room;
            align_width
                .saturating_sub(used)
                .max(2)
                .min(room.saturating_sub(used))
        } else if used < room {
            1
        } else {
            0
        };
        if gap > 0 {
            spans.push(Span::styled(" ".repeat(gap), gap_style));
            used += gap;
        }
        if badge_width > 0 {
            let badge_text = choice
                .badge
                .map(|badge| format!("✓ {badge}"))
                .unwrap_or_default();
            let badge_room = badge_width.saturating_sub(2);
            let badge = truncate(&badge_text, badge_room);
            let badge_style = if chosen {
                t.selection_on(t.fg(t.good))
            } else {
                t.fg(t.good)
            };
            if !badge.is_empty() {
                spans.push(Span::styled(badge.clone(), badge_style));
                used += badge.width();
            }
            let pad = badge_width.saturating_sub(badge.width());
            if pad > 0 && used + pad <= room {
                spans.push(Span::styled(" ".repeat(pad), pad_style));
                used += pad;
            }
        }
        let detail_room = room.saturating_sub(used);
        let detail = Self::truncate_detail(&choice.detail, detail_room);
        spans.push(Span::styled(
            detail.clone(),
            if chosen {
                t.selection_secondary()
            } else {
                t.muted()
            },
        ));
        used += detail.width();
        if chosen && used < room {
            spans.push(Span::styled(" ".repeat(room - used), t.selection_fill()));
        }
        rows.push(Line::from(spans));
    }

    fn render_editor(&self, frame: &mut Frame, area: ratatui::layout::Rect, edit: &EditState) {
        let t = theme::get();
        let width = dialog::fit_width(area, 72, 96);
        let room = usize::from(width.saturating_sub(4));
        let def = definition(edit.setting);
        let mut rows = Vec::new();
        rows.extend(Self::provider_header_lines(def, room));
        if let Some(entry) = self.entry(edit.setting) {
            rows.extend(Self::current_rows(entry, room));
        }
        if room > 0 {
            rows.push(Line::styled("─".repeat(room), t.chrome()));
        }
        let mut status = Vec::new();
        if let Some(error) = &edit.error {
            Self::push_wrapped(&mut status, error.clone(), t.fg(t.bad), room, 2);
        } else if self.pending_write() {
            Self::push_wrapped(&mut status, "Applying…".into(), t.muted(), room, 1);
        }
        let mut detail = Self::wrapped_lines(def.description, t.muted(), room);
        let chosen = edit.choices.get(edit.selected);
        if let Some(warning) = chosen.and_then(|choice| def.kind.warning(choice.value)) {
            // Takes the description's lines, so the dialog keeps its size.
            let mut lines = Self::wrapped_lines(warning, t.fg(t.warn), room);
            lines.resize(detail.len().max(lines.len()), Line::default());
            detail = lines;
        }
        let max_inner = usize::from(area.height).saturating_sub(2).max(1);
        if rows.len() + status.len() > max_inner {
            rows.truncate(max_inner);
            status.clear();
        } else {
            rows.extend(status);
        }
        let available = max_inner.saturating_sub(rows.len());
        let total_fits = rows.len() + edit.choices.len() + detail.len() <= max_inner;
        let (capacity, viewport) = if total_fits {
            (edit.choices.len(), detail.len())
        } else if available == 0 {
            (0, 0)
        } else if edit.choices.is_empty() {
            (0, detail.len().min(available))
        } else {
            let detail_target = detail.len().min(available.saturating_sub(1)).min(3);
            let capacity = edit
                .choices
                .len()
                .min(available.saturating_sub(detail_target))
                .max(1);
            let viewport = detail.len().min(available.saturating_sub(capacity));
            (capacity, viewport)
        };
        let label_width = edit
            .choices
            .iter()
            .map(|choice| choice.label.width())
            .max()
            .unwrap_or(0)
            .min(room.saturating_sub(2));
        let badge_width = if edit.choices.iter().any(|choice| choice.badge.is_some()) {
            let text_width = edit
                .choices
                .iter()
                .filter_map(|choice| choice.badge)
                .map(|badge| format!("✓ {badge}").width())
                .max()
                .unwrap_or(0);
            let needed = text_width + 2;
            let detail_room = room.saturating_sub(2 + label_width + 2 + needed);
            if detail_room >= 24 { needed } else { 0 }
        } else {
            0
        };
        let aligned = badge_width > 0 || room >= 2 + label_width + 2 + 23;
        let start = if capacity > 0 && edit.choices.len() > capacity {
            edit.selected
                .saturating_sub(capacity.saturating_sub(1))
                .min(edit.choices.len().saturating_sub(capacity))
        } else {
            0
        };
        let first = rows.len();
        for (index, choice) in edit.choices.iter().enumerate().skip(start).take(capacity) {
            Self::push_choice_row(
                &mut rows,
                choice,
                index == edit.selected,
                label_width,
                aligned,
                badge_width,
                room,
            );
        }
        self.push_detail(&mut rows, detail, viewport);
        let hint = self.render_hint(self.detail_max.get() > 0, room);
        let height = (rows.len() as u16)
            .saturating_add(2)
            .clamp(3, area.height.max(3));
        let rect = dialog::place(area, width, height);
        let inner = dialog::frame(frame, rect, def.name, None, &hint);
        Self::clickable(
            inner,
            (start..edit.choices.len())
                .take(capacity)
                .map(|index| (first + index - start, index)),
        );
        frame.render_widget(Paragraph::new(rows), inner);
    }

    /// Makes settings clickable: the line of the dialog and the row it shows.
    fn clickable(inner: ratatui::layout::Rect, rows: impl IntoIterator<Item = (usize, usize)>) {
        for (line, row) in rows {
            let area = ratatui::layout::Rect {
                y: inner.y + line as u16,
                height: 1,
                ..inner
            };
            crate::mouse::row(area.intersection(inner), row, row);
        }
    }

    pub fn render(&self, frame: &mut Frame) {
        dialog::backdrop(frame);
        let area = frame.area();
        match &self.mode {
            Mode::Browse => self.render_browser(frame, area),
            Mode::Edit(edit) => self.render_editor(frame, area, edit),
            Mode::Models(list) => self.render_models(frame, area, list),
        }
    }
}

#[cfg(test)]
mod tests;
