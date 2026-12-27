//! The dashboard's rows: everything Harness runs, ran or will run, grouped by
//! state, with nested subagents and workflow agents under what started them.

use crate::work::model::{
    JobItem, OtherSubagent, ScheduleItem, SubagentItem, WorkSnapshot, WorkflowItem, WorkflowMember,
};
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Section {
    Running,
    Finished,
    Scheduled,
}

impl Section {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Finished => "Finished",
            Self::Scheduled => "Scheduled",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Subject<'a> {
    Subagent(&'a SubagentItem),
    /// Finished, or started by another subagent.
    Other(&'a OtherSubagent),
    Workflow(&'a WorkflowItem),
    Member(&'a WorkflowItem, &'a WorkflowMember),
    Job(&'a JobItem),
    Schedule(&'a ScheduleItem),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Entry<'a> {
    pub(super) section: Section,
    pub(super) depth: usize,
    pub(super) subject: Subject<'a>,
}

impl Entry<'_> {
    pub(super) fn key(&self) -> String {
        match self.subject {
            Subject::Subagent(item) => item.key().as_wire(),
            Subject::Other(item) => item.key().as_wire(),
            Subject::Workflow(item) => item.key().as_wire(),
            Subject::Member(flow, member) => member.key(&flow.id),
            Subject::Job(item) => item.key().as_wire(),
            Subject::Schedule(item) => item.key().as_wire(),
        }
    }
}

/// `expanded` names the workflows whose settled agents are listed too.
pub(super) fn entries<'a>(
    snapshot: &'a WorkSnapshot,
    expanded: &HashSet<String>,
) -> Vec<Entry<'a>> {
    let workflows = || snapshot.workflows.iter().chain(&snapshot.ended_workflows);
    // A workflow's agents are listed under it, not among the others.
    let mut open: Vec<&OtherSubagent> = snapshot
        .others
        .iter()
        .filter(|other| {
            let owner = other.workflow_id.as_deref();
            !workflows().any(|flow| Some(flow.id.as_str()) == owner)
        })
        .collect();
    let mut rows = Rows {
        section: Section::Running,
        rows: Vec::new(),
    };
    for item in &snapshot.subagents {
        rows.add(0, Subject::Subagent(item));
        rows.nest(&item.id, 1, true, &mut open);
    }
    for flow in &snapshot.workflows {
        rows.add_workflow(flow, expanded, true, &mut open);
    }
    for job in &snapshot.jobs {
        rows.add(0, Subject::Job(job));
    }
    // One goes on after the subagent that started it finished.
    while let Some(index) = open.iter().position(|other| other.running) {
        let other = open.remove(index);
        rows.add(0, Subject::Other(other));
        rows.nest(&other.id, 1, true, &mut open);
    }

    rows.section = Section::Finished;
    let mut finished: Vec<(Option<u64>, Subject)> = Vec::new();
    let ids: HashSet<&str> = open.iter().map(|other| other.id.as_str()).collect();
    // Agents of an ended workflow that are listed take theirs below them.
    let members: HashSet<&str> = (snapshot.ended_workflows.iter())
        .filter(|flow| expanded.contains(&flow.id))
        .flat_map(|flow| flow.members.iter().map(|member| member.child_id.as_str()))
        .collect();
    let roots: Vec<&OtherSubagent> = open
        .iter()
        .filter(|other| {
            let parent = other.parent_id.as_deref();
            !parent.is_some_and(|parent| ids.contains(parent) || members.contains(parent))
        })
        .copied()
        .collect();
    open.retain(|other| roots.iter().all(|root| root.id != other.id));
    finished.extend(roots.into_iter().map(|other| {
        let ended = other.ended.as_ref().map(|ended| ended.ended_at_ms);
        (ended, Subject::Other(other))
    }));
    let ended = snapshot.ended_workflows.iter();
    finished.extend(ended.map(|flow| (flow.ended_at_ms, Subject::Workflow(flow))));
    let jobs = snapshot.finished_jobs.iter();
    finished.extend(jobs.map(|job| (job.ended_at_ms, Subject::Job(job))));
    // Newest first; Harness's own order for those that ended before.
    finished.sort_by_key(|(ended, _)| std::cmp::Reverse(*ended));
    for (_, subject) in finished {
        match subject {
            Subject::Workflow(flow) => rows.add_workflow(flow, expanded, false, &mut open),
            Subject::Other(other) => {
                rows.add(0, subject);
                rows.nest(&other.id, 1, false, &mut open);
            }
            _ => rows.add(0, subject),
        }
    }

    rows.section = Section::Scheduled;
    for item in &snapshot.schedules {
        rows.add(0, Subject::Schedule(item));
    }
    rows.rows
}

struct Rows<'a> {
    section: Section,
    rows: Vec<Entry<'a>>,
}

impl<'a> Rows<'a> {
    fn add(&mut self, depth: usize, subject: Subject<'a>) {
        self.rows.push(Entry {
            section: self.section,
            depth,
            subject,
        });
    }

    fn add_workflow(
        &mut self,
        flow: &'a WorkflowItem,
        expanded: &HashSet<String>,
        running: bool,
        open: &mut Vec<&'a OtherSubagent>,
    ) {
        self.add(0, Subject::Workflow(flow));
        let all = expanded.contains(&flow.id);
        for member in &flow.members {
            if all || member.outcome.is_none() {
                self.add(1, Subject::Member(flow, member));
                self.nest(&member.child_id, 2, running, open);
            }
        }
    }

    /// Adds what `parent` started, and what those started, out of `open`.
    fn nest(
        &mut self,
        parent: &str,
        depth: usize,
        running: bool,
        open: &mut Vec<&'a OtherSubagent>,
    ) {
        while let Some(index) = open.iter().position(|other| {
            other.running == running && other.parent_id.as_deref() == Some(parent)
        }) {
            let other = open.remove(index);
            self.add(depth, Subject::Other(other));
            self.nest(&other.id, depth + 1, running, open);
        }
    }
}
