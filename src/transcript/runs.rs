//! Groups consecutive tool calls into runs and phrases their summaries.

use super::cells::thought_time;
use super::{
    Cell, DETAILED_PREVIEW, Display, FindField, Hit, Level, NameSegment, Presentation, Thinking,
    Toggle, Tool, Transcript, View, display_name_mapped, fit, parse_tool_arguments, shows_diff,
    target_text_from_parsed, thought_level, truncate,
};
use crate::{
    diff::Applied,
    stopwatch::{Stopwatch, whole_seconds},
    theme,
};
use ratatui::{style::Modifier, text::Line};
use std::time::Duration;
use unicode_width::UnicodeWidthStr;

/// What a call does, for its group's summary. Derived from the tool name
/// only, so an unknown tool still counts (as "called N tools").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Edit,
    Search,
    Read,
    List,
    Mcp,
    Agent,
    Other,
    Shell,
}

/// The icon of a run whose calls are all of one kind; the same family as
/// `tool_icon`, so a run and its opened calls match.
fn kind_icon(kind: Kind) -> &'static str {
    match kind {
        Kind::Edit => "◆",
        Kind::Search | Kind::List => "⌕",
        Kind::Read => "◇",
        Kind::Agent => "◈",
        Kind::Mcp | Kind::Other | Kind::Shell => "❯",
    }
}

/// The icon a call's run starts with, from its tool name.
pub(crate) fn run_icon(name: &str) -> &'static str {
    kind_icon(kind(name))
}

pub(super) fn kind(name: &str) -> Kind {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("mcp__") {
        return Kind::Mcp;
    }
    let tokens: Vec<&str> = lower
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect();
    let any = |words: &[&str]| tokens.iter().any(|token| words.contains(token));
    if any(&["todo", "todos", "schedule"]) {
        Kind::Other
    } else if any(&["agent", "task", "subagent", "delegate"]) {
        Kind::Agent
    } else if any(&[
        "edit",
        "write",
        "replace",
        "patch",
        "create",
        "apply",
        "delete",
        "remove",
        "move",
        "rename",
        "multiedit",
        "str",
    ]) {
        Kind::Edit
    } else if any(&["grep", "glob", "search", "find", "rg"]) {
        Kind::Search
    } else if any(&["ls", "list", "tree", "dir", "du"]) {
        Kind::List
    } else if any(&["read", "view", "cat", "open"]) {
        Kind::Read
    } else if any(&[
        "bash", "shell", "sh", "exec", "run", "command", "terminal", "zsh", "cmd",
    ]) {
        Kind::Shell
    } else {
        Kind::Other
    }
}

/// The file a call reads or edits, from its usual argument names.
fn tool_path_from_value(value: &serde_json::Value) -> Option<String> {
    ["file_path", "path", "filePath", "notebook_path"]
        .iter()
        .find_map(|key| value.get(key)?.as_str().map(str::to_owned))
}

/// Lines an edit adds and removes, from its old/new text or written content.
fn edit_lines_from_value(value: Option<&serde_json::Value>) -> (usize, usize) {
    let Some(value) = value else {
        return (0, 0);
    };
    let lines = |key: &str| {
        value
            .get(key)
            .and_then(|text| text.as_str())
            .map_or(0, |text| text.lines().count())
    };
    let added = lines("new_string") + lines("content") + lines("new_str");
    let removed = lines("old_string") + lines("old_str");
    (added, removed)
}

/// `mcp__slack__post_message` → `slack`.
fn mcp_server(name: &str) -> Option<&str> {
    name.strip_prefix("mcp__")?.split("__").next()
}

/// What a call is, parsed once when it arrives (arguments never change),
/// so regrouping, find scans, rendering and context lookups never reparse
/// JSON or rebuild the label mapping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ToolFacts {
    pub(super) kind: Kind,
    /// The file it reads or edits.
    pub(super) path: Option<String>,
    /// Lines an edit adds and removes, estimated from its arguments.
    pub(super) added: usize,
    pub(super) removed: usize,
    /// The MCP server it calls.
    pub(super) server: Option<String>,
    /// Full logical target text (all explicit target values, or fallback),
    /// reused by find, target reveal and the header's one-line context.
    pub(super) full_target: String,
    /// Rendered human-readable label and its canonical-name mapping.
    pub(super) label: String,
    pub(super) name_segments: Vec<NameSegment>,
}

impl ToolFacts {
    pub(super) fn of(tool: &Tool) -> Self {
        let kind = kind(&tool.name);
        let parsed = parse_tool_arguments(&tool.arguments);
        let value = parsed.as_ref().ok();
        let path = value.and_then(tool_path_from_value);
        let (added, removed) = if kind == Kind::Edit {
            edit_lines_from_value(value)
        } else {
            (0, 0)
        };
        let full_target = target_text_from_parsed(&tool.arguments, parsed);
        let (label, name_segments) = display_name_mapped(&tool.name);
        Self {
            kind,
            path,
            added,
            removed,
            server: mcp_server(&tool.name).map(str::to_owned),
            full_target,
            label,
            name_segments,
        }
    }

    /// One-line context shown in a header or approval summary: the first line
    /// of the target text, or empty when there is no explicit target.
    pub(super) fn context_line(&self) -> &str {
        self.full_target.lines().next().unwrap_or_default()
    }

    /// What it works on, for the live hint: its context or rendered label.
    fn hint_target(&self) -> &str {
        let context = self.context_line();
        if context.is_empty() {
            &self.label
        } else {
            context
        }
    }
}

/// The phrase each kind contributes, in Claude Code's order: present and
/// past verb, then the counted noun.
const PHRASES: [(Kind, &str, &str, &str, &str); 8] = [
    (Kind::Edit, "editing", "edited", "file", "files"),
    (
        Kind::Search,
        "searching for",
        "searched for",
        "pattern",
        "patterns",
    ),
    (Kind::Read, "reading", "read", "file", "files"),
    (Kind::List, "listing", "listed", "directory", "directories"),
    (Kind::Mcp, "calling", "called", "time", "times"),
    (Kind::Agent, "running", "ran", "agent", "agents"),
    (Kind::Other, "calling", "called", "tool", "tools"),
    (
        Kind::Shell,
        "running",
        "ran",
        "shell command",
        "shell commands",
    ),
];

fn kind_index(kind: Kind) -> usize {
    PHRASES
        .iter()
        .position(|(phrase, ..)| *phrase == kind)
        .unwrap_or(0)
}

/// `slack`, `slack and github`, `slack, github and jira`.
fn name_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Columns before a thought on the live line: `  ⎿ ✻ `.
pub const LIVE_LINE_LEAD: usize = 6;

/// The live line: the `⎿` row that ends an active run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Hint {
    /// A call still running, by its target and cell.
    Running(String, u64),
    /// The latest call finished; the run waits for the next step.
    Done(String, Option<Duration>),
    /// The latest call failed.
    Failed(String, Option<Duration>),
    /// The latest committed thought's first line and how long it took.
    Thought(String, Option<Duration>),
    /// A thought still streaming into the run: its `✻` expands the stream.
    StreamingThought(String),
    /// Tool-call arguments are streaming: `Preparing Write… · 12.0 KB`.
    /// Provisional; never the arguments themselves.
    Preparing(String),
}

/// A run of consecutive tool calls, summarized the way Claude Code does:
/// one verb phrase per kind; a kind reads in present tense only while one of
/// its calls is running.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Summary {
    pub(super) open: bool,
    /// The run is the live tail of a running turn: it ends in the live line.
    pub(super) active: bool,
    pub(super) failed: usize,
    /// Outcome of the last call in run order that reported a result:
    /// `Some(true)` failed, `Some(false)` succeeded.
    pub(super) last_result_failed: Option<bool>,
    /// A call in the run has no recorded result.
    pub(super) missing: bool,
    /// Calls per kind, indexed like `PHRASES` (edits and reads count files).
    pub(super) counts: [usize; 8],
    /// Kinds with a call still running.
    pub(super) running: [bool; 8],
    pub(super) added: usize,
    pub(super) removed: usize,
    /// MCP servers called, in first-seen order.
    pub(super) servers: Vec<String>,
}

impl Summary {
    /// Whether the run is still live: the live tail of its turn, or a call
    /// in it is still running. A live dot stays subdued while waiting and
    /// pulses while the app is actively processing; only settled runs show
    /// a final outcome colour.
    pub(super) fn live(&self) -> bool {
        self.active || self.running.contains(&true)
    }

    /// What the run did at a glance: its kind's icon, or `●` when it mixes
    /// kinds.
    fn icon(&self) -> &'static str {
        let mut kinds = PHRASES
            .iter()
            .zip(&self.counts)
            .filter(|(_, count)| **count > 0)
            .map(|(phrase, _)| phrase.0);
        match (kinds.next(), kinds.next()) {
            (Some(kind), None) => kind_icon(kind),
            _ => "●",
        }
    }

    /// `Searched for 2 patterns, read 3 files, running 1 shell command…`.
    pub(super) fn phrase(&self) -> String {
        let mut parts = Vec::new();
        for (index, &(kind, present, past, one, many)) in PHRASES.iter().enumerate() {
            let count = self.counts[index];
            if count == 0 {
                continue;
            }
            let verb = if self.running[index] { present } else { past };
            parts.push(match kind {
                Kind::Mcp if !self.servers.is_empty() => {
                    let servers = name_list(&self.servers);
                    if count == 1 {
                        format!("{verb} {servers}")
                    } else {
                        format!("{verb} {servers} {count} {many}")
                    }
                }
                Kind::Mcp => format!(
                    "{verb} {count} MCP {}",
                    if count == 1 { "tool" } else { "tools" }
                ),
                Kind::Edit if self.added + self.removed > 0 => format!(
                    "{verb} {count} {} +{} −{}",
                    if count == 1 { one } else { many },
                    self.added,
                    self.removed
                ),
                _ => format!("{verb} {count} {}", if count == 1 { one } else { many }),
            });
        }
        let mut phrase = parts.join(", ");
        if let Some(first) = phrase.get(..1) {
            phrase = first.to_ascii_uppercase() + &phrase[1..];
        }
        if self.running.contains(&true) {
            phrase.push('…');
        }
        phrase
    }
}

/// The summary line: `● Read 3 files, ran 1 shell command · 1 failed`.
pub(super) fn summary_row(summary: &Summary, width: usize) -> Line<'static> {
    let t = theme::get();
    // A live dot is static subdued here; the view pulses it while active
    // processing (see `pulses`). Settled runs show their last outcome.
    let dot = if summary.live() || summary.missing {
        t.subdued()
    } else {
        match summary.last_result_failed {
            Some(true) => t.fg(t.bad),
            Some(false) => t.fg(t.good),
            None => t.subdued(),
        }
    };
    // A failure must survive a narrow row: the phrase gives way first.
    let failed = (summary.failed > 0).then(|| format!(" · {} failed", summary.failed));
    let reserved = failed.as_deref().map_or(0, UnicodeWidthStr::width);
    let phrase = truncate(&summary.phrase(), width.saturating_sub(2 + reserved).max(1));
    let mut segments = vec![(format!("{} ", summary.icon()), dot), (phrase, t.subdued())];
    if let Some(failed) = failed {
        segments.push((failed, t.fg(t.bad)));
    }
    Line::from(fit(segments, width))
}

/// The `⎿` row naming what is happening now. `running` is how long a running
/// call has taken so far.
fn live_row(hint: &Hint, running: Option<Duration>, width: usize) -> Line<'static> {
    let t = theme::get();
    let time = match hint {
        Hint::Running(..) => running,
        Hint::Done(_, took) | Hint::Failed(_, took) => *took,
        _ => None,
    };
    let time = time
        .and_then(whole_seconds)
        .map(|time| format!(" · {time}"))
        .unwrap_or_default();
    // The time must survive a long command: the target gives way first.
    let target = |target: &str, mark: usize| {
        let room = width.saturating_sub(4 + mark + time.width()).max(1);
        format!("{}{time}", truncate(target, room))
    };
    let thought = t.muted().add_modifier(Modifier::ITALIC);
    let mut segments = vec![("  ⎿ ".to_owned(), t.muted())];
    match hint {
        Hint::Running(call, _) => segments.push((target(call, 0), t.muted())),
        Hint::Done(call, _) => {
            segments.push(("✓ ".to_owned(), t.fg(t.good)));
            segments.push((target(call, 2), t.muted()));
        }
        Hint::Failed(call, _) => {
            segments.push(("✗ ".to_owned(), t.fg(t.bad)));
            segments.push((target(call, 2), t.muted()));
        }
        Hint::Thought(line, took) => {
            let time = thought_time(*took, width.saturating_sub(LIVE_LINE_LEAD));
            segments.push((format!("✻ {time}{line}"), thought));
        }
        Hint::StreamingThought(line) => segments.push((format!("✻ {line}"), thought)),
        Hint::Preparing(status) => segments.push((status.clone(), t.muted())),
    }
    Line::from(fit(segments, width))
}

/// One call inside a run, as the keyboard run inspector describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunCallInfo {
    pub label: String,
    pub context: String,
    pub running: bool,
    pub failed: bool,
    pub no_result: bool,
}

/// One tool run derived from the current cells and presentation, with a
/// stable lead cell id for keyboard inspection. Unlike a click target, the id
/// names the run's first cell, so a later result or appended call keeps it
/// while an eviction or re-heading retires it instead of moving it to another
/// run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunInfo {
    pub id: u64,
    /// Claude Code style summary phrase, excluding the failure suffix.
    pub phrase: String,
    pub failed: usize,
    pub open: bool,
    pub running: usize,
    pub no_result: usize,
    /// Harness turn number and this run's 1-based place within it.
    pub turn: u64,
    pub ordinal: usize,
    pub calls: Vec<RunCallInfo>,
}

impl Transcript {
    /// Every tool run in the cache, in transcript order, for keyboard
    /// inspection. Derives the same summary and open state as the transcript
    /// layout but works if an update arrived since the last layout.
    pub fn runs(&self, view: View) -> Vec<RunInfo> {
        let mut runs = Vec::new();
        let mut index = 0;
        let mut last_turn: Option<u64> = None;
        let mut ordinal = 0;
        while index < self.cells.len() {
            if let Some(end) = self.run_end(index, view.display) {
                let (summary, _) = self.run_summary(index, end, view);
                let turn = self.cells[index].turn;
                if last_turn != Some(turn) {
                    last_turn = Some(turn);
                    ordinal = 0;
                }
                ordinal += 1;
                let calls = self
                    .cells
                    .range(index..=end)
                    .filter_map(|entry| {
                        let Cell::Tool(tool) = &entry.cell else {
                            return None;
                        };
                        let missing = tool.output.is_none();
                        let running = self.call_running(entry, tool);
                        Some(RunCallInfo {
                            label: tool.label(),
                            context: tool.context(),
                            running,
                            failed: tool.output.is_some() && tool.error,
                            no_result: missing && !running,
                        })
                    })
                    .collect::<Vec<_>>();
                let running = calls.iter().filter(|call| call.running).count();
                let no_result = calls.iter().filter(|call| call.no_result).count();
                runs.push(RunInfo {
                    id: self.cells[index].id,
                    phrase: summary.phrase(),
                    failed: summary.failed,
                    open: summary.open,
                    running,
                    no_result,
                    turn,
                    ordinal,
                    calls,
                });
                index = end + 1;
            } else {
                index += 1;
            }
        }
        runs
    }

    /// Whether `id` still leads a run under `view`, without constructing
    /// summaries or call rows. Used to validate an inspector target before
    /// accepting Enter.
    pub fn has_run(&self, id: u64, view: View) -> bool {
        let mut index = 0;
        while index < self.cells.len() {
            if let Some(end) = self.run_end(index, view.display) {
                if self.cells[index].id == id {
                    return true;
                }
                index = end + 1;
            } else {
                index += 1;
            }
        }
        false
    }

    /// The first row of the run led by `id` in the last layout.
    pub fn run_row(&self, id: u64) -> Option<usize> {
        self.placed()
            .find_map(|(start, entry, _)| (entry.id == id).then_some(start))
    }

    /// Derives every cell's presentation for `view`: which consecutive tool
    /// calls form a run, whether each run is open, and how much of each call
    /// shows. Cheap (no rendering) and skipped while nothing changed; a cell
    /// whose presentation changes is laid out again.
    pub(super) fn regroup(&mut self, view: View) {
        if self.grouped == Some(view) {
            return;
        }
        self.grouped = Some(view);
        self.hint = None;
        let mut next = vec![Presentation::default(); self.cells.len()];
        let mut index = 0;
        // The last run only started subagents: they are listed right below it.
        let mut starts = false;
        while index < self.cells.len() {
            if let Some(end) = self.run_end(index, view.display) {
                self.present_run(index, end, view, &mut next);
                let mut facts = self
                    .cells
                    .range(index..=end)
                    .filter_map(|of| of.facts.as_ref());
                starts = facts.all(|facts| facts.kind == Kind::Agent);
                index = end + 1;
                continue;
            }
            let entry = &self.cells[index];
            next[index] = Presentation {
                level: match &entry.cell {
                    Cell::Thinking(_) => thought_level(view.thinking, entry.expanded),
                    Cell::Shell(_)
                        if entry.expanded
                            || view.display == Display::Detailed
                            || view.find.is_some_and(|m| {
                                m.cell == entry.id && m.field == FindField::ToolResult
                            }) =>
                    {
                        Level::Full
                    }
                    _ => Level::Line,
                },
                joined: starts && matches!(entry.cell, Cell::SubagentsStarted(_)),
                expanded: entry.expanded,
                reveal: view.find.filter(|m| m.cell == entry.id),
                ..Presentation::default()
            };
            starts = false;
            index += 1;
        }
        for (entry, presentation) in self.cells.iter_mut().zip(next) {
            if entry.presentation != presentation {
                entry.presentation = presentation;
                entry.dirty = true;
            }
        }
        self.touch();
    }

    /// The last cell of the run that starts at a tool call at `start`. Every
    /// call belongs to a run, even a lone one, so a second call never
    /// restructures the first: the summary line only changes its words.
    /// Reasoning between and after calls belongs to the run (shown as its
    /// live hint, then folded). Anything else (a prompt, a reply, a notice,
    /// a subagent start or settlement, an error, todos) or a new turn ends it, except that Focus folds a
    /// turn's interim replies and todos into one run per turn.
    pub(super) fn run_end(&self, start: usize, display: Display) -> Option<usize> {
        let first = &self.cells[start];
        if !matches!(first.cell, Cell::Tool(_)) {
            return None;
        }
        let mut last_tool = start;
        let mut end = start;
        for (index, entry) in self.cells.iter().enumerate().skip(start + 1) {
            if entry.turn != first.turn {
                break;
            }
            match entry.cell {
                Cell::Tool(_) => {
                    last_tool = index;
                    end = index;
                }
                // Reasoning right after the last call so far stays in.
                Cell::Thinking(_) if end + 1 == index => end = index,
                Cell::Thinking(_) | Cell::Assistant(_) | Cell::Todos(_)
                    if display == Display::Focus => {}
                _ => break,
            }
        }
        // Focus keeps the turn's final reply (after the last call) outside.
        Some(end.max(last_tool))
    }

    /// The run's summary, and what its live line says while no model output
    /// is streaming: a running call, else the latest thought or result.
    fn run_summary(&self, start: usize, end: usize, view: View) -> (Summary, Option<Hint>) {
        let mut summary = Summary::default();
        let mut files: [Vec<&str>; 2] = [Vec::new(), Vec::new()];
        let mut latest: Option<Hint> = None;
        let mut running_target = None;
        for entry in self.cells.range(start..=end) {
            let (Cell::Tool(tool), Some(facts)) = (&entry.cell, &entry.facts) else {
                if let Cell::Thinking(thought) = &entry.cell
                    && view.thinking != Thinking::Hidden
                    && let Some(line) = thought.text.trim().lines().next()
                {
                    latest = Some(Hint::Thought(line.to_owned(), thought.elapsed));
                }
                continue;
            };
            let index = kind_index(facts.kind);
            let missing = tool.output.is_none();
            let failed = !missing && tool.error;
            let running = self.call_running(entry, tool);
            summary.failed += usize::from(failed);
            summary.missing |= missing;
            if !missing {
                summary.last_result_failed = Some(tool.error);
            }
            summary.running[index] |= running;
            if running {
                running_target = Some((facts.hint_target().to_owned(), entry.id));
            }
            latest = Some(if running {
                Hint::Running(facts.hint_target().to_owned(), entry.id)
            } else if failed {
                Hint::Failed(facts.hint_target().to_owned(), entry.took)
            } else {
                Hint::Done(facts.hint_target().to_owned(), entry.took)
            });
            // A failed edit changed nothing; it shows only as "1 failed".
            if failed && facts.kind == Kind::Edit {
                continue;
            }
            // With `/diffs on`, an edit counts what Harness applied; off, or
            // without every hunk, the estimate from its arguments, as before.
            let applied = tool
                .diff
                .as_ref()
                .filter(|_| view.diffs && facts.kind == Kind::Edit);
            let (added, removed) = applied
                .and_then(Applied::counts)
                .unwrap_or((facts.added, facts.removed));
            summary.added += added;
            summary.removed += removed;
            if let Some(server) = &facts.server
                && !summary.servers.contains(server)
            {
                summary.servers.push(server.clone());
            }
            // Edits and reads count distinct files.
            let distinct = match facts.kind {
                Kind::Edit => Some(0),
                Kind::Read => Some(1),
                _ => None,
            };
            // A patch names no file in its arguments: its applied hunks do.
            let paths: Vec<&str> = match (facts.path.as_deref(), applied) {
                (Some(path), _) => vec![path],
                // Files and lines fall back to the estimate together.
                (None, Some(diff)) if diff.counts().is_some() => {
                    diff.paths.iter().map(String::as_str).collect()
                }
                (None, _) => Vec::new(),
            };
            match distinct {
                Some(set) if !paths.is_empty() => {
                    for path in paths {
                        if !files[set].contains(&path) {
                            files[set].push(path);
                            summary.counts[index] += 1;
                        }
                    }
                }
                _ => summary.counts[index] += 1,
            }
        }
        // A run from an earlier turn is history even if a new turn is
        // running now.
        summary.active = end + 1 == self.cells.len() && self.turn_is_live(self.cells[start].turn);
        summary.open = self.cells[start]
            .group_open
            .unwrap_or(view.display == Display::Detailed);
        (
            summary,
            running_target
                .map(|(target, cell)| Hint::Running(target, cell))
                .or(latest),
        )
    }

    /// What the live line says now: streaming call arguments or a streaming
    /// thought (whichever is latest, so at most one is set), then what the
    /// run itself says.
    fn live_hint(&self) -> Option<Hint> {
        self.preparing
            .clone()
            .map(Hint::Preparing)
            .or_else(|| self.streaming.clone().map(Hint::StreamingThought))
            .or_else(|| self.hint.clone())
    }

    /// Writes the live line into the row its cell keeps for it. It changes
    /// with every delta, so it is never part of a cell's cached layout: the
    /// cell above it can be a long diff.
    pub(super) fn draw_live_line(&mut self, width: usize) {
        if !self.ends_in_live_line() {
            return;
        }
        let Some(hint) = self.live_hint() else {
            return;
        };
        let running = self
            .running_call()
            .zip(self.now)
            .map(|(call, now)| call.elapsed(now));
        let Some((_, content)) = self.cells.back_mut().and_then(|entry| entry.cache.as_mut())
        else {
            return;
        };
        let row = content.lines.len() - 1;
        content.lines[row] = live_row(&hint, running, width);
        content.targets.retain(|hit| hit.row != row);
        if matches!(hint, Hint::StreamingThought(_)) {
            // The thought marker expands the live stream; the rest of the
            // row still opens or folds the run.
            content.targets.push(Hit {
                row,
                cols: (4, 6),
                toggle: Toggle::Stream,
            });
        }
        content.targets.push(Hit {
            row,
            cols: (0, usize::MAX),
            toggle: Toggle::Group,
        });
    }

    /// The time of the call the live line names as running.
    pub(super) fn running_call(&self) -> Option<&Stopwatch> {
        let Hint::Running(_, cell) = self.live_hint()? else {
            return None;
        };
        let entry = self.cells.iter().rev().find(|entry| entry.id == cell)?;
        entry.running.as_ref().filter(|_| self.ends_in_live_line())
    }

    fn ends_in_live_line(&self) -> bool {
        self.cells
            .back()
            .is_some_and(|entry| entry.presentation.live_line)
    }

    /// Whether a find target in `start..=end` temporarily reveals this run.
    fn find_reveals_run(&self, start: usize, end: usize, view: View) -> bool {
        view.find
            .is_some_and(|m| self.cells.range(start..=end).any(|e| e.id == m.cell))
    }

    /// The same open state the presentation derives: explicit choice, the
    /// display mode default, or a find reveal in this run.
    pub(super) fn run_open(&self, start: usize, end: usize, view: View) -> bool {
        self.cells[start]
            .group_open
            .unwrap_or(view.display == Display::Detailed)
            || self.find_reveals_run(start, end, view)
    }

    fn present_run(&mut self, start: usize, end: usize, view: View, next: &mut [Presentation]) {
        // A find target inside this run opens only this run and call.
        let find = view
            .find
            .filter(|m| self.cells.range(start..=end).any(|e| e.id == m.cell));
        let (mut summary, hint) = self.run_summary(start, end, view);
        let open = self.run_open(start, end, view);
        summary.open = open;
        for (index, entry) in self.cells.range(start..=end).enumerate() {
            let level = match &entry.cell {
                Cell::Tool(tool) => {
                    // While find is active, one output at a time: the user's
                    // pinned expansion is suppressed (not mutated) so only the
                    // matched call's result can render Full, and closing find
                    // restores the saved pin.
                    let level = if entry.expanded && view.find.is_none() {
                        Level::Full
                    } else if open {
                        match (&tool.output, view.display) {
                            (None, _) => Level::Line,
                            (Some(_), Display::Detailed) => Level::Preview(DETAILED_PREVIEW),
                            (Some(_), _) => Level::Line,
                        }
                    } else if tool.output.is_some() && tool.error {
                        Level::Line
                    } else if shows_diff(tool, view) && view.display != Display::Focus {
                        // Like Claude Code: edits stay unfolded with their
                        // diff while the run folds reads and searches.
                        Level::Line
                    } else {
                        Level::Hidden
                    };
                    // A result hit needs the retained output visible; the
                    // renderer bounds it and adds an excerpt past the cap.
                    if level != Level::Hidden
                        && find
                            .is_some_and(|m| m.cell == entry.id && m.field == FindField::ToolResult)
                    {
                        Level::Full
                    } else {
                        level
                    }
                }
                Cell::Thinking(_) if open || entry.expanded || view.thinking == Thinking::Full => {
                    thought_level(view.thinking, entry.expanded)
                }
                Cell::Assistant(_) | Cell::Todos(_) if open => Level::Line,
                _ => Level::Hidden,
            };
            next[start + index] = Presentation {
                joined: index > 0,
                indent: 2,
                level,
                heading: (index == 0).then(|| summary.clone()),
                expanded: entry.expanded,
                pending: match &entry.cell {
                    Cell::Tool(tool) => self.call_running(entry, tool),
                    _ => false,
                },
                reveal: find.filter(|m| m.cell == entry.id),
                diff: matches!(&entry.cell, Cell::Tool(tool) if shows_diff(tool, view)),
                live_line: false,
                took: entry.took,
            };
        }
        if summary.active {
            // A thought with rows of its own at the end of the run already
            // says what is happening: naming it again would repeat it.
            let thought_shown = self.thought_in_place
                || matches!(self.cells[end].cell, Cell::Thinking(_))
                    && next[end].level != Level::Hidden;
            self.hint = hint.filter(|_| !thought_shown);
            next[end].live_line = self.live_hint().is_some();
        }
    }
}
