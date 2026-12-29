use crate::{
    composer::Composer,
    inspection::Inspection,
    picker::{Choice, Picker},
    prompt_history::Prompt,
    provider_editor::ProviderEditor,
    review_ui::Review,
    settings_ui::SettingsUi,
    theme,
    transcript::truncate,
    transport::PermissionPreset,
    work::ui::WorkUi,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::UnicodeWidthStr;

pub const SHORTCUTS: [(&str, &str); 23] = [
    ("enter", "send prompt"),
    ("shift+enter · ctrl+j", "new line"),
    ("↑ · ↓", "move between lines, then prompt history"),
    ("ctrl+r", "search prompt history"),
    ("/", "commands and skills"),
    ("@", "files"),
    ("!", "run a shell command"),
    ("ctrl+g · ctrl+p", "edit in $EDITOR · edit a paste"),
    ("ctrl+v", "paste clipboard image or text"),
    ("ctrl+s", "stash prompt · restore it"),
    ("shift+tab", "cycle reasoning effort"),
    ("alt+g", "toggle plan mode"),
    ("alt+p", "cycle permission preset"),
    (
        "pgup · pgdn",
        "scroll transcript · shift-drag to select/copy",
    ),
    ("ctrl+t", "find a tool result or run and toggle it"),
    ("ctrl+f", "find text in the recent transcript (/find)"),
    ("ctrl+o", "toggle detailed view (/view)"),
    ("ctrl+home · ctrl+end", "jump to top · back to live"),
    ("ctrl+← · ctrl+→", "move by word"),
    (
        "ctrl+w · ctrl+u · ctrl+k",
        "delete word · to line start · to line end",
    ),
    ("esc", "interrupt · close dialog · twice to clear prompt"),
    ("ctrl+c", "copy · interrupt · clear prompt · twice to quit"),
    ("ctrl+d", "delete next · press twice to quit"),
];

/// How one `/context` dashboard row is presented.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextRowKind {
    /// A muted label above a normal value (measured sample, window, composition).
    Labeled,
    /// The accent headline value (estimate occupancy).
    Headline,
    /// A muted caveat/warning without a label.
    Note,
}

/// One row of the `/context` dashboard, styled like the sessions picker's
/// stacked rows: a muted label on its own line and the value beneath it, so
/// long text wraps over the full width instead of running into the label on
/// one crowded line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextRow {
    pub label: String,
    pub value: String,
    pub kind: ContextRowKind,
}

impl ContextRow {
    /// A labelled value row in the normal text tone.
    pub fn labeled(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            kind: ContextRowKind::Labeled,
        }
    }

    /// The headline occupancy row, drawn in the accent colour.
    pub fn headline(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            kind: ContextRowKind::Headline,
        }
    }

    /// A muted caveat line with no label.
    pub fn note(note: impl Into<String>) -> Self {
        Self {
            label: String::new(),
            value: note.into(),
            kind: ContextRowKind::Note,
        }
    }
}

/// The `/context` dashboard's content as structured rows instead of one flat
/// text blob; owners keep every state's wording and caveats.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContextView {
    pub rows: Vec<ContextRow>,
}

impl ContextView {
    /// A single labelled value row in the normal text tone.
    pub fn row(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            rows: vec![ContextRow::labeled(label, value)],
        }
    }

    /// A single headline row, drawn in the accent colour.
    pub fn headline(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            rows: vec![ContextRow::headline(label, value)],
        }
    }

    pub fn push(mut self, row: ContextRow) -> Self {
        self.rows.push(row);
        self
    }

    /// Appends a muted caveat line with no label.
    pub fn note(&mut self, note: impl Into<String>) {
        self.rows.push(ContextRow::note(note));
    }

    /// Inserts a muted status/caveat line before the rows unless the same note
    /// is already present, so pending refresh status stays visible on the first
    /// frame even when the content scrolls.
    pub fn note_first_once(&mut self, note: impl Into<String>) {
        let note = note.into();
        if !self
            .rows
            .iter()
            .any(|row| row.kind == ContextRowKind::Note && row.value == note)
        {
            self.rows.insert(0, ContextRow::note(note));
        }
    }

    /// Display rows inside a `room`-wide dialog. Labelled and headline values
    /// wrap with a hanging indent; notes wrap muted across the full width.
    /// The modal sizes its dialog height from this layout.
    pub fn layout(&self, room: usize) -> Vec<Line<'static>> {
        let room = room.max(1);
        let mut rows = Vec::new();
        for row in &self.rows {
            match row.kind {
                ContextRowKind::Note => {
                    if !row.value.is_empty() {
                        rows.extend(crate::wrap::wrap(
                            &[Span::styled(row.value.clone(), theme::get().muted())],
                            room,
                            &[],
                            &[],
                        ));
                    }
                }
                ContextRowKind::Labeled | ContextRowKind::Headline => {
                    if !row.label.is_empty() {
                        rows.push(Line::styled(row.label.clone(), theme::get().muted()));
                    }
                    if row.value.is_empty() {
                        continue;
                    }
                    let style = if row.kind == ContextRowKind::Headline {
                        theme::get().accent()
                    } else {
                        theme::get().text()
                    };
                    rows.extend(crate::wrap::wrap(
                        &[Span::styled(row.value.clone(), style)],
                        room,
                        &[Span::raw("  ")],
                        &[Span::raw("  ")],
                    ));
                }
            }
        }
        rows
    }

    /// Every row's text joined with newlines, for owners that only need the
    /// content (and tests that assert on wording, not layout).
    #[cfg(test)]
    pub fn text(&self) -> String {
        self.rows
            .iter()
            .map(|row| {
                if row.label.is_empty() {
                    row.value.clone()
                } else {
                    format!("{} {}", row.label, row.value)
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub enum Modal {
    History {
        query: Composer,
        selected: usize,
    },
    Help,
    /// Read-only context estimate and composition with its transient scroll
    /// and last rendered viewport height (for page keys).
    Context {
        /// The read that fills it when it is about a subagent.
        agent_request_id: Option<u64>,
        view: ContextView,
        scroll: usize,
        page: usize,
    },
    /// Read-only cumulative prompt-cache usage with its transient scroll and
    /// last rendered viewport height (for page keys).
    Cache {
        /// As for `Context`.
        agent_request_id: Option<u64>,
        view: ContextView,
        scroll: usize,
        page: usize,
    },
    /// `App::paste_editor` is open; it holds the panel.
    PasteEditor,
    Conflict {
        session: String,
        message: String,
        previous: Option<Box<Modal>>,
        /// Startup detected a Herdr pane; presentation only.
        in_herdr: bool,
    },
    Review(Review),
    Work(Box<WorkUi>),
    /// Docked read-only snapshot for `/todos`, `/usage` or `/session`.
    Inspection(Inspection),
    Picker {
        picker: Box<Picker>,
        kind: PickerKind,
    },
    /// The Sessions picker: roots plus, when drilled in, one root's flat
    /// descendants. Both pickers live in the modal so the exact filters and
    /// selections survive a conflict/rollback restore.
    Sessions(Box<SessionsModal>),
    PermissionRead {
        request_id: u64,
        target: String,
    },
    /// Create or edit one custom provider.
    ProviderEditor(Box<ProviderEditor>),
    /// Native reviewed Harness settings browser and value selector.
    Settings(Box<SettingsUi>),
    /// Masked entry of an API key for `provider`.
    Secret {
        provider: String,
        reference: String,
        /// Other providers that read this key.
        shared_with: Vec<String>,
        input: Composer,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum PickerKind {
    ToolOutputs,
    ToolRuns,
    Providers,
    /// Actions for one provider.
    ProviderActions(String),
    Models,
    Context,
    Cache,
    Efforts,
    /// The models a subagent could run on, by its session id.
    AgentModels(String),
    /// The efforts of the model a subagent runs on.
    AgentEfforts {
        child_id: String,
        route: String,
    },
    ThinkingModes,
    DisplayModes,
    Skills,
    EnterModes,
    Permissions {
        request_id: u64,
        revision: String,
        current: String,
        options: Vec<PermissionPreset>,
    },
    /// Palettes; moving through the list previews them live.
    Themes {
        previous: theme::Palette,
    },
}

/// The Sessions modal view model: the root picker and, while drilled into a
/// root, its descendant picker. Derived from [`crate::transport::SessionCatalog`]
/// without keeping a second catalog.
pub struct SessionsModal {
    pub root: Picker,
    pub child: Option<SessionChildPicker>,
    /// The user moved, typed or drilled into the root picker; a provisional
    /// initial highlight may follow refreshed data only until then.
    pub root_touched: bool,
}

pub struct SessionChildPicker {
    pub root_id: String,
    pub picker: Picker,
}

impl SessionsModal {
    pub fn new(root: Picker) -> Self {
        Self {
            root,
            child: None,
            root_touched: false,
        }
    }

    pub fn active(&self) -> &Picker {
        match &self.child {
            Some(child) => &child.picker,
            None => &self.root,
        }
    }

    pub fn paste(&mut self, text: &str) {
        match &mut self.child {
            Some(child) => child.picker.paste(text),
            None => {
                self.root.paste(text);
                self.root_touched = true;
            }
        }
    }
}

pub enum Action {
    Stay,
    Close,
    /// Show the history entry at this position in the composer.
    Recall(usize),
    Picked(PickerKind, String),
    RetryConflict(String),
    Secret {
        provider: String,
        key: String,
        shared_with: Vec<String>,
    },
}

/// Apply a standard read-only scroll key with the given page size. Returns
/// whether the key was consumed.
fn scroll_key(code: KeyCode, scroll: &mut usize, page: usize) -> bool {
    let page = page.max(1);
    match code {
        KeyCode::Up => *scroll = scroll.saturating_sub(1),
        KeyCode::Down => *scroll = scroll.saturating_add(1),
        KeyCode::PageUp => *scroll = scroll.saturating_sub(page),
        KeyCode::PageDown => *scroll = scroll.saturating_add(page),
        KeyCode::Home => *scroll = 0,
        KeyCode::End => *scroll = usize::MAX,
        _ => return false,
    }
    true
}

impl Modal {
    pub fn history() -> Self {
        Self::History {
            query: Composer::default(),
            selected: 0,
        }
    }

    /// The main agent's `/context`. Its reads and model changes reach the
    /// dialog only through this, so a subagent's is left alone.
    pub fn main_context(&mut self) -> Option<&mut ContextView> {
        match self {
            Self::Context {
                agent_request_id: None,
                view,
                ..
            } => Some(view),
            _ => None,
        }
    }

    /// The main agent's `/cache`, as `main_context`.
    pub fn main_cache(&mut self) -> Option<&mut ContextView> {
        match self {
            Self::Cache {
                agent_request_id: None,
                view,
                ..
            } => Some(view),
            _ => None,
        }
    }

    pub fn is_main_cache(&self) -> bool {
        matches!(
            self,
            Self::Cache {
                agent_request_id: None,
                ..
            }
        )
    }

    /// The `/context` or `/cache` of a subagent that `request` fills.
    pub fn agent_dashboard(&mut self, request: u64) -> Option<&mut ContextView> {
        match self {
            Self::Context {
                agent_request_id,
                view,
                ..
            }
            | Self::Cache {
                agent_request_id,
                view,
                ..
            } if *agent_request_id == Some(request) => Some(view),
            _ => None,
        }
    }

    /// Whether this is about a subagent, and goes with its conversation.
    pub fn about_agent(&self) -> bool {
        match self {
            Self::Context {
                agent_request_id, ..
            }
            | Self::Cache {
                agent_request_id, ..
            } => agent_request_id.is_some(),
            Self::Inspection(panel) => panel.about_agent(),
            Self::Picker { kind, .. } => matches!(
                kind,
                PickerKind::AgentModels(_) | PickerKind::AgentEfforts { .. }
            ),
            _ => false,
        }
    }

    /// The picker this dialog is showing, if it is one.
    pub fn list(&mut self) -> Option<&mut Picker> {
        match self {
            Self::Picker { picker, .. } => Some(picker),
            Self::Sessions(view) => Some(match &mut view.child {
                Some(child) => &mut child.picker,
                None => &mut view.root,
            }),
            Self::Review(review) => review.list(),
            Self::ProviderEditor(editor) => editor.list(),
            _ => None,
        }
    }

    /// Moves to clicked row `index`. True when Enter should follow; a text
    /// field only takes the focus.
    pub fn select_row(&mut self, index: usize) -> bool {
        if let Self::Sessions(view) = self
            && view.child.is_none()
        {
            view.root_touched = true;
        }
        if let Some(list) = self.list() {
            list.select_row(index);
            return true;
        }
        match self {
            Self::History { selected, .. } => *selected = index,
            // `App` has what its rows stand for.
            Self::Work(_) => return false,
            Self::ProviderEditor(editor) => return editor.select_row(index),
            Self::Settings(ui) => ui.select_row(index),
            _ => return false,
        }
        true
    }

    pub fn paste(&mut self, text: &str) {
        match self {
            Self::History { query, selected } => {
                query.paste(&crate::display::modal(text).replace('\n', " "));
                *selected = 0;
            }
            Self::PermissionRead { .. } => {}
            Self::Picker { picker, .. } => picker.paste(text),
            Self::Sessions(view) => view.paste(text),
            Self::Review(review) => review.paste(text),
            Self::Work(_) | Self::Inspection(_) => {}
            Self::ProviderEditor(editor) => editor.paste(text),
            Self::Settings(ui) => ui.paste(text),
            Self::Secret { input, .. } => input.paste(text.trim()),
            Self::Help
            | Self::Context { .. }
            | Self::Cache { .. }
            | Self::PasteEditor
            | Self::Conflict { .. } => {}
        }
    }

    pub fn key(&mut self, key: KeyEvent, history: &[Prompt]) -> Action {
        if matches!(
            self,
            Self::Review(_)
                | Self::Work(_)
                | Self::ProviderEditor(_)
                | Self::Settings(_)
                | Self::Sessions(_)
                | Self::PasteEditor
        ) {
            unreachable!("delegated modal keys are routed by the app")
        }
        if key.code == KeyCode::Esc {
            return Action::Close;
        }
        match self {
            Self::Inspection(panel) => {
                match key.code {
                    KeyCode::Up => panel.scroll_by(-1),
                    KeyCode::Down => panel.scroll_by(1),
                    KeyCode::PageUp => panel.page(true),
                    KeyCode::PageDown => panel.page(false),
                    KeyCode::Home => panel.scroll_top(),
                    KeyCode::End => panel.scroll_end(),
                    _ => {}
                }
                Action::Stay
            }
            Self::Conflict { session, .. } => match key.code {
                KeyCode::Enter => Action::RetryConflict(session.clone()),
                _ => Action::Stay,
            },
            Self::PermissionRead { .. } => Action::Stay,
            Self::Picker { picker, kind } => match picker.key(key) {
                Choice::Stay => Action::Stay,
                Choice::Close => Action::Close,
                Choice::Chose(value) => Action::Picked(kind.clone(), value),
            },
            Self::Secret {
                provider,
                input,
                shared_with,
                ..
            } => match key.code {
                KeyCode::Enter if !input.text().trim().is_empty() => Action::Secret {
                    provider: provider.clone(),
                    key: input.text().trim().to_owned(),
                    shared_with: shared_with.clone(),
                },
                KeyCode::Backspace => {
                    input.backspace();
                    Action::Stay
                }
                KeyCode::Char(ch)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    input.insert(ch);
                    Action::Stay
                }
                _ => Action::Stay,
            },
            Self::Help => match key.code {
                KeyCode::Enter | KeyCode::Char('q') => Action::Close,
                _ => Action::Stay,
            },
            Self::Context { scroll, page, .. } | Self::Cache { scroll, page, .. } => {
                if scroll_key(key.code, scroll, *page) {
                    Action::Stay
                } else {
                    match key.code {
                        KeyCode::Enter | KeyCode::Char('q') => Action::Close,
                        _ => Action::Stay,
                    }
                }
            }
            Self::History { query, selected } => {
                let count = matches(history, query.text()).count();
                match key.code {
                    KeyCode::Enter | KeyCode::Tab => {
                        return matches(history, query.text())
                            .nth(*selected)
                            .map_or(Action::Stay, |(index, _)| Action::Recall(index));
                    }
                    KeyCode::Up => *selected = selected.saturating_sub(1),
                    KeyCode::Down => *selected = (*selected + 1).min(count.saturating_sub(1)),
                    KeyCode::Char('r') if key.modifiers == KeyModifiers::CONTROL => {
                        *selected = (*selected + 1).min(count.saturating_sub(1));
                    }
                    KeyCode::Backspace => {
                        query.backspace();
                        *selected = 0;
                    }
                    KeyCode::Char(ch)
                        if !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                    {
                        query.insert(ch);
                        *selected = 0;
                    }
                    _ => {}
                }
                Action::Stay
            }
            Self::Review(_)
            | Self::Work(_)
            | Self::ProviderEditor(_)
            | Self::Settings(_)
            | Self::Sessions(_)
            | Self::PasteEditor => unreachable!("delegated modal keys are routed by the app"),
        }
    }

    #[cfg(test)]
    pub fn render(&mut self, frame: &mut Frame, history: &[Prompt]) {
        self.render_at(frame, frame.area(), history);
    }

    /// Draws the open dialog. `dock` is the transcript's area, where quick
    /// choices sit directly above the composer.
    pub fn render_at(&mut self, frame: &mut Frame, dock: Rect, history: &[Prompt]) {
        let standard = match self {
            // `App`'s work store has what they show.
            Self::Work(_) => return,
            Self::Context {
                view, scroll, page, ..
            } => {
                render_dashboard(frame, " Context ", view, scroll, page);
                return;
            }
            Self::Cache {
                view, scroll, page, ..
            } => {
                render_dashboard(frame, " Cache ", view, scroll, page);
                return;
            }
            // Explicit invocations perform the same read, but never open a list.
            Self::PermissionRead { .. } => return,
            // The main view layout draws these.
            Self::Inspection(_) | Self::PasteEditor => return,
            Self::Picker { picker, .. } => {
                picker.render_in(frame, dock);
                return;
            }
            Self::Sessions(view) => {
                view.active().render_in(frame, dock);
                return;
            }
            Self::Review(review) => {
                review.render(frame);
                return;
            }
            Self::ProviderEditor(editor) => {
                editor.render(frame);
                return;
            }
            Self::Settings(ui) => {
                ui.render(frame);
                return;
            }
            Self::Conflict {
                session,
                message,
                in_herdr,
                ..
            } => StandardModal::Conflict {
                session,
                message,
                in_herdr: *in_herdr,
            },
            Self::Secret {
                provider,
                reference,
                shared_with,
                input,
            } => StandardModal::Secret {
                provider,
                reference,
                shared_with,
                input,
            },
            Self::Help => StandardModal::Help,
            Self::History { query, selected } => StandardModal::History {
                query,
                selected: *selected,
            },
        };
        let t = theme::get();
        let (title, height, width, hint) = match &standard {
            StandardModal::Conflict { in_herdr, .. } => (
                " Session in use ",
                if *in_herdr { 10 } else { 8 },
                76,
                "enter retry · esc cancel",
            ),
            StandardModal::Secret { .. } => (" API key ", 6, 76, "enter save · esc cancel"),
            StandardModal::Help => (
                " Keyboard shortcuts ",
                SHORTCUTS.len() as u16 + 2,
                76,
                "esc close",
            ),
            StandardModal::History { query, .. } => {
                let entries = matches(history, query.text()).count().max(1);
                (
                    " Prompt history ",
                    entries.min(10) as u16 + 4,
                    76,
                    "↑↓ select · enter/tab recall · esc cancel",
                )
            }
        };
        // A recalled prompt lands in the composer, so its list opens right
        // above it, like the other quick choices.
        let popup = if matches!(standard, StandardModal::History { .. })
            && dock.height >= crate::picker::Picker::MIN_DOCK
        {
            crate::dialog::dock(dock, height)
        } else {
            crate::dialog::backdrop(frame);
            let area = frame.area();
            let width = area.width.saturating_sub(2).min(width).max(1);
            crate::dialog::place(area, width, height)
        };
        let inner = crate::dialog::frame(frame, popup, title, None, hint);
        let room = usize::from(inner.width);
        let budget = usize::from(inner.height);
        let mut rows = Vec::new();
        match standard {
            StandardModal::Conflict {
                session,
                message,
                in_herdr,
            } => {
                rows.push(Line::from(vec![
                    Span::styled("Session ", t.text()),
                    Span::styled(truncate(session, room.saturating_sub(20)), t.accent()),
                    Span::styled(" is in use.", t.text()),
                ]));
                rows.push(Line::styled(truncate(message, room), t.subdued()));
                rows.push(Line::raw(truncate(
                    "Another Harness holds this session, even if it switched away.",
                    room,
                )));
                rows.push(Line::raw(truncate(
                    "Return there, or quit that frontend when safe, then retry.",
                    room,
                )));
                rows.push(Line::styled(
                    truncate(
                        "Quitting it also ends its other open roots and unsent drafts.",
                        room,
                    ),
                    t.muted(),
                ));
                if in_herdr {
                    rows.push(Line::styled(
                        truncate("Herdr: Ctrl+B, then g to find panes (default).", room),
                        t.muted(),
                    ));
                    rows.push(Line::styled(
                        truncate("Detaching keeps them running.", room),
                        t.muted(),
                    ));
                    rows.push(Line::styled(
                        truncate(
                            "Go To focuses terminals; it does not guarantee the owner.",
                            room,
                        ),
                        t.muted(),
                    ));
                } else {
                    rows.push(Line::styled(
                        truncate(
                            "Using tmux? Run tmux ls on the launch host and reattach.",
                            room,
                        ),
                        t.muted(),
                    ));
                }
            }
            StandardModal::Secret {
                provider,
                reference,
                shared_with,
                input,
            } => {
                rows.push(Line::from(vec![
                    Span::raw("Key for "),
                    Span::styled(provider, t.accent()),
                    Span::styled(format!(", stored as {reference}"), t.subdued()),
                ]));
                rows.push(Line::default());
                let dots = "•".repeat(input.text().chars().count().min(room.saturating_sub(4)));
                frame.set_cursor_position((inner.x + 2 + dots.chars().count() as u16, inner.y + 2));
                rows.push(Line::from(vec![
                    Span::styled("› ", t.accent()),
                    Span::raw(dots),
                ]));
                let (note, style) = if shared_with.is_empty() {
                    (
                        "The key goes only to Harness's credential store.".to_owned(),
                        t.muted(),
                    )
                } else {
                    let others = shared_with.join(", ");
                    (
                        format!("{others} will use this key too."),
                        ratatui::style::Style::new().fg(t.warn),
                    )
                };
                rows.push(Line::styled(truncate(&note, room), style));
            }
            StandardModal::Help => {
                let keys = SHORTCUTS
                    .iter()
                    .map(|(key, _)| key.width())
                    .max()
                    .unwrap_or(0);
                for (key, description) in SHORTCUTS {
                    rows.push(Line::from(vec![
                        Span::styled(format!("{key:<keys$}"), t.accent()),
                        Span::raw("  "),
                        Span::styled(
                            truncate(description, room.saturating_sub(keys + 2)),
                            t.subdued(),
                        ),
                    ]));
                }
            }
            StandardModal::History { query, selected } => {
                let (text, cursor) = if query.is_empty() {
                    (Span::styled("Search prompts…", t.muted()), 0)
                } else {
                    let (shown, width) = query.search_window(room.saturating_sub(2));
                    (Span::raw(shown), width)
                };
                rows.push(Line::from(vec![Span::styled("⌕ ", t.accent()), text]));
                if inner.width > 2 && inner.height > 0 {
                    frame.set_cursor_position((inner.x + 2 + cursor as u16, inner.y));
                }
                rows.push(Line::styled("─".repeat(room), t.chrome()));
                let entries: Vec<_> = matches(history, query.text())
                    .map(|(_, entry)| entry.text())
                    .collect();
                let visible = budget.saturating_sub(2);
                if entries.is_empty() {
                    rows.push(Line::styled("  No matching prompts", t.subdued()));
                }
                let start = selected.saturating_sub(visible.saturating_sub(1));
                for (index, entry) in entries.iter().enumerate().skip(start).take(visible) {
                    crate::mouse::row(
                        Rect::new(inner.x, inner.y + rows.len() as u16, inner.width, 1),
                        index,
                        entry,
                    );
                    let flat = crate::display::modal(entry).replace('\n', "; ");
                    let label_room = room.saturating_sub(2);
                    let label = truncate(&flat, label_room);
                    rows.push(if index == selected {
                        Line::from(vec![
                            Span::styled("▌ ", t.selection_marker()),
                            Span::styled(
                                format!(
                                    "{label}{}",
                                    " ".repeat(label_room.saturating_sub(label.width()))
                                ),
                                t.selection_primary(),
                            ),
                        ])
                    } else {
                        Line::from(format!("  {label}"))
                    });
                }
            }
        }
        rows.truncate(budget);
        frame.render_widget(Paragraph::new(rows), inner);
    }
}

enum StandardModal<'a> {
    Conflict {
        session: &'a str,
        message: &'a str,
        in_herdr: bool,
    },
    Secret {
        provider: &'a str,
        reference: &'a str,
        shared_with: &'a [String],
        input: &'a Composer,
    },
    Help,
    History {
        query: &'a Composer,
        selected: usize,
    },
}

/// Draw a `/context` or `/cache` dashboard in its single render path. The
/// dialog grows with its wrapped rows; when the terminal is shorter than the
/// content, the rows scroll and the border shows the visible range and scroll
/// keys so caveats cannot be clipped without a way to reach them.
fn render_dashboard(
    frame: &mut Frame,
    title: &str,
    view: &ContextView,
    scroll: &mut usize,
    page: &mut usize,
) {
    let area = frame.area();
    let width = area.width.saturating_sub(2).clamp(1, 76);
    let room = usize::from(width.saturating_sub(4));
    let rows = view.layout(room);
    let total = rows.len();
    let height = (total.min(usize::from(u16::MAX)) as u16)
        .saturating_add(2)
        .min(area.height.max(3));
    let popup = crate::dialog::place(area, width, height);
    let budget = usize::from(popup.height.saturating_sub(2));
    *page = budget.max(1);
    let max_scroll = total.saturating_sub(budget);
    *scroll = (*scroll).min(max_scroll);
    let start = *scroll;
    let end = start.saturating_add(budget).min(total);
    let counter = (max_scroll > 0).then(|| {
        if budget == 0 {
            format!("{total} lines")
        } else {
            let range = format!("{}-{}/{}", start + 1, end, total);
            let compact = format!("{end}/{total}");
            let remaining = room.saturating_sub(title.width());
            if range.width() + 2 <= remaining {
                range
            } else {
                compact
            }
        }
    });
    let hint = if max_scroll == 0 {
        "esc close"
    } else if width >= 29 {
        "esc close · ↑↓ scroll"
    } else {
        "esc close · ↑↓"
    };
    let visible: Vec<_> = rows
        .into_iter()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect();
    crate::dialog::backdrop(frame);
    let inner = crate::dialog::frame(frame, popup, title, counter.as_deref(), hint);
    frame.render_widget(Paragraph::new(visible), inner);
}

/// Entries that contain `query`, also inside their pasted blocks, newest
/// first and with their position in `history`.
fn matches<'a>(history: &'a [Prompt], query: &str) -> impl Iterator<Item = (usize, &'a Prompt)> {
    let query = query.to_lowercase();
    history
        .iter()
        .enumerate()
        .rev()
        .filter(move |(_, entry)| entry.text().to_lowercase().contains(&query))
}

#[cfg(test)]
mod tests;
