//! Which rows the list has: the part of the tree that runs, just ended or leads
//! to the conversation on screen.

use super::{ENDED, MAIN, Open, Stop};
use crate::work::conversation::Target;
use crate::work::flat;
use crate::work::model::{
    OtherSubagent, Outcome, WorkKey, WorkSnapshot, WorkflowItem, WorkflowMember,
};
use crate::work::tree::{Agent, Mark, Node, holds, tree};
use std::collections::HashSet;

/// How long a subagent stays listed once it finished, or failed to.
const DONE_MS: u64 = 5_000;
const FAILED_MS: u64 = 30_000;

#[derive(Clone)]
pub(super) struct Row {
    pub(super) key: String,
    pub(super) name: String,
    /// When it started, and when it ended if it did.
    pub(super) time: Option<(u64, Option<u64>)>,
    /// What the user removes with the row: the run that ended, or the agent of a
    /// workflow.
    pub(super) run: Option<String>,
    /// When the row goes by itself.
    pub(super) until: Option<u64>,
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

impl Row {
    fn new(key: String, name: String) -> Self {
        Self {
            key,
            name,
            time: None,
            run: None,
            until: None,
            doing: String::new(),
            mark: Mark::None,
            depth: 1,
            guide: String::new(),
            more: 0,
            open: Open::Main,
            stop: Err("Only subagents and workflows are stopped from this list"),
        }
    }

    pub(super) fn opens(&self, child_id: &str) -> bool {
        matches!(&self.open, Open::Agent(target) if target.child_id == child_id)
    }
}

/// What decides which rows there are, besides the tree.
pub(super) struct Choice<'a> {
    /// The subagent whose conversation is on screen.
    pub(super) viewed: Option<&'a Target>,
    /// Workflows whose agents are listed.
    pub(super) expanded: &'a HashSet<String>,
    /// Those that ended and whose rows the user removed, by `Row::run`.
    pub(super) dismissed: &'a HashSet<String>,
    pub(super) now_ms: u64,
}

/// The main agent's row and those below it; none if nothing is.
pub(super) fn rows(snapshot: &WorkSnapshot, choice: Choice) -> Vec<Row> {
    let viewed = choice.viewed;
    let mut list = List {
        choice,
        blocks: Vec::new(),
    };
    for node in tree(snapshot) {
        list.top(node.agent, &node.below);
    }
    // In the order they started, so that one that ends keeps its place.
    let started = |rows: &Vec<Row>| rows[0].time.map_or(u64::MAX, |(started, _)| started);
    list.blocks.sort_by_key(started);
    let mut rows = list.blocks.concat();
    // One that is no longer known at all is still on screen.
    if let Some(viewed) = viewed
        && !rows.iter().any(|row| row.opens(&viewed.child_id))
    {
        rows.push(Row {
            mark: Mark::Done,
            doing: "Finished".into(),
            stop: Ok(Stop::Dismiss),
            open: Open::Agent(viewed.clone()),
            ..Row::new(
                WorkKey::other_subagent(&viewed.child_id).as_wire(),
                flat(&viewed.name),
            )
        });
    }
    if !rows.is_empty() {
        let main = Row {
            depth: 0,
            ..Row::new(MAIN.into(), MAIN.into())
        };
        rows.insert(0, main);
        draw_guides(&mut rows);
    }
    rows
}

struct List<'a> {
    choice: Choice<'a>,
    /// What stands right below the main agent, each with its own rows.
    blocks: Vec<Vec<Row>>,
}

impl List<'_> {
    /// Lists it right below the main agent. One that is not listed leaves its
    /// place to what it started, which goes on after it.
    fn top(&mut self, agent: Agent, below: &[Node]) {
        let agent = match agent {
            // The agents of a workflow that ended are on their own.
            Agent::Member(_, _, Some(other)) => Agent::Other(other),
            agent => agent,
        };
        let listed = match agent {
            Agent::Run(_) => true,
            Agent::Workflow(_) => agent.mark().running(),
            // One that ended is listed only below the one that started it.
            Agent::Other(other) => {
                self.stays(other) && (other.running || other.depth <= 1 || self.leads(agent, below))
            }
            Agent::Member(..) => false,
        };
        if listed {
            let rows = self.rows(agent, below, 1);
            self.blocks.push(rows);
        } else {
            self.tops(below);
        }
    }

    fn tops(&mut self, nodes: &[Node]) {
        for node in nodes {
            self.top(node.agent, &node.below);
        }
    }

    /// Its row and, on the way to the conversation on screen, what it started;
    /// elsewhere that is a number.
    fn rows(&mut self, agent: Agent, below: &[Node], depth: usize) -> Vec<Row> {
        let mut rows = vec![Row {
            depth,
            ..self.row(agent)
        }];
        let leads = self.leads(agent, below);
        for node in below {
            let (listed, counted) = match node.agent {
                // The workflow counts its own agents, not what they started.
                Agent::Member(flow, member, _) => {
                    if self.removed(flow, member) {
                        self.tops(&node.below);
                        continue;
                    }
                    let expanded = self.choice.expanded.contains(&flow.id);
                    let listed = expanded && member.outcome.is_none();
                    (listed || self.leads(node.agent, &node.below), false)
                }
                Agent::Other(other) => (leads && self.stays(other), true),
                Agent::Run(_) | Agent::Workflow(_) => (true, true),
            };
            if listed {
                rows.extend(self.rows(node.agent, &node.below, depth + 1));
            } else if counted {
                rows[0].more += self.count(node);
            } else {
                rows[0].more += self.count_all(&node.below);
            }
        }
        rows
    }

    /// How many of it and those below it run, without a row of their own.
    fn count(&mut self, node: &Node) -> usize {
        match node.agent {
            Agent::Other(other) if self.stays(other) => {
                usize::from(other.running) + self.count_all(&node.below)
            }
            _ => {
                self.tops(&node.below);
                0
            }
        }
    }

    fn count_all(&mut self, nodes: &[Node]) -> usize {
        nodes.iter().map(|node| self.count(node)).sum()
    }

    /// Whether the conversation on screen is this one's or of one below it.
    fn leads(&self, agent: Agent, below: &[Node]) -> bool {
        (self.choice.viewed).is_some_and(|viewed| holds(agent, below, &viewed.child_id))
    }

    /// Whether the user removed this agent of a workflow. Opened again, it is
    /// back.
    fn removed(&self, flow: &WorkflowItem, member: &WorkflowMember) -> bool {
        member.outcome.is_some()
            && self.choice.dismissed.contains(&member.key(&flow.id))
            && !self.on_screen(&member.child_id)
    }

    /// Whether it runs, ended a moment ago or is on screen.
    fn stays(&self, other: &OtherSubagent) -> bool {
        other.running || self.until(other).is_some() || self.on_screen(&other.id)
    }

    fn on_screen(&self, child_id: &str) -> bool {
        (self.choice.viewed).is_some_and(|viewed| viewed.child_id == child_id)
    }

    /// When the row of one that ended goes, if it has not gone yet.
    fn until(&self, other: &OtherSubagent) -> Option<u64> {
        let ended = other.ended.as_ref()?;
        if other.workflow_id.is_some() || self.choice.dismissed.contains(&ended.run_id) {
            return None;
        }
        let stays = match ended.outcome {
            Outcome::Completed => DONE_MS,
            Outcome::Stopped | Outcome::Failed => FAILED_MS,
        };
        Some(ended.ended_at_ms + stays).filter(|until| self.choice.now_ms < *until)
    }

    fn row(&self, agent: Agent) -> Row {
        let row = |key: String| Row {
            mark: agent.mark(),
            doing: agent.doing(),
            ..Row::new(key, agent.name())
        };
        match agent {
            Agent::Run(item) => Row {
                time: Some((item.started_at_ms, None)),
                open: match item.local {
                    true => Open::Agent(Target::run(item)),
                    false => Open::External,
                },
                stop: match item.interruptible {
                    true => Ok(Stop::Subagent(item.run_id.clone())),
                    false => Err("Harness cannot stop this subagent by itself"),
                },
                ..row(item.key().as_wire())
            },
            Agent::Workflow(flow) => Row {
                time: Some((flow.started_at_ms, None)),
                doing: format!(
                    "{} · {} active",
                    flow.phase.as_deref().map_or("Workflow".into(), flat),
                    flow.members_active
                ),
                open: Open::Workflow(flow.id.clone()),
                stop: match flow.stoppable {
                    true => Ok(Stop::Workflow(flow.id.clone())),
                    false => {
                        Err("The main agent waits for this workflow: stop the main agent instead")
                    }
                },
                ..row(flow.key().as_wire())
            },
            Agent::Member(flow, member, _) => {
                let run = (member.subagent.as_ref()).map(|item| self.row(Agent::Run(item)));
                Row {
                    time: run.as_ref().and_then(|run| run.time),
                    run: member.outcome.map(|_| member.key(&flow.id)),
                    open: match &member.subagent {
                        Some(item) if !item.local => Open::External,
                        _ => Open::Agent(Target::member(member)),
                    },
                    stop: match run {
                        Some(run) => run.stop,
                        None if member.outcome.is_some() => Ok(Stop::Dismiss),
                        None => Err(ENDED),
                    },
                    ..row(member.key(&flow.id))
                }
            }
            Agent::Other(other) => {
                let ended = other.ended.as_ref();
                let row = row(other.key().as_wire());
                let result = ended.and_then(|ended| ended.result.as_deref()).map(flat);
                Row {
                    time: match ended {
                        Some(ended) => Some((ended.started_at_ms, Some(ended.ended_at_ms))),
                        None => other.started_at_ms.map(|started| (started, None)),
                    },
                    run: ended.map(|ended| ended.run_id.clone()),
                    until: self.until(other),
                    doing: match row.mark {
                        Mark::Failed => "Failed".into(),
                        Mark::Stopped => "Stopped".into(),
                        Mark::Done | Mark::Unknown => {
                            match result.filter(|text| !text.is_empty()) {
                                Some(result) => format!("Finished · {result}"),
                                None => "Finished".into(),
                            }
                        }
                        _ => row.doing,
                    },
                    stop: if other.running {
                        Err("Another subagent started this one: stop that one, or message it")
                    } else {
                        Ok(Stop::Dismiss)
                    },
                    open: Open::Agent(Target::other(other)),
                    ..row
                }
            }
        }
    }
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
