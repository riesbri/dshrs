//! Drawing the dashboard: its frame, totals, roster and footer.

use super::roster::{Entry, Section, Subject};
use super::{
    Layout, Notice, NoticeTone, SPINNER_CADENCE, State, WorkUi, conversation, flat, running,
};
use crate::stopwatch::format_duration;
use crate::theme;
use crate::tokens::compact;
use crate::transcript::truncate;
use crate::work::model::{
    Activity, JobItem, JobState, MemberOutcome, OtherSubagent, Outcome, ScheduleItem,
    ScheduleState, SubagentItem, WorkflowItem, WorkflowMember, WorkflowState,
};
use crate::work::store::WorkStore;
use ratatui::{
    Frame,
    layout::{Margin, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
};
use std::time::Instant;
use unicode_width::UnicodeWidthStr;

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const TINY_WIDTH: u16 = 40;
const TINY_HEIGHT: u16 = 9;
/// From here on the panel fits beside the roster.
const WIDE: u16 = 96;
const MAX_WIDTH: u16 = 160;
/// Fewer rows than this look cut off.
const MIN_HEIGHT: u16 = 12;
/// Width of the dialog shown when there is nothing to list.
const MESSAGE_WIDTH: u16 = 84;

impl WorkUi {
    pub fn render(&mut self, frame: &mut Frame, work: &WorkStore, now: Instant) {
        let area = frame.area();
        self.layout = if area.width < TINY_WIDTH || area.height < TINY_HEIGHT {
            Layout::Tiny
        } else if area.width < WIDE {
            Layout::Narrow
        } else {
            Layout::Wide
        };
        let state = self.state(work);
        if self.layout == Layout::Tiny {
            self.render_tiny(frame, area, work, &state);
        } else if state == State::Ready {
            self.render_roster(frame, area, work, now);
        } else {
            self.render_message(frame, area, work, &state, now);
        }
    }

    /// With nothing to list, a small dialog says so over the dimmed screen.
    fn render_message(
        &self,
        frame: &mut Frame,
        area: Rect,
        work: &WorkStore,
        state: &State,
        now: Instant,
    ) {
        let t = theme::get();
        let width = area.width.saturating_sub(2).min(MESSAGE_WIDTH);
        // The frame's borders and the body's margins.
        let room = usize::from(width.saturating_sub(6)).max(1);
        let missing = missing_services(work);
        let not_installed = format!("Not installed in this profile: {missing}.");
        let mut says: Vec<(String, Style)> = match state {
            State::Loading => {
                let step = now.saturating_duration_since(self.opened_at).as_millis()
                    / SPINNER_CADENCE.as_millis();
                let spinner = SPINNER[step as usize % SPINNER.len()];
                vec![(format!("{spinner}  Reading Harness work…"), t.muted())]
            }
            State::NoBridge => vec![
                (
                    "Work needs the Harness bridge, which is not connected.".into(),
                    t.fg(t.bad),
                ),
                (
                    "Start dshrs without --no-bridge to see subagents, workflows, jobs and schedules."
                        .into(),
                    t.muted(),
                ),
            ],
            State::Disconnected => vec![(
                "Harness bridge disconnected. Work is paused.".into(),
                t.fg(t.bad),
            )],
            State::Error(reason) => vec![(
                format!("Could not read Harness work: {}", flat(reason)),
                t.fg(t.bad),
            )],
            State::Unavailable => vec![(not_installed.clone(), t.muted())],
            State::Empty | State::Ready => vec![(
                "No subagents, workflows, jobs or schedules yet.".into(),
                t.muted(),
            )],
        };
        if *state == State::Empty && !missing.is_empty() {
            says.push((not_installed, t.muted()));
        }
        // The answer to deleting or stopping the last item.
        if let Some(notice) = &self.notice {
            says.insert(0, (flat(&notice.text), notice.style()));
        }
        let lines: Vec<Line> = says
            .into_iter()
            .flat_map(|(text, style)| {
                crate::wrap::wrap(&[Span::styled(text, style)], room, &[], &[])
            })
            .collect();
        let height = u16::try_from(lines.len() + 2).unwrap_or(u16::MAX);
        let rect = crate::dialog::place(area, width, height);
        crate::dialog::backdrop(frame);
        frame.render_widget(Clear, rect);
        self.frame(frame, rect, "", "esc close");
        frame.render_widget(Paragraph::new(lines), body_of(rect));
    }

    fn frame(&self, frame: &mut Frame, rect: Rect, totals: &str, hint: &str) {
        let t = theme::get();
        let hint = crate::dialog::hint_line(hint, usize::from(rect.width.saturating_sub(6)));
        crate::mouse::hints(rect.x + 1, rect.bottom() - 1, rect.right() - 1, &hint);
        crate::mouse::surface(body_of(rect));
        let mut block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(t.focus_border())
            .title_top(Line::styled(
                " Work ",
                t.accent().add_modifier(Modifier::BOLD),
            ));
        if !totals.is_empty() {
            let room = usize::from(rect.width).saturating_sub(12);
            let totals = format!(" {} ", truncate(totals, room));
            block = block.title_top(Line::styled(totals, t.muted()).right_aligned());
        }
        frame.render_widget(block.title_bottom(hint), rect);
    }

    fn render_roster(&mut self, frame: &mut Frame, area: Rect, work: &WorkStore, now: Instant) {
        let t = theme::get();
        let now_ms = work.ms_at(now);
        let width = area.width.saturating_sub(2).min(MAX_WIDTH);
        let rows = self.entries(work);
        let selected = self.entry(work);
        // The frame's borders and margins, and the row for a notice.
        let inside = width.saturating_sub(6);
        let (list, panel) = match self.layout {
            Layout::Wide => {
                let list = inside * 11 / 20;
                (Some(list), Some(inside - list - 3))
            }
            _ if self.panel_open => (None, Some(inside)),
            _ => (Some(inside), None),
        };
        let (lines, at) = match list {
            Some(width) => self.list_lines(&rows, usize::from(width), now_ms),
            None => (Vec::new(), 0),
        };
        let details = match (panel, &selected) {
            (Some(width), Some(entry)) => self.panel_lines(entry, work, usize::from(width), now_ms),
            _ => Vec::new(),
        };
        // As tall as what it shows. It never shrinks while it is open, so
        // moving the selection does not move the dialog.
        self.tallest = self.tallest.max(lines.len()).max(details.len());
        let height = u16::try_from(self.tallest + 3).unwrap_or(u16::MAX);
        let rect = crate::dialog::place(area, width, height.max(MIN_HEIGHT));
        crate::dialog::backdrop(frame);
        frame.render_widget(Clear, rect);
        let hint = self.hint(selected.as_ref());
        self.frame(frame, rect, &totals(work, &rows), &hint);
        let mut body = body_of(rect);
        // A row of its own, so that a notice moves nothing.
        if let Some(notice) = &self.notice {
            frame.render_widget(
                notice_line(notice, usize::from(body.width)),
                Rect { height: 1, ..body },
            );
        }
        body.y += 1;
        body.height = body.height.saturating_sub(1);
        if let (Some(list), Some(_)) = (list, panel) {
            let rule = Rect {
                x: body.x + list + 1,
                width: 1,
                ..body
            };
            let line = vec![Line::styled("│", t.chrome()); usize::from(rule.height)];
            frame.render_widget(Paragraph::new(line), rule);
        }
        if let Some(width) = list {
            self.render_list(frame, Rect { width, ..body }, &rows, lines, at);
        }
        let panel = panel.map(|width| Rect {
            x: body.right() - width,
            width,
            ..body
        });
        self.panel_area = panel.unwrap_or_default();
        if let (Some(area), Some(entry)) = (panel, selected) {
            self.panel_rows = details.len();
            self.panel_height = usize::from(area.height).max(1);
            let last = self.panel_rows.saturating_sub(self.panel_height);
            // Only output grows at its end; other text is read from the top.
            let tail = matches!(entry.subject, Subject::Job(_)) && self.follow;
            self.panel_top = if tail { last } else { self.panel_top.min(last) };
            let shown = details.into_iter().skip(self.panel_top);
            let shown: Vec<Line> = shown.take(self.panel_height).collect();
            frame.render_widget(Paragraph::new(shown), area);
        }
    }

    /// The roster under its headings, each line with the row it is, and which
    /// line is selected.
    fn list_lines(
        &self,
        rows: &[Entry],
        width: usize,
        now_ms: u64,
    ) -> (Vec<(Option<usize>, Line<'static>)>, usize) {
        let t = theme::get();
        let mut lines: Vec<(Option<usize>, Line)> = Vec::new();
        // What each does starts in one column, unless a name is long.
        let names = rows.iter().map(|entry| {
            let shown = shown(entry, now_ms);
            entry.depth.min(4) * 2 + shown.name.width()
        });
        let names = names.max().unwrap_or(0).min(width * 2 / 5);
        let mut section = None;
        let mut at = 0;
        for (index, entry) in rows.iter().enumerate() {
            if section != Some(entry.section) {
                if section.is_some() {
                    lines.push((None, Line::default()));
                }
                section = Some(entry.section);
                let count = rows.iter().filter(|other| other.section == entry.section);
                let heading = Line::from(vec![
                    Span::styled(entry.section.label(), t.subdued().patch(t.bold())),
                    Span::styled(format!(" {}", count.count()), t.muted()),
                ]);
                lines.push((None, heading));
            }
            let selected = self.selected.as_ref() == Some(&entry.key());
            if selected {
                at = lines.len();
            }
            lines.push((Some(index), row(entry, selected, width, names, now_ms)));
        }
        (lines, at)
    }

    fn render_list(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        rows: &[Entry],
        lines: Vec<(Option<usize>, Line)>,
        at: usize,
    ) {
        self.list_height = usize::from(area.height).max(1);
        // The first row brings its heading into view.
        let first = if at == 1 { 0 } else { at };
        self.list_top = self
            .list_top
            .clamp((at + 1).saturating_sub(self.list_height), first)
            .min(lines.len().saturating_sub(self.list_height));
        let visible = lines.into_iter().skip(self.list_top).take(self.list_height);
        for (line, (index, content)) in visible.enumerate() {
            let at = Rect::new(area.x, area.y + line as u16, area.width, 1);
            if let Some(index) = index {
                crate::mouse::row(at, index, rows[index].key());
            }
            frame.render_widget(content, at);
        }
    }

    fn hint(&self, entry: Option<&Entry>) -> String {
        let mut parts = Vec::new();
        parts.push(if self.reading() {
            "↑↓ scroll"
        } else {
            "↑↓ select"
        });
        if let Some(entry) = entry {
            match entry.subject {
                Subject::Workflow(flow) if self.expanded.contains(&flow.id) => {
                    parts.push("enter fold");
                }
                Subject::Workflow(_) => parts.push("enter all agents"),
                _ if conversation(entry).is_some() => parts.push("enter open"),
                _ => {}
            }
            if self.layout == Layout::Narrow && !self.panel_open {
                parts.push("i details");
            }
            let armed = self.confirm.armed(&entry.key());
            match entry.subject {
                Subject::Schedule(item) if item.here => {
                    parts.push(match item.state {
                        ScheduleState::Paused => "p resume",
                        _ => "p pause",
                    });
                    parts.push(if armed {
                        "x confirm delete"
                    } else {
                        "x delete"
                    });
                }
                _ if stoppable(entry) => {
                    parts.push(if armed { "x confirm stop" } else { "x stop" });
                }
                _ => {}
            }
        }
        if self.panel_rows > self.panel_height && self.layout == Layout::Wide {
            parts.push("pgup/pgdn page");
        }
        parts.push(if self.reading() {
            "esc back"
        } else {
            "esc close"
        });
        parts.join(" · ")
    }

    fn render_tiny(&self, frame: &mut Frame, area: Rect, work: &WorkStore, state: &State) {
        let t = theme::get();
        let width = usize::from(area.width);
        let counts = work.summary.counts.label();
        let (text, style) = match (&self.notice, state) {
            (Some(notice), _) if notice.tone == NoticeTone::Error => {
                (flat(&notice.text), t.fg(t.bad))
            }
            (_, State::NoBridge) => ("Work needs the Harness bridge".into(), t.muted()),
            (_, State::Disconnected) => ("Harness bridge disconnected".into(), t.muted()),
            (_, State::Loading) => ("Reading Harness work…".into(), t.muted()),
            _ => (
                counts.unwrap_or_else(|| "No active work".into()),
                t.subdued(),
            ),
        };
        let lines = vec![
            Line::styled(truncate(&text, width), style),
            Line::styled("esc close", t.muted()),
        ];
        frame.render_widget(Clear, area);
        if area.height > 1 {
            crate::mouse::hints(area.x, area.y + 1, area.right(), &lines[1]);
        }
        frame.render_widget(Paragraph::new(lines), area);
    }
}

fn body_of(rect: Rect) -> Rect {
    rect.inner(Margin::new(3, 1))
}

fn missing_services(work: &WorkStore) -> String {
    let has = work.summary.capabilities;
    let missing = [
        (has.jobs, "jobs"),
        (has.subagents, "subagents"),
        (has.workflows, "workflows"),
        (has.schedules, "schedules"),
    ];
    let missing: Vec<&str> = missing
        .into_iter()
        .filter_map(|(has, name)| (!has).then_some(name))
        .collect();
    missing.join(", ")
}

/// `3 running · 1 failed · 3 of 8 slots · 41k tokens`.
fn totals(work: &WorkStore, rows: &[Entry]) -> String {
    let running_rows = rows
        .iter()
        .filter(|entry| entry.section == Section::Running && entry.depth == 0)
        .count();
    let mut parts = Vec::new();
    if running_rows > 0 {
        parts.push(format!("{running_rows} running"));
    }
    let failed = rows.iter().filter(|entry| failed(entry)).count();
    if failed > 0 {
        parts.push(format!("{failed} failed"));
    }
    let snapshot = work.snapshot();
    if let Some((used, limit)) = snapshot
        .and_then(|all| all.slots)
        .filter(|(used, _)| *used > 0)
    {
        parts.push(format!("{used} of {limit} slots"));
    }
    let tokens: u64 = rows
        .iter()
        .filter_map(running)
        .filter_map(|item| item.tokens)
        .sum();
    if tokens > 0 {
        parts.push(format!("{} tokens", compact(tokens)));
    }
    parts.join(" · ")
}

fn failed(entry: &Entry) -> bool {
    match entry.subject {
        Subject::Other(other) => {
            (other.ended.as_ref()).is_some_and(|ended| ended.outcome == Outcome::Failed)
        }
        Subject::Workflow(flow) => flow.state == WorkflowState::Error,
        Subject::Job(job) => job.state == JobState::Failed,
        _ => false,
    }
}

fn stoppable(entry: &Entry) -> bool {
    match entry.subject {
        Subject::Workflow(flow) => flow.stoppable,
        Subject::Job(job) => job.state == JobState::Running,
        _ => running(entry).is_some_and(|item| item.interruptible),
    }
}

/// One row as drawn: what it is, what it is doing and for how long.
struct Shown {
    mark: &'static str,
    style: Style,
    name: String,
    doing: String,
    time: String,
}

fn shown(entry: &Entry, now_ms: u64) -> Shown {
    match entry.subject {
        Subject::Subagent(item) => subagent(item, now_ms),
        Subject::Other(other) => finished(other, now_ms),
        Subject::Workflow(flow) => workflow(flow, now_ms),
        Subject::Member(_, member) => self::member(member, now_ms),
        Subject::Job(job) => self::job(job, now_ms),
        Subject::Schedule(item) => schedule(item, now_ms),
    }
}

fn row(entry: &Entry, selected: bool, width: usize, names: usize, now_ms: u64) -> Line<'static> {
    let t = theme::get();
    let shown = shown(entry, now_ms);
    let lead = format!(
        "{}{}",
        if selected { "› " } else { "  " },
        "  ".repeat(entry.depth.min(4))
    );
    let mut room = width.saturating_sub(lead.width() + shown.mark.width() + 1);
    // The time stands at the right; the name comes before what it is doing.
    let time_width = shown.time.width() + 1;
    let time = if room > time_width + 12 {
        room -= time_width;
        shown.time
    } else {
        String::new()
    };
    let name_room = if shown.doing.is_empty() {
        room
    } else {
        room.min((room * 3 / 5).max(12))
    };
    let name = truncate(&shown.name, name_room);
    let indent = names.saturating_sub(entry.depth.min(4) * 2);
    let gap = 2 + indent.saturating_sub(name.width());
    let rest = room.saturating_sub(name.width() + gap);
    let doing = if rest >= 6 && !shown.doing.is_empty() {
        format!("{}{}", " ".repeat(gap), truncate(&shown.doing, rest))
    } else {
        String::new()
    };
    let used = name.width() + doing.width();
    let fill = " ".repeat(room.saturating_sub(used) + usize::from(!time.is_empty()));
    let mut spans = vec![
        Span::styled(lead, t.accent()),
        Span::styled(format!("{} ", shown.mark), shown.style),
        Span::styled(name, t.text()),
        Span::styled(doing, t.muted()),
        Span::raw(fill),
        Span::styled(time, t.muted()),
    ];
    if selected {
        for span in &mut spans {
            span.style = t.selection_on(span.style);
        }
        spans[2].style = t.selection_primary();
    }
    Line::from(spans)
}

fn subagent(item: &SubagentItem, now_ms: u64) -> Shown {
    let t = theme::get();
    // Harness's `busy` is the only confirmed sign of work: never infer one.
    let (mark, style) = if item.busy {
        ("●", t.accent())
    } else {
        ("○", t.muted())
    };
    Shown {
        mark,
        style,
        name: flat(item.name()),
        doing: item
            .activity
            .as_ref()
            .map(Activity::line)
            .unwrap_or_default(),
        time: format_duration(now_ms.saturating_sub(item.started_at_ms)),
    }
}

fn finished(other: &OtherSubagent, now_ms: u64) -> Shown {
    let t = theme::get();
    let ended = other.ended.as_ref();
    let (mark, style, state) = match ended.map(|ended| ended.outcome) {
        _ if other.running => ("●", t.accent(), "started by a subagent"),
        Some(Outcome::Completed) => ("✓", t.fg(t.good), ""),
        Some(Outcome::Stopped) => ("⊘", t.fg(t.warn), "stopped"),
        Some(Outcome::Failed) => ("✕", t.fg(t.bad), "failed"),
        None => ("○", t.muted(), "finished earlier"),
    };
    Shown {
        mark,
        style,
        name: flat(other.name()),
        doing: match ended.and_then(|ended| ended.result.as_deref()) {
            Some(result) if state.is_empty() => flat(result),
            _ => state.into(),
        },
        time: ended.map_or_else(String::new, |ended| ago(ended.ended_at_ms, now_ms)),
    }
}

fn workflow(flow: &WorkflowItem, now_ms: u64) -> Shown {
    let t = theme::get();
    let (mark, style) = match flow.state {
        WorkflowState::Running if flow.members_executing > 0 => ("◆", t.accent()),
        WorkflowState::Running => ("◇", t.accent()),
        WorkflowState::Completed => ("✓", t.fg(t.good)),
        WorkflowState::Cancelled => ("⊘", t.fg(t.warn)),
        WorkflowState::Error => ("✕", t.fg(t.bad)),
    };
    let progress = flow.progress_label();
    Shown {
        mark,
        style,
        name: flat(&flow.label),
        doing: match flow.phase.as_deref().filter(|_| flow.ended_at_ms.is_none()) {
            Some(phase) => format!("{} · {progress}", flat(phase)),
            None => progress,
        },
        time: match flow.ended_at_ms {
            Some(at) => ago(at, now_ms),
            None => format_duration(now_ms.saturating_sub(flow.started_at_ms)),
        },
    }
}

pub(super) fn member_mark(member: &WorkflowMember) -> (&'static str, Style) {
    let t = theme::get();
    match (member.outcome, &member.subagent) {
        (Some(MemberOutcome::Completed), _) => ("✓", t.fg(t.good)),
        (Some(MemberOutcome::Failed), _) => ("✕", t.fg(t.bad)),
        (Some(MemberOutcome::Cancelled), _) => ("⊘", t.fg(t.warn)),
        (None, Some(item)) if item.busy => ("●", t.accent()),
        _ => ("○", t.muted()),
    }
}

fn member(member: &WorkflowMember, now_ms: u64) -> Shown {
    let (mark, style) = member_mark(member);
    let run = member.subagent.as_ref().map(|item| subagent(item, now_ms));
    let (doing, time) = match (member.outcome, run) {
        (Some(outcome), _) => (outcome.label().to_owned(), String::new()),
        (None, Some(run)) => (run.doing, run.time),
        (None, None) => Default::default(),
    };
    Shown {
        mark,
        style,
        name: flat(&member.label),
        doing,
        time,
    }
}

fn job(job: &JobItem, now_ms: u64) -> Shown {
    let t = theme::get();
    let (mark, style) = match job.state {
        JobState::Running => ("•", t.accent()),
        JobState::Stopping => ("◐", t.fg(t.warn)),
        JobState::Completed => ("✓", t.fg(t.good)),
        JobState::Killed => ("⊘", t.fg(t.warn)),
        JobState::Failed => ("✕", t.fg(t.bad)),
    };
    let mut doing = flat(&job.kind);
    if let Some(progress) = job.progress.as_ref().filter(|_| !job.state.settled()) {
        doing = format!("{doing} · {}", flat(progress));
    }
    if !matches!(job.state, JobState::Running | JobState::Completed) {
        doing = format!("{doing} · {}", job.state.label());
    }
    Shown {
        mark,
        style,
        name: flat(if job.label.is_empty() {
            &job.kind
        } else {
            &job.label
        }),
        doing,
        time: match job.ended_at_ms {
            Some(at) => ago(at, now_ms),
            None => format_duration(now_ms.saturating_sub(job.started_at_ms)),
        },
    }
}

fn schedule(item: &ScheduleItem, now_ms: u64) -> Shown {
    let t = theme::get();
    let (mark, style, time) = match item.state {
        ScheduleState::Waiting => ("○", t.accent(), due_in(item, now_ms)),
        ScheduleState::Running => ("●", t.accent(), "running".into()),
        ScheduleState::Paused => ("‖", t.muted(), "paused".into()),
    };
    let elsewhere = (!item.here).then_some("another session");
    let doing: Vec<&str> = item
        .repeat
        .as_deref()
        .into_iter()
        .chain(elsewhere)
        .collect();
    Shown {
        mark,
        style,
        name: flat(&item.title),
        doing: flat(&doing.join(" · ")),
        time,
    }
}

fn ago(at: u64, now_ms: u64) -> String {
    format!("{} ago", format_duration(now_ms.saturating_sub(at)))
}

/// `in 4m 05s`, or `due` once its time has come.
pub(super) fn due_in(item: &ScheduleItem, now_ms: u64) -> String {
    match item.next_ms.saturating_sub(now_ms) {
        0..=999 => "due".into(),
        left => format!("in {}", format_duration(left)),
    }
}

impl Notice {
    fn style(&self) -> Style {
        let t = theme::get();
        match self.tone {
            NoticeTone::Info => t.accent(),
            NoticeTone::Warning => t.fg(t.warn),
            NoticeTone::Error => t.fg(t.bad),
        }
    }
}

fn notice_line(notice: &Notice, width: usize) -> Line<'static> {
    Line::styled(truncate(&flat(&notice.text), width), notice.style())
}
