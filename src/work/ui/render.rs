//! Drawing for the `/work` dashboard: the frame, its footer and the rows of
//! each stage.

use super::schedules::overview_schedule_row;
use super::{Notice, NoticeTone, OutputLine, SPINNER_CADENCE, Stage, State, WorkUi};
use crate::display;
use crate::theme;
use crate::tokens::compact;
use crate::transcript::{Thinking, truncate};
use crate::work::conversation::{Conversation, Status};
use crate::work::model::{
    JobItem, JobState, MAX_OUTPUT_TAIL, MemberOutcome, OtherSubagent, OutputChannel, SubagentItem,
    WorkDetail, WorkflowItem, WorkflowMember, WorkflowState,
};
use ratatui::{
    Frame,
    layout::{Margin, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
};
use std::collections::HashMap;
use std::time::Instant;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// Lines converted to rows in one frame. The tail retains more, but a dashboard
/// frame only ever shows a few dozen rows; building all 2,000 was pure churn.
pub(super) const MAX_RENDERED_OUTPUT_LINES: usize = 256;
const COMPACT_WIDTH: u16 = 40;
const COMPACT_HEIGHT: u16 = 9;
const MAX_FRAME_WIDTH: u16 = 112;
/// Width of the dialog shown when there is no work to list.
const MESSAGE_FRAME_WIDTH: u16 = 84;

impl WorkUi {
    fn footer_hint(&self) -> String {
        let (enter, interrupt, stop, exit): (bool, bool, Option<&str>, &str) =
            match &self.top().stage {
                Stage::Overview => {
                    let interrupt = self
                        .selected_subagent()
                        .is_some_and(|item| item.interruptible);
                    (
                        self.overview_selected().is_some(),
                        interrupt,
                        None,
                        "esc close",
                    )
                }
                Stage::Workflow(_) => (
                    self.selected_member().is_some_and(|member| {
                        member.subagent.is_some() || self.summary.capabilities.conversations
                    }),
                    false,
                    None,
                    "esc back",
                ),
                Stage::Subagent(_) => (
                    false,
                    self.selected_subagent()
                        .is_some_and(|item| item.interruptible),
                    None,
                    "esc back",
                ),
                Stage::Conversation(_) => return self.conversation_hint(),
                Stage::Schedule(_) => return self.schedule_hint(),
                Stage::Job(_) => {
                    let running = self
                        .selected_job()
                        .is_some_and(|job| job.state == JobState::Running);
                    let armed = self.armed_stop.as_ref().is_some_and(|armed| {
                        self.selected_job()
                            .is_some_and(|job| job.key() == armed.key)
                    });
                    (
                        false,
                        false,
                        if running {
                            Some(if armed { "k confirm stop" } else { "k stop" })
                        } else {
                            None
                        },
                        "esc back",
                    )
                }
            };
        let scroll = matches!(self.top().stage, Stage::Subagent(_) | Stage::Job(_));
        let mut parts = Vec::new();
        // Nothing to select in a dashboard that only explains itself.
        if scroll || !self.message_only() {
            parts.push("↑↓".to_owned() + if scroll { " scroll" } else { " select" });
        }
        if enter {
            parts.push("enter inspect".into());
        }
        if interrupt {
            parts.push("k interrupt".into());
        }
        if let Some(stop) = stop {
            parts.push(stop.into());
        }
        if self.is_detail() {
            parts.push("pgup/pgdn page".into());
        }
        parts.push(exit.into());
        parts.join(" · ")
    }

    /// Whether the overview has a message and no list.
    fn message_only(&self) -> bool {
        matches!(
            self.state,
            State::NoBridge | State::Unavailable | State::Empty
        ) && self.top().stage == Stage::Overview
    }

    pub fn render(&mut self, frame: &mut Frame, now: Instant) {
        let area = frame.area();
        if area.width < COMPACT_WIDTH || area.height < COMPACT_HEIGHT {
            self.compact = true;
            self.render_compact(frame, area);
            return;
        }
        self.compact = false;
        // With nothing to list, a small dialog says so over the dimmed screen
        // instead of an empty dashboard.
        let message_only = self.message_only();
        let rect = if message_only {
            let width = area.width.saturating_sub(2).min(MESSAGE_FRAME_WIDTH);
            // The frame's borders and the body's margins.
            self.view_width = usize::from(width.saturating_sub(6)).max(1);
            let rows = self.build_rows(now).len();
            let height = u16::try_from(rows + 2).unwrap_or(u16::MAX);
            crate::dialog::place(area, width, height)
        } else {
            let width = area.width.saturating_sub(2).min(MAX_FRAME_WIDTH);
            Rect {
                x: area.x + (area.width.saturating_sub(width)) / 2,
                y: area.y,
                width,
                height: area.height,
            }
        };
        let t = theme::get();
        if message_only {
            crate::dialog::backdrop(frame);
            frame.render_widget(Clear, rect);
        } else {
            // The dashboard owns the whole screen; clearing only the frame
            // would leave stale footer/transcript cells in the margins.
            frame.render_widget(Clear, area);
        }
        let conversation = matches!(self.top().stage, Stage::Conversation(_));
        let (left, right) = if conversation {
            self.conversation_titles(usize::from(rect.width.saturating_sub(4)))
        } else {
            (" Work ".to_owned(), String::new())
        };
        let state = match &self.state {
            State::Loading => " reading ",
            State::Ready | State::Empty => " live ",
            State::Unavailable => " unavailable ",
            State::NoBridge => " no bridge ",
            State::Disconnected => " paused ",
            State::Error(_) => " error ",
        };
        let base = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(t.focus_border())
            .title_top(
                Line::from(Span::styled(left, t.accent().add_modifier(Modifier::BOLD)))
                    .left_aligned(),
            )
            .title_top(
                Line::from(Span::styled(
                    if conversation && self.can_read() {
                        right
                    } else {
                        state.to_owned()
                    },
                    t.muted(),
                ))
                .right_aligned(),
            );
        let inner = base.inner(rect);
        let body = inner.inner(Margin::new(2, 0));
        self.view_width = usize::from(body.width).max(1);
        self.view_height = usize::from(inner.height).max(1);

        if self.snapshot.is_some()
            && self.top().stage == Stage::Overview
            && self.top().selected.is_none()
        {
            self.reconcile();
        }
        if conversation {
            self.render_conversation(frame, body);
            let hint = self.footer_hint();
            let hint = crate::dialog::hint_line(&hint, usize::from(rect.width.saturating_sub(6)));
            crate::mouse::hints(rect.x + 1, rect.bottom() - 1, rect.right() - 1, &hint);
            crate::mouse::surface(body);
            frame.render_widget(base.title_bottom(hint), rect);
            return;
        }
        let rows = self.build_rows(now);
        self.total_rows = rows.len();
        self.row_index.clear();
        for (index, row) in rows.iter().enumerate() {
            if let Some(key) = &row.key {
                self.row_index.insert(key.clone(), index);
            }
        }
        self.ensure_selected_visible();
        let max_scroll = self.total_rows.saturating_sub(self.view_height);
        if self.follow_output && matches!(self.top().stage, Stage::Job(_)) {
            self.top_mut().scroll = max_scroll;
        }
        if self.top().scroll > max_scroll {
            self.top_mut().scroll = max_scroll;
        }
        let start = self.top().scroll.min(max_scroll);
        let keys = self.nav_keys();
        let visible: Vec<Line> = rows
            .into_iter()
            .skip(start)
            .take(self.view_height)
            .enumerate()
            .map(|(line, row)| {
                if let Some(key) = &row.key
                    && let Some(index) = keys.iter().position(|shown| shown == key)
                {
                    let area = Rect::new(body.x, body.y + line as u16, body.width, 1);
                    crate::mouse::row(area, index, key);
                }
                row.line
            })
            .collect();
        // Compute the hint only after the selection has been re-anchored for
        // this frame, so a first snapshot never draws a footer that omits Enter.
        let hint = self.footer_hint();
        let hint = crate::dialog::hint_line(&hint, usize::from(rect.width.saturating_sub(6)));
        crate::mouse::hints(rect.x + 1, rect.bottom() - 1, rect.right() - 1, &hint);
        crate::mouse::surface(body);
        let block = base.title_bottom(hint);
        frame.render_widget(block, rect);
        frame.render_widget(Paragraph::new(visible), body);
    }

    fn conversation_hint(&self) -> String {
        let mut parts = vec!["↑↓ scroll"];
        if !self.follow_output {
            parts.push("end latest");
        }
        if self.can_read()
            && self
                .conversation_position()
                .is_none_or(|(_, count)| count > 1)
        {
            parts.push("n next");
            parts.push("p previous");
        }
        parts.push(
            match self.conversation.as_ref().map(Conversation::thinking) {
                Some(Thinking::Full) => "t fold thinking",
                _ => "t show thinking",
            },
        );
        if self.conversation_facts().is_some() {
            parts.push("i details");
        }
        if self.can_read()
            && self
                .conversation_run()
                .is_some_and(|item| item.interruptible)
        {
            parts.push("k interrupt");
        }
        parts.push("esc back");
        parts.join(" · ")
    }

    /// ` Subagent 2 of 3 · name ` and what it is doing, within `width`.
    fn conversation_titles(&self, width: usize) -> (String, String) {
        let Some(conversation) = &self.conversation else {
            return (" Subagent ".into(), String::new());
        };
        let mut right = match conversation.status {
            Status::Reading => "reading".to_owned(),
            Status::Running => "● running".to_owned(),
            Status::Idle if self.conversation_facts().is_some() => "○ idle".to_owned(),
            Status::Idle => "finished".to_owned(),
            Status::Failed(_) => "unavailable".to_owned(),
        };
        if let Some(run) = self.conversation_run() {
            let elapsed = self.now_ms().saturating_sub(run.started_at_ms);
            right = format!("{right} · {}", format_duration(elapsed));
        }
        let right = format!(" {right} ");
        let place = match self.conversation_position() {
            Some((index, count)) if count > 1 => format!("Subagent {} of {count}", index + 1),
            _ => "Subagent".to_owned(),
        };
        let left = format!("{place} · {}", flat(&conversation.target.name));
        let room = width.saturating_sub(right.width() + 3).max(8);
        (format!(" {} ", truncate(&left, room)), right)
    }

    fn render_conversation(&mut self, frame: &mut Frame, mut body: Rect) {
        let t = theme::get();
        // One row above the conversation, so a notice never moves with it.
        if let Some(notice) = &self.notice
            && body.height > 1
        {
            let area = Rect { height: 1, ..body };
            frame.render_widget(notice_line(notice, t, self.view_width), area);
            body = Rect {
                y: body.y + 1,
                height: body.height - 1,
                ..body
            };
        }
        self.view_height = usize::from(body.height).max(1);
        let Some(conversation) = &mut self.conversation else {
            return;
        };
        let (total, moved) = conversation.layout(self.view_width);
        let max = total.saturating_sub(self.view_height);
        let scroll = if self.follow_output {
            max
        } else {
            self.top().scroll.saturating_add_signed(moved).min(max)
        };
        self.total_rows = total;
        self.top_mut().scroll = scroll;
        let Some(conversation) = &self.conversation else {
            return;
        };
        let lines = match &conversation.status {
            Status::Reading => vec![Line::styled("Reading the conversation…", t.muted())],
            Status::Failed(message) => crate::wrap::wrap(
                &[Span::styled(
                    format!("Could not show the conversation: {}", flat(message)),
                    t.fg(t.bad),
                )],
                self.view_width,
                &[],
                &[],
            ),
            _ if total == 0 => vec![Line::styled("Nothing said yet.", t.muted())],
            _ => conversation.rows(scroll, self.view_height),
        };
        frame.render_widget(Paragraph::new(lines), body);
    }

    fn render_compact(&mut self, frame: &mut Frame, area: Rect) {
        let t = theme::get();
        let counts = self
            .summary
            .counts
            .label()
            .unwrap_or_else(|| "No active work".into());
        let state = match &self.state {
            State::NoBridge => {
                Some("Work needs the Harness bridge (not available with --no-bridge)")
            }
            State::Disconnected => Some("Harness bridge disconnected"),
            State::Unavailable => Some("Jobs and subagents are not installed in this profile"),
            State::Loading => Some("Reading Harness work…"),
            State::Empty => Some("No active workflows, subagents, jobs or schedules"),
            State::Ready | State::Error(_) => None,
        };
        frame.render_widget(Clear, area);
        let mut lines = Vec::new();
        if let Some(notice) = self
            .notice
            .as_ref()
            .filter(|notice| notice.tone == NoticeTone::Error)
        {
            lines.push(Line::styled(
                truncate(&flat(&notice.text), usize::from(area.width)),
                t.fg(t.bad),
            ));
        } else {
            if let Some(state) = state {
                lines.push(Line::styled(
                    truncate(state, usize::from(area.width)),
                    t.muted(),
                ));
            } else {
                lines.push(Line::styled(
                    truncate(&counts, usize::from(area.width)),
                    t.subdued(),
                ));
            }
        }
        lines.push(Line::styled("esc close", t.muted()));
        lines.truncate(usize::from(area.height));
        if let Some(line) = lines.get(1) {
            crate::mouse::hints(area.x, area.y + 1, area.right(), line);
        }
        frame.render_widget(Paragraph::new(lines), area);
    }

    fn build_rows(&mut self, now: Instant) -> Vec<Row> {
        let notice = self.notice.clone();
        let mut rows = match self.top().stage.clone() {
            Stage::Overview => self.overview_rows(now),
            Stage::Workflow(id) => self.workflow_rows(&id),
            Stage::Subagent(run_id) => self.subagent_rows(&run_id),
            // Drawn by `render_conversation`, which only lays out what shows.
            Stage::Conversation(_) => Vec::new(),
            Stage::Job(id) => self.job_rows(&id, now),
            Stage::Schedule(id) => self.schedule_rows(&id),
        };
        if !matches!(self.top().stage, Stage::Overview)
            && let Some(notice) = notice
        {
            rows.insert(0, Row::blank());
            rows.insert(
                0,
                Row::line(notice_line(&notice, theme::get(), self.view_width)),
            );
        }
        rows
    }

    pub(super) fn overview_rows(&mut self, now: Instant) -> Vec<Row> {
        let t = theme::get();
        let mut rows = Vec::new();
        let notice = self.notice.clone();
        let width = self.view_width;
        let say = |rows: &mut Vec<Row>, text: String, style: Style| {
            rows.extend(
                crate::wrap::wrap(&[Span::styled(text, style)], width, &[], &[])
                    .into_iter()
                    .map(Row::line),
            );
        };
        let add_notice = |rows: &mut Vec<Row>| {
            if let Some(notice) = notice.as_ref() {
                rows.push(Row::line(notice_line(notice, t, self.view_width)));
                rows.push(Row::blank());
            }
        };
        match &self.state {
            State::Loading => {
                rows.push(Row::line(Line::from(vec![
                    Span::styled(spinner(now, self.opened_at), t.accent()),
                    Span::styled("  Reading Harness work…", t.muted()),
                ])));
                add_notice(&mut rows);
                return rows;
            }
            State::NoBridge => {
                say(
                    &mut rows,
                    "Work needs the Harness bridge, which is not connected.".into(),
                    t.fg(t.bad),
                );
                rows.push(Row::blank());
                say(
                    &mut rows,
                    "Start dshrs without --no-bridge to inspect subagents, workflows, jobs and schedules."
                        .into(),
                    t.muted(),
                );
                add_notice(&mut rows);
                return rows;
            }
            State::Disconnected => {
                say(
                    &mut rows,
                    "Harness bridge disconnected. Work is paused.".into(),
                    t.fg(t.bad),
                );
                add_notice(&mut rows);
                return rows;
            }
            State::Error(message) => {
                say(
                    &mut rows,
                    format!("Could not read Harness work: {}", flat(message)),
                    t.fg(t.bad),
                );
                rows.push(Row::blank());
            }
            State::Unavailable => {
                let missing = self.missing_services();
                say(
                    &mut rows,
                    format!(
                        "Not installed in this profile: {}.",
                        if missing.is_empty() {
                            "work services".into()
                        } else {
                            missing
                        }
                    ),
                    t.muted(),
                );
                add_notice(&mut rows);
                return rows;
            }
            State::Empty => {
                say(
                    &mut rows,
                    "No active workflows, subagents, jobs or schedules.".into(),
                    t.muted(),
                );
                let missing = self.missing_services();
                if !missing.is_empty() {
                    say(
                        &mut rows,
                        format!("Not installed in this profile: {missing}."),
                        t.muted(),
                    );
                }
                add_notice(&mut rows);
                return rows;
            }
            State::Ready => {}
        }
        let Some(snapshot) = &self.snapshot else {
            return rows;
        };
        rows.push(Row::line(Line::styled(
            truncate(
                // The footer and the header share the one cheap bridge count,
                // even if the last full roster snapshot is a beat older.
                &self
                    .summary
                    .counts
                    .label()
                    .unwrap_or_else(|| "no active work".into()),
                self.view_width,
            ),
            t.muted(),
        )));
        rows.push(Row::blank());
        add_notice(&mut rows);
        let selected = self.top().selected.clone();
        let now_ms = self.now_ms();
        let width = self.view_width;
        if !snapshot.workflows.is_empty() {
            rows.push(Row::heading("WORKFLOWS"));
            for item in &snapshot.workflows {
                let key = item.key().as_wire();
                rows.push(overview_workflow_row(
                    item,
                    &key,
                    selected.as_deref() == Some(key.as_str()),
                    width,
                    now_ms,
                ));
            }
        }
        if !snapshot.subagents.is_empty() {
            if !rows.is_empty() {
                rows.push(Row::blank());
            }
            rows.push(Row::heading("SUBAGENTS"));
            for item in &snapshot.subagents {
                let key = item.key().as_wire();
                rows.push(overview_subagent_row(
                    item,
                    &key,
                    selected.as_deref() == Some(key.as_str()),
                    width,
                    now_ms,
                ));
            }
        }
        if !snapshot.jobs.is_empty() {
            if !rows.is_empty() {
                rows.push(Row::blank());
            }
            rows.push(Row::heading("JOBS"));
            for item in &snapshot.jobs {
                let key = item.key().as_wire();
                rows.push(overview_job_row(
                    item,
                    &key,
                    selected.as_deref() == Some(key.as_str()),
                    width,
                    now_ms,
                ));
            }
        }
        if !snapshot.schedules.is_empty() {
            rows.push(Row::blank());
            rows.push(Row::heading("SCHEDULES"));
            for item in &snapshot.schedules {
                let selected = selected.as_deref() == Some(item.key().as_wire().as_str());
                rows.push(overview_schedule_row(item, selected, width, now_ms));
            }
        }
        if !snapshot.others.is_empty() {
            rows.push(Row::blank());
            rows.push(Row::heading("OTHER SUBAGENTS"));
            for item in &snapshot.others {
                let key = item.key().as_wire();
                rows.push(other_subagent_row(
                    item,
                    &key,
                    selected.as_deref() == Some(key.as_str()),
                    width,
                ));
            }
        }
        let missing = self.missing_services();
        if !missing.is_empty() {
            rows.push(Row::blank());
            rows.push(Row::line(Line::styled(
                format!("Not installed in this profile: {missing}."),
                t.muted(),
            )));
        }
        rows
    }

    fn workflow_rows(&self, id: &str) -> Vec<Row> {
        let t = theme::get();
        let mut rows = Vec::new();
        let Some(WorkDetail::Workflow(workflow)) = self
            .detail
            .as_ref()
            .filter(|detail| matches!(detail, WorkDetail::Workflow(item) if item.id == id))
        else {
            rows.push(Row::line(Line::styled(
                "No active work to inspect.",
                t.muted(),
            )));
            return rows;
        };
        let width = self.view_width;
        rows.push(Row::heading(format!(
            "Workflow · {}",
            flat(&workflow.label)
        )));
        rows.push(Row::blank());
        if let Some(description) = workflow
            .description
            .as_deref()
            .filter(|text| !text.is_empty())
        {
            rows.push(Row::fact("description", description, width));
        }
        rows.push(Row::fact("state", workflow.state.label(), width));
        if let Some(phase) = &workflow.phase {
            rows.push(Row::fact("phase", phase, width));
        }
        if let Some(log) = &workflow.log {
            rows.push(Row::fact("log", log, width));
        }
        let elapsed = format_duration(self.now_ms().saturating_sub(workflow.started_at_ms));
        rows.push(Row::fact("elapsed", &elapsed, width));
        rows.push(Row::fact("agents", &workflow.progress_label(), width));
        rows.push(Row::fact("run id", &workflow.id, width));
        if workflow.members.is_empty() {
            rows.push(Row::blank());
            rows.push(Row::line(Line::styled(
                "No members published yet.",
                t.muted(),
            )));
            return rows;
        }
        let selected = self.top().selected.clone();
        let mut groups: Vec<(Option<String>, Vec<&WorkflowMember>)> = Vec::new();
        let mut group_index: HashMap<Option<&str>, usize> = HashMap::new();
        for member in &workflow.members {
            let phase = member.phase.as_deref();
            match group_index.get(&phase) {
                Some(index) => groups[*index].1.push(member),
                None => {
                    group_index.insert(phase, groups.len());
                    groups.push((member.phase.clone(), vec![member]));
                }
            }
        }
        for (phase, members) in groups {
            rows.push(Row::blank());
            if let Some(phase) = phase {
                rows.push(Row::heading(flat(&phase)));
            }
            for member in members {
                let key = member.key(&workflow.id);
                rows.push(member_row(
                    member,
                    &key,
                    selected.as_deref() == Some(key.as_str()),
                    width,
                    self.now_ms(),
                ));
            }
        }
        rows
    }

    pub(super) fn subagent_rows(&self, run_id: &str) -> Vec<Row> {
        let t = theme::get();
        let mut rows = Vec::new();
        let item = match &self.detail {
            Some(WorkDetail::Subagent(item)) if item.run_id == run_id => item,
            _ => {
                rows.push(Row::line(Line::styled("Loading subagent…", t.muted())));
                return rows;
            }
        };
        let width = self.view_width;
        rows.push(Row::heading(format!("Subagent · {}", flat(item.name()))));
        rows.push(Row::blank());
        let headline = match (&item.activity, &item.output_tail) {
            (Some(activity), _) => match &activity.title {
                Some(title) if !title.is_empty() => {
                    format!("{} · {}", activity.word.label(), flat(title))
                }
                _ => activity.word.label().to_owned(),
            },
            (None, _) if item.local => "no activity reported".into(),
            (None, _) => "provider-managed".into(),
        };
        rows.push(Row::line(Line::from(vec![
            Span::styled(
                if item.busy { "●" } else { "○" },
                if item.busy { t.accent() } else { t.muted() },
            ),
            Span::raw(" "),
            Span::styled(truncate(&headline, width.saturating_sub(4)), t.subdued()),
        ])));
        if let Some(tail) = &item.output_tail {
            rows.push(Row::line(Line::from(vec![
                Span::styled("  output  ", t.muted()),
                Span::styled(tail_text(tail, width.saturating_sub(10)), t.text()),
            ])));
        }
        rows.push(Row::blank());
        if let Some(route) = &item.route {
            rows.push(Row::fact("model", &route.label(), width));
            if let Some(effort) = &route.reasoning_effort {
                rows.push(Row::fact("reasoning", effort, width));
            }
        }
        rows.push(Row::fact("backend", &item.backend, width));
        if item.activity.is_none() {
            rows.push(Row::fact(
                "activity",
                if item.local {
                    "no activity reported"
                } else {
                    "provider-managed"
                },
                width,
            ));
        }
        let (clock_label, clock_ms) = match item.timing {
            Some(timing) => ("active time", timing.active_ms(item.busy, self.now_ms())),
            None => ("elapsed", self.now_ms().saturating_sub(item.started_at_ms)),
        };
        rows.push(Row::fact(clock_label, &format_duration(clock_ms), width));
        if let Some(tokens) = item.tokens {
            rows.push(Row::fact("tokens", &compact(tokens), width));
        }
        if let Some(mode) = item.mode {
            rows.push(Row::fact("mode", mode.label(), width));
        }
        if let Some(membership) = &item.membership {
            rows.push(Row::blank());
            rows.push(Row::fact("workflow", &membership.workflow_label, width));
            if let Some(phase) = &membership.phase {
                rows.push(Row::fact("phase", phase, width));
            }
            rows.push(Row::fact("member", &membership.member_label, width));
        }
        rows.push(Row::blank());
        if item.interruptible {
            rows.push(Row::fact("interrupt", "available", width));
        }
        rows.push(Row::fact(
            if item.local { "session" } else { "execution" },
            &item.id,
            width,
        ));
        if let Some(status) = item.agent_status {
            rows.push(Row::fact("agent status", status.label(), width));
        }
        if let Some(residency) = item.residency {
            rows.push(Row::fact("residency", residency.label(), width));
        }
        if let Some(has_children) = item.has_children {
            rows.push(Row::fact(
                "child sessions",
                if has_children { "yes" } else { "no" },
                width,
            ));
        }
        rows.push(Row::fact("lineage", "direct child of this session", width));
        rows.push(Row::fact("run id", &item.run_id, width));
        rows.push(Row::fact(
            "local agent",
            if item.local { "yes" } else { "no" },
            width,
        ));
        rows
    }

    pub(super) fn job_rows(&self, id: &str, _now: Instant) -> Vec<Row> {
        let t = theme::get();
        let mut rows = Vec::new();
        let Some(job) = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.jobs.iter().find(|job| job.id == id))
        else {
            rows.push(Row::line(Line::styled(
                "No active work to inspect.",
                t.muted(),
            )));
            return rows;
        };
        let width = self.view_width;
        let title = if job.label.is_empty() {
            &job.kind
        } else {
            &job.label
        };
        rows.push(Row::heading(format!("Job · {}", flat(title))));
        rows.push(Row::blank());
        rows.push(Row::fact("status", job.state.label(), width));
        rows.push(Row::fact("kind", &job.kind, width));
        if let Some(progress) = &job.progress {
            rows.push(Row::fact("progress", progress, width));
        }
        if let Some(detail) = &job.detail {
            rows.push(Row::fact("detail", detail, width));
        }
        let elapsed = format_duration(self.now_ms().saturating_sub(job.started_at_ms));
        rows.push(Row::fact("elapsed", &elapsed, width));
        rows.push(Row::fact("owner", job.ownership.label(), width));
        if let Some(tail) = &self.output {
            rows.push(Row::blank());
            rows.push(Row::heading("OUTPUT"));
            if tail.lines.is_empty() && tail.partial.is_empty() {
                if tail.gap {
                    rows.push(Row::line(Line::styled(
                        "… earlier output not retained …",
                        t.muted(),
                    )));
                } else {
                    rows.push(Row::line(Line::styled("No output yet.", t.muted())));
                }
            } else {
                let mut gap_pending = tail.gap;
                let lines: Vec<&OutputLine> = tail.lines().collect();
                let start = lines.len().saturating_sub(MAX_RENDERED_OUTPUT_LINES);
                if start > 0 {
                    rows.push(Row::line(Line::styled(
                        "… earlier output not shown …",
                        t.muted(),
                    )));
                }
                for line in &lines[start..] {
                    if line.gap_before || gap_pending {
                        rows.push(Row::line(Line::styled(
                            "… earlier output not retained …",
                            t.muted(),
                        )));
                        gap_pending = false;
                    }
                    rows.push(output_row(line, width, t));
                }
                if gap_pending {
                    rows.push(Row::line(Line::styled(
                        "… earlier output not retained …",
                        t.muted(),
                    )));
                }
                if !tail.partial.is_empty() {
                    rows.push(output_row(
                        &OutputLine {
                            text: tail.partial.clone(),
                            channel: tail.partial_channel,
                            gap_before: false,
                        },
                        width,
                        t,
                    ));
                }
            }
        }
        rows.push(Row::blank());
        rows.push(Row::fact("job id", &job.id, width));
        rows
    }
}

pub(super) struct Row {
    pub(super) line: Line<'static>,
    pub(super) key: Option<String>,
}

impl Row {
    pub(super) fn line(line: Line<'static>) -> Self {
        Self { line, key: None }
    }

    pub(super) fn heading(text: impl Into<String>) -> Self {
        Self {
            line: Line::styled(
                text.into(),
                theme::get().tool().add_modifier(Modifier::BOLD),
            ),
            key: None,
        }
    }

    pub(super) fn blank() -> Self {
        Self::line(Line::default())
    }

    pub(super) fn fact(key: &str, value: &str, width: usize) -> Self {
        let t = theme::get();
        let key_width = 14.min(width.saturating_sub(2) / 2);
        let value_width = width.saturating_sub(key_width + 2).max(1);
        let line = Line::from(vec![
            Span::styled(format!("{key:<key_width$}"), t.muted()),
            Span::raw(" "),
            Span::styled(truncate(&flat(value), value_width), t.subdued()),
        ]);
        Self::line(line)
    }
}

fn overview_workflow_row(
    item: &WorkflowItem,
    key: &str,
    selected: bool,
    width: usize,
    now_ms: u64,
) -> Row {
    let t = theme::get();
    let mark = match item.state {
        WorkflowState::Running if item.members_executing > 0 => "●".to_owned(),
        WorkflowState::Running => "◉".to_owned(),
        WorkflowState::Completed => "✓".into(),
        WorkflowState::Cancelled => "⊘".into(),
        WorkflowState::Error => "✕".into(),
    };
    let mark_style = match item.state {
        WorkflowState::Running => t.accent(),
        WorkflowState::Completed => t.fg(t.good),
        WorkflowState::Cancelled => t.fg(t.warn),
        WorkflowState::Error => t.fg(t.bad),
    };
    let name = flat(&item.label);
    let segments = vec![
        Segment::new(&item.progress_label(), " · ", 2),
        Segment::new(
            &format_duration(now_ms.saturating_sub(item.started_at_ms)),
            " ",
            3,
        ),
    ];
    let body = fit_segments(&name, segments, width.saturating_sub(5));
    Row {
        key: Some(key.to_owned()),
        line: row_line(selected, &mark, mark_style, &body, t),
    }
}

fn overview_subagent_row(
    item: &SubagentItem,
    key: &str,
    selected: bool,
    width: usize,
    now_ms: u64,
) -> Row {
    let t = theme::get();
    // Harness's `busy` flag is the only confirmed executing state. Keep the
    // activity word from the existing projection; never synthesize a state
    // when the child has no projected activity.
    let (mark, mark_style) = if item.busy {
        ("●", t.accent())
    } else {
        ("○", t.muted())
    };
    let name = flat(item.name());
    let mut segments = Vec::new();
    if let Some(activity) = &item.activity {
        let mut word = activity.word.label().to_owned();
        if let Some(title) = activity.title.as_deref().filter(|title| !title.is_empty()) {
            word.push_str(" · ");
            word.push_str(&flat(title));
        }
        segments.push(Segment::new(&word, " · ", 1));
    }
    if item.activity.is_none() && flat(&item.backend) != name {
        segments.push(Segment::new(&item.backend, " · ", 4));
    }
    segments.push(Segment::new(
        &format_duration(now_ms.saturating_sub(item.started_at_ms)),
        " ",
        5,
    ));
    let body = fit_segments(&name, segments, width.saturating_sub(5));
    Row {
        key: Some(key.to_owned()),
        line: row_line(selected, mark, mark_style, &body, t),
    }
}

fn other_subagent_row(item: &OtherSubagent, key: &str, selected: bool, width: usize) -> Row {
    let t = theme::get();
    let (mark, mark_style, state) = if item.running {
        ("●", t.accent(), "running")
    } else {
        ("○", t.muted(), "finished")
    };
    let mut segments = vec![Segment::new(state, " · ", 1)];
    if item.depth > 1 {
        segments.push(Segment::new("started by a subagent", " · ", 2));
    }
    let body = fit_segments(&flat(item.name()), segments, width.saturating_sub(5));
    Row {
        key: Some(key.to_owned()),
        line: row_line(selected, mark, mark_style, &body, t),
    }
}

fn overview_job_row(item: &JobItem, key: &str, selected: bool, width: usize, now_ms: u64) -> Row {
    let t = theme::get();
    let (mark, mark_style) = match item.state {
        JobState::Running => ("•", t.subdued()),
        JobState::Stopping => ("◐", t.fg(t.warn)),
    };
    let name = flat(&item.kind);
    let mut segments = Vec::new();
    if !item.label.is_empty() {
        segments.push(Segment::new(&item.label, " ", 4));
    }
    if let Some(progress) = &item.progress {
        segments.push(Segment::new(progress, " · ", 1));
    }
    segments.push(Segment::new(
        &format_duration(now_ms.saturating_sub(item.started_at_ms)),
        " ",
        2,
    ));
    if item.state == JobState::Stopping {
        segments.push(Segment::new("stopping", " ", 3));
    }
    let body = fit_segments(&name, segments, width.saturating_sub(5));
    Row {
        key: Some(key.to_owned()),
        line: row_line(selected, mark, mark_style, &body, t),
    }
}

pub(super) fn member_row(
    item: &WorkflowMember,
    key: &str,
    selected: bool,
    width: usize,
    now_ms: u64,
) -> Row {
    let t = theme::get();
    let (mark, mark_style) = match item.outcome {
        Some(MemberOutcome::Completed) => ("✓".to_owned(), t.fg(t.good)),
        Some(MemberOutcome::Failed) => ("✕".to_owned(), t.fg(t.bad)),
        Some(MemberOutcome::Cancelled) => ("⊘".to_owned(), t.fg(t.warn)),
        None => match &item.subagent {
            Some(child) if child.busy => ("●".to_owned(), t.accent()),
            Some(_) => ("○".to_owned(), t.muted()),
            None => ("○".to_owned(), t.muted()),
        },
    };
    let mut segments = Vec::new();
    if let Some(outcome) = item.outcome {
        segments.push(Segment::new(outcome.label(), " · ", 1));
    } else if let Some(child) = &item.subagent {
        if let Some(activity) = &child.activity {
            let mut word = activity.word.label().to_owned();
            if let Some(title) = activity.title.as_deref().filter(|title| !title.is_empty()) {
                word.push_str(" · ");
                word.push_str(&flat(title));
            }
            segments.push(Segment::new(&word, " · ", 1));
        }
        segments.push(Segment::new(
            &format_duration(now_ms.saturating_sub(child.started_at_ms)),
            " ",
            3,
        ));
    }
    let body = fit_segments(&flat(&item.label), segments, width.saturating_sub(5));
    let mut row = Row {
        key: Some(key.to_owned()),
        line: row_line(selected, &mark, mark_style, &body, t),
    };
    if selected {
        row.key = Some(key.to_owned());
    }
    row
}

fn output_row(line: &OutputLine, width: usize, t: &crate::theme::Theme) -> Row {
    let style = match line.channel {
        Some(OutputChannel::Stderr) => t.fg(t.bad),
        Some(OutputChannel::Log) => t.muted(),
        _ => t.subdued(),
    };
    let text = flat(&line.text);
    Row::line(Line::styled(truncate(&text, width), style))
}

pub(super) fn row_line(
    selected: bool,
    mark: &str,
    mark_style: Style,
    body: &str,
    t: &crate::theme::Theme,
) -> Line<'static> {
    if selected {
        Line::styled(
            format!("› {mark} {body}"),
            t.selected().add_modifier(Modifier::BOLD),
        )
    } else {
        Line::from(vec![
            Span::styled(mark.to_owned(), mark_style),
            Span::raw(" "),
            Span::styled(body.to_owned(), t.subdued()),
        ])
    }
}

fn notice_line(notice: &Notice, t: &crate::theme::Theme, width: usize) -> Line<'static> {
    let style = match notice.tone {
        NoticeTone::Info => t.accent(),
        NoticeTone::Warning => t.fg(t.warn),
        NoticeTone::Error => t.fg(t.bad),
    };
    Line::styled(truncate(&flat(&notice.text), width), style)
}

pub(super) struct Segment {
    text: String,
    separator: &'static str,
    rank: u8,
}

impl Segment {
    pub(super) fn new(text: &str, separator: &'static str, rank: u8) -> Self {
        Self {
            text: flat(text),
            separator,
            rank,
        }
    }
}

/// Drop whole facts, highest rank first. A truncated `127/2` would state a
/// different, smaller truth, so a fact is never cut mid-way by this function.
pub(super) fn fit_segments(name: &str, mut segments: Vec<Segment>, width: usize) -> String {
    let render = |segments: &[Segment]| {
        let mut text = name.to_owned();
        for segment in segments {
            text.push_str(segment.separator);
            text.push_str(&segment.text);
        }
        text
    };
    while !segments.is_empty() && render(&segments).width() > width {
        let worst = segments
            .iter()
            .enumerate()
            .max_by_key(|(_, segment)| segment.rank)
            .map(|(index, _)| index)
            .unwrap_or(0);
        segments.remove(worst);
    }
    truncate(&render(&segments), width.max(1))
}

fn spinner(now: Instant, opened: Instant) -> String {
    let index = (now.duration_since(opened).as_millis() / SPINNER_CADENCE.as_millis()) as usize;
    SPINNER[index % SPINNER.len()].to_owned()
}

pub(crate) fn format_duration(ms: u64) -> String {
    let seconds = ms / 1000;
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3_599 if seconds.is_multiple_of(60) => format!("{}m", seconds / 60),
        60..=3_599 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ if seconds.is_multiple_of(3_600) => format!("{}h", seconds / 3_600),
        _ => format!("{}h {:02}m", seconds / 3_600, (seconds % 3_600) / 60),
    }
}

/// Work text keeps at most this many characters; the output tail retains a
/// smaller bound (`MAX_OUTPUT_TAIL`). Both use the shared flat preset.
pub(super) const WORK_FLAT_CHARS: usize = 4096;

pub(super) fn flat(text: &str) -> String {
    display::work_flat(text, WORK_FLAT_CHARS)
}

/// Newest assistant text, cut from the front so a long answer shows its tail.
pub(super) fn tail_text(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let clean = display::work_flat(text, MAX_OUTPUT_TAIL);
    if clean.width() <= width {
        return clean;
    }
    let mut output: Vec<char> = Vec::new();
    let mut used = 0;
    for ch in clean.chars().rev() {
        let char_width = ch.width().unwrap_or(0);
        if used + char_width > width.saturating_sub(1) {
            break;
        }
        used += char_width;
        output.push(ch);
    }
    output.reverse();
    let mut text: String = output.into_iter().collect();
    text.insert(0, '…');
    text
}
