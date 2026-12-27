//! What the dashboard says of the selected item, beside the roster.

use super::roster::{Entry, Subject};
use super::{OutputLine, WorkUi, flat, running};
use crate::stopwatch::format_duration;
use crate::theme;
use crate::tokens::compact;
use crate::transcript::truncate;
use crate::work::model::{
    Ended, JobItem, OtherSubagent, OutputChannel, Ownership, ScheduleItem, ScheduleState,
    SubagentItem, WorkflowItem, WorkflowMember,
};
use crate::work::store::WorkStore;
use crate::work::tree::{Agent, Mark};
use crate::wrap::wrap;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

/// Output lines laid out in one frame; the tail keeps more than is ever shown.
const MAX_OUTPUT_LINES: usize = 256;

/// Rows of the panel, wrapped to its width.
struct Panel {
    width: usize,
    now_ms: u64,
    rows: Vec<Line<'static>>,
}

impl WorkUi {
    pub(super) fn panel_lines(
        &self,
        entry: &Entry,
        work: &WorkStore,
        width: usize,
        now_ms: u64,
    ) -> Vec<Line<'static>> {
        let mut panel = Panel {
            width: width.max(1),
            now_ms,
            rows: Vec::new(),
        };
        // The panel's own read knows more of a run than the roster.
        let detail = self.detail.as_ref();
        let run = running(entry).map(|item| {
            detail
                .filter(|detail| detail.run_id == item.run_id)
                .unwrap_or(item)
        });
        match entry.subject {
            Subject::Subagent(item) => panel.subagent(item.name(), run.unwrap_or(item)),
            Subject::Other(other) => panel.other(other),
            Subject::Workflow(flow) => panel.workflow(flow),
            Subject::Member(flow, member) => {
                let snapshot = work.snapshot();
                let other = snapshot
                    .and_then(|all| all.others.iter().find(|other| other.id == member.child_id));
                panel.member(flow, member, run, other);
            }
            Subject::Job(job) => {
                panel.job(job);
                self.output_lines(&mut panel, job);
            }
            Subject::Schedule(item) => panel.schedule(item),
        }
        panel.rows
    }

    fn output_lines(&self, panel: &mut Panel, job: &JobItem) {
        let Some(tail) = self.output.as_ref().filter(|tail| tail.job_id == job.id) else {
            return;
        };
        panel.heading("Output");
        let muted = theme::get().muted();
        if tail.lines.is_empty() && tail.partial.is_empty() && !tail.gap {
            let empty = if job.state.settled() {
                "It printed nothing."
            } else {
                "No output yet."
            };
            return panel.say(empty, muted);
        }
        let mut missing = tail.gap;
        let lines: Vec<&OutputLine> = tail.lines().collect();
        let start = lines.len().saturating_sub(MAX_OUTPUT_LINES);
        if start > 0 {
            panel.say("… earlier output not shown …", muted);
        }
        for line in &lines[start..] {
            if line.gap_before || missing {
                panel.say("… some output was not kept …", muted);
                missing = false;
            }
            panel.output(&line.text, line.channel);
        }
        if missing {
            panel.say("… some output was not kept …", muted);
        }
        if !tail.partial.is_empty() {
            panel.output(&tail.partial, tail.partial_channel);
        }
    }
}

impl Panel {
    fn title(&mut self, kind: &str, name: &str) {
        let t = theme::get();
        let name = flat(name);
        self.wrapped(&[
            Span::styled(name, t.bold()),
            Span::styled(format!("  {kind}"), t.muted()),
        ]);
        self.rows.push(Line::default());
    }

    fn heading(&mut self, text: &str) {
        self.rows.push(Line::default());
        let t = theme::get();
        let style = t.subdued().patch(t.bold());
        self.rows.push(Line::styled(text.to_owned(), style));
    }

    fn wrapped(&mut self, spans: &[Span<'static>]) {
        self.rows.extend(wrap(spans, self.width, &[], &[]));
    }

    fn say(&mut self, text: &str, style: Style) {
        self.wrapped(&[Span::styled(text.to_owned(), style)]);
    }

    /// Text of several lines, as it was written.
    fn text(&mut self, heading: &str, text: Option<&str>) {
        let Some(text) = text.filter(|text| !text.trim().is_empty()) else {
            return;
        };
        self.heading(heading);
        for line in text.trim().lines() {
            self.say(&flat(line), theme::get().subdued());
        }
    }

    fn fact(&mut self, key: &str, value: &str) {
        let t = theme::get();
        let column = 10.min(self.width / 2);
        let room = self.width.saturating_sub(column + 1).max(1);
        self.rows.push(Line::from(vec![
            Span::styled(format!("{key:<column$} "), t.muted()),
            Span::styled(truncate(&flat(value), room), t.subdued()),
        ]));
    }

    fn output(&mut self, text: &str, channel: Option<OutputChannel>) {
        let t = theme::get();
        let style = match channel {
            Some(OutputChannel::Stderr) => t.fg(t.bad),
            Some(OutputChannel::Log) => t.muted(),
            _ => t.subdued(),
        };
        let text = truncate(&flat(text), self.width);
        self.rows.push(Line::styled(text, style));
    }

    fn since(&mut self, key: &str, from: u64, to: Option<u64>) {
        let ms = to.unwrap_or(self.now_ms).saturating_sub(from);
        self.fact(key, &format_duration(ms));
    }

    fn subagent(&mut self, name: &str, item: &SubagentItem) {
        self.title("subagent", name);
        self.run(item);
    }

    fn run(&mut self, item: &SubagentItem) {
        let state = match (&item.activity, item.busy) {
            (Some(activity), _) => activity.line(),
            (None, true) => "Working".into(),
            (None, false) => "Waiting".into(),
        };
        self.fact("now", &state);
        match item.timing {
            Some(timing) => {
                let active = timing.active_ms(item.busy, self.now_ms);
                self.fact("active", &format_duration(active));
            }
            None => self.since("running", item.started_at_ms, None),
        }
        if let Some(tokens) = item.tokens {
            self.fact("tokens", &compact(tokens));
        }
        if let Some(route) = &item.route {
            self.fact("model", &route.described());
        }
        if !item.local {
            self.fact("runs in", &item.backend);
        }
        self.text("Task", item.task.as_deref());
        self.text("Latest", item.output_tail.as_deref());
    }

    fn ended(&mut self, ended: &Ended) {
        self.fact("state", ended.outcome.label());
        self.since("took", ended.started_at_ms, Some(ended.ended_at_ms));
        let ago = self.now_ms.saturating_sub(ended.ended_at_ms);
        self.fact("ended", &format!("{} ago", format_duration(ago)));
        self.text("Task", ended.task.as_deref());
        self.text("Result", ended.result.as_deref());
    }

    fn other(&mut self, other: &OtherSubagent) {
        self.title("subagent", other.name());
        if other.depth > 1 {
            self.fact("started by", "another subagent");
        }
        match &other.ended {
            Some(ended) => self.ended(ended),
            None if other.running => {
                self.fact("now", &Agent::Other(other).doing());
                if let Some(started) = other.started_at_ms {
                    self.since("running", started, None);
                }
            }
            None => self.say(
                "It finished before this session was opened here. Its conversation is kept.",
                theme::get().muted(),
            ),
        }
    }

    fn workflow(&mut self, flow: &WorkflowItem) {
        self.title("workflow", &flow.label);
        self.fact("state", flow.state.label());
        self.since("elapsed", flow.started_at_ms, flow.ended_at_ms);
        self.fact("agents", &flow.progress_label());
        if let Some(phase) = &flow.phase {
            self.fact("phase", phase);
        }
        if let Some(log) = &flow.log {
            self.fact("log", log);
        }
        self.text("About", flow.description.as_deref());
        // Phases in the order they began, each with its agents.
        let mut phases: Vec<(Option<&str>, Vec<&WorkflowMember>)> = Vec::new();
        for member in &flow.members {
            let phase = member.phase.as_deref();
            match phases.iter_mut().find(|(known, _)| *known == phase) {
                Some((_, members)) => members.push(member),
                None => phases.push((phase, vec![member])),
            }
        }
        for (phase, members) in phases {
            self.heading(&phase.map_or("Agents".into(), flat));
            for member in members {
                let mark = Mark::member(member);
                let line = Line::from(vec![
                    Span::styled(format!("{} ", mark.symbol(false)), mark.style(true)),
                    Span::styled(
                        truncate(&flat(&member.label), self.width.saturating_sub(2)),
                        theme::get().subdued(),
                    ),
                ]);
                self.rows.push(line);
            }
        }
    }

    fn member(
        &mut self,
        flow: &WorkflowItem,
        member: &WorkflowMember,
        run: Option<&SubagentItem>,
        other: Option<&OtherSubagent>,
    ) {
        self.title("workflow agent", &member.label);
        self.fact("workflow", &flow.label);
        if let Some(phase) = member.phase.as_deref().filter(|phase| !phase.is_empty()) {
            self.fact("phase", phase);
        }
        match (run, other.and_then(|other| other.ended.as_ref())) {
            (Some(run), _) => self.run(run),
            (None, Some(ended)) => self.ended(ended),
            (None, None) => {
                let state = member.outcome.map_or("starting", |outcome| outcome.label());
                self.fact("state", state);
            }
        }
    }

    fn job(&mut self, job: &JobItem) {
        let name = if job.label.is_empty() {
            &job.kind
        } else {
            &job.label
        };
        self.title(&format!("{} job", flat(&job.kind)), name);
        self.fact("state", job.state.label());
        if let Some(code) = job.exit_code {
            self.fact("exit code", &code.to_string());
        }
        self.since("elapsed", job.started_at_ms, job.ended_at_ms);
        if job.ownership == Ownership::Unowned {
            self.fact("started by", job.ownership.label());
        }
        if let Some(progress) = &job.progress {
            self.fact("progress", progress);
        }
        if let Some(detail) = &job.detail {
            self.fact("detail", detail);
        }
    }

    fn schedule(&mut self, item: &ScheduleItem) {
        let t = theme::get();
        self.title("schedule", &item.title);
        let state = match item.state {
            ScheduleState::Waiting => "waiting",
            ScheduleState::Running => "running now",
            ScheduleState::Paused => "paused",
        };
        self.fact("state", state);
        if let Some(repeat) = &item.repeat {
            self.fact("repeats", repeat);
        }
        if item.state != ScheduleState::Paused {
            let due = super::render::due_in(item, self.now_ms);
            let next = match &item.next {
                Some(at) => format!("{at} ({due})"),
                None => due,
            };
            self.fact("next run", &next);
        }
        self.fact("last run", item.last.as_deref().unwrap_or("not yet"));
        self.fact("runs in", item.target.label());
        if !item.here {
            self.rows.push(Line::default());
            self.say(
                "This schedule belongs to another session. Open that session to change it.",
                t.fg(t.warn),
            );
        }
        self.text("Prompt", Some(&item.prompt));
    }
}
