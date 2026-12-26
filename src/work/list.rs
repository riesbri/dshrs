//! The running subagents listed under the prompt, with the main agent first.
//!
//! It draws the shared `WorkStore` and owns only what is selected. `App`
//! decides what opening or stopping a row does.

use super::conversation::Target;
use super::flat;
use super::model::{
    OtherSubagent, Outcome, SubagentItem, WorkCounts, WorkKey, WorkflowItem, WorkflowMember,
};
use super::store::WorkStore;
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
use std::collections::HashSet;
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

/// Rows shown at once; the rest scrolls.
const MAX_ROWS: usize = 5;
/// Columns a name may take.
const MAX_NAME: usize = 32;
/// How long a subagent that did not finish its work stays listed.
const LINGER_MS: u64 = 30_000;
const MAIN: &str = "main";

/// What Enter or a click on a row does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Open {
    /// Back to the main agent's conversation.
    Main,
    Agent(Target),
    /// It runs outside Harness, which has no conversation to show.
    External,
    /// Shows or hides the agents of this workflow.
    Workflow(String),
}

/// What can be stopped by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    Subagent(String),
    Workflow(String),
}

struct Row {
    key: String,
    name: String,
    /// When it started, and when it ended if it did.
    time: Option<(u64, Option<u64>)>,
    doing: String,
    busy: bool,
    failed: bool,
    nested: bool,
    open: Open,
    stop: Option<Stop>,
}

pub struct AgentList {
    pub enabled: bool,
    rows: Vec<Row>,
    /// Workflows whose agents are listed under them.
    expanded: HashSet<String>,
    /// The row of the conversation on screen.
    shown: usize,
    /// When a row that only lingers goes.
    expires: Option<Instant>,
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
            rows: Vec::new(),
            expanded: HashSet::new(),
            shown: 0,
            expires: None,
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
        self.enabled && (counts.subagents + counts.workflows > 0 || !self.rows.is_empty())
    }

    /// Forgets the rows; the user's choice to show the list stays.
    pub fn clear(&mut self) {
        *self = Self {
            enabled: self.enabled,
            ..Self::default()
        };
    }

    /// Lists what `work` has now. `viewed` is the subagent whose conversation
    /// is on screen: it keeps its row after it ended.
    pub fn sync(&mut self, work: &WorkStore, viewed: Option<&Target>, now: Instant) {
        self.rows.clear();
        self.expires = None;
        if self.enabled {
            self.list(work, viewed, now);
        }
        let shown = |row: &Row| matches!((&row.open, viewed), (Open::Agent(target), Some(viewed)) if target.child_id == viewed.child_id);
        self.shown = self.rows.iter().position(shown).unwrap_or(0);
        self.follow_selection();
    }

    fn list(&mut self, work: &WorkStore, viewed: Option<&Target>, now: Instant) {
        let Some(snapshot) = work.snapshot() else {
            return;
        };
        let mut rows: Vec<Row> = snapshot.subagents.iter().map(subagent_row).collect();
        for flow in &snapshot.workflows {
            rows.push(workflow_row(flow));
            let expanded = self.expanded.contains(&flow.id);
            rows.extend(
                flow.members
                    .iter()
                    .filter(|member| {
                        expanded && member.outcome.is_none()
                            || viewed.is_some_and(|viewed| viewed.child_id == member.child_id)
                    })
                    .map(|member| member_row(flow, member)),
            );
        }
        let now_ms = work.ms_at(now);
        for other in &snapshot.others {
            let failed = other
                .ended
                .as_ref()
                .filter(|ended| ended.outcome != Outcome::Completed)
                .filter(|_| other.depth <= 1 && other.workflow_id.is_none());
            let gone_at = failed.map(|ended| ended.ended_at_ms + LINGER_MS);
            let lingers = gone_at.filter(|at| now_ms < *at);
            if let Some(at) = lingers.and_then(|at| work.instant_of(at)) {
                self.expires = Some(self.expires.map_or(at, |known| known.min(at)));
            }
            let listed = viewed.is_some_and(|viewed| viewed.child_id == other.id)
                && rows.iter().all(|row| !opens(row, &other.id));
            if lingers.is_some() || listed {
                rows.push(other_row(other));
            }
        }
        // One that is no longer known at all is still on screen.
        if let Some(viewed) = viewed
            && rows.iter().all(|row| !opens(row, &viewed.child_id))
        {
            rows.push(Row {
                doing: "Finished".into(),
                open: Open::Agent(viewed.clone()),
                ..Row::new(
                    WorkKey::other_subagent(&viewed.child_id).as_wire(),
                    &viewed.name,
                )
            });
        }
        if !rows.is_empty() {
            rows.insert(0, Row::new(MAIN.into(), MAIN));
        }
        self.rows = rows;
    }

    /// When a row goes by itself.
    pub fn deadline(&self) -> Option<Instant> {
        self.expires
    }

    /// Shows or hides the agents of a workflow at the next `sync`.
    pub fn toggle(&mut self, workflow: &str) {
        if !self.expanded.remove(workflow) {
            self.expanded.insert(workflow.to_owned());
        }
    }

    /// Keeps the same subagent selected, or its place when it ended.
    fn follow_selection(&mut self) {
        if let Some(index) = self
            .selected
            .as_ref()
            .and_then(|selected| self.rows.iter().position(|row| row.key == *selected))
        {
            self.cursor = index;
        }
        self.cursor = self.cursor.min(self.rows.len().saturating_sub(1));
        self.selected = self.rows.get(self.cursor).map(|row| row.key.clone());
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

    /// Takes the keyboard, on the conversation shown or else the first
    /// subagent. False when nothing is listed.
    pub fn focus(&mut self) -> bool {
        if !self.visible() || self.rows.is_empty() {
            return false;
        }
        self.focused = true;
        self.select(self.shown.max(1).min(self.rows.len() - 1));
        true
    }

    pub fn unfocus(&mut self) {
        self.focused = false;
    }

    /// The selected row's key, name and what stops it.
    pub fn selected_stop(&self) -> Option<(&str, &str, &Stop)> {
        let row = self.rows.get(self.cursor).filter(|_| self.focused)?;
        Some((&row.key, &row.name, row.stop.as_ref()?))
    }

    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// What opening the row `key` does.
    pub fn open(&self, key: &str) -> Option<Open> {
        let row = self.rows.iter().find(|row| row.key == key)?;
        Some(row.open.clone())
    }

    /// Moves the selection; false when it was already at that end.
    pub fn step(&mut self, down: bool) -> bool {
        let next = if down {
            (self.cursor + 1).min(self.rows.len().saturating_sub(1))
        } else {
            self.cursor.saturating_sub(1)
        };
        let moved = next != self.cursor;
        self.select(next);
        moved
    }

    fn select(&mut self, index: usize) {
        self.cursor = index;
        self.selected = self.rows.get(index).map(|row| row.key.clone());
        self.show_cursor();
    }

    fn show_cursor(&mut self) {
        let page = usize::from(self.area.height).max(1);
        let first = (self.cursor + 1).saturating_sub(page);
        self.top = self.top.clamp(first, self.cursor);
    }

    /// Scrolls by a row; false when every row is already on screen.
    pub fn wheel(&mut self, down: bool) -> bool {
        let last_top = self
            .rows
            .len()
            .saturating_sub(usize::from(self.area.height));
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
        (self.rows.len().min(MAX_ROWS) as u16).min(room)
    }

    /// The screen has no place for it: it cannot keep the keyboard either.
    pub fn hide(&mut self) {
        self.area = Rect::default();
        self.focused = false;
    }

    /// Name, elapsed time and activity in columns. A `•` marks the
    /// conversation on screen and a dim name a subagent that waits. Returns
    /// when a time shown changes next.
    pub fn render(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        work: &WorkStore,
        now: Instant,
    ) -> Option<Instant> {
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
        let page = usize::from(area.height);
        self.top = self.top.min(self.rows.len().saturating_sub(page));
        if self.focused {
            // The list may have fewer rows than when the selection moved.
            self.show_cursor();
        }
        let width = usize::from(body.width);
        let now_ms = work.ms_at(now);
        let elapsed: Vec<String> = self
            .rows
            .iter()
            .map(|row| {
                row.time.map_or_else(String::new, |(from, to)| {
                    format_duration(to.unwrap_or(now_ms).saturating_sub(from))
                })
            })
            .collect();
        // Over every row, so that scrolling moves no column.
        let names = self.rows.iter().map(|row| row.label().width()).max();
        let names = names.unwrap_or(0).min(MAX_NAME).min(width / 2);
        let times = elapsed.iter().map(|text| text.width()).max().unwrap_or(0);
        let visible = self.rows.iter().zip(&elapsed).enumerate();
        for (line, (index, (row, elapsed))) in visible.skip(self.top).take(page).enumerate() {
            let selected = self.focused && index == self.cursor;
            let shown = index == self.shown;
            let mut room = width;
            let mut cell = |text: String, style| {
                let text = truncate(&text, room);
                room -= text.width();
                Span::styled(text, style)
            };
            let marker = match (selected, shown) {
                (true, _) => "› ",
                (_, true) => "• ",
                _ => "  ",
            };
            let marker = cell(marker.into(), t.accent());
            let name = truncate(&row.label(), names);
            let gap = " ".repeat(names - name.width());
            let name_style = if shown {
                t.bold()
            } else if row.busy {
                t.text()
            } else {
                t.muted()
            };
            let name = cell(name + &gap, name_style);
            let time = cell(format!("  {elapsed:>times$}"), t.muted());
            let doing_style = if row.failed {
                t.fg(t.bad)
            } else if row.busy {
                t.subdued()
            } else {
                t.muted()
            };
            let doing = cell(format!("  {}", row.doing), doing_style);
            let fill = Span::raw(" ".repeat(room));
            let mut spans = vec![marker, name, time, doing, fill];
            if selected {
                for span in &mut spans {
                    span.style = t.selection_on(span.style);
                }
                spans[1].style = t.selection_primary();
            }
            let y = area.y + line as u16;
            let at = |rect: Rect| Rect {
                y,
                height: 1,
                ..rect
            };
            frame.render_widget(Line::from(spans), at(body));
            mouse::target(at(area), mouse::Target::Agent(row.key.clone()));
        }
        let changes_in = self
            .rows
            .iter()
            .skip(self.top)
            .take(page)
            .filter_map(|row| match row.time {
                Some((from, None)) => Some(next_change(now_ms.saturating_sub(from))),
                _ => None,
            })
            .min()?;
        // The marker, the names and two gaps come before and between them.
        (4 + names + times <= width)
            .then(|| now.checked_add(Duration::from_millis(changes_in)))
            .flatten()
    }
}

impl Row {
    fn new(key: String, name: &str) -> Self {
        Self {
            key,
            name: flat(name),
            time: None,
            doing: String::new(),
            busy: false,
            failed: false,
            nested: false,
            open: Open::Main,
            stop: None,
        }
    }

    fn label(&self) -> String {
        format!("{}{}", if self.nested { "  " } else { "" }, self.name)
    }
}

fn opens(row: &Row, child_id: &str) -> bool {
    matches!(&row.open, Open::Agent(target) if target.child_id == child_id)
}

fn subagent_row(item: &SubagentItem) -> Row {
    Row {
        time: Some((item.started_at_ms, None)),
        doing: item
            .activity
            .as_ref()
            .map_or_else(String::new, |activity| activity.line()),
        busy: item.busy,
        open: if item.local {
            Open::Agent(Target::run(item))
        } else {
            Open::External
        },
        stop: item
            .interruptible
            .then(|| Stop::Subagent(item.run_id.clone())),
        ..Row::new(item.key().as_wire(), item.name())
    }
}

fn workflow_row(flow: &WorkflowItem) -> Row {
    let mut doing = flow.phase.as_deref().map(flat).unwrap_or("Workflow".into());
    doing.push_str(&format!(" · {} active", flow.members_active));
    Row {
        time: Some((flow.started_at_ms, None)),
        doing,
        busy: flow.members_executing > 0,
        open: Open::Workflow(flow.id.clone()),
        stop: flow.stoppable.then(|| Stop::Workflow(flow.id.clone())),
        ..Row::new(flow.key().as_wire(), &flow.label)
    }
}

fn member_row(flow: &WorkflowItem, member: &WorkflowMember) -> Row {
    let base = member.subagent.as_ref().map(subagent_row);
    Row {
        key: member.key(&flow.id),
        name: flat(&member.label),
        doing: match (&base, member.outcome) {
            (_, Some(outcome)) => outcome.label().to_owned(),
            (Some(row), None) => row.doing.clone(),
            (None, None) => String::new(),
        },
        nested: true,
        open: match &member.subagent {
            Some(item) if !item.local => Open::External,
            _ => Open::Agent(Target::member(member)),
        },
        ..base.unwrap_or_else(|| Row::new(String::new(), ""))
    }
}

fn other_row(other: &OtherSubagent) -> Row {
    let ended = other.ended.as_ref();
    let doing = match ended.map(|ended| ended.outcome) {
        Some(Outcome::Failed) => "Failed",
        Some(Outcome::Stopped) => "Stopped",
        _ if other.running => "Running",
        _ => "Finished",
    };
    Row {
        time: ended.map(|ended| (ended.started_at_ms, Some(ended.ended_at_ms))),
        doing: doing.into(),
        busy: other.running,
        failed: ended.is_some_and(|ended| ended.outcome == Outcome::Failed),
        open: Open::Agent(Target::other(other)),
        ..Row::new(other.key().as_wire(), other.name())
    }
}
