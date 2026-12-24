//! One subagent's conversation as `/work` shows it: read-only, followed live,
//! and separate from the attached session's transcript.

use crate::{
    conversation::{self, Entry},
    display::safe_text_owned,
    live::{Live, LiveTool},
    markdown, theme,
    transcript::{
        Cell, Display, Thinking, Transcript, View, reasoning_rows_indented, streaming_thought_row,
        truncate,
    },
    transport::Stream,
};
use ratatui::text::{Line, Span};
use serde_json::Value;

/// Newest cells kept, as in the attached session's transcript.
const MAX_CELLS: usize = 512;

/// One committed step of the conversation.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// What the subagent was told, by its parent or a user.
    Prompt(String),
    TurnStarted,
    TurnEnded(Option<String>),
    /// The unfinished output became (or was replaced by) what follows.
    Committed,
    Entry(Entry),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ConversationUpdate {
    /// The conversation so far. Later updates continue exactly from here.
    Opened {
        steps: Vec<Step>,
        /// Older messages were left out.
        truncated: bool,
        /// It began as a copy of its parent's conversation, which is left out.
        inherited: bool,
        running: bool,
        /// Reasoning and text of the step in progress.
        unfinished: Option<(String, String)>,
    },
    Steps(Vec<Step>),
    Stream(Stream),
    Failed(String),
}

impl ConversationUpdate {
    pub(super) fn parse(method: &str, params: &Value) -> Option<Self> {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        match method {
            "work/conversation" => Some(Self::Opened {
                steps: params["events"]
                    .as_array()?
                    .iter()
                    .flat_map(steps)
                    .collect(),
                truncated: params["truncated"] == true,
                inherited: params["inherited"] == true,
                running: params["running"] == true,
                unfinished: params["unfinished"]
                    .as_object()
                    .map(|step| (text(&step["reasoning"]), text(&step["text"]))),
            }),
            "work/conversation-event" => Some(Self::Steps(steps(&params["event"]))),
            "work/conversation-stream" => Some(Self::Stream(match params["kind"].as_str()? {
                "start" => Stream::Start,
                "text" => Stream::Text(text(&params["text"])),
                "reasoning" => Stream::Reasoning(text(&params["text"])),
                "tool" => Stream::Tool {
                    index: params["index"].as_u64()?,
                    name: params["name"].as_str().map(str::to_owned),
                    bytes: params["bytes"].as_u64()?,
                },
                // A committed step is retired by its event, which may come later.
                "end" if params["outcome"]["kind"] != "committed" => Stream::Clear,
                _ => return None,
            })),
            _ => None,
        }
    }
}

fn steps(event: &Value) -> Vec<Step> {
    let kind = event["type"].as_str().unwrap_or_default();
    let data = &event["data"];
    match kind {
        "user/message" => vec![Step::Prompt(crate::sdk::content_text(&data["content"]))],
        "turn/start" => vec![Step::TurnStarted],
        "turn/end" => vec![Step::TurnEnded(conversation::turn_problem(&data["reason"]))],
        "assistant/attempt" => vec![Step::Committed],
        "assistant/message" => std::iter::once(Step::Committed)
            .chain(
                conversation::entries(kind, data)
                    .into_iter()
                    .map(Step::Entry),
            )
            .collect(),
        _ => conversation::entries(kind, data)
            .into_iter()
            .map(Step::Entry)
            .collect(),
    }
}

/// Which subagent a conversation belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// Its durable session id: later runs continue the same conversation.
    pub child_id: String,
    pub name: String,
    /// The run whose facts can be shown, when it was opened from one.
    pub run_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Status {
    Reading,
    Running,
    Idle,
    Failed(String),
}

pub(super) struct Conversation {
    pub(super) target: Target,
    pub(super) status: Status,
    transcript: Transcript,
    /// What is missing before the first message. Kept apart from the
    /// transcript, which drops its oldest cells.
    notices: Transcript,
    /// Cells pushed since the conversation opened.
    pushed: usize,
    /// Older messages are gone, and a notice says so.
    missing: bool,
    live: Option<Live>,
    view: View,
    /// Rows of the notices in the last layout, with the blank row after them.
    head: usize,
    /// Rows of the transcript in the last layout; the unfinished step follows.
    committed: usize,
    rows: LiveRows,
}

/// Rows of the unfinished step, kept while nothing they depend on changed.
#[derive(Default)]
struct LiveRows {
    key: Option<(usize, usize, usize, View, usize, Option<LiveTool>)>,
    lines: Vec<Line<'static>>,
}

impl Conversation {
    pub(super) fn new(target: Target) -> Self {
        Self {
            target,
            status: Status::Reading,
            transcript: Transcript::new(MAX_CELLS),
            notices: Transcript::new(2),
            pushed: 0,
            missing: false,
            live: None,
            // Reasoning is why this view is opened, so it starts in full; an
            // open run keeps each thought beside the calls it led to.
            view: View {
                display: Display::Detailed,
                thinking: Thinking::Full,
                ..View::default()
            },
            head: 0,
            committed: 0,
            rows: LiveRows::default(),
        }
    }

    pub(super) fn apply(&mut self, update: ConversationUpdate) {
        match update {
            ConversationUpdate::Opened {
                steps,
                truncated,
                inherited,
                running,
                unfinished,
            } => {
                self.transcript.clear();
                self.notices.clear();
                self.pushed = 0;
                self.missing = false;
                if inherited {
                    self.notices.push(Cell::Notice(
                        "This subagent started with a copy of its parent's conversation, which is not repeated here.".into(),
                    ));
                }
                if truncated {
                    self.note_missing();
                }
                for step in steps {
                    self.step(step);
                }
                // The turn may have started before the first event shown.
                self.set_running(running);
                self.replace_live(unfinished.map(|(reasoning, text)| {
                    let mut live = Live::default();
                    live.push(Stream::Reasoning(reasoning));
                    live.push(Stream::Text(text));
                    live
                }));
            }
            ConversationUpdate::Steps(steps) => {
                for step in steps {
                    self.step(step);
                }
            }
            ConversationUpdate::Stream(Stream::Start) => self.replace_live(Some(Live::default())),
            ConversationUpdate::Stream(Stream::Clear) => self.replace_live(None),
            ConversationUpdate::Stream(delta) => {
                if let Some(live) = &mut self.live {
                    live.push(delta);
                }
            }
            ConversationUpdate::Failed(message) => {
                self.replace_live(None);
                self.status = Status::Failed(safe_text_owned(message));
            }
        }
    }

    /// Starts, replaces or ends the unfinished step. Its cached rows go too:
    /// their key only tells apart the lengths of one growing step.
    fn replace_live(&mut self, live: Option<Live>) {
        self.live = live;
        self.rows = LiveRows::default();
    }

    fn step(&mut self, step: Step) {
        match step {
            Step::Prompt(text) if !text.trim().is_empty() => {
                self.push(Cell::User(safe_text_owned(text)));
            }
            Step::Prompt(_) => {}
            Step::TurnStarted => {
                self.transcript.begin_turn();
                self.set_running(true);
            }
            Step::TurnEnded(problem) => {
                self.replace_live(None);
                self.set_running(false);
                if let Some(problem) = problem {
                    self.push(Cell::Error(safe_text_owned(problem)));
                }
            }
            Step::Committed => self.replace_live(None),
            Step::Entry(Entry::Reply(text)) if !text.trim().is_empty() => {
                self.push(Cell::Assistant(safe_text_owned(text)));
            }
            Step::Entry(Entry::Reasoning(mut thought)) if !thought.text.trim().is_empty() => {
                thought.text = safe_text_owned(thought.text);
                self.push(Cell::Thinking(thought));
            }
            Step::Entry(Entry::Reply(_) | Entry::Reasoning(_)) => {}
            Step::Entry(Entry::ToolCall {
                id,
                name,
                arguments,
            }) => self.push(Cell::tool_call(id, name, arguments)),
            Step::Entry(Entry::ToolResult {
                id,
                output,
                error,
                diffs,
            }) => {
                if let Some(unmatched) = self.transcript.finish_tool(id, output, error, diffs) {
                    self.push(unmatched);
                }
            }
        }
    }

    fn push(&mut self, cell: Cell) {
        self.transcript.push(cell);
        self.pushed += 1;
        if self.pushed == MAX_CELLS + 1 {
            self.note_missing();
        }
    }

    fn note_missing(&mut self) {
        if !self.missing {
            self.missing = true;
            self.notices
                .push(Cell::Notice("Earlier messages are not shown.".into()));
        }
    }

    fn set_running(&mut self, running: bool) {
        self.transcript.set_live(running);
        self.status = if running {
            Status::Running
        } else {
            Status::Idle
        };
    }

    pub(super) fn thinking(&self) -> Thinking {
        self.view.thinking
    }

    pub(super) fn toggle_thinking(&mut self) {
        self.view.thinking = match self.view.thinking {
            Thinking::Full => Thinking::Collapsed,
            _ => Thinking::Full,
        };
    }

    pub(super) fn toggle_detail(&mut self) {
        self.view.display = match self.view.display {
            Display::Detailed => Display::Normal,
            _ => Display::Detailed,
        };
    }

    /// Lays the conversation out. Returns its rows, and how far the messages
    /// moved since the last layout: up by the rows dropped, down by a notice.
    pub(super) fn layout(&mut self, width: usize) -> (usize, isize) {
        let evicted = self.transcript.take_evicted_rows();
        let notices = self.notices.height(width, self.view);
        let head = notices + usize::from(notices > 0);
        let moved = head as isize - self.head as isize - evicted as isize;
        self.head = head;
        self.layout_live(width);
        self.committed = self.transcript.height(width, self.view);
        (head + self.committed + self.rows.lines.len(), moved)
    }

    fn layout_live(&mut self, width: usize) {
        let Some(live) = &mut self.live else {
            self.rows = LiveRows::default();
            return;
        };
        let key = (
            live.reasoning.len(),
            live.text.len(),
            width,
            self.view,
            theme::generation(),
            live.tool.clone(),
        );
        if self.rows.key.as_ref() == Some(&key) {
            return;
        }
        let t = theme::get();
        let mut lines = Vec::new();
        let reasoning = if self.view.thinking == Thinking::Collapsed {
            streaming_thought_row("", live.thought_row(width.saturating_sub(2)), width, 0)
        } else {
            reasoning_rows_indented(&live.reasoning, width, self.view.thinking, false, 0)
        };
        if !reasoning.lines.is_empty() {
            lines.push(Line::default());
            lines.extend(reasoning.lines);
        }
        if !live.text.trim().is_empty() {
            lines.push(Line::default());
            let first = [Span::styled("● ", t.accent())];
            lines.extend(
                markdown::render_with_copy(&live.text, width, &first, &[Span::raw("  ")]).0,
            );
        }
        if let Some(tool) = &live.tool {
            lines.push(Line::default());
            lines.push(Line::styled(truncate(&tool.status(), width), t.muted()));
        }
        self.rows = LiveRows {
            key: Some(key),
            lines,
        };
    }

    /// Up to `count` rows from `start` of the last layout.
    pub(super) fn rows(&self, start: usize, count: usize) -> Vec<Line<'static>> {
        let mut rows = self.notices.rows_with_copy(start, count).0;
        if start < self.head {
            rows.resize(count.min(self.head - start), Line::default());
        }
        let start = start.saturating_sub(self.head);
        rows.extend(self.transcript.rows_with_copy(start, count - rows.len()).0);
        let skip = start.saturating_sub(self.committed);
        rows.extend(
            self.rows
                .lines
                .iter()
                .skip(skip)
                .take(count.saturating_sub(rows.len()))
                .cloned(),
        );
        rows
    }
}
