//! Harness's scheduled tasks in `/work`: rows, facts, pause and delete.

use super::render::{Row, Segment, fit_segments, flat, row_line};
use super::{Action, NoticeTone, Stage, WorkCall, WorkUi, next_request_id};
use crate::stopwatch::format_duration;
use crate::theme;
use crate::work::model::{ScheduleAction, ScheduleItem, ScheduleState};
use ratatui::text::{Line, Span};
use std::time::Instant;

impl WorkUi {
    fn open_schedule(&self) -> Option<&ScheduleItem> {
        let Stage::Schedule(id) = &self.top().stage else {
            return None;
        };
        let schedules = &self.snapshot.as_ref()?.schedules;
        schedules.iter().find(|item| item.id == *id)
    }

    pub(super) fn schedule_hint(&self) -> String {
        let mut parts = vec!["↑↓ scroll".to_owned()];
        if let Some(item) = self.open_schedule().filter(|item| item.here) {
            parts.push(format!("p {}", item.toggle().as_str()));
            let armed = self.armed_stop.as_ref();
            let confirm = armed
                .is_some_and(|armed| armed.key == item.key() && armed.revision == item.updated_at);
            parts.push(
                if confirm {
                    "k confirm delete"
                } else {
                    "k delete"
                }
                .into(),
            );
        }
        parts.push("esc back".into());
        parts.join(" · ")
    }

    pub(super) fn schedule_rows(&self, id: &str) -> Vec<Row> {
        let t = theme::get();
        let Some(item) = self.open_schedule().filter(|item| item.id == id) else {
            return vec![Row::line(Line::styled(
                "That schedule has ended.",
                t.muted(),
            ))];
        };
        let width = self.view_width;
        let mut rows = vec![
            Row::heading(format!("Schedule · {}", flat(&item.title))),
            Row::blank(),
        ];
        let state = match item.state {
            ScheduleState::Waiting => "waiting",
            ScheduleState::Running => "running now",
            ScheduleState::Paused => "paused",
        };
        rows.push(Row::fact("status", state, width));
        if let Some(repeat) = &item.repeat {
            rows.push(Row::fact("repeats", repeat, width));
        }
        if item.state != ScheduleState::Paused {
            let due = due_in(item, self.now_ms());
            let next = match &item.next {
                Some(at) => format!("{at} ({due})"),
                None => due,
            };
            rows.push(Row::fact("next run", &next, width));
        }
        let last = item.last.as_deref().unwrap_or("not yet");
        rows.push(Row::fact("last run", last, width));
        rows.push(Row::fact("runs in", item.target.label(), width));
        rows.push(Row::blank());
        let mut say = |text: &str, style| {
            rows.extend(
                crate::wrap::wrap(&[Span::styled(text.to_owned(), style)], width, &[], &[])
                    .into_iter()
                    .map(Row::line),
            );
        };
        if !item.here {
            say(
                "This schedule belongs to another session. Open that session to change it.",
                t.fg(t.warn),
            );
            say("", t.muted());
        }
        say(&flat(&item.prompt), t.subdued());
        rows
    }

    /// `p` pauses the open schedule, or resumes it.
    pub(super) fn schedule_pause(&mut self, now: Instant) -> Action {
        let Some(item) = self.open_schedule() else {
            return Action::Stay;
        };
        let action = item.toggle();
        self.change_schedule(action, now)
    }

    pub(super) fn schedule_delete(&mut self, now: Instant, last_k: Option<Instant>) -> Action {
        let Some(item) = self.open_schedule() else {
            return Action::Stay;
        };
        let (key, revision) = (item.key(), item.updated_at.clone());
        if item.here && !self.confirmed(key, revision, "Press k again to delete", now, last_k) {
            return Action::Stay;
        }
        self.change_schedule(ScheduleAction::Delete, now)
    }

    fn change_schedule(&mut self, action: ScheduleAction, now: Instant) -> Action {
        let Some(item) = self.open_schedule() else {
            return Action::Stay;
        };
        if !item.here {
            self.notify(
                "Open the session of this schedule to change it.",
                NoticeTone::Warning,
                now,
            );
            return Action::Stay;
        }
        let call = WorkCall::Schedule {
            request_id: next_request_id(),
            id: item.id.clone(),
            action,
            updated_at: item.updated_at.clone(),
        };
        self.request_action(now, call)
            .map_or(Action::Stay, Action::Call)
    }
}

/// "in 4m 05s", or "due" once its time has come.
fn due_in(item: &ScheduleItem, now_ms: u64) -> String {
    match item.next_ms.saturating_sub(now_ms) {
        0..=999 => "due".into(),
        left => format!("in {}", format_duration(left)),
    }
}

pub(super) fn overview_schedule_row(
    item: &ScheduleItem,
    selected: bool,
    width: usize,
    now_ms: u64,
) -> Row {
    let t = theme::get();
    let (mark, style, when) = match item.state {
        ScheduleState::Waiting => ("○", t.accent(), due_in(item, now_ms)),
        ScheduleState::Running => ("●", t.accent(), "running".into()),
        ScheduleState::Paused => ("‖", t.muted(), "paused".into()),
    };
    let mut segments = vec![Segment::new(&when, " · ", 1)];
    if let Some(repeat) = &item.repeat {
        segments.push(Segment::new(repeat, " · ", 3));
    }
    if !item.here {
        segments.push(Segment::new("another session", " · ", 2));
    }
    // The name gives way first, so that a long one never hides the time.
    let room = width.saturating_sub(5);
    let name = crate::transcript::truncate(&flat(&item.title), (room * 3 / 5).max(8));
    let body = fit_segments(&name, segments, room);
    Row {
        key: Some(item.key().as_wire()),
        line: row_line(selected, mark, style, &body, t),
    }
}
