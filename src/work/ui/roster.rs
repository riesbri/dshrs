//! The dashboard's rows: everything Harness runs, ran or will run, grouped by
//! state, with nested subagents and workflow agents under what started them.

use crate::work::model::{
    JobItem, OtherSubagent, ScheduleItem, SubagentItem, WorkSnapshot, WorkflowItem, WorkflowMember,
};
use crate::work::tree::{Agent, Node, tree};
use std::cmp::Reverse;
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
    /// Whether its section counts it. An agent that finished is listed with its
    /// workflow, but does not run.
    pub(super) fn counted(&self) -> bool {
        let ended = matches!(self.subject, Subject::Member(_, member) if member.outcome.is_some());
        self.section != Section::Running || !ended
    }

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
    let tree = tree(snapshot);
    let roster = Roster { snapshot, expanded };
    let mut tops = Vec::new();
    for node in &tree {
        roster.tops(node, None, &mut tops);
    }
    let (running, finished): (Vec<&Node>, Vec<&Node>) =
        tops.into_iter().partition(|node| goes_on(node.agent));
    // Those that go on after the subagent that started them come last.
    let (outlived, running): (Vec<&Node>, Vec<&Node>) =
        (running.into_iter()).partition(|node| matches!(node.agent, Agent::Other(_)));
    let mut rows = Vec::new();
    let single = |section, subject| Entry {
        section,
        depth: 0,
        subject,
    };
    for node in running {
        roster.add(node, Section::Running, 0, &mut rows);
    }
    let jobs = snapshot.jobs.iter();
    rows.extend(jobs.map(|job| single(Section::Running, Subject::Job(job))));
    for node in outlived {
        roster.add(node, Section::Running, 0, &mut rows);
    }

    // Newest first; Harness's own order for those that ended before.
    let mut ended: Vec<(Option<u64>, Vec<Entry>)> = Vec::new();
    for node in finished {
        let mut block = Vec::new();
        roster.add(node, Section::Finished, 0, &mut block);
        let at = match node.agent {
            Agent::Other(other) => other.ended.as_ref().map(|ended| ended.ended_at_ms),
            Agent::Workflow(flow) => flow.ended_at_ms,
            Agent::Run(_) | Agent::Member(..) => None,
        };
        ended.push((at, block));
    }
    for job in &snapshot.finished_jobs {
        let row = single(Section::Finished, Subject::Job(job));
        ended.push((job.ended_at_ms, vec![row]));
    }
    ended.sort_by_key(|(at, _)| Reverse(*at));
    rows.extend(ended.into_iter().flat_map(|(_, block)| block));

    let schedules = snapshot.schedules.iter();
    rows.extend(schedules.map(|item| single(Section::Scheduled, Subject::Schedule(item))));
    rows
}

/// Whether it belongs under Running. A workflow's agents are listed with it,
/// whatever became of them.
fn goes_on(agent: Agent) -> bool {
    match agent {
        Agent::Run(_) => true,
        Agent::Other(other) => other.running,
        Agent::Workflow(flow) | Agent::Member(flow, ..) => !flow.state.settled(),
    }
}

struct Roster<'a, 'e> {
    snapshot: &'a WorkSnapshot,
    expanded: &'e HashSet<String>,
}

impl<'a> Roster<'a, '_> {
    /// Finds what is listed under nothing else: one that ended leaves the
    /// running one that started it, and one that runs leaves one that ended.
    fn tops<'n>(&self, node: &'n Node<'a>, parent: Option<&Node>, tops: &mut Vec<&'n Node<'a>>) {
        if self.listed(node.agent) && !parent.is_some_and(|parent| self.under(parent, node)) {
            tops.push(node);
        }
        for child in &node.below {
            self.tops(child, Some(node), tops);
        }
    }

    fn under(&self, parent: &Node, node: &Node) -> bool {
        self.listed(parent.agent) && goes_on(parent.agent) == goes_on(node.agent)
    }

    fn listed(&self, agent: Agent) -> bool {
        match agent {
            Agent::Member(flow, member, _) => {
                member.outcome.is_none() || self.expanded.contains(&flow.id)
            }
            // An agent its workflow does not name; the workflow counts it.
            Agent::Other(other) => {
                let all = &self.snapshot;
                let mut workflows = all.workflows.iter().chain(&all.ended_workflows);
                !workflows.any(|flow| other.workflow_id.as_ref() == Some(&flow.id))
            }
            Agent::Run(_) | Agent::Workflow(_) => true,
        }
    }

    fn add(&self, node: &Node<'a>, section: Section, depth: usize, rows: &mut Vec<Entry<'a>>) {
        rows.push(Entry {
            section,
            depth,
            subject: match node.agent {
                Agent::Run(item) => Subject::Subagent(item),
                Agent::Other(other) => Subject::Other(other),
                Agent::Workflow(flow) => Subject::Workflow(flow),
                Agent::Member(flow, member, _) => Subject::Member(flow, member),
            },
        });
        for child in &node.below {
            if self.listed(child.agent) && self.under(node, child) {
                self.add(child, section, depth + 1, rows);
            }
        }
    }
}
