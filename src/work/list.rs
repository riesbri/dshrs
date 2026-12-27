//! The running subagents under the prompt, as a tree below the main agent.
//!
//! It draws the shared `WorkStore`. Its own are the selection, the rows the user
//! removed or is stopping, and the way to the conversation on screen. `App`
//! decides what opening or stopping a row does.

use super::conversation::Target;
use super::flat;
use super::model::{
    Activity, ActivityWord, MemberOutcome, OtherSubagent, Outcome, SubagentItem, WorkCounts,
    WorkKey, WorkflowItem, WorkflowMember,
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

/// Rows shown at once, the main agent's among them; the rest scrolls.
const MAX_ROWS: usize = 6;
/// Columns between the parts of a row.
const GAP: usize = 2;
/// Columns a name may take.
const MAX_NAME: usize = 32;
/// How long a subagent stays listed once it finished, or failed to.
const DONE_MS: u64 = 5_000;
const FAILED_MS: u64 = 30_000;
const MAIN: &str = "main";
const ENDED: &str = "It has already ended";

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

/// What `x` does to a row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    /// It has ended: only its row goes.
    Dismiss,
    Subagent(String),
    Workflow(String),
}

/// What a row's dot says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mark {
    /// The main agent: a place to return to, not a job.
    None,
    /// It works: the dot pulses.
    Busy,
    /// It waits for the model, or is being stopped: the dot rests.
    Resting,
    /// It waits, for its own agents or for a message.
    Waiting,
    Done,
    Stopped,
    Failed,
}

impl Mark {
    fn of(item: &SubagentItem) -> Self {
        match &item.activity {
            // Harness does not say what an external one does.
            None if item.busy && !item.local => Self::Busy,
            activity => Self::doing(item.busy, activity.as_ref()),
        }
    }

    fn doing(busy: bool, activity: Option<&Activity>) -> Self {
        match activity.map(|activity| activity.word) {
            _ if !busy => Self::Waiting,
            None | Some(ActivityWord::Waiting) => Self::Resting,
            Some(_) => Self::Busy,
        }
    }
}

#[derive(Clone)]
struct Row {
    key: String,
    name: String,
    /// When it started, and when it ended if it did.
    time: Option<(u64, Option<u64>)>,
    /// The run that ended.
    run: Option<String>,
    doing: String,
    mark: Mark,
    /// How far below the main agent, and the lines that lead there.
    depth: usize,
    guide: String,
    /// Running subagents below it that are not listed.
    more: usize,
    open: Open,
    /// What stops it, or why it cannot be stopped from here.
    stop: Result<Stop, &'static str>,
}

pub struct AgentList {
    pub enabled: bool,
    /// When it got its first row; its dots pulse from there.
    pub since: Option<Instant>,
    rows: Vec<Row>,
    /// Ended ones whose rows the user removed, by run.
    dismissed: HashSet<String>,
    /// Rows the user stopped, until Harness reports the end.
    stopping: HashSet<String>,
    /// The names from the main agent to the conversation on screen.
    path: Vec<String>,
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
    /// Rows the last frame had place for.
    page: usize,
    focused: bool,
    /// Where the last frame drew it; empty when it did not.
    area: Rect,
}

impl Default for AgentList {
    fn default() -> Self {
        Self {
            enabled: true,
            since: None,
            rows: Vec::new(),
            dismissed: HashSet::new(),
            stopping: HashSet::new(),
            path: Vec::new(),
            expanded: HashSet::new(),
            shown: 0,
            expires: None,
            cursor: 0,
            selected: None,
            top: 0,
            page: 0,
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
        self.list(work, viewed, now);
        self.path = self.path_to(viewed);
        if !self.enabled {
            self.rows.clear();
            self.expires = None;
        }
        self.since = (!self.rows.is_empty()).then(|| self.since.unwrap_or(now));
        let shown = |row: &Row| matches!((&row.open, viewed), (Open::Agent(target), Some(viewed)) if target.child_id == viewed.child_id);
        self.shown = self.rows.iter().position(shown).unwrap_or(0);
        self.follow_selection();
    }

    fn list(&mut self, work: &WorkStore, viewed: Option<&Target>, now: Instant) {
        let Some(snapshot) = work.snapshot() else {
            return;
        };
        let family = family(&snapshot.others, viewed);
        let now_ms = work.ms_at(now);
        // Those not listed yet; each goes below the one that started it.
        let mut open: Vec<&OtherSubagent> = Vec::new();
        let mut leaving: Vec<(&String, u64)> = Vec::new();
        let ended = |run: &String| {
            let mut ended = snapshot.others.iter().filter_map(|of| of.ended.as_ref());
            ended.any(|ended| ended.run_id == *run)
        };
        self.dismissed.retain(ended);
        for other in &snapshot.others {
            let ended = other.ended.as_ref();
            let goes_at = ended
                .filter(|_| other.workflow_id.is_none())
                .filter(|ended| !self.dismissed.contains(&ended.run_id))
                .map(|ended| match ended.outcome {
                    Outcome::Completed => ended.ended_at_ms + DONE_MS,
                    _ => ended.ended_at_ms + FAILED_MS,
                })
                .filter(|at| now_ms < *at);
            leaving.extend(goes_at.map(|at| (&other.id, at)));
            let on_screen = viewed.is_some_and(|viewed| viewed.child_id == other.id);
            if other.running || goes_at.is_some() || on_screen {
                open.push(other);
            }
        }
        // What the main agent started, each with what is below it.
        let mut blocks: Vec<Vec<Row>> = Vec::new();
        for item in &snapshot.subagents {
            open.retain(|other| other.id != item.id);
            blocks.push(nest(subagent_row(item), &item.id, &mut open, &family));
        }
        for flow in &snapshot.workflows {
            let mut rows = vec![workflow_row(flow)];
            let expanded = self.expanded.contains(&flow.id);
            for member in &flow.members {
                open.retain(|other| other.id != member.child_id);
                let row = member_row(flow, member);
                if expanded && member.outcome.is_none() || family.contains(&member.child_id) {
                    rows.extend(nest(row, &member.child_id, &mut open, &family));
                } else {
                    // The workflow counts its own agents, not what they started.
                    rows[0].more += take_below(&member.child_id, &mut open);
                }
            }
            blocks.push(rows);
        }
        // What is left goes on after the one that started it finished.
        while !open.is_empty() {
            let started_here = |other: &&OtherSubagent| {
                let parent = other.parent_id.as_deref();
                !open.iter().any(|open| Some(open.id.as_str()) == parent)
            };
            let root = open.iter().position(started_here).unwrap_or(0);
            let other = open.remove(root);
            // One that ended is listed only below the one that started it.
            if other.running || other.depth <= 1 || family.contains(&other.id) {
                blocks.push(nest(other_row(other), &other.id, &mut open, &family));
            }
        }
        // In the order they started, so that one that ends keeps its place.
        blocks.sort_by_key(|rows| rows[0].time.map_or(u64::MAX, |(started, _)| started));
        let mut rows = blocks.concat();
        // One that is not listed needs no redraw when its time is over.
        let listed = leaving
            .iter()
            .filter(|(id, _)| rows.iter().any(|row| opens(row, id)));
        self.expires = listed.filter_map(|(_, at)| work.instant_of(*at)).min();
        // One that is no longer known at all is still on screen.
        if let Some(viewed) = viewed
            && rows.iter().all(|row| !opens(row, &viewed.child_id))
        {
            rows.push(Row {
                mark: Mark::Done,
                doing: "Finished".into(),
                stop: Err(ENDED),
                open: Open::Agent(viewed.clone()),
                ..Row::new(
                    WorkKey::other_subagent(&viewed.child_id).as_wire(),
                    &viewed.name,
                )
            });
        }
        if !rows.is_empty() {
            let main = Row {
                depth: 0,
                ..Row::new(MAIN.into(), MAIN)
            };
            rows.insert(0, main);
            draw_guides(&mut rows);
        }
        self.stopping
            .retain(|key| rows.iter().any(|row| row.key == *key && row.running()));
        for row in &mut rows {
            if self.stopping.contains(&row.key) {
                row.mark = Mark::Resting;
                row.doing = "Stopping".into();
            }
        }
        self.rows = rows;
    }

    /// The names from the main agent to the conversation on screen.
    pub fn path(&self) -> &[String] {
        &self.path
    }

    fn path_to(&self, viewed: Option<&Target>) -> Vec<String> {
        let shown = |row: &Row| viewed.is_some_and(|viewed| opens(row, &viewed.child_id));
        let Some(at) = self.rows.iter().position(shown) else {
            return Vec::new();
        };
        let mut depth = self.rows[at].depth + 1;
        let mut names = Vec::new();
        for row in self.rows[..=at].iter().rev() {
            if row.depth < depth {
                depth = row.depth;
                names.push(row.name.clone());
            }
        }
        names.reverse();
        names
    }

    /// Removes the row of a subagent that ended at the next `sync`.
    pub fn dismiss(&mut self, key: &str) {
        let row = self.rows.iter().find(|row| row.key == key);
        self.dismissed.extend(row.and_then(|row| row.run.clone()));
    }

    /// The row says that it is being stopped from the next `sync` on.
    pub fn stopping(&mut self, key: &str) {
        self.stopping.insert(key.to_owned());
    }

    /// Harness did not stop what the user asked it to.
    pub fn not_stopped(&mut self) {
        self.stopping.clear();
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
    pub fn selected_stop(&self) -> Option<(&str, &str, &Result<Stop, &'static str>)> {
        let row = self.rows.get(self.cursor).filter(|_| self.focused)?;
        Some((&row.key, &row.name, &row.stop))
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
        let page = self.page.max(1);
        let first = (self.cursor + 1).saturating_sub(page);
        self.top = self.top.clamp(first, self.cursor);
    }

    /// Scrolls by a row; false when every row is already on screen.
    pub fn wheel(&mut self, down: bool) -> bool {
        let last_top = self.rows.len().saturating_sub(self.page);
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

    /// Rows it takes of the `room` left on screen: a blank one first and, with
    /// more subagents than it shows, one that counts the others.
    pub fn height(&self, room: u16) -> u16 {
        let rows = match self.rows.len() {
            0 => 0,
            count => 1 + count.min(MAX_ROWS) + usize::from(count > MAX_ROWS),
        };
        (rows as u16).min(room)
    }

    /// The screen has no place for it: it cannot keep the keyboard either.
    pub fn hide(&mut self) {
        self.area = Rect::default();
        self.focused = false;
    }

    /// A dot, the name, what it is doing and, at the right, for how long. The
    /// name of the conversation on screen stands out. `pulse` is the phase of
    /// the working dots and when it changes. Returns when to draw it again.
    pub fn render(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        work: &WorkStore,
        main_works: bool,
        pulse: Option<(bool, Instant)>,
        now: Instant,
    ) -> Option<Instant> {
        // The dots line up with the prompt's marker, the names with its text.
        let body = Rect {
            width: area.width.saturating_sub(2),
            ..area
        };
        if body.is_empty() {
            self.hide();
            return None;
        }
        self.area = area;
        // Beside its own conversation, the activity line says so already.
        let away = main_works && self.shown != 0;
        if let Some(main) = self.rows.first_mut() {
            main.doing = if away { "Working" } else { "" }.into();
        }
        // Short of the rows it asked for, it does without what is not a row.
        let roomy = area.height == self.height(u16::MAX);
        self.page = usize::from(area.height);
        if roomy {
            self.page = self.rows.len().min(MAX_ROWS);
        }
        let page = self.page;
        self.top = self.top.min(self.rows.len().saturating_sub(page));
        if self.focused {
            // The list may have fewer rows than when the selection moved.
            self.show_cursor();
        }
        let t = theme::get();
        let width = usize::from(body.width);
        let now_ms = work.ms_at(now);
        let at = |line: usize, rect: Rect| Rect {
            y: area.y + line as u16,
            height: 1,
            ..rect
        };
        let columns = Columns::of(&self.rows, width, now_ms);
        let first = usize::from(roomy);
        let visible = self.rows.iter().enumerate().skip(self.top).take(page);
        for (line, (index, row)) in visible.enumerate() {
            let selected = self.focused && index == self.cursor;
            let shown = index == self.shown;
            let bright = pulse.map(|(bright, _)| bright);
            let spans = row.spans(&columns, now_ms, selected, shown, bright);
            frame.render_widget(Line::from(spans), at(first + line, body));
            mouse::target(
                at(first + line, area),
                mouse::Target::Agent(row.key.clone()),
            );
        }
        let above = self.top;
        let below = self.rows.len().saturating_sub(self.top + page);
        if roomy && above + below > 0 {
            let count = |arrow: &str, count: usize| (count > 0).then(|| format!("{arrow} {count}"));
            let more = [count("↑", above), count("↓", below)];
            let more: Vec<String> = more.into_iter().flatten().collect();
            let line = Line::styled(format!("    {} more", more.join("  ")), t.muted());
            frame.render_widget(line, at(first + page, body));
        }
        let visible = || self.rows.iter().skip(self.top).take(page);
        let timed = visible()
            .filter_map(|row| match row.time {
                Some((from, None)) => Some(next_change(now_ms.saturating_sub(from))),
                _ => None,
            })
            .min()
            .filter(|_| columns.time > 0)
            .and_then(|ms| now.checked_add(Duration::from_millis(ms)));
        let pulsing = pulse
            .filter(|_| visible().any(|row| row.mark == Mark::Busy))
            .map(|(_, next)| next);
        [timed, pulsing].into_iter().flatten().min()
    }
}

/// Column widths over every row, so that scrolling moves none.
struct Columns {
    width: usize,
    name: usize,
    /// None where the row is too narrow for it.
    time: usize,
}

impl Columns {
    fn of(rows: &[Row], width: usize, now_ms: u64) -> Self {
        let widest = |of: &dyn Fn(&Row) -> usize| rows.iter().map(of).max().unwrap_or(0);
        let name = widest(&|row| row.lead().width() + row.title().width());
        let name = name.min(MAX_NAME).min(width / 2);
        let time = widest(&|row| row.elapsed(now_ms).width());
        let fits = 2 + name + GAP + time <= width;
        Self {
            width,
            name,
            time: if fits { time } else { 0 },
        }
    }
}

impl Row {
    fn new(key: String, name: &str) -> Self {
        Self {
            key,
            name: flat(name),
            time: None,
            run: None,
            doing: String::new(),
            mark: Mark::None,
            depth: 1,
            guide: String::new(),
            more: 0,
            open: Open::Main,
            stop: Err("Only subagents and workflows are stopped from this list"),
        }
    }

    fn running(&self) -> bool {
        matches!(self.mark, Mark::Busy | Mark::Resting | Mark::Waiting)
    }

    /// What comes before the name: its place in the tree, then its mark.
    fn lead(&self) -> String {
        format!("{}{}", self.guide, self.dot())
    }

    /// The name, and how many it started that are not listed.
    fn title(&self) -> String {
        match self.more {
            0 => self.name.clone(),
            more => format!("{} (+{more})", self.name),
        }
    }

    fn dot(&self) -> String {
        let workflow = matches!(self.open, Open::Workflow(_));
        let mark = match self.mark {
            Mark::None => return String::new(),
            Mark::Busy | Mark::Resting if workflow => "◆",
            Mark::Waiting if workflow => "◇",
            Mark::Busy | Mark::Resting => "●",
            Mark::Waiting => "○",
            Mark::Done => "✓",
            Mark::Stopped => "⊘",
            Mark::Failed => "✕",
        };
        format!("{mark} ")
    }

    fn elapsed(&self, now_ms: u64) -> String {
        self.time.map_or_else(String::new, |(from, to)| {
            format_duration(to.unwrap_or(now_ms).saturating_sub(from))
        })
    }

    fn spans(
        &self,
        columns: &Columns,
        now_ms: u64,
        selected: bool,
        shown: bool,
        bright: Option<bool>,
    ) -> Vec<Span<'static>> {
        let t = theme::get();
        let mark = match self.mark {
            Mark::Busy => bright.map_or(t.accent(), |bright| t.pulse(bright)),
            Mark::Resting => t.accent(),
            Mark::None | Mark::Waiting => t.muted(),
            Mark::Done => t.fg(t.good),
            Mark::Stopped => t.fg(t.warn),
            Mark::Failed => t.fg(t.bad),
        };
        let name = if shown {
            t.accent().patch(t.bold())
        } else if matches!(self.mark, Mark::None | Mark::Waiting) {
            t.subdued()
        } else {
            t.text()
        };
        let doing = match self.mark {
            Mark::Failed => t.fg(t.bad),
            Mark::Busy => t.subdued(),
            _ => t.muted(),
        };
        let mut room = columns.width;
        let mut cell = |text: &str, columns: usize, style| {
            let columns = columns.min(room);
            let text = truncate(text, columns);
            room -= columns;
            let fill = " ".repeat(columns - text.width());
            Span::styled(text + &fill, style)
        };
        let lead = self.lead();
        let pointer = cell(if selected { "› " } else { "" }, 2, t.accent());
        let guide = cell(&self.guide, self.guide.width(), t.chrome());
        let dot = cell(&self.dot(), self.dot().width(), mark);
        let name = cell(
            &self.title(),
            columns.name.saturating_sub(lead.width()),
            name,
        );
        let time = match columns.time {
            0 => 0,
            time => GAP + time,
        };
        let taken = 2 + columns.name.max(lead.width()) + time;
        let doing_room = columns.width.saturating_sub(taken);
        let doing = cell(&format!("  {}", self.doing), doing_room, doing);
        let elapsed = format!("{:>time$}", self.elapsed(now_ms));
        let mut spans = vec![
            pointer,
            guide,
            dot,
            name,
            doing,
            cell(&elapsed, time, t.muted()),
        ];
        if selected {
            for span in &mut spans {
                span.style = t.selection_on(span.style);
            }
            spans[3].style = t.selection_primary();
        }
        spans
    }
}

/// The subagent on screen and those that led to it: what they started is listed.
fn family(others: &[OtherSubagent], viewed: Option<&Target>) -> HashSet<String> {
    let mut family = HashSet::new();
    let mut next = viewed.map(|viewed| viewed.child_id.clone());
    while let Some(id) = next.filter(|id| !family.contains(id)) {
        let known = others.iter().find(|other| other.id == id);
        next = known.and_then(|other| other.parent_id.clone());
        family.insert(id);
    }
    family
}

/// `row` and, out of `open`, what the subagent `id` started: as rows if it is
/// in `family`, else as a number.
fn nest(row: Row, id: &str, open: &mut Vec<&OtherSubagent>, family: &HashSet<String>) -> Vec<Row> {
    let depth = row.depth + 1;
    let mut rows = vec![row];
    if !family.contains(id) {
        rows[0].more = take_below(id, open);
        return rows;
    }
    while let Some(index) = started_by(id, open) {
        let other = open.remove(index);
        let row = Row {
            depth,
            ..other_row(other)
        };
        rows.extend(nest(row, &other.id, open, family));
    }
    rows
}

/// Takes all that `id` started out of `open`, and says how many run.
fn take_below(id: &str, open: &mut Vec<&OtherSubagent>) -> usize {
    let mut running = 0;
    while let Some(index) = started_by(id, open) {
        let other = open.remove(index);
        running += usize::from(other.running) + take_below(&other.id, open);
    }
    running
}

fn started_by(id: &str, open: &[&OtherSubagent]) -> Option<usize> {
    (open.iter()).position(|other| other.parent_id.as_deref() == Some(id))
}

/// Draws the lines of the tree, from the last row up.
fn draw_guides(rows: &mut [Row]) {
    // Whether another row follows below the same one, by depth.
    let mut follows: Vec<bool> = Vec::new();
    for row in rows.iter_mut().rev() {
        follows.resize(row.depth + 1, false);
        for more in follows.iter().take(row.depth).skip(1) {
            row.guide.push_str(if *more { "│ " } else { "  " });
        }
        if row.depth > 0 {
            row.guide
                .push_str(if follows[row.depth] { "├ " } else { "└ " });
        }
        follows[row.depth] = true;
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
        mark: Mark::of(item),
        open: if item.local {
            Open::Agent(Target::run(item))
        } else {
            Open::External
        },
        stop: item
            .interruptible
            .then(|| Stop::Subagent(item.run_id.clone()))
            .ok_or("Harness cannot stop this subagent by itself"),
        ..Row::new(item.key().as_wire(), item.name())
    }
}

fn workflow_row(flow: &WorkflowItem) -> Row {
    let mut doing = flow.phase.as_deref().map(flat).unwrap_or("Workflow".into());
    doing.push_str(&format!(" · {} active", flow.members_active));
    let mut agents = flow.members.iter().filter_map(|of| of.subagent.as_ref());
    let works = agents.any(|item| Mark::of(item) == Mark::Busy);
    Row {
        time: Some((flow.started_at_ms, None)),
        doing,
        mark: match flow.members_executing {
            0 => Mark::Waiting,
            _ if works => Mark::Busy,
            _ => Mark::Resting,
        },
        open: Open::Workflow(flow.id.clone()),
        stop: flow
            .stoppable
            .then(|| Stop::Workflow(flow.id.clone()))
            .ok_or("The main agent waits for this workflow: stop the main agent instead"),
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
        depth: 2,
        mark: match (member.outcome, &base) {
            (Some(MemberOutcome::Completed), _) => Mark::Done,
            (Some(MemberOutcome::Failed), _) => Mark::Failed,
            (Some(MemberOutcome::Cancelled), _) => Mark::Stopped,
            (None, Some(row)) => row.mark,
            (None, None) => Mark::Waiting,
        },
        stop: match &base {
            Some(row) => row.stop.clone(),
            None => Err(ENDED),
        },
        open: match &member.subagent {
            Some(item) if !item.local => Open::External,
            _ => Open::Agent(Target::member(member)),
        },
        ..base.unwrap_or_else(|| Row::new(String::new(), ""))
    }
}

fn other_row(other: &OtherSubagent) -> Row {
    let ended = other.ended.as_ref();
    let result = ended.and_then(|ended| ended.result.as_deref()).map(flat);
    let result = result.filter(|result| !result.is_empty());
    let (mark, doing) = match ended.map(|ended| ended.outcome) {
        Some(Outcome::Failed) => (Mark::Failed, "Failed".into()),
        Some(Outcome::Stopped) => (Mark::Stopped, "Stopped".into()),
        None if other.running => {
            let activity = other.activity.as_ref();
            let doing = activity.map_or_else(|| "Running".into(), Activity::line);
            (Mark::doing(other.busy, activity), doing)
        }
        _ => (Mark::Done, "Finished".to_owned()),
    };
    Row {
        time: ended.map(|ended| (ended.started_at_ms, Some(ended.ended_at_ms))),
        run: ended.map(|ended| ended.run_id.clone()),
        doing: match result.filter(|_| mark == Mark::Done) {
            Some(result) => format!("{doing} · {result}"),
            None => doing,
        },
        mark,
        stop: if other.running {
            Err("Another subagent started this one: stop that one, or message it")
        } else if ended.is_some() {
            Ok(Stop::Dismiss)
        } else {
            Err(ENDED)
        },
        open: Open::Agent(Target::other(other)),
        ..Row::new(other.key().as_wire(), other.name())
    }
}
