//! Every subagent and workflow of the session, each below the one that started
//! it, and the state each is in. The list under the prompt and `/work` choose
//! from this one tree what they show.

use super::flat;
use super::model::{
    Activity, ActivityWord, MemberOutcome, OtherSubagent, Outcome, SubagentItem, WorkSnapshot,
    WorkflowItem, WorkflowMember, WorkflowState,
};
use crate::theme;
use ratatui::style::Style;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug)]
pub(super) enum Agent<'a> {
    /// The main agent started it, and it runs.
    Run(&'a SubagentItem),
    /// It finished, or another subagent started it.
    Other(&'a OtherSubagent),
    Workflow(&'a WorkflowItem),
    /// An agent of a workflow, and what is known of it besides.
    Member(
        &'a WorkflowItem,
        &'a WorkflowMember,
        Option<&'a OtherSubagent>,
    ),
}

#[derive(Debug)]
pub(super) struct Node<'a> {
    pub(super) agent: Agent<'a>,
    pub(super) below: Vec<Node<'a>>,
}

/// Those whose parent is not known stand at the top, beside what the main agent
/// started. Each is in the tree once, also if their parents form a loop.
pub(super) fn tree(snapshot: &WorkSnapshot) -> Vec<Node<'_>> {
    let workflows = || snapshot.workflows.iter().chain(&snapshot.ended_workflows);
    let others: HashMap<&str, &OtherSubagent> = (snapshot.others.iter())
        .map(|other| (other.id.as_str(), other))
        .collect();
    // Those that are in the tree as something else.
    let mut placed: HashSet<&str> = HashSet::new();
    placed.extend(snapshot.subagents.iter().map(|item| item.id.as_str()));
    placed.extend(workflows().flat_map(|flow| flow.members.iter().map(|of| of.child_id.as_str())));

    let mut tops = Vec::new();
    let mut started: Started = HashMap::new();
    for other in &snapshot.others {
        if placed.contains(other.id.as_str()) {
            continue;
        }
        match other.parent_id.as_deref() {
            Some(parent) if placed.contains(parent) || others.contains_key(parent) => {
                started.entry(parent).or_default().push(other);
            }
            _ => tops.push(other),
        }
    }

    let mut tree = Vec::new();
    for item in &snapshot.subagents {
        tree.push(Node {
            agent: Agent::Run(item),
            below: below(&item.id, &mut started),
        });
    }
    for flow in workflows() {
        let members = flow.members.iter().map(|member| Node {
            agent: Agent::Member(flow, member, others.get(member.child_id.as_str()).copied()),
            below: below(&member.child_id, &mut started),
        });
        tree.push(Node {
            agent: Agent::Workflow(flow),
            below: members.collect(),
        });
    }
    tree.extend(tops.into_iter().map(|other| Node {
        agent: Agent::Other(other),
        below: below(&other.id, &mut started),
    }));
    // What is left has parents in a loop: it opens where Harness lists it first.
    for other in &snapshot.others {
        let siblings = other
            .parent_id
            .as_deref()
            .and_then(|id| started.get_mut(id));
        let Some(siblings) = siblings else { continue };
        let Some(at) = siblings.iter().position(|of| of.id == other.id) else {
            continue;
        };
        siblings.remove(at);
        tree.push(Node {
            agent: Agent::Other(other),
            below: below(&other.id, &mut started),
        });
    }
    tree
}

type Started<'a> = HashMap<&'a str, Vec<&'a OtherSubagent>>;

/// Takes what `id` started out of `started`, so that no loop can form.
fn below<'a>(id: &str, started: &mut Started<'a>) -> Vec<Node<'a>> {
    let children = started.remove(id).unwrap_or_default();
    let nodes = children.into_iter().map(|other| Node {
        agent: Agent::Other(other),
        below: below(&other.id, started),
    });
    nodes.collect()
}

impl Agent<'_> {
    /// Whether it is the subagent with this conversation.
    fn is(&self, child_id: &str) -> bool {
        match self {
            Self::Run(item) => item.id == child_id,
            Self::Other(other) => other.id == child_id,
            Self::Member(_, member, _) => member.child_id == child_id,
            Self::Workflow(_) => false,
        }
    }

    pub(super) fn mark(&self) -> Mark {
        match self {
            Self::Run(item) => Mark::run(item),
            Self::Other(other) if other.running => Mark::doing(other.busy, other.activity.as_ref()),
            Self::Other(other) => match other.ended.as_ref().map(|ended| ended.outcome) {
                Some(Outcome::Completed) => Mark::Done,
                Some(Outcome::Stopped) => Mark::Stopped,
                Some(Outcome::Failed) => Mark::Failed,
                None => Mark::Unknown,
            },
            Self::Workflow(flow) => Mark::workflow(flow),
            Self::Member(_, member, _) => Mark::member(member),
        }
    }

    /// What a running subagent does now, as far as Harness says.
    pub(super) fn doing(&self) -> String {
        match self {
            Self::Run(item) => item.activity.as_ref().map(Activity::line),
            Self::Other(other) if other.running => {
                let activity = other.activity.as_ref().map(Activity::line);
                activity.or_else(|| Some("Running".into()))
            }
            Self::Member(_, member, _) => match (member.outcome, &member.subagent) {
                (Some(outcome), _) => Some(outcome.label().into()),
                (None, Some(item)) => item.activity.as_ref().map(Activity::line),
                (None, None) => None,
            },
            Self::Other(_) | Self::Workflow(_) => None,
        }
        .unwrap_or_default()
    }

    pub(super) fn name(&self) -> String {
        flat(match self {
            Self::Run(item) => item.name(),
            Self::Other(other) => other.name(),
            Self::Workflow(flow) => &flow.label,
            Self::Member(_, member, _) => &member.label,
        })
    }
}

/// Whether the conversation `child_id` is this one's or of one below it.
pub(super) fn holds(agent: Agent, below: &[Node], child_id: &str) -> bool {
    agent.is(child_id) || (below.iter()).any(|node| holds(node.agent, &node.below, child_id))
}

/// The state a row's mark shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mark {
    /// The main agent: a place to return to, not a job.
    None,
    /// It thinks, writes or uses a tool.
    Busy,
    /// It waits for the model, or is being stopped.
    Resting,
    /// It waits, for its own agents or for a message.
    Waiting,
    Done,
    Stopped,
    Failed,
    /// It ended before this session was watched.
    Unknown,
}

impl Mark {
    fn run(item: &SubagentItem) -> Self {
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

    pub(super) fn member(member: &WorkflowMember) -> Self {
        match (member.outcome, &member.subagent) {
            (Some(MemberOutcome::Completed), _) => Self::Done,
            (Some(MemberOutcome::Failed), _) => Self::Failed,
            (Some(MemberOutcome::Cancelled), _) => Self::Stopped,
            (None, Some(item)) => Self::run(item),
            (None, None) => Self::Waiting,
        }
    }

    fn workflow(flow: &WorkflowItem) -> Self {
        let mut agents = flow.members.iter().filter_map(|of| of.subagent.as_ref());
        match flow.state {
            WorkflowState::Completed => Self::Done,
            WorkflowState::Cancelled => Self::Stopped,
            WorkflowState::Error => Self::Failed,
            WorkflowState::Running if flow.members_executing == 0 => Self::Waiting,
            WorkflowState::Running if agents.any(|item| Self::run(item) == Self::Busy) => {
                Self::Busy
            }
            WorkflowState::Running => Self::Resting,
        }
    }

    pub(super) fn running(self) -> bool {
        matches!(self, Self::Busy | Self::Resting | Self::Waiting)
    }

    pub(super) fn symbol(self, workflow: bool) -> &'static str {
        match self {
            Self::None => "",
            Self::Busy | Self::Resting if workflow => "◆",
            Self::Waiting if workflow => "◇",
            Self::Busy | Self::Resting => "●",
            Self::Waiting | Self::Unknown => "○",
            Self::Done => "✓",
            Self::Stopped => "⊘",
            Self::Failed => "✕",
        }
    }

    /// Only one that works has the accent; `lit` is false in the dim half of
    /// its pulse.
    pub(super) fn style(self, lit: bool) -> Style {
        let t = theme::get();
        match self {
            Self::Busy if lit => t.accent(),
            Self::Done => t.fg(t.good),
            Self::Stopped => t.fg(t.warn),
            Self::Failed => t.fg(t.bad),
            _ => t.muted(),
        }
    }
}
