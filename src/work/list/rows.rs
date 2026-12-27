//! The rows of the list, and how they nest.

use super::{ENDED, Open, Stop};
use crate::work::conversation::Target;
use crate::work::flat;
use crate::work::model::{
    Activity, ActivityWord, MemberOutcome, OtherSubagent, Outcome, SubagentItem, WorkflowItem,
    WorkflowMember,
};
use std::collections::HashSet;

/// What a row's dot says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mark {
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
    pub(super) fn of(item: &SubagentItem) -> Self {
        match &item.activity {
            // Harness does not say what an external one does.
            None if item.busy && !item.local => Self::Busy,
            activity => Self::doing(item.busy, activity.as_ref()),
        }
    }

    pub(super) fn doing(busy: bool, activity: Option<&Activity>) -> Self {
        match activity.map(|activity| activity.word) {
            _ if !busy => Self::Waiting,
            None | Some(ActivityWord::Waiting) => Self::Resting,
            Some(_) => Self::Busy,
        }
    }
}

#[derive(Clone)]
pub(super) struct Row {
    pub(super) key: String,
    pub(super) name: String,
    /// When it started, and when it ended if it did.
    pub(super) time: Option<(u64, Option<u64>)>,
    /// The run that ended.
    pub(super) run: Option<String>,
    pub(super) doing: String,
    pub(super) mark: Mark,
    /// How far below the main agent, and the lines that lead there.
    pub(super) depth: usize,
    pub(super) guide: String,
    /// Running subagents below it that are not listed.
    pub(super) more: usize,
    pub(super) open: Open,
    /// What stops it, or why it cannot be stopped from here.
    pub(super) stop: Result<Stop, &'static str>,
}

/// The subagent on screen and those that led to it: what they started is listed.
pub(super) fn family(others: &[OtherSubagent], viewed: Option<&Target>) -> HashSet<String> {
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
pub(super) fn nest(
    row: Row,
    id: &str,
    open: &mut Vec<&OtherSubagent>,
    family: &HashSet<String>,
) -> Vec<Row> {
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
pub(super) fn take_below(id: &str, open: &mut Vec<&OtherSubagent>) -> usize {
    let mut running = 0;
    while let Some(index) = started_by(id, open) {
        let other = open.remove(index);
        running += usize::from(other.running) + take_below(&other.id, open);
    }
    running
}

pub(super) fn started_by(id: &str, open: &[&OtherSubagent]) -> Option<usize> {
    (open.iter()).position(|other| other.parent_id.as_deref() == Some(id))
}

/// Draws the lines of the tree, from the last row up.
pub(super) fn draw_guides(rows: &mut [Row]) {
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

pub(super) fn opens(row: &Row, child_id: &str) -> bool {
    matches!(&row.open, Open::Agent(target) if target.child_id == child_id)
}

pub(super) fn subagent_row(item: &SubagentItem) -> Row {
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

pub(super) fn workflow_row(flow: &WorkflowItem) -> Row {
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

pub(super) fn member_row(flow: &WorkflowItem, member: &WorkflowMember) -> Row {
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

pub(super) fn other_row(other: &OtherSubagent) -> Row {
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
