//! The running subagents listed under the prompt.
//!
//! It shows the same bridge snapshot as the `/work` dashboard, read less
//! often, and only while something is running. `App` decides when it may read
//! and what opening a row does.

use super::model::{WorkCall, WorkCounts, WorkEvent, WorkSnapshot};
use super::ui::{Clock, flat, next_request_id};
use crate::{
    mouse,
    stopwatch::{format_duration, next_change},
    theme,
    transcript::truncate,
};
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

/// Rows shown at once; the rest scrolls.
const MAX_ROWS: usize = 4;
/// Columns a name may take.
const MAX_NAME: usize = 32;
/// Between reads when a subagent started, ended or got its name.
const ROSTER_INTERVAL: Duration = Duration::from_millis(200);
/// Between reads when only what a subagent is doing changed.
const ACTIVITY_INTERVAL: Duration = Duration::from_secs(1);
const RETRY: Duration = Duration::from_secs(2);

pub struct AgentList {
    pub enabled: bool,
    snapshot: Option<WorkSnapshot>,
    clock: Clock,
    pending: Option<u64>,
    /// When the next read may go out; `None` while the rows are current.
    due: Option<Instant>,
    last_read: Option<Instant>,
    /// The selected row, and its key to follow it when others come and go.
    cursor: usize,
    selected: Option<String>,
    top: usize,
    focused: bool,
    /// Where the last frame drew it; empty when it did not.
    area: Rect,
}

impl Default for AgentList {
    fn default() -> Self {
        Self {
            enabled: true,
            snapshot: None,
            clock: Clock::default(),
            pending: None,
            due: None,
            last_read: None,
            cursor: 0,
            selected: None,
            top: 0,
            focused: false,
            area: Rect::default(),
        }
    }
}

impl AgentList {
    /// Whether the list has something to show, and so needs live Work.
    pub fn wants(&self, counts: WorkCounts) -> bool {
        self.enabled && counts.subagents + counts.workflows > 0
    }

    /// Forgets the rows; the user's choice to show the list stays.
    pub fn clear(&mut self) {
        *self = Self {
            enabled: self.enabled,
            ..Self::default()
        };
    }

    /// Asks for a read as soon as one is allowed.
    pub fn refresh(&mut self, now: Instant) {
        self.due = Some(now);
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.due.filter(|_| self.pending.is_none())
    }

    pub fn tick(&mut self, now: Instant) -> Option<WorkCall> {
        self.deadline().filter(|due| now >= *due)?;
        let request_id = next_request_id();
        self.pending = Some(request_id);
        self.due = None;
        self.last_read = Some(now);
        Some(WorkCall::Snapshot {
            request_id,
            since: self.snapshot.as_ref().map(|snapshot| snapshot.revision),
        })
    }

    /// Takes in a Work event of the attached session. The dashboard's own
    /// reads count too, so the list is current when the dashboard closes.
    pub fn apply(&mut self, event: &WorkEvent, now: Instant) {
        match event {
            WorkEvent::Changed {
                revision,
                counts,
                activity,
                ..
            } => {
                let known = self.snapshot.as_ref();
                if known.is_some_and(|snapshot| *revision <= snapshot.revision) {
                    return;
                }
                let roster = !activity || known.is_none_or(|snapshot| snapshot.counts != *counts);
                let interval = if roster {
                    ROSTER_INTERVAL
                } else {
                    ACTIVITY_INTERVAL
                };
                let at = self.last_read.map_or(now, |last| last + interval);
                self.due = Some(self.due.map_or(at, |due| due.min(at)));
            }
            WorkEvent::Snapshot {
                request_id, result, ..
            } => {
                let own = self.pending == Some(*request_id);
                if own {
                    self.pending = None;
                }
                match result {
                    Ok(Some(snapshot))
                        if self
                            .snapshot
                            .as_ref()
                            .is_none_or(|known| known.revision <= snapshot.revision) =>
                    {
                        self.clock.set(snapshot.now_ms, now);
                        self.snapshot = Some(snapshot.clone());
                        self.follow_selection();
                    }
                    Err(_) if own => self.due = Some(now + RETRY),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// What opening a row needs: the roster it came from, and its clock.
    pub(super) fn roster(&self) -> Option<(&WorkSnapshot, Clock)> {
        Some((self.snapshot.as_ref()?, self.clock))
    }

    fn keys(&self) -> Vec<String> {
        let Some(snapshot) = &self.snapshot else {
            return Vec::new();
        };
        let subagents = snapshot.subagents.iter().map(|item| item.key());
        let workflows = snapshot.workflows.iter().map(|item| item.key());
        subagents
            .chain(workflows)
            .map(|key| key.as_wire())
            .collect()
    }

    fn len(&self) -> usize {
        self.snapshot.as_ref().map_or(0, |snapshot| {
            snapshot.subagents.len() + snapshot.workflows.len()
        })
    }

    /// Keeps the same subagent selected, or its place when it ended.
    fn follow_selection(&mut self) {
        let keys = self.keys();
        if let Some(index) = self
            .selected
            .as_ref()
            .and_then(|selected| keys.iter().position(|key| key == selected))
        {
            self.cursor = index;
        }
        self.cursor = self.cursor.min(keys.len().saturating_sub(1));
        self.selected = keys.into_iter().nth(self.cursor);
        self.focused &= self.selected.is_some();
        if self.focused {
            self.show_cursor();
        }
    }

    pub fn visible(&self) -> bool {
        !self.area.is_empty()
    }

    pub fn contains(&self, x: u16, y: u16) -> bool {
        self.area.contains((x, y).into())
    }

    pub fn focused(&self) -> bool {
        self.focused
    }

    /// Takes the keyboard, on the first row. False when nothing is listed.
    pub fn focus(&mut self) -> bool {
        if !self.visible() {
            return false;
        }
        self.focused = true;
        self.select(0);
        true
    }

    pub fn unfocus(&mut self) {
        self.focused = false;
    }

    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Moves the selection; false when it was already at that end.
    pub fn step(&mut self, down: bool) -> bool {
        let next = if down {
            (self.cursor + 1).min(self.len().saturating_sub(1))
        } else {
            self.cursor.saturating_sub(1)
        };
        let moved = next != self.cursor;
        self.select(next);
        moved
    }

    fn select(&mut self, index: usize) {
        self.cursor = index;
        self.selected = self.keys().into_iter().nth(index);
        self.show_cursor();
    }

    fn show_cursor(&mut self) {
        let page = usize::from(self.area.height).max(1);
        let first = (self.cursor + 1).saturating_sub(page);
        self.top = self.top.clamp(first, self.cursor);
    }

    /// Scrolls by a row; false when every row is already on screen.
    pub fn wheel(&mut self, down: bool) -> bool {
        let last_top = self.len().saturating_sub(usize::from(self.area.height));
        if last_top == 0 {
            return false;
        }
        if self.focused {
            self.step(down);
        } else if down {
            self.top = (self.top + 1).min(last_top);
        } else {
            self.top = self.top.saturating_sub(1);
        }
        true
    }

    /// Rows it takes of the `room` left on screen.
    pub fn height(&self, room: u16) -> u16 {
        if !self.enabled {
            return 0;
        }
        (self.len().min(MAX_ROWS) as u16).min(room)
    }

    /// The screen has no place for it: it cannot keep the keyboard either.
    pub fn hide(&mut self) {
        self.area = Rect::default();
        self.focused = false;
    }

    fn entries(&self, now: Instant) -> Vec<Entry> {
        let Some(snapshot) = &self.snapshot else {
            return Vec::new();
        };
        let now_ms = self.clock.ms_at(now);
        let age = |since: u64| now_ms.saturating_sub(since);
        let subagents = snapshot.subagents.iter().map(|item| Entry {
            key: item.key().as_wire(),
            name: flat(item.name()),
            elapsed: format_duration(age(item.started_at_ms)),
            changes_in: next_change(age(item.started_at_ms)),
            doing: item.activity.as_ref().map_or_else(String::new, |activity| {
                let word = activity.word.label();
                match activity.title.as_deref().map(flat) {
                    Some(title) if !title.is_empty() => format!("{word} {title}"),
                    _ => word.to_owned(),
                }
            }),
            busy: item.busy,
        });
        let workflows = snapshot.workflows.iter().map(|item| Entry {
            key: item.key().as_wire(),
            name: flat(&item.label),
            elapsed: format_duration(age(item.started_at_ms)),
            changes_in: next_change(age(item.started_at_ms)),
            doing: format!("Workflow, {} active", item.members_active),
            busy: item.members_executing > 0,
        });
        subagents.chain(workflows).collect()
    }

    /// Name, elapsed time and activity in columns. The footer above already
    /// says that these run and how many, so the rows carry no marks: a name
    /// is dim while its subagent waits. Returns when a time shown changes next.
    pub fn render(&mut self, frame: &mut Frame, area: Rect, now: Instant) -> Option<Instant> {
        // The marker lines up with the prompt's, the names with its text.
        let body = Rect {
            x: area.x + 2.min(area.width),
            width: area.width.saturating_sub(4),
            ..area
        };
        if body.is_empty() {
            self.hide();
            return None;
        }
        self.area = area;
        let t = theme::get();
        let entries = self.entries(now);
        let page = usize::from(area.height);
        self.top = self.top.min(entries.len().saturating_sub(page));
        if self.focused {
            // The list may have fewer rows than when the selection moved.
            self.show_cursor();
        }
        let width = usize::from(body.width);
        // Over every row, so that scrolling moves no column.
        let widest = |text: fn(&Entry) -> &str| {
            let widths = entries.iter().map(|entry| text(entry).width());
            widths.max().unwrap_or(0)
        };
        let names = widest(|entry| &entry.name).min(MAX_NAME).min(width / 2);
        let times = widest(|entry| &entry.elapsed);
        for (line, entry) in entries.iter().skip(self.top).take(page).enumerate() {
            let selected = self.focused && self.top + line == self.cursor;
            let mut room = width;
            let mut cell = |text: String, style| {
                let text = truncate(&text, room);
                room -= text.width();
                Span::styled(text, style)
            };
            let marker = cell(if selected { "› " } else { "  " }.into(), t.accent());
            let name = truncate(&entry.name, names);
            let gap = " ".repeat(names - name.width());
            let name_style = if entry.busy { t.text() } else { t.muted() };
            let name = cell(name + &gap, name_style);
            let elapsed = cell(format!("  {:>times$}", entry.elapsed), t.muted());
            let doing_style = if entry.busy { t.subdued() } else { t.muted() };
            let doing = cell(format!("  {}", entry.doing), doing_style);
            let fill = Span::raw(" ".repeat(room));
            let mut line_shown = Line::from(vec![marker, name, elapsed, doing, fill]);
            if selected {
                for span in &mut line_shown.spans {
                    span.style = t.selection_on(span.style);
                }
                line_shown.spans[1].style = t.selection_primary();
            }
            let y = area.y + line as u16;
            frame.render_widget(
                line_shown,
                Rect {
                    y,
                    height: 1,
                    ..body
                },
            );
            mouse::target(
                Rect {
                    y,
                    height: 1,
                    ..area
                },
                mouse::Target::Agent(entry.key.clone()),
            );
        }
        let shown = entries.iter().skip(self.top).take(page);
        let changes_in = shown.map(|entry| entry.changes_in).min()?;
        // The marker, the names and two gaps come before and between them.
        (4 + names + times <= width)
            .then(|| now.checked_add(Duration::from_millis(changes_in)))
            .flatten()
    }
}

/// One row as shown.
struct Entry {
    key: String,
    name: String,
    elapsed: String,
    /// Milliseconds until `elapsed` reads differently.
    changes_in: u64,
    doing: String,
    busy: bool,
}
